use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, Response, StatusCode, header};
use serde_json::{Value, json};
use tower::ServiceExt;

struct TestApp {
    _dir: tempfile::TempDir,
    home: std::path::PathBuf,
    router: Router,
    cookie: String,
    csrf: String,
    root_id: i64,
}

async fn setup_app() -> TestApp {
    let dir = tempfile::tempdir().unwrap();
    let state = filehub::state::AppState::new_test(dir.path(), "test-token")
        .await
        .unwrap();
    let router = filehub::app::router(state);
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
    let roots = send(&router, Method::GET, "/api/v1/roots", Some(&cookie), None).await;
    assert_eq!(roots.status(), StatusCode::OK);
    let root_id = json_body(roots).await["roots"][0]["id"].as_i64().unwrap();
    let home = dir.path().join("users/admin");
    std::fs::create_dir_all(home.join("pub")).unwrap();
    std::fs::write(home.join("a.txt"), b"alpha").unwrap();
    std::fs::write(home.join("b.txt"), b"bravo").unwrap();
    std::fs::write(home.join("pub/.env"), b"SECRET=1").unwrap();
    TestApp {
        _dir: dir,
        home,
        router,
        cookie,
        csrf,
        root_id,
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

fn session_cookie(response: &Response<Body>) -> String {
    response
        .headers()
        .get(header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned()
}

async fn json_body(response: Response<Body>) -> Value {
    let body = to_bytes(response.into_body(), 10 * 1024 * 1024)
        .await
        .unwrap();
    serde_json::from_slice(&body).unwrap()
}

async fn cmd(app: &TestApp, line: &str) -> Response<Body> {
    send_json(
        &app.router,
        Method::POST,
        "/api/v1/cmd",
        Some(&app.cookie),
        Some(&app.csrf),
        json!({"root": app.root_id, "cwd": "", "line": line, "confirm": false}),
    )
    .await
}

#[cfg(unix)]
#[tokio::test]
async fn deleting_or_renaming_symlink_does_not_touch_target() {
    let app = setup_app().await;
    let target = app.home.join("a.txt");
    let link = app.home.join("link.txt");
    std::os::unix::fs::symlink(&target, &link).unwrap();

    let preview = send_json(
        &app.router,
        Method::POST,
        "/api/v1/fs/delete/preview",
        Some(&app.cookie),
        Some(&app.csrf),
        json!({"root": app.root_id, "paths": ["link.txt"]}),
    )
    .await;
    assert_eq!(preview.status(), StatusCode::OK);
    let preview_body = json_body(preview).await;
    let token = preview_body["token"].as_str().unwrap().to_owned();
    let confirm = send_json(
        &app.router,
        Method::POST,
        "/api/v1/fs/delete",
        Some(&app.cookie),
        Some(&app.csrf),
        json!({"token": token}),
    )
    .await;
    assert_eq!(confirm.status(), StatusCode::NO_CONTENT);
    assert!(!link.exists());
    assert_eq!(std::fs::read(&target).unwrap(), b"alpha");

    let dangling = app.home.join("dangling.txt");
    std::os::unix::fs::symlink(app.home.join("missing-target.txt"), &dangling).unwrap();
    let preview = send_json(
        &app.router,
        Method::POST,
        "/api/v1/fs/delete/preview",
        Some(&app.cookie),
        Some(&app.csrf),
        json!({"root": app.root_id, "paths": ["dangling.txt"]}),
    )
    .await;
    assert_eq!(preview.status(), StatusCode::OK);
    let token = json_body(preview).await["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let confirm = send_json(
        &app.router,
        Method::POST,
        "/api/v1/fs/delete",
        Some(&app.cookie),
        Some(&app.csrf),
        json!({"token": token}),
    )
    .await;
    assert_eq!(confirm.status(), StatusCode::NO_CONTENT);
    assert!(!dangling.exists());
    assert!(std::fs::symlink_metadata(&dangling).is_err());

    let rename_link = app.home.join("rename-link.txt");
    std::os::unix::fs::symlink(&target, &rename_link).unwrap();
    let renamed = send_json(
        &app.router,
        Method::POST,
        "/api/v1/fs/rename",
        Some(&app.cookie),
        Some(&app.csrf),
        json!({"root": app.root_id, "path": "rename-link.txt", "new_name": "renamed-link.txt"}),
    )
    .await;
    assert_eq!(renamed.status(), StatusCode::OK);
    assert!(
        std::fs::symlink_metadata(app.home.join("renamed-link.txt"))
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(std::fs::read(&target).unwrap(), b"alpha");
}

#[cfg(unix)]
#[tokio::test]
async fn terminal_rm_symlink_keeps_target_and_root() {
    let app = setup_app().await;
    let target = app.home.join("a.txt");
    std::os::unix::fs::symlink(&target, app.home.join("link.txt")).unwrap();
    let removed = cmd(&app, "rm -y link.txt").await;
    assert_eq!(removed.status(), StatusCode::OK);
    assert!(!app.home.join("link.txt").exists());
    assert_eq!(std::fs::read(&target).unwrap(), b"alpha");

    std::os::unix::fs::symlink(".", app.home.join("rootlink")).unwrap();
    let removed = cmd(&app, "rm -r -y rootlink").await;
    assert_eq!(removed.status(), StatusCode::OK);
    assert!(!app.home.join("rootlink").exists());
    assert!(app.home.exists());
    assert_eq!(std::fs::read(&target).unwrap(), b"alpha");
}

#[cfg(unix)]
#[tokio::test]
async fn terminal_cp_refuses_symlink_target() {
    let app = setup_app().await;
    let target = app.home.join("a.txt");
    let link = app.home.join("link.txt");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    let response = cmd(&app, "cp b.txt link.txt").await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert!(
        std::fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(std::fs::read(&target).unwrap(), b"alpha");
}

#[cfg(unix)]
#[tokio::test]
async fn hardlink_cannot_escape_to_readonly_trusted_link() {
    let app = setup_app().await;
    let outside = app._dir.path().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("secret.txt"), b"secret").unwrap();
    let trusted = app.home.join("trusted");
    std::os::unix::fs::symlink(&outside, &trusted).unwrap();
    let created = send_json(
        &app.router,
        Method::POST,
        "/api/v1/admin/trusted-links",
        Some(&app.cookie),
        Some(&app.csrf),
        json!({
            "link_path": trusted.to_string_lossy(),
            "target_path": outside.to_string_lossy(),
            "access": "read_only"
        }),
    )
    .await;
    assert_eq!(created.status(), StatusCode::OK);

    let response = cmd(&app, "ln trusted/secret.txt hard.txt").await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert!(!app.home.join("hard.txt").exists());
}

#[cfg(unix)]
#[tokio::test]
async fn public_share_blocks_hidden_symlink_target() {
    let app = setup_app().await;
    let leak = app.home.join("pub/leak");
    std::os::unix::fs::symlink(".env", &leak).unwrap();
    let created = send_json(
        &app.router,
        Method::POST,
        "/api/v1/shares",
        Some(&app.cookie),
        Some(&app.csrf),
        json!({"root": app.root_id, "path": "pub", "read_only": true}),
    )
    .await;
    assert_eq!(created.status(), StatusCode::OK);
    let token = json_body(created).await["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let response = send(
        &app.router,
        Method::GET,
        &format!("/api/v1/public/shares/{token}/download?path=leak"),
        None,
        None,
    )
    .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let response = send(
        &app.router,
        Method::GET,
        &format!("/api/v1/public/shares/{token}?path=leak"),
        None,
        None,
    )
    .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn read_token_cannot_call_post_endpoints_missing_csrf() {
    let app = setup_app().await;
    let token_created = send_json(
        &app.router,
        Method::POST,
        "/api/v1/auth/tokens",
        Some(&app.cookie),
        Some(&app.csrf),
        json!({"name":"read-only","scope":"read"}),
    )
    .await;
    assert_eq!(token_created.status(), StatusCode::OK);
    let token = json_body(token_created).await["token"]
        .as_str()
        .unwrap()
        .to_owned();
    for (uri, body) in [
        ("/api/v1/remote/probe", json!({"url": "http://127.0.0.1:1"})),
        (
            "/api/v1/hashes",
            json!({"root": app.root_id, "paths": ["a.txt"]}),
        ),
    ] {
        let response = app
            .router
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri(uri)
                    .header(header::AUTHORIZATION, format!("Bearer {token}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN, "{uri}");
    }
}
