use std::sync::Arc;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, Response, StatusCode, header};
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tower::ServiceExt;

struct Instance {
    _dir: tempfile::TempDir,
    base: String,
    router: Router,
    state: Arc<filehub::state::AppState>,
    cookie: String,
    csrf: String,
    root_id: i64,
    _server: tokio::task::JoinHandle<()>,
}

async fn start() -> Instance {
    let dir = tempfile::tempdir().unwrap();
    let state = filehub::state::AppState::new_test(dir.path(), "test-token")
        .await
        .unwrap();
    let router = filehub::app::router(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let served = router.clone();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, served).await;
    });

    let setup = send_json(
        &router,
        Method::POST,
        "/api/v1/setup",
        None,
        None,
        json!({"token":"test-token","username":"admin","password":"correct horse"}),
    )
    .await;
    assert_eq!(setup.status(), StatusCode::OK);
    let cookie = session_cookie(&setup);
    let body = json_body(setup).await;
    let csrf = body["csrf_token"].as_str().unwrap().to_owned();

    let features = send_json(
        &router,
        Method::PUT,
        "/api/v1/admin/users/1",
        Some(&cookie),
        Some(&csrf),
        json!({
            "feature_federation_mount": true,
            "feature_federation_share": true,
        }),
    )
    .await;
    assert_eq!(
        features.status(),
        StatusCode::OK,
        "enabling federation failed"
    );

    state
        .db
        .upsert_settings_batch(vec![
            ("federation.enabled_inbound".to_owned(), "true".to_owned()),
            ("federation.enabled_outbound".to_owned(), "true".to_owned()),
            ("federation.allow_loopback".to_owned(), "true".to_owned()),
            (
                "federation.allow_plaintext_lan".to_owned(),
                "true".to_owned(),
            ),
            // The integration suite runs in a debug build; WebRTC's DTLS/SCTP
            // path is much slower there and would turn a 17 MB fixture into a
            // timeout. The browser-free WebSocket tunnel covers the same code
            // path deterministically.
            ("federation.webrtc".to_owned(), "false".to_owned()),
        ])
        .await
        .unwrap();
    state.reload_settings(true).await.unwrap();

    let roots = send(&router, Method::GET, "/api/v1/roots", Some(&cookie), None).await;
    assert_eq!(roots.status(), StatusCode::OK);
    let roots = json_body(roots).await;
    let root_id = roots["roots"][0]["id"].as_i64().unwrap();

    std::fs::create_dir_all(dir.path().join("users/admin/shared")).unwrap();
    std::fs::write(dir.path().join("users/admin/shared/hello.txt"), b"hello").unwrap();
    std::fs::write(dir.path().join("users/admin/shared/nested.txt"), b"nested").unwrap();

    Instance {
        _dir: dir,
        base: format!("http://{addr}"),
        router,
        state,
        cookie,
        csrf,
        root_id,
        _server: server,
    }
}

async fn send(
    app: &Router,
    method: Method,
    uri: &str,
    cookie: Option<&str>,
    csrf: Option<&str>,
) -> Response<Body> {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(cookie) = cookie {
        builder = builder.header(header::COOKIE, cookie);
    }
    if let Some(csrf) = csrf {
        builder = builder.header("x-csrf-token", csrf);
    }
    app.clone()
        .oneshot(builder.body(Body::empty()).unwrap())
        .await
        .unwrap()
}

async fn send_json(
    app: &Router,
    method: Method,
    uri: &str,
    cookie: Option<&str>,
    csrf: Option<&str>,
    body: Value,
) -> Response<Body> {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(cookie) = cookie {
        builder = builder.header(header::COOKIE, cookie);
    }
    if let Some(csrf) = csrf {
        builder = builder.header("x-csrf-token", csrf);
    }
    app.clone()
        .oneshot(builder.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap()
}

async fn send_bytes(
    app: &Router,
    method: Method,
    uri: &str,
    cookie: Option<&str>,
    csrf: Option<&str>,
    data: Vec<u8>,
) -> Response<Body> {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::CONTENT_TYPE, "application/octet-stream");
    if let Some(cookie) = cookie {
        builder = builder.header(header::COOKIE, cookie);
    }
    if let Some(csrf) = csrf {
        builder = builder.header("x-csrf-token", csrf);
    }
    app.clone()
        .oneshot(builder.body(Body::from(data)).unwrap())
        .await
        .unwrap()
}

fn session_cookie(response: &Response<Body>) -> String {
    response
        .headers()
        .get(header::SET_COOKIE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .unwrap()
        .to_owned()
}

async fn json_body(response: Response<Body>) -> Value {
    let bytes = to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

async fn upload(app: &Instance, root: i64, dir: &str, name: &str, data: &[u8]) -> Response<Body> {
    let created = send_json(
        &app.router,
        Method::POST,
        "/api/v1/uploads",
        Some(&app.cookie),
        Some(&app.csrf),
        json!({"root": root, "path": dir, "filename": name, "total_size": data.len()}),
    )
    .await;
    assert_eq!(created.status(), StatusCode::OK, "create upload failed");
    let body = json_body(created).await;
    let id = body["upload_id"].as_str().unwrap().to_owned();
    let put = send_bytes(
        &app.router,
        Method::PUT,
        &format!("/api/v1/uploads/{id}/chunks/0"),
        Some(&app.cookie),
        Some(&app.csrf),
        data.to_vec(),
    )
    .await;
    assert!(
        put.status().is_success(),
        "chunk upload failed: {}",
        put.status()
    );
    send_json(
        &app.router,
        Method::POST,
        &format!("/api/v1/uploads/{id}/complete"),
        Some(&app.cookie),
        Some(&app.csrf),
        json!({}),
    )
    .await
}

async fn peer(
    client: &reqwest::Client,
    base: &str,
    method: Method,
    path: &str,
    token: Option<&str>,
    key: Option<&str>,
    body: Option<Value>,
) -> reqwest::Response {
    let mut request = client
        .request(method, format!("{base}/api/federation/v1{path}"))
        .header("content-type", "application/json");
    if let Some(token) = token {
        request = request.bearer_auth(token);
    }
    if let Some(key) = key {
        request = request.header("idempotency-key", key);
    }
    if let Some(body) = body {
        request = request.body(body.to_string());
    }
    request.send().await.unwrap()
}

async fn wait_job(app: &Instance, id: &str) -> Value {
    for _ in 0..100 {
        let response = send(
            &app.router,
            Method::GET,
            &format!("/api/v1/jobs/{id}"),
            Some(&app.cookie),
            None,
        )
        .await;
        let body = json_body(response).await;
        match body["status"].as_str() {
            Some("completed") => return body,
            Some("failed") => panic!("job failed: {body}"),
            Some("cancelled") => panic!("job cancelled: {body}"),
            _ => tokio::time::sleep(std::time::Duration::from_millis(50)).await,
        }
    }
    panic!("job did not finish");
}

async fn peer_json(response: reqwest::Response) -> Value {
    let status = response.status();
    let bytes = response.bytes().await.unwrap();
    assert!(
        status.is_success() || status == StatusCode::MULTI_STATUS,
        "peer returned {status}: {}",
        String::from_utf8_lossy(&bytes)
    );
    serde_json::from_slice(&bytes).unwrap_or(Value::Null)
}

async fn put_chunk(
    client: &reqwest::Client,
    base: &str,
    token: &str,
    upload_id: &str,
    index: usize,
    key: &str,
    body: Vec<u8>,
) -> StatusCode {
    client
        .put(format!(
            "{base}/api/federation/v1/uploads/{upload_id}/chunks/{index}"
        ))
        .bearer_auth(token)
        .header("idempotency-key", key)
        .body(body)
        .send()
        .await
        .unwrap()
        .status()
}

#[tokio::test]
async fn roots_mark_unreachable_remote_offline_and_list_returns_503() {
    let app = start().await;
    let root_id = app
        .state
        .db
        .federation_add_remote_root(1, "Offline", "/__filehub_remote__/offline", true)
        .await
        .unwrap();
    let key = filehub::federation::crypto::mount_key(&app.state.db)
        .await
        .unwrap();
    let ciphertext = filehub::federation::crypto::encrypt(&key, "offline-token").unwrap();
    let mount_id = app
        .state
        .db
        .federation_create_mount(
            1,
            root_id,
            "http://127.0.0.1:1",
            1,
            "Offline",
            "ro",
            "",
            "[]",
            &ciphertext,
            "",
            0,
            "fake-peer",
        )
        .await
        .unwrap();
    app.state
        .db
        .federation_bind_root(root_id, mount_id)
        .await
        .unwrap();

    let roots = send(
        &app.router,
        Method::GET,
        "/api/v1/roots",
        Some(&app.cookie),
        None,
    )
    .await;
    assert_eq!(roots.status(), StatusCode::OK);
    let roots = json_body(roots).await;
    let roots = roots["roots"].as_array().unwrap();
    assert!(
        roots
            .iter()
            .any(|root| root["id"] == app.root_id && root["online"] == true)
    );
    assert!(
        roots
            .iter()
            .any(|root| root["id"] == root_id && root["online"] == false),
        "unreachable remote root should be offline: {roots:?}"
    );

    let list = send(
        &app.router,
        Method::GET,
        &format!("/api/v1/list?root={root_id}&path="),
        Some(&app.cookie),
        None,
    )
    .await;
    assert_eq!(list.status(), StatusCode::SERVICE_UNAVAILABLE);
    let list = json_body(list).await;
    assert_eq!(list["error"]["code"], "REMOTE_OFFLINE");
}

#[tokio::test]
async fn chained_mount_gets_a_direct_delegated_session() {
    let a = start().await;
    let b = start().await;
    let c = start().await;

    std::fs::create_dir_all(a._dir.path().join("users/admin/chain")).unwrap();
    std::fs::write(
        a._dir.path().join("users/admin/chain/hello.txt"),
        b"direct chain body",
    )
    .unwrap();

    let grant_a = send_json(
        &a.router,
        Method::POST,
        "/api/v1/remote/grants",
        Some(&a.cookie),
        Some(&a.csrf),
        json!({
            "root": a.root_id,
            "path": "chain",
            "label": "chain",
            "mode": "rw",
            "allow_chain_share": true,
        }),
    )
    .await;
    assert_eq!(grant_a.status(), StatusCode::OK);
    let grant_a = json_body(grant_a).await;
    let grant_a_id = grant_a["id"].as_i64().unwrap();

    let token_a = send_json(
        &a.router,
        Method::POST,
        "/api/v1/remote/tokens",
        Some(&a.cookie),
        Some(&a.csrf),
        json!({"name": "to-b", "grant_ids": [grant_a_id]}),
    )
    .await;
    assert_eq!(token_a.status(), StatusCode::OK);
    let token_a = json_body(token_a).await["token"]
        .as_str()
        .unwrap()
        .to_owned();

    let mount_b = send_json(
        &b.router,
        Method::POST,
        "/api/v1/remote/mounts",
        Some(&b.cookie),
        Some(&b.csrf),
        json!({"urls": [a.base], "token": token_a, "grant_id": grant_a_id, "alias": "a"}),
    )
    .await;
    assert_eq!(mount_b.status(), StatusCode::OK);
    let mount_b = json_body(mount_b).await;
    let b_remote_root = mount_b["root_id"].as_i64().unwrap();

    let grant_b = send_json(
        &b.router,
        Method::POST,
        "/api/v1/remote/grants",
        Some(&b.cookie),
        Some(&b.csrf),
        json!({
            "root": b_remote_root,
            "path": "",
            "label": "chain",
            "mode": "rw",
            "allow_chain_share": true,
        }),
    )
    .await;
    assert_eq!(grant_b.status(), StatusCode::OK, "B chained grant failed");
    let grant_b = json_body(grant_b).await;
    let grant_b_id = grant_b["id"].as_i64().unwrap();

    let token_b = send_json(
        &b.router,
        Method::POST,
        "/api/v1/remote/tokens",
        Some(&b.cookie),
        Some(&b.csrf),
        json!({"name": "to-c", "grant_ids": [grant_b_id]}),
    )
    .await;
    assert_eq!(token_b.status(), StatusCode::OK);
    let token_b = json_body(token_b).await["token"]
        .as_str()
        .unwrap()
        .to_owned();

    let mount_c = send_json(
        &c.router,
        Method::POST,
        "/api/v1/remote/mounts",
        Some(&c.cookie),
        Some(&c.csrf),
        json!({"urls": [b.base], "token": token_b, "grant_id": grant_b_id, "alias": "chain"}),
    )
    .await;
    assert_eq!(mount_c.status(), StatusCode::OK);
    let mount_c = json_body(mount_c).await;
    let c_remote_root = mount_c["root_id"].as_i64().unwrap();

    let copy = send_json(
        &c.router,
        Method::POST,
        "/api/v1/fs/transfer-jobs",
        Some(&c.cookie),
        Some(&c.csrf),
        json!({
            "source_root": c_remote_root,
            "paths": ["hello.txt"],
            "dest_root": c.root_id,
            "dest_path": "",
            "move_items": false,
            "preserve_mtime": true,
        }),
    )
    .await;
    assert_eq!(copy.status(), StatusCode::OK, "chained copy submit failed");
    let copy = json_body(copy).await;
    wait_job(&c, copy["job_id"].as_str().unwrap()).await;
    assert_eq!(
        std::fs::read(c._dir.path().join("users/admin/hello.txt")).unwrap(),
        b"direct chain body"
    );

    // D -> C -> B -> A: the direct-session request must recurse through both
    // middle instances and still mint the token at the origin.
    let d = start().await;
    let grant_c = send_json(
        &c.router,
        Method::POST,
        "/api/v1/remote/grants",
        Some(&c.cookie),
        Some(&c.csrf),
        json!({
            "root": c_remote_root,
            "path": "",
            "label": "chain2",
            "mode": "rw",
            "allow_chain_share": true,
        }),
    )
    .await;
    assert_eq!(grant_c.status(), StatusCode::OK);
    let grant_c = json_body(grant_c).await;
    let grant_c_id = grant_c["id"].as_i64().unwrap();
    let token_c = send_json(
        &c.router,
        Method::POST,
        "/api/v1/remote/tokens",
        Some(&c.cookie),
        Some(&c.csrf),
        json!({"name": "to-d", "grant_ids": [grant_c_id]}),
    )
    .await;
    assert_eq!(token_c.status(), StatusCode::OK);
    let token_c = json_body(token_c).await["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let mount_d = send_json(
        &d.router,
        Method::POST,
        "/api/v1/remote/mounts",
        Some(&d.cookie),
        Some(&d.csrf),
        json!({"urls": [c.base], "token": token_c, "grant_id": grant_c_id, "alias": "chain2"}),
    )
    .await;
    assert_eq!(mount_d.status(), StatusCode::OK);
    let d_remote_root = json_body(mount_d).await["root_id"].as_i64().unwrap();
    let copy = send_json(
        &d.router,
        Method::POST,
        "/api/v1/fs/transfer-jobs",
        Some(&d.cookie),
        Some(&d.csrf),
        json!({
            "source_root": d_remote_root,
            "paths": ["hello.txt"],
            "dest_root": d.root_id,
            "dest_path": "",
            "move_items": false,
            "preserve_mtime": true,
        }),
    )
    .await;
    assert_eq!(copy.status(), StatusCode::OK, "four-hop copy submit failed");
    let copy = json_body(copy).await;
    wait_job(&d, copy["job_id"].as_str().unwrap()).await;
    assert_eq!(
        std::fs::read(d._dir.path().join("users/admin/hello.txt")).unwrap(),
        b"direct chain body"
    );

    let c_instance = c.state.db.federation_instance_id().await.unwrap();
    let d_instance = d.state.db.federation_instance_id().await.unwrap();
    let tokens = send(
        &a.router,
        Method::GET,
        "/api/v1/remote/tokens",
        Some(&a.cookie),
        None,
    )
    .await;
    let tokens = json_body(tokens).await;
    assert!(
        tokens["tokens"]
            .as_array()
            .unwrap()
            .iter()
            .any(|token| token["name"] == format!("direct:{c_instance}")),
        "upstream should issue a delegated direct token: {tokens}"
    );
    assert!(
        tokens["tokens"]
            .as_array()
            .unwrap()
            .iter()
            .any(|token| token["name"] == format!("direct:{d_instance}")),
        "four-hop upstream should issue a delegated direct token: {tokens}"
    );
}

#[tokio::test]
async fn federation_contract_round_trip() {
    let peer_instance = start().await;
    let mount_instance = start().await;

    let grant = send_json(
        &peer_instance.router,
        Method::POST,
        "/api/v1/remote/grants",
        Some(&peer_instance.cookie),
        Some(&peer_instance.csrf),
        json!({"root": peer_instance.root_id, "path": "shared", "label": "Shared", "mode": "rw"}),
    )
    .await;
    assert_eq!(grant.status(), StatusCode::OK);
    let grant = json_body(grant).await;
    let grant_id = grant["id"].as_i64().unwrap();

    let token = send_json(
        &peer_instance.router,
        Method::POST,
        "/api/v1/remote/tokens",
        Some(&peer_instance.cookie),
        Some(&peer_instance.csrf),
        json!({"name": "contract", "grant_ids": [grant_id]}),
    )
    .await;
    assert_eq!(token.status(), StatusCode::OK);
    let token = json_body(token).await;
    let token_id = token["id"].as_i64().unwrap();
    let token = token["token"].as_str().unwrap().to_owned();

    let mount = send_json(
        &mount_instance.router,
        Method::POST,
        "/api/v1/remote/mounts",
        Some(&mount_instance.cookie),
        Some(&mount_instance.csrf),
        json!({
            "urls": ["http://127.0.0.1:1", peer_instance.base],
            "token": token.clone(),
            "grant_id": grant_id,
            "alias": "peer",
        }),
    )
    .await;
    assert_eq!(mount.status(), StatusCode::OK, "mount failed");
    let mount = json_body(mount).await;
    let remote_root = mount["root_id"].as_i64().unwrap();
    let roots = send(
        &mount_instance.router,
        Method::GET,
        "/api/v1/roots",
        Some(&mount_instance.cookie),
        None,
    )
    .await;
    assert_eq!(roots.status(), StatusCode::OK);
    let roots = json_body(roots).await;
    let roots = roots["roots"].as_array().unwrap();
    assert!(
        roots
            .iter()
            .any(|root| root["id"] == mount_instance.root_id && root["online"] == true)
    );
    assert!(
        roots
            .iter()
            .any(|root| root["id"] == remote_root && root["online"] == true),
        "remote root should be online: {roots:?}"
    );
    let listed = send(
        &mount_instance.router,
        Method::GET,
        "/api/v1/remote/mounts",
        Some(&mount_instance.cookie),
        None,
    )
    .await;
    let listed = json_body(listed).await;
    let addresses = listed["mounts"][0]["addresses"].as_array().unwrap();
    assert_eq!(addresses.len(), 2);
    assert_eq!(addresses[0]["state"], "offline");
    assert_eq!(addresses[1]["active"], true);
    assert_eq!(listed["mounts"][0]["base_url"], peer_instance.base);

    let duplicate = send_json(
        &mount_instance.router,
        Method::POST,
        "/api/v1/remote/mounts",
        Some(&mount_instance.cookie),
        Some(&mount_instance.csrf),
        json!({
            "urls": [peer_instance.base],
            "token": token.clone(),
            "grant_id": grant_id,
            "alias": "another name",
        }),
    )
    .await;
    assert_eq!(duplicate.status(), StatusCode::OK);
    assert_eq!(json_body(duplicate).await["root_id"], remote_root);
    let listed = send(
        &mount_instance.router,
        Method::GET,
        "/api/v1/remote/mounts",
        Some(&mount_instance.cookie),
        None,
    )
    .await;
    assert_eq!(
        json_body(listed).await["mounts"].as_array().unwrap().len(),
        1
    );

    let remote_mkdir = send_json(
        &mount_instance.router,
        Method::POST,
        "/api/v1/fs/mkdir",
        Some(&mount_instance.cookie),
        Some(&mount_instance.csrf),
        json!({"root": remote_root, "path": "", "name": "repeat-dir"}),
    )
    .await;
    assert_eq!(remote_mkdir.status(), StatusCode::OK);
    let remote_mkdir = send_json(
        &mount_instance.router,
        Method::POST,
        "/api/v1/fs/mkdir",
        Some(&mount_instance.cookie),
        Some(&mount_instance.csrf),
        json!({"root": remote_root, "path": "", "name": "repeat-dir"}),
    )
    .await;
    assert_eq!(remote_mkdir.status(), StatusCode::CONFLICT);

    let mtime = 1_700_000_001_i64;
    let remote_upload = send_json(
        &mount_instance.router,
        Method::POST,
        "/api/v1/uploads",
        Some(&mount_instance.cookie),
        Some(&mount_instance.csrf),
        json!({
            "root": remote_root,
            "path": "",
            "filename": "remote-mtime.txt",
            "total_size": 3,
            "chunk_size": 3,
            "mtime": mtime
        }),
    )
    .await;
    assert_eq!(remote_upload.status(), StatusCode::OK);
    let remote_upload = json_body(remote_upload).await;
    let remote_upload_id = remote_upload["upload_id"].as_str().unwrap();
    let chunk = send_bytes(
        &mount_instance.router,
        Method::PUT,
        &format!("/api/v1/uploads/{remote_upload_id}/chunks/0"),
        Some(&mount_instance.cookie),
        Some(&mount_instance.csrf),
        b"abc".to_vec(),
    )
    .await;
    assert_eq!(chunk.status(), StatusCode::OK);
    let complete = send(
        &mount_instance.router,
        Method::POST,
        &format!("/api/v1/uploads/{remote_upload_id}/complete"),
        Some(&mount_instance.cookie),
        Some(&mount_instance.csrf),
    )
    .await;
    assert_eq!(complete.status(), StatusCode::OK);
    let remote_mtime = std::fs::metadata(
        peer_instance
            ._dir
            .path()
            .join("users/admin/shared/remote-mtime.txt"),
    )
    .unwrap()
    .modified()
    .unwrap()
    .duration_since(std::time::UNIX_EPOCH)
    .unwrap()
    .as_secs();
    assert_eq!(remote_mtime, mtime as u64);

    let legacy_mtime_ms = 1_700_000_003_000_i64;
    let legacy_upload = send_json(
        &mount_instance.router,
        Method::POST,
        "/api/v1/uploads",
        Some(&mount_instance.cookie),
        Some(&mount_instance.csrf),
        json!({
            "root": remote_root,
            "path": "",
            "filename": "remote-legacy-mtime.txt",
            "total_size": 3,
            "chunk_size": 3,
            "mtime": legacy_mtime_ms
        }),
    )
    .await;
    assert_eq!(legacy_upload.status(), StatusCode::OK);
    let legacy_upload = json_body(legacy_upload).await;
    let legacy_upload_id = legacy_upload["upload_id"].as_str().unwrap();
    let legacy_chunk = send_bytes(
        &mount_instance.router,
        Method::PUT,
        &format!("/api/v1/uploads/{legacy_upload_id}/chunks/0"),
        Some(&mount_instance.cookie),
        Some(&mount_instance.csrf),
        b"abc".to_vec(),
    )
    .await;
    assert_eq!(legacy_chunk.status(), StatusCode::OK);
    let legacy_complete = send(
        &mount_instance.router,
        Method::POST,
        &format!("/api/v1/uploads/{legacy_upload_id}/complete"),
        Some(&mount_instance.cookie),
        Some(&mount_instance.csrf),
    )
    .await;
    assert_eq!(legacy_complete.status(), StatusCode::OK);
    let legacy_remote_mtime = std::fs::metadata(
        peer_instance
            ._dir
            .path()
            .join("users/admin/shared/remote-legacy-mtime.txt"),
    )
    .unwrap()
    .modified()
    .unwrap()
    .duration_since(std::time::UNIX_EPOCH)
    .unwrap()
    .as_secs();
    assert_eq!(legacy_remote_mtime, 1_700_000_003);

    let future = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 2 * 86_400;
    let rejected = send_json(
        &mount_instance.router,
        Method::POST,
        "/api/v1/uploads",
        Some(&mount_instance.cookie),
        Some(&mount_instance.csrf),
        json!({
            "root": remote_root,
            "path": "",
            "filename": "remote-future.txt",
            "total_size": 3,
            "chunk_size": 3,
            "mtime": future
        }),
    )
    .await;
    assert_eq!(rejected.status(), StatusCode::BAD_REQUEST);

    let update = send_json(
        &mount_instance.router,
        Method::PUT,
        "/api/v1/remote/mounts/1/addresses",
        Some(&mount_instance.cookie),
        Some(&mount_instance.csrf),
        json!({"urls": [peer_instance.base, "http://127.0.0.1:1"]}),
    )
    .await;
    assert_eq!(update.status(), StatusCode::OK);
    let listed = send(
        &mount_instance.router,
        Method::GET,
        "/api/v1/remote/mounts",
        Some(&mount_instance.cookie),
        None,
    )
    .await;
    let listed = json_body(listed).await;
    let addresses = listed["mounts"][0]["addresses"].as_array().unwrap();
    assert_eq!(addresses.len(), 2);
    assert_eq!(addresses[0]["active"], true);

    std::fs::create_dir_all(peer_instance._dir.path().join("users/admin/shared/sub")).unwrap();
    std::fs::write(
        peer_instance
            ._dir
            .path()
            .join("users/admin/shared/sub/attached.txt"),
        b"attached",
    )
    .unwrap();
    let second = send_json(
        &peer_instance.router,
        Method::POST,
        "/api/v1/remote/grants",
        Some(&peer_instance.cookie),
        Some(&peer_instance.csrf),
        json!({"root": peer_instance.root_id, "path": "shared/sub", "label": "Sub", "mode": "rw"}),
    )
    .await;
    let second_id = json_body(second).await["id"].as_i64().unwrap();
    let update = send_json(
        &peer_instance.router,
        Method::PATCH,
        &format!("/api/v1/remote/tokens/{token_id}"),
        Some(&peer_instance.cookie),
        Some(&peer_instance.csrf),
        json!({"grant_ids": [grant_id, second_id]}),
    )
    .await;
    assert_eq!(update.status(), StatusCode::OK);
    let available = send(
        &mount_instance.router,
        Method::GET,
        "/api/v1/remote/mounts/1/grants",
        Some(&mount_instance.cookie),
        None,
    )
    .await;
    let available = json_body(available).await;
    assert_eq!(available["grants"].as_array().unwrap().len(), 2);
    let attach = send_json(
        &mount_instance.router,
        Method::POST,
        &format!("/api/v1/remote/mounts/1/grants/{second_id}"),
        Some(&mount_instance.cookie),
        Some(&mount_instance.csrf),
        json!({}),
    )
    .await;
    assert_eq!(attach.status(), StatusCode::OK);
    let attach = json_body(attach).await;
    let attached_root = attach["root_id"].as_i64().unwrap();
    let attached_list = send(
        &mount_instance.router,
        Method::GET,
        &format!("/api/v1/list?root={attached_root}&path="),
        Some(&mount_instance.cookie),
        None,
    )
    .await;
    let attached_list = json_body(attached_list).await;
    assert!(
        attached_list["entries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["name"].as_str() == Some("attached.txt"))
    );

    let peer_list = send(
        &peer_instance.router,
        Method::GET,
        &format!("/api/v1/list?root={}&path=", peer_instance.root_id),
        Some(&peer_instance.cookie),
        None,
    )
    .await;
    let peer_list = json_body(peer_list).await;
    let shared_marked = peer_list["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["name"].as_str() == Some("shared"))
        .and_then(|entry| entry["shared"].as_bool());
    assert_eq!(shared_marked, Some(true));

    let delete_shared = send_json(
        &peer_instance.router,
        Method::POST,
        "/api/v1/fs/delete/preview",
        Some(&peer_instance.cookie),
        Some(&peer_instance.csrf),
        json!({"root": peer_instance.root_id, "paths": ["shared"]}),
    )
    .await;
    assert_eq!(delete_shared.status(), StatusCode::CONFLICT);

    let list = send(
        &mount_instance.router,
        Method::GET,
        &format!("/api/v1/list?root={remote_root}&path="),
        Some(&mount_instance.cookie),
        None,
    )
    .await;
    let list_status = list.status();
    let list = json_body(list).await;
    assert_eq!(list_status, StatusCode::OK, "remote list failed: {list}");
    let names: Vec<&str> = list["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|entry| entry["name"].as_str())
        .collect();
    assert!(
        names.contains(&"hello.txt"),
        "remote list missing hello.txt"
    );

    let page_dir = peer_instance._dir.path().join("users/admin/shared/page");
    std::fs::create_dir_all(&page_dir).unwrap();
    for index in 0..5 {
        std::fs::write(page_dir.join(format!("item-{index}.txt")), b"x").unwrap();
    }
    let first_page = send(
        &mount_instance.router,
        Method::GET,
        &format!("/api/v1/list?root={remote_root}&path=page&limit=2"),
        Some(&mount_instance.cookie),
        None,
    )
    .await;
    assert_eq!(first_page.status(), StatusCode::OK);
    let first_page = json_body(first_page).await;
    let first_names: Vec<String> = first_page["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|entry| entry["name"].as_str().map(str::to_owned))
        .collect();
    let cursor = first_page["next_cursor"].as_str().unwrap().to_owned();
    let second_page = send(
        &mount_instance.router,
        Method::GET,
        &format!("/api/v1/list?root={remote_root}&path=page&limit=2&cursor={cursor}"),
        Some(&mount_instance.cookie),
        None,
    )
    .await;
    assert_eq!(second_page.status(), StatusCode::OK);
    let second_page = json_body(second_page).await;
    let second_names: Vec<String> = second_page["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|entry| entry["name"].as_str().map(str::to_owned))
        .collect();
    assert_eq!(first_names.len(), 2);
    assert_eq!(second_names.len(), 2);
    assert!(
        first_names.iter().all(|name| !second_names.contains(name)),
        "remote pagination repeated the first page: {first_names:?} vs {second_names:?}"
    );

    let mkdir = send_json(
        &mount_instance.router,
        Method::POST,
        "/api/v1/fs/mkdir",
        Some(&mount_instance.cookie),
        Some(&mount_instance.csrf),
        json!({"root": remote_root, "path": "", "name": "created"}),
    )
    .await;
    assert_eq!(mkdir.status(), StatusCode::OK);

    let uploaded = upload(
        &mount_instance,
        remote_root,
        "created",
        "note.txt",
        b"remote body",
    )
    .await;
    assert_eq!(uploaded.status(), StatusCode::OK, "remote upload failed");
    let remote_file = peer_instance
        ._dir
        .path()
        .join("users/admin/shared/created/note.txt");
    assert_eq!(std::fs::read(&remote_file).unwrap(), b"remote body");

    let rename = send_json(
        &mount_instance.router,
        Method::POST,
        "/api/v1/fs/rename",
        Some(&mount_instance.cookie),
        Some(&mount_instance.csrf),
        json!({"root": remote_root, "path": "created/note.txt", "new_name": "renamed.txt"}),
    )
    .await;
    assert_eq!(rename.status(), StatusCode::OK);
    assert!(
        peer_instance
            ._dir
            .path()
            .join("users/admin/shared/created/renamed.txt")
            .is_file()
    );

    let zip = send_json(
        &mount_instance.router,
        Method::POST,
        "/api/v1/download/zip",
        Some(&mount_instance.cookie),
        Some(&mount_instance.csrf),
        json!({"root": remote_root, "paths": ["created"]}),
    )
    .await;
    assert_eq!(zip.status(), StatusCode::OK, "remote recursive zip failed");
    let bytes = to_bytes(zip.into_body(), 8 * 1024 * 1024).await.unwrap();
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes.to_vec())).unwrap();
    let mut found = false;
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index).unwrap();
        if entry.name().unwrap() == "created/renamed.txt" {
            let mut content = String::new();
            std::io::Read::read_to_string(&mut entry, &mut content).unwrap();
            assert_eq!(content, "remote body");
            found = true;
        }
    }
    assert!(found, "zip missing remote file");

    let preview = send_json(
        &mount_instance.router,
        Method::POST,
        "/api/v1/fs/delete/preview",
        Some(&mount_instance.cookie),
        Some(&mount_instance.csrf),
        json!({"root": remote_root, "paths": ["created/renamed.txt"]}),
    )
    .await;
    assert_eq!(preview.status(), StatusCode::OK);
    let preview = json_body(preview).await;
    let delete = send_json(
        &mount_instance.router,
        Method::POST,
        "/api/v1/fs/delete",
        Some(&mount_instance.cookie),
        Some(&mount_instance.csrf),
        json!({
            "token": preview["token"],
            "confirm_code": preview["confirm_code"],
        }),
    )
    .await;
    assert!(
        delete.status().is_success(),
        "delete failed: {}",
        delete.status()
    );
    assert!(
        !peer_instance
            ._dir
            .path()
            .join("users/admin/shared/created/renamed.txt")
            .exists()
    );

    std::fs::write(
        mount_instance._dir.path().join("users/admin/local-up.txt"),
        b"local body",
    )
    .unwrap();
    let cross = send_json(
        &mount_instance.router,
        Method::POST,
        "/api/v1/fs/transfer-jobs",
        Some(&mount_instance.cookie),
        Some(&mount_instance.csrf),
        json!({
            "source_root": mount_instance.root_id,
            "paths": ["local-up.txt"],
            "dest_root": remote_root,
            "dest_path": "",
            "move_items": false,
        }),
    )
    .await;
    assert_eq!(
        cross.status(),
        StatusCode::OK,
        "cross transfer submit failed"
    );
    let cross = json_body(cross).await;
    let job_id = cross["job_id"].as_str().unwrap();
    wait_job(&mount_instance, job_id).await;
    let remote_copy = peer_instance
        ._dir
        .path()
        .join("users/admin/shared/local-up.txt");
    assert_eq!(std::fs::read(&remote_copy).unwrap(), b"local body");

    // A file larger than a single upload chunk exercises the concurrent chunk
    // pipeline and the peer's bitmap merge. The byte pattern catches misplaced
    // or overlapping writes.
    let big_name = "large-upload.bin";
    let big_len = 17 * 1024 * 1024 + 123;
    let big: Vec<u8> = (0..big_len).map(|index| (index % 251) as u8).collect();
    std::fs::write(
        mount_instance
            ._dir
            .path()
            .join("users/admin")
            .join(big_name),
        &big,
    )
    .unwrap();
    let big_job = send_json(
        &mount_instance.router,
        Method::POST,
        "/api/v1/fs/transfer-jobs",
        Some(&mount_instance.cookie),
        Some(&mount_instance.csrf),
        json!({
            "source_root": mount_instance.root_id,
            "paths": [big_name],
            "dest_root": remote_root,
            "dest_path": "",
            "move_items": false,
        }),
    )
    .await;
    assert_eq!(
        big_job.status(),
        StatusCode::OK,
        "large upload submit failed"
    );
    let big_job = json_body(big_job).await;
    wait_job(&mount_instance, big_job["job_id"].as_str().unwrap()).await;
    assert_eq!(
        std::fs::read(
            peer_instance
                ._dir
                .path()
                .join("users/admin/shared")
                .join(big_name)
        )
        .unwrap(),
        big,
        "large multi-chunk upload differs"
    );

    std::fs::write(
        mount_instance
            ._dir
            .path()
            .join("users/admin/move-local.txt"),
        b"move body",
    )
    .unwrap();
    let moved = send_json(
        &mount_instance.router,
        Method::POST,
        "/api/v1/fs/transfer-jobs",
        Some(&mount_instance.cookie),
        Some(&mount_instance.csrf),
        json!({
            "source_root": mount_instance.root_id,
            "paths": ["move-local.txt"],
            "dest_root": remote_root,
            "dest_path": "",
            "move_items": true,
        }),
    )
    .await;
    assert_eq!(moved.status(), StatusCode::OK);
    let moved = json_body(moved).await;
    wait_job(&mount_instance, moved["job_id"].as_str().unwrap()).await;
    assert_eq!(
        std::fs::read(
            peer_instance
                ._dir
                .path()
                .join("users/admin/shared/move-local.txt")
        )
        .unwrap(),
        b"move body"
    );
    assert!(
        !mount_instance
            ._dir
            .path()
            .join("users/admin/move-local.txt")
            .exists()
    );

    let remote_source = peer_instance
        ._dir
        .path()
        .join("users/admin/shared/from-peer.txt");
    std::fs::write(&remote_source, b"peer body").unwrap();
    let back = send_json(
        &mount_instance.router,
        Method::POST,
        "/api/v1/fs/transfer-jobs",
        Some(&mount_instance.cookie),
        Some(&mount_instance.csrf),
        json!({
            "source_root": remote_root,
            "paths": ["from-peer.txt"],
            "dest_root": mount_instance.root_id,
            "dest_path": "",
            "move_items": false,
        }),
    )
    .await;
    assert_eq!(
        back.status(),
        StatusCode::OK,
        "remote to local submit failed"
    );
    let back = json_body(back).await;
    let job_id = back["job_id"].as_str().unwrap();
    wait_job(&mount_instance, job_id).await;
    assert_eq!(
        std::fs::read(mount_instance._dir.path().join("users/admin/from-peer.txt")).unwrap(),
        b"peer body"
    );

    let remote_nested = peer_instance
        ._dir
        .path()
        .join("users/admin/shared/nested/from-peer-nested.txt");
    std::fs::create_dir_all(remote_nested.parent().unwrap()).unwrap();
    std::fs::write(&remote_nested, b"nested peer body").unwrap();
    let nested_back = send_json(
        &mount_instance.router,
        Method::POST,
        "/api/v1/fs/transfer-jobs",
        Some(&mount_instance.cookie),
        Some(&mount_instance.csrf),
        json!({
            "source_root": remote_root,
            "paths": ["nested/from-peer-nested.txt"],
            "dest_root": mount_instance.root_id,
            "dest_path": "",
            "move_items": false,
        }),
    )
    .await;
    assert_eq!(nested_back.status(), StatusCode::OK);
    let nested_back = json_body(nested_back).await;
    wait_job(&mount_instance, nested_back["job_id"].as_str().unwrap()).await;
    assert_eq!(
        std::fs::read(
            mount_instance
                ._dir
                .path()
                .join("users/admin/from-peer-nested.txt")
        )
        .unwrap(),
        b"nested peer body"
    );

    let local_nested = mount_instance
        ._dir
        .path()
        .join("users/admin/nested/local-nested.txt");
    std::fs::create_dir_all(local_nested.parent().unwrap()).unwrap();
    std::fs::write(&local_nested, b"nested local body").unwrap();
    let nested_up = send_json(
        &mount_instance.router,
        Method::POST,
        "/api/v1/fs/transfer-jobs",
        Some(&mount_instance.cookie),
        Some(&mount_instance.csrf),
        json!({
            "source_root": mount_instance.root_id,
            "paths": ["nested/local-nested.txt"],
            "dest_root": remote_root,
            "dest_path": "",
            "move_items": false,
        }),
    )
    .await;
    assert_eq!(nested_up.status(), StatusCode::OK);
    let nested_up = json_body(nested_up).await;
    wait_job(&mount_instance, nested_up["job_id"].as_str().unwrap()).await;
    assert_eq!(
        std::fs::read(
            peer_instance
                ._dir
                .path()
                .join("users/admin/shared/local-nested.txt")
        )
        .unwrap(),
        b"nested local body"
    );

    let big_client = reqwest::Client::new();
    let created = big_client
        .post(format!("{}/api/federation/v1/uploads", peer_instance.base))
        .bearer_auth(&token)
        .header("idempotency-key", "big-upload")
        .json(&json!({
            "grant": grant_id,
            "dir": "",
            "filename": "big.bin",
            "total_size": 5 * 1024 * 1024,
            "chunk_size": 4 * 1024 * 1024,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(created.status(), StatusCode::OK);
    let created = created.json::<Value>().await.unwrap();
    let big_id = created["id"].as_str().unwrap().to_owned();
    let chunk0 = big_client
        .put(format!(
            "{}/api/federation/v1/uploads/{big_id}/chunks/0",
            peer_instance.base
        ))
        .bearer_auth(&token)
        .header("idempotency-key", "big-chunk-0")
        .body(vec![7_u8; 4 * 1024 * 1024])
        .send()
        .await
        .unwrap();
    assert_eq!(chunk0.status(), StatusCode::NO_CONTENT);
    let chunk1 = big_client
        .put(format!(
            "{}/api/federation/v1/uploads/{big_id}/chunks/1",
            peer_instance.base
        ))
        .bearer_auth(&token)
        .header("idempotency-key", "big-chunk-1")
        .body(vec![8_u8; 1024 * 1024])
        .send()
        .await
        .unwrap();
    assert_eq!(chunk1.status(), StatusCode::NO_CONTENT);
    let completed = big_client
        .post(format!(
            "{}/api/federation/v1/uploads/{big_id}/complete",
            peer_instance.base
        ))
        .bearer_auth(&token)
        .header("idempotency-key", "big-complete")
        .send()
        .await
        .unwrap();
    assert_eq!(completed.status(), StatusCode::OK);

    // Three 8 MB chunks sent at the same time exercise the peer's bitmap
    // merge; a lost update would make completion fail.
    const PARALLEL_CHUNK: usize = 8 * 1024 * 1024;
    let parallel_total = 2 * PARALLEL_CHUNK + 12_345;
    let mut parallel_head = vec![1_u8; PARALLEL_CHUNK];
    parallel_head.extend(vec![2_u8; PARALLEL_CHUNK]);
    let parallel_tail = vec![3_u8; 12_345];
    let created = big_client
        .post(format!("{}/api/federation/v1/uploads", peer_instance.base))
        .bearer_auth(&token)
        .header("idempotency-key", "parallel-upload")
        .json(&json!({
            "grant": grant_id,
            "dir": "",
            "filename": "parallel.bin",
            "total_size": parallel_total,
            "chunk_size": PARALLEL_CHUNK,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(created.status(), StatusCode::OK);
    let parallel_id = created.json::<Value>().await.unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let (chunk0, chunk1, chunk2) = tokio::join!(
        put_chunk(
            &big_client,
            &peer_instance.base,
            &token,
            &parallel_id,
            0,
            "parallel-chunk-0",
            parallel_head[..PARALLEL_CHUNK].to_vec(),
        ),
        put_chunk(
            &big_client,
            &peer_instance.base,
            &token,
            &parallel_id,
            1,
            "parallel-chunk-1",
            parallel_head[PARALLEL_CHUNK..].to_vec(),
        ),
        put_chunk(
            &big_client,
            &peer_instance.base,
            &token,
            &parallel_id,
            2,
            "parallel-chunk-2",
            parallel_tail.clone(),
        ),
    );
    assert_eq!(chunk0, StatusCode::NO_CONTENT);
    assert_eq!(chunk1, StatusCode::NO_CONTENT);
    assert_eq!(chunk2, StatusCode::NO_CONTENT);
    let completed = big_client
        .post(format!(
            "{}/api/federation/v1/uploads/{parallel_id}/complete",
            peer_instance.base
        ))
        .bearer_auth(&token)
        .header("idempotency-key", "parallel-complete")
        .send()
        .await
        .unwrap();
    assert_eq!(completed.status(), StatusCode::OK);
    let mut expected = parallel_head;
    expected.extend(parallel_tail);
    assert_eq!(
        std::fs::read(
            peer_instance
                ._dir
                .path()
                .join("users/admin/shared/parallel.bin")
        )
        .unwrap(),
        expected
    );

    let activity = send(
        &peer_instance.router,
        Method::GET,
        "/api/v1/remote/activity",
        Some(&peer_instance.cookie),
        None,
    )
    .await;
    assert_eq!(activity.status(), StatusCode::OK);
    let activity = json_body(activity).await;
    assert!(
        !activity["activity"].as_array().unwrap().is_empty(),
        "peer activity log is empty"
    );
}

#[tokio::test]
async fn federation_security_and_idempotency() {
    let peer_instance = start().await;
    let client = reqwest::Client::new();

    let anonymous = peer(
        &client,
        &peer_instance.base,
        Method::GET,
        "/grants",
        None,
        None,
        None,
    )
    .await;
    assert_eq!(anonymous.status(), StatusCode::UNAUTHORIZED);

    let invalid = peer(
        &client,
        &peer_instance.base,
        Method::GET,
        "/grants",
        Some("fhfed_invalid"),
        None,
        None,
    )
    .await;
    assert_eq!(invalid.status(), StatusCode::UNAUTHORIZED);

    let grant = send_json(
        &peer_instance.router,
        Method::POST,
        "/api/v1/remote/grants",
        Some(&peer_instance.cookie),
        Some(&peer_instance.csrf),
        json!({"root": peer_instance.root_id, "path": "shared", "label": "Shared", "mode": "rw"}),
    )
    .await;
    let grant = json_body(grant).await;
    let grant_id = grant["id"].as_i64().unwrap();

    let created = send_json(
        &peer_instance.router,
        Method::POST,
        "/api/v1/remote/tokens",
        Some(&peer_instance.cookie),
        Some(&peer_instance.csrf),
        json!({"name": "security", "grant_ids": [grant_id]}),
    )
    .await;
    assert_eq!(created.status(), StatusCode::OK);
    let created = json_body(created).await;
    let raw = created["token"].as_str().unwrap().to_owned();
    let created_id = created["id"].as_i64().unwrap();

    let me = send(
        &peer_instance.router,
        Method::GET,
        "/api/v1/me",
        Some(&peer_instance.cookie),
        None,
    )
    .await;
    let me = json_body(me).await;
    assert_eq!(me["remote"]["mount"].as_bool(), Some(true));
    assert_eq!(me["remote"]["share"].as_bool(), Some(true));

    std::fs::create_dir_all(peer_instance._dir.path().join("users/admin/shared/sub")).unwrap();
    let second = send_json(
        &peer_instance.router,
        Method::POST,
        "/api/v1/remote/grants",
        Some(&peer_instance.cookie),
        Some(&peer_instance.csrf),
        json!({"root": peer_instance.root_id, "path": "shared/sub", "label": "Shared 2", "mode": "rw"}),
    )
    .await;
    let second_id = json_body(second).await["id"].as_i64().unwrap();
    let update = send_json(
        &peer_instance.router,
        Method::PATCH,
        &format!("/api/v1/remote/tokens/{created_id}"),
        Some(&peer_instance.cookie),
        Some(&peer_instance.csrf),
        json!({"grant_ids": [second_id]}),
    )
    .await;
    assert_eq!(update.status(), StatusCode::OK);
    let grants = peer(
        &client,
        &peer_instance.base,
        Method::GET,
        "/grants",
        Some(&raw),
        None,
        None,
    )
    .await;
    let grants = peer_json(grants).await;
    assert_eq!(grants["grants"][0]["id"].as_i64(), Some(second_id));

    let mkdir = peer(
        &client,
        &peer_instance.base,
        Method::POST,
        "/mkdir",
        Some(&raw),
        Some("key-1"),
        Some(json!({"grant": second_id, "path": "idem"})),
    )
    .await;
    let mkdir_status = mkdir.status();
    let first = mkdir.text().await.unwrap();
    assert_eq!(mkdir_status, StatusCode::CREATED, "{first}");

    let replay = peer(
        &client,
        &peer_instance.base,
        Method::POST,
        "/mkdir",
        Some(&raw),
        Some("key-1"),
        Some(json!({"grant": second_id, "path": "idem"})),
    )
    .await;
    assert_eq!(replay.status(), StatusCode::CREATED);
    assert_eq!(replay.text().await.unwrap(), first);

    let mismatch = peer(
        &client,
        &peer_instance.base,
        Method::POST,
        "/mkdir",
        Some(&raw),
        Some("key-1"),
        Some(json!({"grant": second_id, "path": "idem-other"})),
    )
    .await;
    assert_eq!(mismatch.status(), StatusCode::CONFLICT);

    let header = peer(
        &client,
        &peer_instance.base,
        Method::GET,
        "/info",
        None,
        None,
        None,
    )
    .await;
    assert_eq!(
        header
            .headers()
            .get("x-filehub-federation")
            .and_then(|value| value.to_str().ok()),
        Some("1")
    );

    let traversal = peer(
        &client,
        &peer_instance.base,
        Method::POST,
        "/mkdir",
        Some(&raw),
        Some("key-traversal"),
        Some(json!({"grant": second_id, "path": "../escape"})),
    )
    .await;
    assert_eq!(traversal.status(), StatusCode::BAD_REQUEST);

    let upload = peer(
        &client,
        &peer_instance.base,
        Method::POST,
        "/uploads",
        Some(&raw),
        Some("key-upload"),
        Some(json!({
            "grant": second_id,
            "dir": "",
            "filename": "guarded.txt",
            "total_size": 3,
            "if_match": "\"stale\"",
        })),
    )
    .await;
    assert_eq!(upload.status(), StatusCode::OK);
    let upload = peer_json(upload).await;
    let upload_id = upload["id"].as_str().unwrap();
    let chunk = client
        .put(format!(
            "{}/api/federation/v1/uploads/{upload_id}/chunks/0",
            peer_instance.base
        ))
        .bearer_auth(&raw)
        .header("idempotency-key", "guard-chunk")
        .body("abc")
        .send()
        .await
        .unwrap();
    assert_eq!(chunk.status(), StatusCode::NO_CONTENT);
    let complete = client
        .post(format!(
            "{}/api/federation/v1/uploads/{upload_id}/complete",
            peer_instance.base
        ))
        .bearer_auth(&raw)
        .header("idempotency-key", "guard-complete")
        .send()
        .await
        .unwrap();
    assert_eq!(complete.status(), StatusCode::PRECONDITION_FAILED);

    let revoke = send(
        &peer_instance.router,
        Method::DELETE,
        &format!("/api/v1/remote/tokens/{created_id}"),
        Some(&peer_instance.cookie),
        Some(&peer_instance.csrf),
    )
    .await;
    assert_eq!(revoke.status(), StatusCode::NO_CONTENT);
    let revoked = peer(
        &client,
        &peer_instance.base,
        Method::GET,
        "/grants",
        Some(&raw),
        None,
        None,
    )
    .await;
    assert_eq!(revoked.status(), StatusCode::GONE);
}

#[tokio::test]
async fn roots_trust_a_recent_health_success() {
    let app = start().await;
    let root_id = app
        .state
        .db
        .federation_add_remote_root(1, "Recent", "/__filehub_remote__/recent", true)
        .await
        .unwrap();
    let key = filehub::federation::crypto::mount_key(&app.state.db)
        .await
        .unwrap();
    let ciphertext = filehub::federation::crypto::encrypt(&key, "recent-token").unwrap();
    let mount_id = app
        .state
        .db
        .federation_create_mount(
            1,
            root_id,
            "http://127.0.0.1:1",
            1,
            "Recent",
            "ro",
            "",
            "[]",
            &ciphertext,
            "",
            0,
            "fake-peer",
        )
        .await
        .unwrap();
    app.state
        .db
        .federation_bind_root(root_id, mount_id)
        .await
        .unwrap();
    // Simulate a successful health check just now. roots must not probe the
    // dead address again, otherwise a slow link shows as offline.
    app.state
        .db
        .federation_update_mount_state(mount_id, true, None, None)
        .await
        .unwrap();

    let roots = send(
        &app.router,
        Method::GET,
        "/api/v1/roots",
        Some(&app.cookie),
        None,
    )
    .await;
    assert_eq!(roots.status(), StatusCode::OK);
    let roots = json_body(roots).await;
    assert!(
        roots["roots"]
            .as_array()
            .unwrap()
            .iter()
            .any(|root| root["id"] == root_id && root["online"] == true),
        "recent health success should be trusted: {roots:?}"
    );
}

#[tokio::test]
async fn presence_websocket_authenticates_and_pushes_events() {
    use futures_util::StreamExt;

    let app = start().await;
    let grant_id = app
        .state
        .db
        .federation_create_grant(1, app.root_id, "/tmp/presence", "Presence", "ro")
        .await
        .unwrap();
    let raw = "fhfed_presence_test_token";
    let hash = filehub::auth::sha256_hex(raw);
    app.state
        .db
        .federation_create_token(1, "presence", &hash, raw, None, &[grant_id])
        .await
        .unwrap();

    let ws_url = format!(
        "{}/api/federation/v1/presence?grant={grant_id}",
        app.base.replace("http://", "ws://")
    );
    let missing = tokio_tungstenite::connect_async(ws_url.clone()).await;
    match missing {
        Err(tokio_tungstenite::tungstenite::Error::Http(response)) => {
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED)
        }
        other => panic!("expected 401, got {other:?}"),
    }

    let mut request = ws_url.clone().into_client_request().expect("request");
    request
        .headers_mut()
        .insert("authorization", format!("Bearer {raw}").parse().unwrap());
    let (mut socket, _) = tokio_tungstenite::connect_async(request)
        .await
        .expect("authorized upgrade");
    let welcome = tokio::time::timeout(std::time::Duration::from_secs(5), socket.next())
        .await
        .expect("welcome timeout")
        .expect("welcome frame")
        .expect("welcome ok");
    let welcome: serde_json::Value = serde_json::from_str(welcome.to_text().unwrap()).unwrap();
    assert_eq!(welcome["type"], "welcome");
    assert!(
        welcome["instance_id"]
            .as_str()
            .is_some_and(|value| !value.is_empty())
    );
    assert!(
        welcome["owner_name"]
            .as_str()
            .is_some_and(|value| !value.is_empty())
    );
    assert!(welcome["avatar_version"].as_i64().is_some());

    filehub::federation::presence::notify_grant(
        &app.state,
        1,
        grant_id,
        "grant.revoked",
        json!({ "grant": grant_id }),
    );
    let event = loop {
        let frame = tokio::time::timeout(std::time::Duration::from_secs(5), socket.next())
            .await
            .expect("event timeout")
            .expect("event frame")
            .expect("event ok");
        let value: serde_json::Value = serde_json::from_str(frame.to_text().unwrap()).unwrap();
        if value["type"] == "grant.revoked" {
            break value;
        }
    };
    assert_eq!(event["type"], "grant.revoked");

    // Auth events close the socket, so use a fresh connection for the next one.
    let mut request = ws_url.into_client_request().expect("request");
    request
        .headers_mut()
        .insert("authorization", format!("Bearer {raw}").parse().unwrap());
    let (mut socket, _) = tokio_tungstenite::connect_async(request)
        .await
        .expect("second upgrade");
    let _welcome = tokio::time::timeout(std::time::Duration::from_secs(5), socket.next())
        .await
        .expect("second welcome timeout")
        .expect("second welcome frame")
        .expect("second welcome ok");
    filehub::federation::presence::notify_token(
        &app.state,
        1,
        "token.rotated",
        json!({ "token": 1 }),
    );
    let rotated = loop {
        let frame = tokio::time::timeout(std::time::Duration::from_secs(5), socket.next())
            .await
            .expect("rotate timeout")
            .expect("rotate frame")
            .expect("rotate ok");
        let value: serde_json::Value = serde_json::from_str(frame.to_text().unwrap()).unwrap();
        if value["type"] == "token.rotated" {
            break value;
        }
    };
    assert_eq!(rotated["type"], "token.rotated");
    socket.close(None).await.unwrap();
}

#[tokio::test]
async fn presence_close_keeps_the_mount_online() {
    let app = start().await;
    // Minimal peer that accepts the upgrade and immediately drops the socket.
    let peer = axum::Router::new().route(
        "/api/federation/v1/presence",
        axum::routing::get(|upgrade: axum::extract::ws::WebSocketUpgrade| async move {
            upgrade.on_upgrade(|_socket| async {})
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, peer).await;
    });

    let root_id = app
        .state
        .db
        .federation_add_remote_root(1, "Presence", "/__filehub_remote__/presence", true)
        .await
        .unwrap();
    let key = filehub::federation::crypto::mount_key(&app.state.db)
        .await
        .unwrap();
    let ciphertext = filehub::federation::crypto::encrypt(&key, "presence-token").unwrap();
    let mount_id = app
        .state
        .db
        .federation_create_mount(
            1,
            root_id,
            &format!("http://{addr}"),
            1,
            "Presence",
            "ro",
            "",
            "[]",
            &ciphertext,
            "",
            0,
            "presence-peer",
        )
        .await
        .unwrap();
    app.state
        .db
        .federation_bind_root(root_id, mount_id)
        .await
        .unwrap();

    let mut events = app.state.events.subscribe();
    filehub::federation::presence::ensure(&app.state, mount_id);
    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    server.abort();
    let went_offline = tokio::time::timeout(std::time::Duration::from_secs(4), async {
        while let Ok(event) = events.recv().await {
            if event.event == "roots.changed"
                && event
                    .data
                    .get("root_id")
                    .and_then(serde_json::Value::as_i64)
                    == Some(root_id)
                && event
                    .data
                    .get("online")
                    .and_then(serde_json::Value::as_bool)
                    == Some(false)
            {
                return true;
            }
        }
        false
    })
    .await
    .unwrap_or(false);
    assert!(
        !went_offline,
        "a closed presence socket must not mark the mount offline"
    );
    let mount = app
        .state
        .db
        .federation_mount_any(mount_id)
        .await
        .unwrap()
        .unwrap();
    assert!(
        mount.last_error_code.is_none(),
        "presence close must not write an error state"
    );
}

#[tokio::test]
async fn revoked_grant_removes_the_mount_on_the_next_health_check() {
    let peer = start().await;
    let mount_instance = start().await;

    let grant = send_json(
        &peer.router,
        Method::POST,
        "/api/v1/remote/grants",
        Some(&peer.cookie),
        Some(&peer.csrf),
        json!({"root": peer.root_id, "path": "shared", "label": "Shared", "mode": "rw"}),
    )
    .await;
    let grant_id = json_body(grant).await["id"].as_i64().unwrap();

    let token = send_json(
        &peer.router,
        Method::POST,
        "/api/v1/remote/tokens",
        Some(&peer.cookie),
        Some(&peer.csrf),
        json!({"name": "revoked", "grant_ids": [grant_id]}),
    )
    .await;
    let token = json_body(token).await["token"].as_str().unwrap().to_owned();

    let mounted = send_json(
        &mount_instance.router,
        Method::POST,
        "/api/v1/remote/mounts",
        Some(&mount_instance.cookie),
        Some(&mount_instance.csrf),
        json!({
            "urls": [peer.base],
            "token": token,
            "grant_id": grant_id,
            "alias": "peer",
        }),
    )
    .await;
    assert_eq!(mounted.status(), StatusCode::OK);
    let mounted = json_body(mounted).await;
    let mount_id = mounted["id"].as_i64().unwrap();
    let root_id = mounted["root_id"].as_i64().unwrap();

    peer.state
        .db
        .federation_revoke_grant(grant_id, 1)
        .await
        .unwrap();

    let tested = send_json(
        &mount_instance.router,
        Method::POST,
        &format!("/api/v1/remote/mounts/{mount_id}/test"),
        Some(&mount_instance.cookie),
        Some(&mount_instance.csrf),
        json!({}),
    )
    .await;
    assert_eq!(tested.status(), StatusCode::OK);

    let roots = send(
        &mount_instance.router,
        Method::GET,
        "/api/v1/roots",
        Some(&mount_instance.cookie),
        None,
    )
    .await;
    let roots = json_body(roots).await;
    assert!(
        !roots["roots"]
            .as_array()
            .unwrap()
            .iter()
            .any(|root| root["id"] == root_id),
        "a confirmed revocation should remove the remote root: {roots:?}"
    );
}

#[tokio::test]
async fn grant_update_changes_label_and_mode() {
    let app = start().await;
    let grant = send_json(
        &app.router,
        Method::POST,
        "/api/v1/remote/grants",
        Some(&app.cookie),
        Some(&app.csrf),
        json!({"root": app.root_id, "path": "shared", "label": "Shared", "mode": "rw"}),
    )
    .await;
    let grant_id = json_body(grant).await["id"].as_i64().unwrap();

    let updated = send_json(
        &app.router,
        Method::PUT,
        &format!("/api/v1/remote/grants/{grant_id}"),
        Some(&app.cookie),
        Some(&app.csrf),
        json!({"label": "Renamed", "mode": "ro"}),
    )
    .await;
    assert_eq!(updated.status(), StatusCode::OK);

    let list = send(
        &app.router,
        Method::GET,
        "/api/v1/remote/grants",
        Some(&app.cookie),
        None,
    )
    .await;
    let list = json_body(list).await;
    let grant = list["grants"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["id"] == grant_id)
        .unwrap();
    assert_eq!(grant["label"], "Renamed");
    assert_eq!(grant["mode"], "ro");
}

#[tokio::test]
async fn duplicate_grant_returns_conflict() {
    let app = start().await;
    let body = json!({"root": app.root_id, "path": "shared", "label": "once", "mode": "rw"});
    let first = send_json(
        &app.router,
        Method::POST,
        "/api/v1/remote/grants",
        Some(&app.cookie),
        Some(&app.csrf),
        body.clone(),
    )
    .await;
    assert_eq!(first.status(), StatusCode::OK);
    let second = send_json(
        &app.router,
        Method::POST,
        "/api/v1/remote/grants",
        Some(&app.cookie),
        Some(&app.csrf),
        body,
    )
    .await;
    assert_eq!(second.status(), StatusCode::CONFLICT);
}

#[tokio::test]
async fn chained_sharing_requires_the_upstream_toggle() {
    let c = start().await;
    let b = start().await;
    let grant = send_json(
        &c.router,
        Method::POST,
        "/api/v1/remote/grants",
        Some(&c.cookie),
        Some(&c.csrf),
        json!({
            "root": c.root_id,
            "path": "shared",
            "label": "no-chain",
            "mode": "rw",
            "allow_chain_share": false,
        }),
    )
    .await;
    let grant_id = json_body(grant).await["id"].as_i64().unwrap();
    let token = send_json(
        &c.router,
        Method::POST,
        "/api/v1/remote/tokens",
        Some(&c.cookie),
        Some(&c.csrf),
        json!({"name": "to-b", "grant_ids": [grant_id]}),
    )
    .await;
    let token = json_body(token).await["token"].as_str().unwrap().to_owned();
    let mounted = send_json(
        &b.router,
        Method::POST,
        "/api/v1/remote/mounts",
        Some(&b.cookie),
        Some(&b.csrf),
        json!({"urls": [c.base], "token": token, "grant_id": grant_id, "alias": "via-c"}),
    )
    .await;
    assert_eq!(mounted.status(), StatusCode::OK);
    let root_b = json_body(mounted).await["root_id"].as_i64().unwrap();

    let denied = send_json(
        &b.router,
        Method::POST,
        "/api/v1/remote/grants",
        Some(&b.cookie),
        Some(&b.csrf),
        json!({"root": root_b, "path": "", "label": "to-a", "mode": "rw"}),
    )
    .await;
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        json_body(denied).await["error"]["code"],
        "CHAIN_SHARING_DISABLED"
    );
}

#[tokio::test]
async fn chained_sharing_enforces_depth_and_read_only() {
    let c = start().await;
    let b = start().await;
    let a = start().await;
    let grant = send_json(
        &c.router,
        Method::POST,
        "/api/v1/remote/grants",
        Some(&c.cookie),
        Some(&c.csrf),
        json!({
            "root": c.root_id,
            "path": "shared",
            "label": "chain",
            "mode": "ro",
            "allow_chain_share": true,
        }),
    )
    .await;
    let grant_id = json_body(grant).await["id"].as_i64().unwrap();
    let token = send_json(
        &c.router,
        Method::POST,
        "/api/v1/remote/tokens",
        Some(&c.cookie),
        Some(&c.csrf),
        json!({"name": "to-b", "grant_ids": [grant_id]}),
    )
    .await;
    let token = json_body(token).await["token"].as_str().unwrap().to_owned();
    let mounted = send_json(
        &b.router,
        Method::POST,
        "/api/v1/remote/mounts",
        Some(&b.cookie),
        Some(&b.csrf),
        json!({"urls": [c.base], "token": token, "grant_id": grant_id, "alias": "via-c"}),
    )
    .await;
    let root_b = json_body(mounted).await["root_id"].as_i64().unwrap();
    let second = send_json(
        &b.router,
        Method::POST,
        "/api/v1/remote/grants",
        Some(&b.cookie),
        Some(&b.csrf),
        json!({
            "root": root_b,
            "path": "",
            "label": "to-a",
            "mode": "ro",
            "allow_chain_share": true,
        }),
    )
    .await;
    assert_eq!(second.status(), StatusCode::OK);
    let second = json_body(second).await;
    let second_id = second["id"].as_i64().unwrap();
    let token2 = send_json(
        &b.router,
        Method::POST,
        "/api/v1/remote/tokens",
        Some(&b.cookie),
        Some(&b.csrf),
        json!({"name": "to-a", "grant_ids": [second_id]}),
    )
    .await;
    let token2 = json_body(token2).await["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let mounted2 = send_json(
        &a.router,
        Method::POST,
        "/api/v1/remote/mounts",
        Some(&a.cookie),
        Some(&a.csrf),
        json!({"urls": [b.base], "token": token2, "grant_id": second_id, "alias": "via-b"}),
    )
    .await;
    assert_eq!(mounted2.status(), StatusCode::OK);
    let root_a = json_body(mounted2).await["root_id"].as_i64().unwrap();

    let mkdir = send_json(
        &a.router,
        Method::POST,
        "/api/v1/fs/mkdir",
        Some(&a.cookie),
        Some(&a.csrf),
        json!({"root": root_a, "path": "", "name": "should-fail"}),
    )
    .await;
    assert_eq!(mkdir.status(), StatusCode::FORBIDDEN);

    a.state
        .db
        .upsert_settings_batch(vec![(
            "federation.max_chain_depth".to_owned(),
            "1".to_owned(),
        )])
        .await
        .unwrap();
    a.state.reload_settings(true).await.unwrap();
    let too_deep = send_json(
        &a.router,
        Method::POST,
        "/api/v1/remote/grants",
        Some(&a.cookie),
        Some(&a.csrf),
        json!({
            "root": root_a,
            "path": "",
            "label": "too-deep",
            "mode": "ro",
            "allow_chain_share": false,
        }),
    )
    .await;
    assert_eq!(too_deep.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        json_body(too_deep).await["error"]["code"],
        "CHAIN_DEPTH_EXCEEDED"
    );
}

#[tokio::test]
async fn split_remote_permissions_are_independent() {
    let c = start().await;
    let b = start().await;

    // Public-share-only grant: downstream may publish a share link but must
    // not create further grants.
    let grant = send_json(
        &c.router,
        Method::POST,
        "/api/v1/remote/grants",
        Some(&c.cookie),
        Some(&c.csrf),
        json!({
            "root": c.root_id,
            "path": "shared",
            "label": "public-only",
            "mode": "ro",
            "allow_public_share": true,
            "allow_chain_grant": false,
        }),
    )
    .await;
    assert_eq!(grant.status(), StatusCode::OK, "create split grant failed");
    let grant = json_body(grant).await;
    let grant_id = grant["id"].as_i64().unwrap();
    assert_eq!(grant["allow_public_share"], true);
    assert_eq!(grant["allow_chain_grant"], false);
    assert_eq!(
        grant["allow_chain_share"], true,
        "legacy field must be the OR"
    );

    let token = send_json(
        &c.router,
        Method::POST,
        "/api/v1/remote/tokens",
        Some(&c.cookie),
        Some(&c.csrf),
        json!({"name": "to-b", "grant_ids": [grant_id]}),
    )
    .await;
    let token = json_body(token).await["token"].as_str().unwrap().to_owned();

    let mounted = send_json(
        &b.router,
        Method::POST,
        "/api/v1/remote/mounts",
        Some(&b.cookie),
        Some(&b.csrf),
        json!({"urls": [c.base.clone()], "token": token, "grant_id": grant_id, "alias": "via-c"}),
    )
    .await;
    assert_eq!(mounted.status(), StatusCode::OK, "mount failed");
    let mounted = json_body(mounted).await;
    let root = mounted["root_id"].as_i64().unwrap();
    assert_eq!(mounted["allow_public_share"], true);
    assert_eq!(mounted["allow_chain_grant"], false);
    assert_eq!(mounted["allow_chain_share"], true);

    let share = send_json(
        &b.router,
        Method::POST,
        "/api/v1/shares",
        Some(&b.cookie),
        Some(&b.csrf),
        json!({"root": root, "path": "", "read_only": true}),
    )
    .await;
    assert_eq!(
        share.status(),
        StatusCode::OK,
        "public share should be allowed"
    );

    let denied = send_json(
        &b.router,
        Method::POST,
        "/api/v1/remote/grants",
        Some(&b.cookie),
        Some(&b.csrf),
        json!({"root": root, "path": "", "label": "denied", "mode": "ro"}),
    )
    .await;
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        json_body(denied).await["error"]["code"],
        "CHAIN_SHARING_DISABLED"
    );

    // Flip the split: public share off, further grants on.
    let updated = send_json(
        &c.router,
        Method::PUT,
        &format!("/api/v1/remote/grants/{grant_id}"),
        Some(&c.cookie),
        Some(&c.csrf),
        json!({"allow_public_share": false, "allow_chain_grant": true}),
    )
    .await;
    assert_eq!(updated.status(), StatusCode::OK, "split update failed");
    let updated = json_body(updated).await;
    assert_eq!(updated["allow_public_share"], false);
    assert_eq!(updated["allow_chain_grant"], true);
    assert_eq!(updated["allow_chain_share"], true);

    let denied = send_json(
        &b.router,
        Method::POST,
        "/api/v1/shares",
        Some(&b.cookie),
        Some(&b.csrf),
        json!({"root": root, "path": "", "read_only": true}),
    )
    .await;
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        json_body(denied).await["error"]["code"],
        "CHAIN_SHARING_DISABLED"
    );

    let allowed = send_json(
        &b.router,
        Method::POST,
        "/api/v1/remote/grants",
        Some(&b.cookie),
        Some(&b.csrf),
        json!({"root": root, "path": "", "label": "allowed", "mode": "ro"}),
    )
    .await;
    assert_eq!(
        allowed.status(),
        StatusCode::OK,
        "downstream grant should be allowed"
    );
    assert_eq!(json_body(allowed).await["chain_depth"], 1);

    // The legacy flag still maps to both permissions.
    let cleared = send_json(
        &c.router,
        Method::PUT,
        &format!("/api/v1/remote/grants/{grant_id}"),
        Some(&c.cookie),
        Some(&c.csrf),
        json!({"allow_chain_share": false}),
    )
    .await;
    assert_eq!(cleared.status(), StatusCode::OK);
    let cleared = json_body(cleared).await;
    assert_eq!(cleared["allow_public_share"], false);
    assert_eq!(cleared["allow_chain_grant"], false);
    assert_eq!(cleared["allow_chain_share"], false);

    let legacy = send_json(
        &c.router,
        Method::PUT,
        &format!("/api/v1/remote/grants/{grant_id}"),
        Some(&c.cookie),
        Some(&c.csrf),
        json!({"allow_chain_share": true}),
    )
    .await;
    assert_eq!(legacy.status(), StatusCode::OK);
    let legacy = json_body(legacy).await;
    assert_eq!(legacy["allow_public_share"], true);
    assert_eq!(legacy["allow_chain_grant"], true);
    assert_eq!(legacy["allow_chain_share"], true);
}

#[tokio::test]
async fn upstream_mode_downgrade_latches_until_manual_upgrade() {
    let c = start().await;
    let b = start().await;
    let a = start().await;

    // C grants a read-write directory to B and allows B to re-share it.
    let grant = send_json(
        &c.router,
        Method::POST,
        "/api/v1/remote/grants",
        Some(&c.cookie),
        Some(&c.csrf),
        json!({
            "root": c.root_id,
            "path": "shared",
            "label": "chain",
            "mode": "rw",
            "allow_public_share": false,
            "allow_chain_grant": true,
        }),
    )
    .await;
    assert_eq!(grant.status(), StatusCode::OK, "C grant failed");
    let grant_id = json_body(grant).await["id"].as_i64().unwrap();
    let token = send_json(
        &c.router,
        Method::POST,
        "/api/v1/remote/tokens",
        Some(&c.cookie),
        Some(&c.csrf),
        json!({"name": "to-b", "grant_ids": [grant_id]}),
    )
    .await;
    let token = json_body(token).await["token"].as_str().unwrap().to_owned();
    let mounted_b = send_json(
        &b.router,
        Method::POST,
        "/api/v1/remote/mounts",
        Some(&b.cookie),
        Some(&b.csrf),
        json!({"urls": [c.base.clone()], "token": token, "grant_id": grant_id, "alias": "via-c"}),
    )
    .await;
    assert_eq!(mounted_b.status(), StatusCode::OK, "B mount failed");
    let mounted_b = json_body(mounted_b).await;
    let root_b = mounted_b["root_id"].as_i64().unwrap();
    let mount_b = mounted_b["id"].as_i64().unwrap();
    assert_eq!(mounted_b["mode"], "rw");

    // B re-shares to A.
    let b_grant = send_json(
        &b.router,
        Method::POST,
        "/api/v1/remote/grants",
        Some(&b.cookie),
        Some(&b.csrf),
        json!({
            "root": root_b,
            "path": "",
            "label": "to-a",
            "mode": "rw",
            "allow_public_share": false,
            "allow_chain_grant": false,
        }),
    )
    .await;
    assert_eq!(b_grant.status(), StatusCode::OK, "B re-share failed");
    let b_grant = json_body(b_grant).await;
    let b_grant_id = b_grant["id"].as_i64().unwrap();
    assert_eq!(b_grant["chain_depth"], 1);
    let token_b = send_json(
        &b.router,
        Method::POST,
        "/api/v1/remote/tokens",
        Some(&b.cookie),
        Some(&b.csrf),
        json!({"name": "to-a", "grant_ids": [b_grant_id]}),
    )
    .await;
    let token_b = json_body(token_b).await["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let mounted_a = send_json(
        &a.router,
        Method::POST,
        "/api/v1/remote/mounts",
        Some(&a.cookie),
        Some(&a.csrf),
        json!({"urls": [b.base.clone()], "token": token_b, "grant_id": b_grant_id, "alias": "via-b"}),
    )
    .await;
    assert_eq!(mounted_a.status(), StatusCode::OK, "A mount failed");
    let mounted_a = json_body(mounted_a).await;
    let root_a = mounted_a["root_id"].as_i64().unwrap();
    let mount_a = mounted_a["id"].as_i64().unwrap();
    assert_eq!(mounted_a["mode"], "rw");

    async fn mount_mode(instance: &Instance, root: i64) -> String {
        let mounts = send(
            &instance.router,
            Method::GET,
            "/api/v1/remote/mounts",
            Some(&instance.cookie),
            None,
        )
        .await;
        assert_eq!(mounts.status(), StatusCode::OK);
        json_body(mounts).await["mounts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|mount| mount["root_id"].as_i64() == Some(root))
            .unwrap_or_else(|| panic!("mount for root {root} missing"))["mode"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    async fn sync_remote(instance: &Instance, root: i64) {
        let list = send(
            &instance.router,
            Method::GET,
            &format!("/api/v1/list?root={root}&path="),
            Some(&instance.cookie),
            None,
        )
        .await;
        assert_eq!(list.status(), StatusCode::OK, "remote list failed");
    }

    // C goes read-only: B and A must both follow.
    let updated = send_json(
        &c.router,
        Method::PUT,
        &format!("/api/v1/remote/grants/{grant_id}"),
        Some(&c.cookie),
        Some(&c.csrf),
        json!({"mode": "ro"}),
    )
    .await;
    assert_eq!(updated.status(), StatusCode::OK, "C grant ro failed");
    sync_remote(&b, root_b).await;
    assert_eq!(mount_mode(&b, root_b).await, "ro", "B must be read-only");
    sync_remote(&a, root_a).await;
    assert_eq!(mount_mode(&a, root_a).await, "ro", "A must be read-only");

    // C goes back to read-write: B and A stay read-only by default.
    let updated = send_json(
        &c.router,
        Method::PUT,
        &format!("/api/v1/remote/grants/{grant_id}"),
        Some(&c.cookie),
        Some(&c.csrf),
        json!({"mode": "rw"}),
    )
    .await;
    assert_eq!(updated.status(), StatusCode::OK, "C grant rw failed");
    sync_remote(&b, root_b).await;
    assert_eq!(
        mount_mode(&b, root_b).await,
        "ro",
        "B must stay read-only until it opts in"
    );
    sync_remote(&a, root_a).await;
    assert_eq!(
        mount_mode(&a, root_a).await,
        "ro",
        "A must stay read-only until B allows and A opts in"
    );

    // B cannot re-enable its own grant while its mount is still read-only.
    let denied = send_json(
        &b.router,
        Method::PUT,
        &format!("/api/v1/remote/grants/{b_grant_id}"),
        Some(&b.cookie),
        Some(&b.csrf),
        json!({"mode": "rw"}),
    )
    .await;
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);

    // B opts in, then re-enables the grant to A.
    let switched = send_json(
        &b.router,
        Method::PATCH,
        &format!("/api/v1/remote/mounts/{mount_b}/mode"),
        Some(&b.cookie),
        Some(&b.csrf),
        json!({"mode": "rw"}),
    )
    .await;
    assert_eq!(switched.status(), StatusCode::OK, "B mount rw failed");
    assert_eq!(mount_mode(&b, root_b).await, "rw");
    let allowed = send_json(
        &b.router,
        Method::PUT,
        &format!("/api/v1/remote/grants/{b_grant_id}"),
        Some(&b.cookie),
        Some(&b.csrf),
        json!({"mode": "rw"}),
    )
    .await;
    assert_eq!(allowed.status(), StatusCode::OK, "B grant rw failed");

    // A still defaults to read-only, and is gated by B's grant.
    sync_remote(&a, root_a).await;
    assert_eq!(
        mount_mode(&a, root_a).await,
        "ro",
        "A must still default to read-only"
    );
    let switched_a = send_json(
        &a.router,
        Method::PATCH,
        &format!("/api/v1/remote/mounts/{mount_a}/mode"),
        Some(&a.cookie),
        Some(&a.csrf),
        json!({"mode": "rw"}),
    )
    .await;
    assert_eq!(
        switched_a.status(),
        StatusCode::OK,
        "A mount rw should be allowed once B's grant is read-write"
    );
    assert_eq!(mount_mode(&a, root_a).await, "rw");
}

#[tokio::test]
async fn chained_grant_allows_a_to_read_c_through_b() {
    let c = start().await;
    let b = start().await;
    let a = start().await;

    // Give B and C different avatar bytes so the test can prove A shows C's
    // avatar through the chain instead of B's.
    let c_avatar = c._dir.path().join("avatar-c.jpg");
    std::fs::write(&c_avatar, b"C-AVATAR").unwrap();
    let b_avatar = b._dir.path().join("avatar-b.jpg");
    std::fs::write(&b_avatar, b"B-AVATAR").unwrap();
    for (instance, path) in [(&c, &c_avatar), (&b, &b_avatar)] {
        let mut preferences = instance.state.db.get_user_preferences(1).await.unwrap();
        preferences.avatar_path = Some(path.to_string_lossy().to_string());
        preferences.avatar_version = 1;
        instance
            .state
            .db
            .save_user_preferences(1, &preferences)
            .await
            .unwrap();
    }

    let grant = send_json(
        &c.router,
        Method::POST,
        "/api/v1/remote/grants",
        Some(&c.cookie),
        Some(&c.csrf),
        json!({
            "root": c.root_id,
            "path": "shared",
            "label": "chain",
            "mode": "rw",
            "allow_chain_share": true,
        }),
    )
    .await;
    let status = grant.status();
    let body = to_bytes(grant.into_body(), usize::MAX).await.unwrap();
    assert_eq!(
        status,
        StatusCode::OK,
        "create grant failed: {}",
        String::from_utf8_lossy(&body)
    );
    let grant_id = serde_json::from_slice::<Value>(&body).unwrap()["id"]
        .as_i64()
        .unwrap();
    let token = send_json(
        &c.router,
        Method::POST,
        "/api/v1/remote/tokens",
        Some(&c.cookie),
        Some(&c.csrf),
        json!({"name": "to-b", "grant_ids": [grant_id]}),
    )
    .await;
    let token_value = json_body(token).await;
    let token_id = token_value["id"].as_i64().unwrap();
    let token = token_value["token"].as_str().unwrap().to_owned();

    let mounted = send_json(
        &b.router,
        Method::POST,
        "/api/v1/remote/mounts",
        Some(&b.cookie),
        Some(&b.csrf),
        json!({"urls": [c.base], "token": token, "grant_id": grant_id, "alias": "via-c"}),
    )
    .await;
    assert_eq!(mounted.status(), StatusCode::OK, "mount C failed");
    let mounted = json_body(mounted).await;
    let root_b = mounted["root_id"].as_i64().unwrap();
    assert_eq!(mounted["chain_depth"], 0);

    let second = send_json(
        &b.router,
        Method::POST,
        "/api/v1/remote/grants",
        Some(&b.cookie),
        Some(&b.csrf),
        json!({
            "root": root_b,
            "path": "",
            "label": "to-a",
            "mode": "rw",
            "allow_chain_share": false,
        }),
    )
    .await;
    assert_eq!(second.status(), StatusCode::OK, "B re-share failed");
    let second = json_body(second).await;
    assert_eq!(second["chain_depth"], 1);
    let second_id = second["id"].as_i64().unwrap();
    let token2 = send_json(
        &b.router,
        Method::POST,
        "/api/v1/remote/tokens",
        Some(&b.cookie),
        Some(&b.csrf),
        json!({"name": "to-a", "grant_ids": [second_id]}),
    )
    .await;
    let token2 = json_body(token2).await["token"]
        .as_str()
        .unwrap()
        .to_owned();

    let mounted2 = send_json(
        &a.router,
        Method::POST,
        "/api/v1/remote/mounts",
        Some(&a.cookie),
        Some(&a.csrf),
        json!({"urls": [b.base], "token": token2, "grant_id": second_id, "alias": "via-b"}),
    )
    .await;
    assert_eq!(mounted2.status(), StatusCode::OK, "mount B failed");
    let mounted2 = json_body(mounted2).await;
    let root_a = mounted2["root_id"].as_i64().unwrap();
    let mount_a_id = mounted2["id"].as_i64().unwrap();
    assert_eq!(mounted2["chain_depth"], 1);

    let mounts = send(
        &a.router,
        Method::GET,
        "/api/v1/remote/mounts",
        Some(&a.cookie),
        None,
    )
    .await;
    assert_eq!(mounts.status(), StatusCode::OK);
    let mounts = json_body(mounts).await;
    let mount_a = mounts["mounts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|mount| mount["root_id"].as_i64() == Some(root_a))
        .expect("A mount metadata missing");
    assert_eq!(mount_a["avatar_version"].as_i64(), Some(1));
    let avatar = send(
        &a.router,
        Method::GET,
        &format!("/api/v1/remote/mounts/{mount_a_id}/avatar"),
        Some(&a.cookie),
        None,
    )
    .await;
    assert_eq!(avatar.status(), StatusCode::OK, "A avatar proxy failed");
    assert_eq!(
        to_bytes(avatar.into_body(), usize::MAX)
            .await
            .unwrap()
            .as_ref(),
        b"C-AVATAR",
        "A must show C's avatar, not B's"
    );

    let list = send(
        &a.router,
        Method::GET,
        &format!("/api/v1/list?root={root_a}&path="),
        Some(&a.cookie),
        None,
    )
    .await;
    assert_eq!(list.status(), StatusCode::OK, "A list failed");
    let list = json_body(list).await;
    assert!(
        list["entries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["name"] == "hello.txt"),
        "A should see C's files: {list:?}"
    );

    let download = send(
        &a.router,
        Method::GET,
        &format!("/api/v1/download?root={root_a}&path=hello.txt"),
        Some(&a.cookie),
        None,
    )
    .await;
    assert_eq!(download.status(), StatusCode::OK, "A download failed");
    let bytes = to_bytes(download.into_body(), usize::MAX).await.unwrap();
    assert_eq!(bytes.as_ref(), b"hello");

    let mkdir = send_json(
        &a.router,
        Method::POST,
        "/api/v1/fs/mkdir",
        Some(&a.cookie),
        Some(&a.csrf),
        json!({"root": root_a, "path": "", "name": "from-a"}),
    )
    .await;
    assert_eq!(mkdir.status(), StatusCode::OK, "A mkdir failed");
    assert!(c._dir.path().join("users/admin/shared/from-a").is_dir());

    let rename = send_json(
        &a.router,
        Method::POST,
        "/api/v1/fs/rename",
        Some(&a.cookie),
        Some(&a.csrf),
        json!({"root": root_a, "path": "hello.txt", "new_name": "hello2.txt"}),
    )
    .await;
    assert_eq!(rename.status(), StatusCode::OK, "A rename failed");
    assert!(
        c._dir
            .path()
            .join("users/admin/shared/hello2.txt")
            .is_file()
    );

    let zipped = send_json(
        &a.router,
        Method::POST,
        "/api/v1/download/zip",
        Some(&a.cookie),
        Some(&a.csrf),
        json!({"root": root_a, "paths": ["nested.txt"]}),
    )
    .await;
    assert_eq!(zipped.status(), StatusCode::OK, "A zip failed");
    let bytes = to_bytes(zipped.into_body(), 1024 * 1024).await.unwrap();
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes.to_vec())).unwrap();
    let mut found = false;
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index).unwrap();
        if entry.name().unwrap() == "nested.txt" {
            let mut content = String::new();
            std::io::Read::read_to_string(&mut entry, &mut content).unwrap();
            assert_eq!(content, "nested");
            found = true;
        }
    }
    assert!(found, "chained zip missing nested.txt");

    let preview = send_json(
        &a.router,
        Method::POST,
        "/api/v1/fs/delete/preview",
        Some(&a.cookie),
        Some(&a.csrf),
        json!({"root": root_a, "paths": ["nested.txt"]}),
    )
    .await;
    assert_eq!(preview.status(), StatusCode::OK);
    let preview = json_body(preview).await;
    let delete = send_json(
        &a.router,
        Method::POST,
        "/api/v1/fs/delete",
        Some(&a.cookie),
        Some(&a.csrf),
        json!({"token": preview["token"], "confirm_code": preview["confirm_code"]}),
    )
    .await;
    assert!(
        delete.status().is_success(),
        "A delete failed: {}",
        delete.status()
    );
    assert!(!c._dir.path().join("users/admin/shared/nested.txt").exists());

    let copy = peer(
        &reqwest::Client::new(),
        &b.base,
        Method::POST,
        "/copy",
        Some(&token2),
        Some("chain-copy"),
        Some(json!({"grant": second_id, "paths": ["hello2.txt"], "dest": "from-a"})),
    )
    .await;
    assert_eq!(copy.status(), StatusCode::OK, "B peer copy failed");
    assert_eq!(
        std::fs::read(c._dir.path().join("users/admin/shared/from-a/hello2.txt")).unwrap(),
        b"hello"
    );
    std::fs::write(c._dir.path().join("users/admin/shared/move.txt"), b"move").unwrap();
    let moved = peer(
        &reqwest::Client::new(),
        &b.base,
        Method::POST,
        "/move",
        Some(&token2),
        Some("chain-move"),
        Some(json!({"grant": second_id, "paths": ["move.txt"], "dest": "from-a"})),
    )
    .await;
    assert_eq!(moved.status(), StatusCode::OK, "B peer move failed");
    assert_eq!(
        std::fs::read(c._dir.path().join("users/admin/shared/from-a/move.txt")).unwrap(),
        b"move"
    );
    assert!(!c._dir.path().join("users/admin/shared/move.txt").exists());

    let public_share = send_json(
        &b.router,
        Method::POST,
        "/api/v1/shares",
        Some(&b.cookie),
        Some(&b.csrf),
        json!({"root": root_b, "path": "", "read_only": true}),
    )
    .await;
    assert_eq!(
        public_share.status(),
        StatusCode::OK,
        "B public share failed"
    );
    let public_token = json_body(public_share).await["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let meta = send(
        &b.router,
        Method::GET,
        &format!("/api/v1/public/shares/{public_token}"),
        None,
        None,
    )
    .await;
    assert_eq!(meta.status(), StatusCode::OK, "public meta failed");
    let meta = json_body(meta).await;
    assert!(
        meta["entries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["name"] == "hello2.txt"),
        "public share should list C's file: {meta:?}"
    );
    let public_download = send(
        &b.router,
        Method::GET,
        &format!("/api/v1/public/shares/{public_token}/download?path=hello2.txt"),
        None,
        None,
    )
    .await;
    assert_eq!(
        public_download.status(),
        StatusCode::OK,
        "public download failed"
    );
    let bytes = to_bytes(public_download.into_body(), usize::MAX)
        .await
        .unwrap();
    assert_eq!(bytes.as_ref(), b"hello");

    let public_zip = send_json(
        &b.router,
        Method::POST,
        &format!("/api/v1/public/shares/{public_token}/zip"),
        None,
        None,
        json!({"paths": ["hello2.txt"]}),
    )
    .await;
    assert_eq!(public_zip.status(), StatusCode::OK, "public zip failed");
    let bytes = to_bytes(public_zip.into_body(), 1024 * 1024).await.unwrap();
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes.to_vec())).unwrap();
    let mut found = false;
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index).unwrap();
        if entry.name().unwrap() == "hello2.txt" {
            let mut content = String::new();
            std::io::Read::read_to_string(&mut entry, &mut content).unwrap();
            assert_eq!(content, "hello");
            found = true;
        }
    }
    assert!(found, "public zip missing hello2.txt");

    let upload_share = send_json(
        &b.router,
        Method::POST,
        "/api/v1/shares",
        Some(&b.cookie),
        Some(&b.csrf),
        json!({"root": root_b, "path": "", "read_only": false}),
    )
    .await;
    assert_eq!(
        upload_share.status(),
        StatusCode::OK,
        "B upload share failed"
    );
    let upload_token = json_body(upload_share).await["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let created = send_json(
        &b.router,
        Method::POST,
        &format!("/api/v1/public/shares/{upload_token}/uploads"),
        None,
        None,
        json!({"path": "", "filename": "public.txt", "total_size": 5}),
    )
    .await;
    let status = created.status();
    let body = to_bytes(created.into_body(), usize::MAX).await.unwrap();
    assert_eq!(
        status,
        StatusCode::OK,
        "public upload create failed: {}",
        String::from_utf8_lossy(&body)
    );
    let created = serde_json::from_slice::<Value>(&body).unwrap();
    let upload_id = created["upload_id"].as_str().unwrap();
    let chunk = send_bytes(
        &b.router,
        Method::PUT,
        &format!("/api/v1/public/shares/{upload_token}/uploads/{upload_id}/chunks/0"),
        None,
        None,
        b"hello".to_vec(),
    )
    .await;
    assert_eq!(chunk.status(), StatusCode::OK, "public upload chunk failed");
    let completed = send_json(
        &b.router,
        Method::POST,
        &format!("/api/v1/public/shares/{upload_token}/uploads/{upload_id}/complete"),
        None,
        None,
        json!({}),
    )
    .await;
    assert_eq!(
        completed.status(),
        StatusCode::OK,
        "public upload complete failed"
    );
    assert_eq!(
        std::fs::read(c._dir.path().join("users/admin/shared/public.txt")).unwrap(),
        b"hello"
    );

    // C revokes the token B uses. The revocation must travel C -> B -> A and
    // remove A's root without a manual page refresh.
    let revoked = send(
        &c.router,
        Method::DELETE,
        &format!("/api/v1/remote/tokens/{token_id}"),
        Some(&c.cookie),
        Some(&c.csrf),
    )
    .await;
    assert!(revoked.status().is_success(), "C token revoke failed");
    // Force A through the stale/upstream-offline revalidation path so the test
    // does not depend solely on a presence race.
    let _ = a
        .state
        .db
        .federation_update_mount_state(
            mount_a_id,
            false,
            Some("upstream offline"),
            Some("UPSTREAM_OFFLINE"),
        )
        .await;
    let mut removed = false;
    let mut last_roots = Value::Null;
    for _ in 0..80 {
        let roots = send(
            &a.router,
            Method::GET,
            "/api/v1/roots",
            Some(&a.cookie),
            None,
        )
        .await;
        assert_eq!(roots.status(), StatusCode::OK);
        last_roots = json_body(roots).await;
        if !last_roots["roots"]
            .as_array()
            .unwrap()
            .iter()
            .any(|root| root["id"].as_i64() == Some(root_a))
        {
            removed = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    }
    assert!(
        removed,
        "A root should disappear after C revokes the token: {last_roots}"
    );
}

#[tokio::test]
async fn disabling_inbound_rejects_federation_requests() {
    let app = start().await;
    let grant = send_json(
        &app.router,
        Method::POST,
        "/api/v1/remote/grants",
        Some(&app.cookie),
        Some(&app.csrf),
        json!({"root": app.root_id, "path": "shared", "label": "Shared", "mode": "rw"}),
    )
    .await;
    let grant_id = json_body(grant).await["id"].as_i64().unwrap();
    let token = send_json(
        &app.router,
        Method::POST,
        "/api/v1/remote/tokens",
        Some(&app.cookie),
        Some(&app.csrf),
        json!({"name": "inbound", "grant_ids": [grant_id]}),
    )
    .await;
    let token = json_body(token).await["token"].as_str().unwrap().to_owned();

    let request = Request::builder()
        .method(Method::GET)
        .uri("/api/federation/v1/grants")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let ok = app.router.clone().oneshot(request).await.unwrap();
    assert_eq!(ok.status(), StatusCode::OK);

    app.state
        .db
        .upsert_settings_batch(vec![(
            "federation.enabled_inbound".to_owned(),
            "false".to_owned(),
        )])
        .await
        .unwrap();
    app.state.reload_settings(true).await.unwrap();

    let request = Request::builder()
        .method(Method::GET)
        .uri("/api/federation/v1/grants")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let blocked = app.router.clone().oneshot(request).await.unwrap();
    assert_eq!(blocked.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn presence_socket_closes_when_the_process_shuts_down() {
    use futures_util::StreamExt;

    let app = start().await;
    let grant_id = app
        .state
        .db
        .federation_create_grant(1, app.root_id, "/tmp/presence", "Presence", "ro")
        .await
        .unwrap();
    let raw = "fhfed_presence_shutdown_token";
    let hash = filehub::auth::sha256_hex(raw);
    app.state
        .db
        .federation_create_token(1, "presence", &hash, raw, None, &[grant_id])
        .await
        .unwrap();

    let ws_url = format!(
        "{}/api/federation/v1/presence?grant={grant_id}",
        app.base.replace("http://", "ws://")
    );
    let mut request = ws_url.into_client_request().expect("request");
    request
        .headers_mut()
        .insert("authorization", format!("Bearer {raw}").parse().unwrap());
    let (mut socket, _) = tokio_tungstenite::connect_async(request)
        .await
        .expect("authorized upgrade");
    let welcome = tokio::time::timeout(std::time::Duration::from_secs(5), socket.next())
        .await
        .expect("welcome timeout")
        .expect("welcome frame")
        .expect("welcome ok");
    assert!(welcome.to_text().unwrap().contains("welcome"));

    app.state.shutdown.cancel();
    let frame = tokio::time::timeout(std::time::Duration::from_secs(2), socket.next())
        .await
        .expect("presence socket stayed open after shutdown");
    match frame {
        Some(Ok(tokio_tungstenite::tungstenite::Message::Close(_))) | None => {}
        other => panic!("expected close frame, got {other:?}"),
    }
}

#[tokio::test]
async fn remote_mount_read_only_blocks_writes() {
    let c = start().await;
    let b = start().await;
    let grant = send_json(
        &c.router,
        Method::POST,
        "/api/v1/remote/grants",
        Some(&c.cookie),
        Some(&c.csrf),
        json!({"root": c.root_id, "path": "shared", "label": "rw", "mode": "rw"}),
    )
    .await;
    assert_eq!(grant.status(), StatusCode::OK);
    let grant_id = json_body(grant).await["id"].as_i64().unwrap();
    let token = send_json(
        &c.router,
        Method::POST,
        "/api/v1/remote/tokens",
        Some(&c.cookie),
        Some(&c.csrf),
        json!({"name": "to-b", "grant_ids": [grant_id]}),
    )
    .await;
    let token = json_body(token).await["token"].as_str().unwrap().to_owned();
    let mounted = send_json(
        &b.router,
        Method::POST,
        "/api/v1/remote/mounts",
        Some(&b.cookie),
        Some(&b.csrf),
        json!({"urls": [c.base], "token": token, "grant_id": grant_id, "alias": "via-c"}),
    )
    .await;
    assert_eq!(mounted.status(), StatusCode::OK);
    let mounted = json_body(mounted).await;
    let mount_id = mounted["id"].as_i64().unwrap();
    let root_b = mounted["root_id"].as_i64().unwrap();

    let patched = send_json(
        &b.router,
        Method::PATCH,
        &format!("/api/v1/remote/mounts/{mount_id}/mode"),
        Some(&b.cookie),
        Some(&b.csrf),
        json!({"mode": "ro"}),
    )
    .await;
    assert_eq!(patched.status(), StatusCode::OK);

    let list = send(
        &b.router,
        Method::GET,
        &format!("/api/v1/list?root={root_b}&path="),
        Some(&b.cookie),
        None,
    )
    .await;
    assert_eq!(list.status(), StatusCode::OK);
    assert_eq!(json_body(list).await["read_only"], true);

    let mkdir = send_json(
        &b.router,
        Method::POST,
        "/api/v1/fs/mkdir",
        Some(&b.cookie),
        Some(&b.csrf),
        json!({"root": root_b, "path": "", "name": "blocked"}),
    )
    .await;
    assert_eq!(mkdir.status(), StatusCode::FORBIDDEN);

    let upload = send_json(
        &b.router,
        Method::POST,
        "/api/v1/uploads",
        Some(&b.cookie),
        Some(&b.csrf),
        json!({"root": root_b, "path": "", "filename": "blocked.txt", "total_size": 1}),
    )
    .await;
    assert_eq!(upload.status(), StatusCode::FORBIDDEN);
    assert!(!c._dir.path().join("users/admin/shared/blocked").exists());
    assert!(
        !c._dir
            .path()
            .join("users/admin/shared/blocked.txt")
            .exists()
    );

    let patched = send_json(
        &b.router,
        Method::PATCH,
        &format!("/api/v1/remote/mounts/{mount_id}/mode"),
        Some(&b.cookie),
        Some(&b.csrf),
        json!({"mode": "rw"}),
    )
    .await;
    assert_eq!(patched.status(), StatusCode::OK);
    let mkdir = send_json(
        &b.router,
        Method::POST,
        "/api/v1/fs/mkdir",
        Some(&b.cookie),
        Some(&b.csrf),
        json!({"root": root_b, "path": "", "name": "allowed"}),
    )
    .await;
    assert_eq!(mkdir.status(), StatusCode::OK);
    assert!(c._dir.path().join("users/admin/shared/allowed").is_dir());
}

#[tokio::test]
async fn nested_grant_keeps_caller_path() {
    let c = start().await;
    let b = start().await;
    let a = start().await;
    std::fs::create_dir_all(c._dir.path().join("users/admin/shared/sub")).unwrap();
    std::fs::write(
        c._dir.path().join("users/admin/shared/sub/inner.txt"),
        b"nested",
    )
    .unwrap();

    let grant = send_json(
        &c.router,
        Method::POST,
        "/api/v1/remote/grants",
        Some(&c.cookie),
        Some(&c.csrf),
        json!({
            "root": c.root_id,
            "path": "shared",
            "label": "chain",
            "mode": "rw",
            "allow_chain_share": true,
        }),
    )
    .await;
    assert_eq!(grant.status(), StatusCode::OK);
    let grant_id = json_body(grant).await["id"].as_i64().unwrap();
    let token = send_json(
        &c.router,
        Method::POST,
        "/api/v1/remote/tokens",
        Some(&c.cookie),
        Some(&c.csrf),
        json!({"name": "to-b", "grant_ids": [grant_id]}),
    )
    .await;
    let token = json_body(token).await["token"].as_str().unwrap().to_owned();
    let mounted = send_json(
        &b.router,
        Method::POST,
        "/api/v1/remote/mounts",
        Some(&b.cookie),
        Some(&b.csrf),
        json!({"urls": [c.base], "token": token, "grant_id": grant_id, "alias": "via-c"}),
    )
    .await;
    assert_eq!(mounted.status(), StatusCode::OK);
    let root_b = json_body(mounted).await["root_id"].as_i64().unwrap();

    let nested = send_json(
        &b.router,
        Method::POST,
        "/api/v1/remote/grants",
        Some(&b.cookie),
        Some(&b.csrf),
        json!({"root": root_b, "path": "sub", "label": "nested", "mode": "ro"}),
    )
    .await;
    assert_eq!(nested.status(), StatusCode::OK);
    let nested_id = json_body(nested).await["id"].as_i64().unwrap();
    let token = send_json(
        &b.router,
        Method::POST,
        "/api/v1/remote/tokens",
        Some(&b.cookie),
        Some(&b.csrf),
        json!({"name": "to-a", "grant_ids": [nested_id]}),
    )
    .await;
    let token = json_body(token).await["token"].as_str().unwrap().to_owned();
    let mounted = send_json(
        &a.router,
        Method::POST,
        "/api/v1/remote/mounts",
        Some(&a.cookie),
        Some(&a.csrf),
        json!({"urls": [b.base], "token": token, "grant_id": nested_id, "alias": "via-b"}),
    )
    .await;
    assert_eq!(mounted.status(), StatusCode::OK);
    let root_a = json_body(mounted).await["root_id"].as_i64().unwrap();

    let list = send(
        &a.router,
        Method::GET,
        &format!("/api/v1/list?root={root_a}&path="),
        Some(&a.cookie),
        None,
    )
    .await;
    assert_eq!(list.status(), StatusCode::OK);
    let list = json_body(list).await;
    assert_eq!(list["path"], "");
    assert!(
        list["entries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["name"] == "inner.txt"),
        "nested grant should list its own root: {list:?}"
    );

    let download = send(
        &a.router,
        Method::GET,
        &format!("/api/v1/download?root={root_a}&path=inner.txt"),
        Some(&a.cookie),
        None,
    )
    .await;
    assert_eq!(download.status(), StatusCode::OK);
    let bytes = to_bytes(download.into_body(), usize::MAX).await.unwrap();
    assert_eq!(bytes.as_ref(), b"nested");
}

#[tokio::test]
async fn chained_unzip_requires_write() {
    let c = start().await;
    let b = start().await;
    let a = start().await;
    let archive_path = c._dir.path().join("users/admin/shared/archive.zip");
    let file = std::fs::File::create(&archive_path).unwrap();
    let mut zip = zip::ZipWriter::new(file);
    zip.start_file("inside.txt", zip::write::SimpleFileOptions::default())
        .unwrap();
    std::io::Write::write_all(&mut zip, b"inside").unwrap();
    zip.finish().unwrap();

    let grant = send_json(
        &c.router,
        Method::POST,
        "/api/v1/remote/grants",
        Some(&c.cookie),
        Some(&c.csrf),
        json!({
            "root": c.root_id,
            "path": "shared",
            "label": "chain",
            "mode": "rw",
            "allow_chain_share": true,
        }),
    )
    .await;
    assert_eq!(grant.status(), StatusCode::OK);
    let grant_id = json_body(grant).await["id"].as_i64().unwrap();
    let token = send_json(
        &c.router,
        Method::POST,
        "/api/v1/remote/tokens",
        Some(&c.cookie),
        Some(&c.csrf),
        json!({"name": "to-b", "grant_ids": [grant_id]}),
    )
    .await;
    let token = json_body(token).await["token"].as_str().unwrap().to_owned();
    let mounted = send_json(
        &b.router,
        Method::POST,
        "/api/v1/remote/mounts",
        Some(&b.cookie),
        Some(&b.csrf),
        json!({"urls": [c.base], "token": token, "grant_id": grant_id, "alias": "via-c"}),
    )
    .await;
    assert_eq!(mounted.status(), StatusCode::OK);
    let root_b = json_body(mounted).await["root_id"].as_i64().unwrap();

    let nested = send_json(
        &b.router,
        Method::POST,
        "/api/v1/remote/grants",
        Some(&b.cookie),
        Some(&b.csrf),
        json!({"root": root_b, "path": "", "label": "ro", "mode": "ro"}),
    )
    .await;
    assert_eq!(nested.status(), StatusCode::OK);
    let nested_id = json_body(nested).await["id"].as_i64().unwrap();
    let token = send_json(
        &b.router,
        Method::POST,
        "/api/v1/remote/tokens",
        Some(&b.cookie),
        Some(&b.csrf),
        json!({"name": "to-a", "grant_ids": [nested_id]}),
    )
    .await;
    let token = json_body(token).await["token"].as_str().unwrap().to_owned();
    let mounted = send_json(
        &a.router,
        Method::POST,
        "/api/v1/remote/mounts",
        Some(&a.cookie),
        Some(&a.csrf),
        json!({"urls": [b.base], "token": token, "grant_id": nested_id, "alias": "via-b"}),
    )
    .await;
    assert_eq!(mounted.status(), StatusCode::OK);
    let root_a = json_body(mounted).await["root_id"].as_i64().unwrap();

    let unzip = send_json(
        &a.router,
        Method::POST,
        "/api/v1/archive/unzip",
        Some(&a.cookie),
        Some(&a.csrf),
        json!({"root": root_a, "path": "archive.zip", "target": "out"}),
    )
    .await;
    assert_eq!(unzip.status(), StatusCode::FORBIDDEN);
    assert!(!c._dir.path().join("users/admin/shared/out").exists());
}

async fn wait_mount_mode(app: &Instance, mount_id: i64, mode: &str) -> bool {
    for _ in 0..60 {
        let list = send(
            &app.router,
            Method::GET,
            "/api/v1/remote/mounts",
            Some(&app.cookie),
            None,
        )
        .await;
        if list.status() == StatusCode::OK {
            let body = json_body(list).await;
            let current = body["mounts"]
                .as_array()
                .and_then(|mounts| mounts.iter().find(|item| item["id"] == mount_id))
                .and_then(|item| item["mode"].as_str());
            if current == Some(mode) {
                return true;
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    false
}

#[tokio::test]
async fn unmount_revokes_remote_public_shares() {
    let c = start().await;
    let b = start().await;
    let grant = send_json(
        &c.router,
        Method::POST,
        "/api/v1/remote/grants",
        Some(&c.cookie),
        Some(&c.csrf),
        json!({
            "root": c.root_id,
            "path": "shared",
            "label": "chain",
            "mode": "rw",
            "allow_chain_share": true,
        }),
    )
    .await;
    assert_eq!(grant.status(), StatusCode::OK);
    let grant_id = json_body(grant).await["id"].as_i64().unwrap();
    let token = send_json(
        &c.router,
        Method::POST,
        "/api/v1/remote/tokens",
        Some(&c.cookie),
        Some(&c.csrf),
        json!({"name": "to-b", "grant_ids": [grant_id]}),
    )
    .await;
    let token = json_body(token).await["token"].as_str().unwrap().to_owned();
    let mounted = send_json(
        &b.router,
        Method::POST,
        "/api/v1/remote/mounts",
        Some(&b.cookie),
        Some(&b.csrf),
        json!({"urls": [c.base], "token": token, "grant_id": grant_id, "alias": "via-c"}),
    )
    .await;
    assert_eq!(mounted.status(), StatusCode::OK);
    let mounted = json_body(mounted).await;
    let mount_id = mounted["id"].as_i64().unwrap();
    let root_b = mounted["root_id"].as_i64().unwrap();

    let shared = send_json(
        &b.router,
        Method::POST,
        "/api/v1/shares",
        Some(&b.cookie),
        Some(&b.csrf),
        json!({"root": root_b, "path": "", "read_only": true}),
    )
    .await;
    assert_eq!(shared.status(), StatusCode::OK);
    let token = json_body(shared).await["token"]
        .as_str()
        .unwrap()
        .to_owned();

    let deleted = send(
        &b.router,
        Method::DELETE,
        &format!("/api/v1/remote/mounts/{mount_id}"),
        Some(&b.cookie),
        Some(&b.csrf),
    )
    .await;
    assert_eq!(deleted.status(), StatusCode::NO_CONTENT);

    let meta = send(
        &b.router,
        Method::GET,
        &format!("/api/v1/public/shares/{token}"),
        None,
        None,
    )
    .await;
    assert_eq!(meta.status(), StatusCode::GONE);
    let body = json_body(meta).await;
    assert_eq!(body["error"]["code"], "SHARE_REVOKED");
}

#[tokio::test]
async fn upstream_read_only_downgrades_chain_and_public_share() {
    let c = start().await;
    let b = start().await;
    let a = start().await;
    let grant = send_json(
        &c.router,
        Method::POST,
        "/api/v1/remote/grants",
        Some(&c.cookie),
        Some(&c.csrf),
        json!({
            "root": c.root_id,
            "path": "shared",
            "label": "chain",
            "mode": "rw",
            "allow_chain_share": true,
        }),
    )
    .await;
    assert_eq!(grant.status(), StatusCode::OK);
    let grant_id = json_body(grant).await["id"].as_i64().unwrap();
    let token = send_json(
        &c.router,
        Method::POST,
        "/api/v1/remote/tokens",
        Some(&c.cookie),
        Some(&c.csrf),
        json!({"name": "to-b", "grant_ids": [grant_id]}),
    )
    .await;
    let token = json_body(token).await["token"].as_str().unwrap().to_owned();
    let mounted = send_json(
        &b.router,
        Method::POST,
        "/api/v1/remote/mounts",
        Some(&b.cookie),
        Some(&b.csrf),
        json!({"urls": [c.base], "token": token, "grant_id": grant_id, "alias": "via-c"}),
    )
    .await;
    assert_eq!(mounted.status(), StatusCode::OK);
    let mounted = json_body(mounted).await;
    let mount_b = mounted["id"].as_i64().unwrap();
    let root_b = mounted["root_id"].as_i64().unwrap();

    let nested = send_json(
        &b.router,
        Method::POST,
        "/api/v1/remote/grants",
        Some(&b.cookie),
        Some(&b.csrf),
        json!({
            "root": root_b,
            "path": "",
            "label": "to-a",
            "mode": "rw",
            "allow_chain_share": true,
        }),
    )
    .await;
    assert_eq!(nested.status(), StatusCode::OK);
    let nested_id = json_body(nested).await["id"].as_i64().unwrap();
    let token = send_json(
        &b.router,
        Method::POST,
        "/api/v1/remote/tokens",
        Some(&b.cookie),
        Some(&b.csrf),
        json!({"name": "to-a", "grant_ids": [nested_id]}),
    )
    .await;
    let token = json_body(token).await["token"].as_str().unwrap().to_owned();
    let mounted = send_json(
        &a.router,
        Method::POST,
        "/api/v1/remote/mounts",
        Some(&a.cookie),
        Some(&a.csrf),
        json!({"urls": [b.base], "token": token, "grant_id": nested_id, "alias": "via-b"}),
    )
    .await;
    assert_eq!(mounted.status(), StatusCode::OK);
    let mounted = json_body(mounted).await;
    let mount_a = mounted["id"].as_i64().unwrap();
    let root_a = mounted["root_id"].as_i64().unwrap();

    let public_share = send_json(
        &b.router,
        Method::POST,
        "/api/v1/shares",
        Some(&b.cookie),
        Some(&b.csrf),
        json!({"root": root_b, "path": "", "read_only": false}),
    )
    .await;
    assert_eq!(public_share.status(), StatusCode::OK);
    let public_token = json_body(public_share).await["token"]
        .as_str()
        .unwrap()
        .to_owned();

    let updated = send_json(
        &c.router,
        Method::PUT,
        &format!("/api/v1/remote/grants/{grant_id}"),
        Some(&c.cookie),
        Some(&c.csrf),
        json!({"mode": "ro"}),
    )
    .await;
    assert_eq!(updated.status(), StatusCode::OK);

    assert!(
        wait_mount_mode(&b, mount_b, "ro").await,
        "B should downgrade"
    );
    assert!(wait_mount_mode(&a, mount_a, "ro").await, "A should follow");

    let grants = send(
        &b.router,
        Method::GET,
        "/api/v1/remote/grants",
        Some(&b.cookie),
        None,
    )
    .await;
    let grants = json_body(grants).await;
    let grant = grants["grants"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["id"] == nested_id)
        .unwrap();
    assert_eq!(grant["mode"], "ro");

    let meta = send(
        &b.router,
        Method::GET,
        &format!("/api/v1/public/shares/{public_token}"),
        None,
        None,
    )
    .await;
    assert_eq!(meta.status(), StatusCode::OK);
    assert_eq!(json_body(meta).await["read_only"], true);

    let mkdir = send_json(
        &a.router,
        Method::POST,
        "/api/v1/fs/mkdir",
        Some(&a.cookie),
        Some(&a.csrf),
        json!({"root": root_a, "path": "", "name": "blocked"}),
    )
    .await;
    assert_eq!(mkdir.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn remote_public_share_zip_and_name() {
    let c = start().await;
    let b = start().await;
    let grant = send_json(
        &c.router,
        Method::POST,
        "/api/v1/remote/grants",
        Some(&c.cookie),
        Some(&c.csrf),
        json!({
            "root": c.root_id,
            "path": "shared",
            "label": "chain",
            "mode": "ro",
            "allow_chain_share": true,
        }),
    )
    .await;
    assert_eq!(grant.status(), StatusCode::OK);
    let grant_id = json_body(grant).await["id"].as_i64().unwrap();
    let token = send_json(
        &c.router,
        Method::POST,
        "/api/v1/remote/tokens",
        Some(&c.cookie),
        Some(&c.csrf),
        json!({"name": "to-b", "grant_ids": [grant_id]}),
    )
    .await;
    let token = json_body(token).await["token"].as_str().unwrap().to_owned();
    let mounted = send_json(
        &b.router,
        Method::POST,
        "/api/v1/remote/mounts",
        Some(&b.cookie),
        Some(&b.csrf),
        json!({"urls": [c.base], "token": token, "grant_id": grant_id, "alias": "via-c"}),
    )
    .await;
    assert_eq!(mounted.status(), StatusCode::OK);
    let root_b = json_body(mounted).await["root_id"].as_i64().unwrap();

    let shared = send_json(
        &b.router,
        Method::POST,
        "/api/v1/shares",
        Some(&b.cookie),
        Some(&b.csrf),
        json!({"root": root_b, "path": "", "read_only": true}),
    )
    .await;
    assert_eq!(shared.status(), StatusCode::OK);
    let token = json_body(shared).await["token"]
        .as_str()
        .unwrap()
        .to_owned();

    let meta = send(
        &b.router,
        Method::GET,
        &format!("/api/v1/public/shares/{token}"),
        None,
        None,
    )
    .await;
    assert_eq!(meta.status(), StatusCode::OK);
    let meta = json_body(meta).await;
    assert_eq!(meta["name"], "via-c");
    assert_eq!(meta["remote"], true);
    assert_eq!(meta["zip_allowed"], true);

    let preflight = send_json(
        &b.router,
        Method::POST,
        &format!("/api/v1/public/shares/{token}/zip/preflight"),
        None,
        None,
        json!({"path": ""}),
    )
    .await;
    assert_eq!(preflight.status(), StatusCode::OK);
    let preflight = json_body(preflight).await;
    assert_eq!(preflight["allowed"], true);

    let zipped = send_json(
        &b.router,
        Method::POST,
        &format!("/api/v1/public/shares/{token}/zip"),
        None,
        None,
        json!({"path": ""}),
    )
    .await;
    assert_eq!(zipped.status(), StatusCode::OK);
    let bytes = to_bytes(zipped.into_body(), 4 * 1024 * 1024).await.unwrap();
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes.to_vec())).unwrap();
    let mut found = false;
    for index in 0..archive.len() {
        let entry = archive.by_index(index).unwrap();
        if entry.name().is_ok_and(|name| name.ends_with("hello.txt")) {
            found = true;
        }
    }
    assert!(found, "remote root ZIP should contain hello.txt");
}

#[tokio::test]
async fn remote_share_read_only_cannot_be_upgraded() {
    let c = start().await;
    let b = start().await;
    let grant = send_json(
        &c.router,
        Method::POST,
        "/api/v1/remote/grants",
        Some(&c.cookie),
        Some(&c.csrf),
        json!({
            "root": c.root_id,
            "path": "shared",
            "label": "chain",
            "mode": "rw",
            "allow_chain_share": true,
        }),
    )
    .await;
    assert_eq!(grant.status(), StatusCode::OK);
    let grant_id = json_body(grant).await["id"].as_i64().unwrap();
    let token = send_json(
        &c.router,
        Method::POST,
        "/api/v1/remote/tokens",
        Some(&c.cookie),
        Some(&c.csrf),
        json!({"name": "to-b", "grant_ids": [grant_id]}),
    )
    .await;
    let token = json_body(token).await["token"].as_str().unwrap().to_owned();
    let mounted = send_json(
        &b.router,
        Method::POST,
        "/api/v1/remote/mounts",
        Some(&b.cookie),
        Some(&b.csrf),
        json!({"urls": [c.base], "token": token, "grant_id": grant_id, "alias": "via-c"}),
    )
    .await;
    assert_eq!(mounted.status(), StatusCode::OK);
    let mounted = json_body(mounted).await;
    let mount_id = mounted["id"].as_i64().unwrap();
    let root_b = mounted["root_id"].as_i64().unwrap();

    let shared = send_json(
        &b.router,
        Method::POST,
        "/api/v1/shares",
        Some(&b.cookie),
        Some(&b.csrf),
        json!({"root": root_b, "path": "", "read_only": true}),
    )
    .await;
    assert_eq!(shared.status(), StatusCode::OK);
    let share_id = json_body(shared).await["id"].as_i64().unwrap();

    let patched = send_json(
        &b.router,
        Method::PATCH,
        &format!("/api/v1/remote/mounts/{mount_id}/mode"),
        Some(&b.cookie),
        Some(&b.csrf),
        json!({"mode": "ro"}),
    )
    .await;
    assert_eq!(patched.status(), StatusCode::OK);

    let upgraded = send_json(
        &b.router,
        Method::PUT,
        &format!("/api/v1/shares/{share_id}"),
        Some(&b.cookie),
        Some(&b.csrf),
        json!({"read_only": false}),
    )
    .await;
    assert_eq!(upgraded.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn read_only_root_locks_remote_mount_read_write_switch() {
    let c = start().await;
    let b = start().await;
    let grant = send_json(
        &c.router,
        Method::POST,
        "/api/v1/remote/grants",
        Some(&c.cookie),
        Some(&c.csrf),
        json!({
            "root": c.root_id,
            "path": "shared",
            "label": "drone",
            "mode": "rw",
        }),
    )
    .await;
    assert_eq!(grant.status(), StatusCode::OK);
    let grant_id = json_body(grant).await["id"].as_i64().unwrap();
    let token = send_json(
        &c.router,
        Method::POST,
        "/api/v1/remote/tokens",
        Some(&c.cookie),
        Some(&c.csrf),
        json!({"name": "to-b", "grant_ids": [grant_id]}),
    )
    .await;
    let token = json_body(token).await["token"].as_str().unwrap().to_owned();
    let mounted = send_json(
        &b.router,
        Method::POST,
        "/api/v1/remote/mounts",
        Some(&b.cookie),
        Some(&b.csrf),
        json!({"urls": [c.base.clone()], "token": token, "grant_id": grant_id, "alias": "drone"}),
    )
    .await;
    assert_eq!(mounted.status(), StatusCode::OK);
    let mounted = json_body(mounted).await;
    let mount_id = mounted["id"].as_i64().unwrap();
    assert_eq!(mounted["mode"], "rw");

    let roots = send(
        &c.router,
        Method::GET,
        "/api/v1/roots",
        Some(&c.cookie),
        None,
    )
    .await;
    let roots = json_body(roots).await;
    let root = roots["roots"]
        .as_array()
        .unwrap()
        .iter()
        .find(|root| root["id"].as_i64() == Some(c.root_id))
        .unwrap();
    let alias = root["alias"].as_str().unwrap().to_owned();
    let updated_root = send_json(
        &c.router,
        Method::PUT,
        &format!("/api/v1/admin/users/1/roots/{}", c.root_id),
        Some(&c.cookie),
        Some(&c.csrf),
        json!({"alias": alias, "read_only": true, "sort_order": 0}),
    )
    .await;
    assert_eq!(updated_root.status(), StatusCode::OK);

    // The source admin view marks the grant's root as read-only so the UI can
    // lock the read-write switch even while the stored grant mode is rw.
    let grants = send(
        &c.router,
        Method::GET,
        "/api/v1/remote/grants",
        Some(&c.cookie),
        None,
    )
    .await;
    let grants = json_body(grants).await;
    let grant = grants["grants"]
        .as_array()
        .unwrap()
        .iter()
        .find(|grant| grant["id"].as_i64() == Some(grant_id))
        .unwrap();
    assert_eq!(grant["root_read_only"], true);

    // Downstream previews and mounts see the effective read-only mode.
    let preview = send_json(
        &b.router,
        Method::POST,
        "/api/v1/remote/grants/preview",
        Some(&b.cookie),
        Some(&b.csrf),
        json!({"url": c.base, "token": token}),
    )
    .await;
    assert_eq!(preview.status(), StatusCode::OK);
    let preview = json_body(preview).await;
    let preview_grant = preview["grants"]
        .as_array()
        .unwrap()
        .iter()
        .find(|grant| grant["id"].as_i64() == Some(grant_id))
        .unwrap();
    assert_eq!(preview_grant["mode"], "ro");

    // The mount dialog reads this live grant list to lock the switch.
    let grant_list = send(
        &b.router,
        Method::GET,
        &format!("/api/v1/remote/mounts/{mount_id}/grants"),
        Some(&b.cookie),
        None,
    )
    .await;
    assert_eq!(grant_list.status(), StatusCode::OK);
    let grant_list = json_body(grant_list).await;
    let live_grant = grant_list["grants"]
        .as_array()
        .unwrap()
        .iter()
        .find(|grant| grant["id"].as_i64() == Some(grant_id))
        .unwrap();
    assert_eq!(live_grant["mode"], "ro");

    let downgraded = send_json(
        &b.router,
        Method::PATCH,
        &format!("/api/v1/remote/mounts/{mount_id}/mode"),
        Some(&b.cookie),
        Some(&b.csrf),
        json!({"mode": "ro"}),
    )
    .await;
    assert_eq!(downgraded.status(), StatusCode::OK);

    let upgraded = send_json(
        &b.router,
        Method::PATCH,
        &format!("/api/v1/remote/mounts/{mount_id}/mode"),
        Some(&b.cookie),
        Some(&b.csrf),
        json!({"mode": "rw"}),
    )
    .await;
    assert_eq!(upgraded.status(), StatusCode::BAD_REQUEST);
}

#[cfg(unix)]
#[tokio::test]
async fn remote_list_shows_valid_symlinks_and_hides_broken_ones() {
    let c = start().await;
    let b = start().await;
    std::os::unix::fs::symlink(
        c._dir.path().join("users/admin/shared/hello.txt"),
        c._dir.path().join("users/admin/shared/link.txt"),
    )
    .unwrap();
    std::os::unix::fs::symlink(
        c._dir.path().join("users/admin/shared/missing.txt"),
        c._dir.path().join("users/admin/shared/broken.txt"),
    )
    .unwrap();
    let grant = send_json(
        &c.router,
        Method::POST,
        "/api/v1/remote/grants",
        Some(&c.cookie),
        Some(&c.csrf),
        json!({
            "root": c.root_id,
            "path": "shared",
            "label": "links",
            "mode": "ro",
            "allow_chain_share": true,
        }),
    )
    .await;
    assert_eq!(grant.status(), StatusCode::OK);
    let grant_id = json_body(grant).await["id"].as_i64().unwrap();
    let token = send_json(
        &c.router,
        Method::POST,
        "/api/v1/remote/tokens",
        Some(&c.cookie),
        Some(&c.csrf),
        json!({"name": "to-b", "grant_ids": [grant_id]}),
    )
    .await;
    let token = json_body(token).await["token"].as_str().unwrap().to_owned();
    let mounted = send_json(
        &b.router,
        Method::POST,
        "/api/v1/remote/mounts",
        Some(&b.cookie),
        Some(&b.csrf),
        json!({"urls": [c.base], "token": token, "grant_id": grant_id, "alias": "via-c"}),
    )
    .await;
    assert_eq!(mounted.status(), StatusCode::OK);
    let root_b = json_body(mounted).await["root_id"].as_i64().unwrap();

    let list = send(
        &b.router,
        Method::GET,
        &format!("/api/v1/list?root={root_b}&path="),
        Some(&b.cookie),
        None,
    )
    .await;
    assert_eq!(list.status(), StatusCode::OK);
    let list = json_body(list).await;
    let entries = list["entries"].as_array().unwrap();
    let link = entries
        .iter()
        .find(|entry| entry["name"] == "link.txt")
        .expect("valid remote symlink should be listed");
    assert_eq!(link["is_symlink"], true);
    assert_eq!(link["symlink_state"], "ok");
    assert!(
        !entries.iter().any(|entry| entry["name"] == "broken.txt"),
        "broken remote symlink should be hidden"
    );
}

async fn wait_mount_gone(app: &Instance, mount_id: i64) -> bool {
    for _ in 0..80 {
        let list = send(
            &app.router,
            Method::GET,
            "/api/v1/remote/mounts",
            Some(&app.cookie),
            None,
        )
        .await;
        if list.status() == StatusCode::OK {
            let body = json_body(list).await;
            if !body["mounts"]
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item["id"] == mount_id)
            {
                return true;
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    false
}

#[tokio::test]
async fn disabling_chain_revokes_downstream_mounts() {
    let c = start().await;
    let b = start().await;
    let a = start().await;
    let grant = send_json(
        &c.router,
        Method::POST,
        "/api/v1/remote/grants",
        Some(&c.cookie),
        Some(&c.csrf),
        json!({
            "root": c.root_id,
            "path": "shared",
            "label": "chain",
            "mode": "rw",
            "allow_chain_share": true,
        }),
    )
    .await;
    assert_eq!(grant.status(), StatusCode::OK);
    let grant_id = json_body(grant).await["id"].as_i64().unwrap();
    let token = send_json(
        &c.router,
        Method::POST,
        "/api/v1/remote/tokens",
        Some(&c.cookie),
        Some(&c.csrf),
        json!({"name": "to-b", "grant_ids": [grant_id]}),
    )
    .await;
    let token = json_body(token).await["token"].as_str().unwrap().to_owned();
    let mounted = send_json(
        &b.router,
        Method::POST,
        "/api/v1/remote/mounts",
        Some(&b.cookie),
        Some(&b.csrf),
        json!({"urls": [c.base], "token": token, "grant_id": grant_id, "alias": "via-c"}),
    )
    .await;
    assert_eq!(mounted.status(), StatusCode::OK);
    let mounted = json_body(mounted).await;
    let root_b = mounted["root_id"].as_i64().unwrap();
    let mount_b = mounted["id"].as_i64().unwrap();

    let nested = send_json(
        &b.router,
        Method::POST,
        "/api/v1/remote/grants",
        Some(&b.cookie),
        Some(&b.csrf),
        json!({
            "root": root_b,
            "path": "",
            "label": "to-a",
            "mode": "rw",
            "allow_chain_share": true,
        }),
    )
    .await;
    assert_eq!(nested.status(), StatusCode::OK);
    let nested_id = json_body(nested).await["id"].as_i64().unwrap();
    let token = send_json(
        &b.router,
        Method::POST,
        "/api/v1/remote/tokens",
        Some(&b.cookie),
        Some(&b.csrf),
        json!({"name": "to-a", "grant_ids": [nested_id]}),
    )
    .await;
    let token = json_body(token).await["token"].as_str().unwrap().to_owned();
    let mounted = send_json(
        &a.router,
        Method::POST,
        "/api/v1/remote/mounts",
        Some(&a.cookie),
        Some(&a.csrf),
        json!({"urls": [b.base], "token": token, "grant_id": nested_id, "alias": "via-b"}),
    )
    .await;
    assert_eq!(mounted.status(), StatusCode::OK);
    let mount_a = json_body(mounted).await["id"].as_i64().unwrap();

    let updated = send_json(
        &c.router,
        Method::PUT,
        &format!("/api/v1/remote/grants/{grant_id}"),
        Some(&c.cookie),
        Some(&c.csrf),
        json!({"allow_chain_share": false}),
    )
    .await;
    assert_eq!(updated.status(), StatusCode::OK);

    // Run the health probe on B and A explicitly so the assertion does not
    // depend on a presence message racing with the mount creation.
    let tested = send_json(
        &b.router,
        Method::POST,
        &format!("/api/v1/remote/mounts/{mount_b}/test"),
        Some(&b.cookie),
        Some(&b.csrf),
        json!({}),
    )
    .await;
    assert_eq!(tested.status(), StatusCode::OK);
    let tested = send_json(
        &a.router,
        Method::POST,
        &format!("/api/v1/remote/mounts/{mount_a}/test"),
        Some(&a.cookie),
        Some(&a.csrf),
        json!({}),
    )
    .await;
    // The presence event may already have removed A's mount, in which case the
    // probe correctly answers 404.
    assert!(
        matches!(tested.status(), StatusCode::OK | StatusCode::NOT_FOUND),
        "unexpected probe status: {}",
        tested.status()
    );
    assert!(
        wait_mount_gone(&a, mount_a).await,
        "A's mount should be revoked when C disables chaining"
    );
    let grants = send(
        &b.router,
        Method::GET,
        "/api/v1/remote/grants",
        Some(&b.cookie),
        None,
    )
    .await;
    let grants = json_body(grants).await;
    let grant = grants["grants"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["id"] == nested_id)
        .unwrap();
    assert_eq!(grant["revoked"], true);
}

async fn wait_mount_not_online(app: &Instance, mount_id: i64) -> bool {
    for _ in 0..80 {
        let list = send(
            &app.router,
            Method::GET,
            "/api/v1/remote/mounts",
            Some(&app.cookie),
            None,
        )
        .await;
        if list.status() == StatusCode::OK {
            let body = json_body(list).await;
            let current = body["mounts"]
                .as_array()
                .and_then(|mounts| mounts.iter().find(|item| item["id"] == mount_id))
                .and_then(|item| item["state"].as_str());
            if current.is_some_and(|state| state != "online") {
                return true;
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    false
}

#[tokio::test]
async fn upstream_offline_reaches_downstream_mount() {
    let c = start().await;
    let b = start().await;
    let a = start().await;
    b.state
        .db
        .upsert_settings_batch(vec![(
            "federation.request_timeout_seconds".to_owned(),
            "1".to_owned(),
        )])
        .await
        .unwrap();
    b.state.reload_settings(true).await.unwrap();

    let grant = send_json(
        &c.router,
        Method::POST,
        "/api/v1/remote/grants",
        Some(&c.cookie),
        Some(&c.csrf),
        json!({
            "root": c.root_id,
            "path": "shared",
            "label": "chain",
            "mode": "rw",
            "allow_chain_share": true,
        }),
    )
    .await;
    assert_eq!(grant.status(), StatusCode::OK);
    let grant_id = json_body(grant).await["id"].as_i64().unwrap();
    let token = send_json(
        &c.router,
        Method::POST,
        "/api/v1/remote/tokens",
        Some(&c.cookie),
        Some(&c.csrf),
        json!({"name": "to-b", "grant_ids": [grant_id]}),
    )
    .await;
    let token = json_body(token).await["token"].as_str().unwrap().to_owned();
    let mounted = send_json(
        &b.router,
        Method::POST,
        "/api/v1/remote/mounts",
        Some(&b.cookie),
        Some(&b.csrf),
        json!({"urls": [c.base], "token": token, "grant_id": grant_id, "alias": "via-c"}),
    )
    .await;
    assert_eq!(mounted.status(), StatusCode::OK);
    let mounted = json_body(mounted).await;
    let mount_b = mounted["id"].as_i64().unwrap();
    let root_b = mounted["root_id"].as_i64().unwrap();

    let nested = send_json(
        &b.router,
        Method::POST,
        "/api/v1/remote/grants",
        Some(&b.cookie),
        Some(&b.csrf),
        json!({
            "root": root_b,
            "path": "",
            "label": "to-a",
            "mode": "ro",
            "allow_chain_share": true,
        }),
    )
    .await;
    assert_eq!(nested.status(), StatusCode::OK);
    let nested_id = json_body(nested).await["id"].as_i64().unwrap();
    let token = send_json(
        &b.router,
        Method::POST,
        "/api/v1/remote/tokens",
        Some(&b.cookie),
        Some(&b.csrf),
        json!({"name": "to-a", "grant_ids": [nested_id]}),
    )
    .await;
    let token = json_body(token).await["token"].as_str().unwrap().to_owned();
    let mounted = send_json(
        &a.router,
        Method::POST,
        "/api/v1/remote/mounts",
        Some(&a.cookie),
        Some(&a.csrf),
        json!({"urls": [b.base], "token": token, "grant_id": nested_id, "alias": "via-b"}),
    )
    .await;
    assert_eq!(mounted.status(), StatusCode::OK);
    let mount_a = json_body(mounted).await["id"].as_i64().unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;

    c._server.abort();
    let tested = send_json(
        &b.router,
        Method::POST,
        &format!("/api/v1/remote/mounts/{mount_b}/test"),
        Some(&b.cookie),
        Some(&b.csrf),
        json!({}),
    )
    .await;
    assert_eq!(tested.status(), StatusCode::OK);
    let tested = json_body(tested).await;
    assert_eq!(tested["ok"], false);
    assert!(
        wait_mount_not_online(&a, mount_a).await,
        "A should learn that B's upstream is offline"
    );
    // Re-probing A must not flip it back online just because B still lists the
    // grant: B now reports root_online=false for the chained grant.
    let retested = send_json(
        &a.router,
        Method::POST,
        &format!("/api/v1/remote/mounts/{mount_a}/test"),
        Some(&a.cookie),
        Some(&a.csrf),
        json!({}),
    )
    .await;
    assert_eq!(retested.status(), StatusCode::OK);
    let retested = json_body(retested).await;
    assert_eq!(retested["ok"], false);
    assert_eq!(retested["code"], "UPSTREAM_OFFLINE");
    assert!(
        wait_mount_not_online(&a, mount_a).await,
        "A must stay offline instead of flapping online"
    );
}

#[tokio::test]
async fn streaming_upload_resumes_by_offset() {
    let peer = start().await;
    let grant = send_json(
        &peer.router,
        Method::POST,
        "/api/v1/remote/grants",
        Some(&peer.cookie),
        Some(&peer.csrf),
        json!({"root": peer.root_id, "path": "shared", "label": "stream", "mode": "rw"}),
    )
    .await;
    assert_eq!(grant.status(), StatusCode::OK);
    let grant_id = json_body(grant).await["id"].as_i64().unwrap();
    let token = send_json(
        &peer.router,
        Method::POST,
        "/api/v1/remote/tokens",
        Some(&peer.cookie),
        Some(&peer.csrf),
        json!({"name": "stream", "grant_ids": [grant_id]}),
    )
    .await;
    assert_eq!(token.status(), StatusCode::OK);
    let token = json_body(token).await["token"].as_str().unwrap().to_owned();

    let client = reqwest::Client::new();
    let total = 3 * 1024 * 1024 + 123;
    let created = client
        .post(format!("{}/api/federation/v1/uploads", peer.base))
        .bearer_auth(&token)
        .header("idempotency-key", "stream-create")
        .json(&json!({
            "grant": grant_id,
            "dir": "",
            "filename": "stream.bin",
            "total_size": total,
            "stream": true,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(created.status(), StatusCode::OK);
    let created = created.json::<Value>().await.unwrap();
    assert_eq!(created["streaming"], true);
    let id = created["id"].as_str().unwrap().to_owned();

    let first = vec![3_u8; 1024 * 1024];
    let second = vec![9_u8; total as usize - first.len()];
    let upload = client
        .patch(format!("{}/api/federation/v1/uploads/{id}", peer.base))
        .bearer_auth(&token)
        .header("idempotency-key", "stream-p1")
        .header("upload-offset", "0")
        .body(first.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(upload.status(), StatusCode::NO_CONTENT);
    assert_eq!(upload.headers()["upload-offset"], first.len().to_string());

    // A stale offset is rejected with 409 and the current offset stays intact.
    let stale = client
        .patch(format!("{}/api/federation/v1/uploads/{id}", peer.base))
        .bearer_auth(&token)
        .header("idempotency-key", "stream-stale")
        .header("upload-offset", "1")
        .body(b"x".to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(stale.status(), StatusCode::CONFLICT);

    let head = client
        .head(format!("{}/api/federation/v1/uploads/{id}", peer.base))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert_eq!(head.status(), StatusCode::OK);
    assert_eq!(head.headers()["upload-offset"], first.len().to_string());
    assert_eq!(head.headers()["upload-length"], total.to_string());

    let upload = client
        .patch(format!("{}/api/federation/v1/uploads/{id}", peer.base))
        .bearer_auth(&token)
        .header("idempotency-key", "stream-p2")
        .header("upload-offset", first.len().to_string())
        .body(second.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(upload.status(), StatusCode::NO_CONTENT);

    let completed = client
        .post(format!(
            "{}/api/federation/v1/uploads/{id}/complete",
            peer.base
        ))
        .bearer_auth(&token)
        .header("idempotency-key", "stream-complete")
        .send()
        .await
        .unwrap();
    assert_eq!(completed.status(), StatusCode::OK);
    let data = std::fs::read(peer._dir.path().join("users/admin/shared/stream.bin")).unwrap();
    assert_eq!(data.len() as i64, total);
    assert_eq!(&data[..first.len()], &first[..]);
    assert_eq!(&data[first.len()..], &second[..]);
}
