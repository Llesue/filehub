use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::extract::{Query, State};
use axum::http::HeaderMap;
use serde::Deserialize;
use serde_json::{Value, json};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;

use crate::auth;
use crate::authz;
use crate::db::{IndexCursor, IndexSearchSpec, Root};
use crate::error::AppError;
use crate::indexer;
use crate::jobs::{JobKind, JobOutcome};
use crate::state::AppState;

#[derive(Debug, Deserialize)]
pub struct IndexRequest {
    root: i64,
    path: Option<String>,
    recursive: Option<bool>,
}

pub async fn index(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(request): Json<IndexRequest>,
) -> Result<Json<Value>, AppError> {
    let current = auth::current_user(&state, &headers).await?;
    auth::require_csrf(&current, &headers)?;
    let root = load_root(&state, current.user.id, request.root).await?;
    let path = request.path.unwrap_or_default();
    let recursive = request.recursive.unwrap_or(false);
    let target = indexer::resolve_index_target(&state, current.user.id, root, &path).await?;
    let job_key = format!(
        "{}|{}|{}",
        target.root.real_path,
        target.relative,
        if recursive { "tree" } else { "dir" }
    );
    let real_path = std::path::Path::new(&target.root.real_path)
        .join(&target.relative)
        .to_string_lossy()
        .to_string();
    let payload = json!({
        "root_id": target.root.id,
        "path": target.relative,
        "real_path": real_path,
        "recursive": recursive,
        "requested_path": path,
        "covered_by": target.covered_by,
    });
    let user_id = current.user.id;
    let covered_by = target.covered_by.clone();
    let job_state = Arc::clone(&state);
    let job_root = target.root;
    let job_relative = target.relative;
    let outcome = state
        .jobs
        .submit(
            JobKind::Index,
            job_key,
            user_id,
            payload,
            1,
            false,
            move |ctx| async move {
                let cancel = ctx.token();
                let mut last_reported = 0_usize;
                let mut progress = |directories: usize, _entries: usize| {
                    if directories.saturating_sub(last_reported) >= 8 {
                        last_reported = directories;
                        ctx.report(directories, 0, 0, 0);
                    }
                };
                let stats = indexer::index_path(
                    &job_state,
                    user_id,
                    job_root,
                    &job_relative,
                    recursive,
                    false,
                    &cancel,
                    &mut progress,
                )
                .await?;
                let directories = stats.directories;
                Ok(JobOutcome::done(
                    json!(stats),
                    directories,
                    directories.max(1),
                ))
            },
        )
        .await?;
    let status = if outcome.job.status == "running" {
        "running"
    } else {
        "queued"
    };
    Ok(Json(json!({
        "job_id": outcome.job.id,
        "status": status,
        "indexing": true,
        "covered_by": covered_by,
    })))
}

#[derive(Debug, Deserialize)]
pub struct StatusQuery {
    root: i64,
    path: Option<String>,
}

pub async fn index_status(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<StatusQuery>,
) -> Result<Json<Value>, AppError> {
    let current = auth::current_user(&state, &headers).await?;
    let root = load_root(&state, current.user.id, query.root).await?;
    let path = query.path.unwrap_or_default();
    let resolved = authz::resolve(&state, current.user.id, root.id, &path, false).await?;
    let real_path = resolved.absolute.to_string_lossy().to_string();
    let status = state
        .db
        .index_status(&real_path)
        .await
        .map_err(AppError::internal)?;
    let policy = crate::policy::resolve(&state, std::path::Path::new(&real_path)).await?;
    let visible = state
        .db
        .indexed_dir_visible(&real_path)
        .await
        .map_err(AppError::internal)?;
    let job = state.jobs.active_job_for_path(JobKind::Index, &real_path);

    match status {
        Some((status, entry_count, indexed_at, total_size_bytes, partial)) => Ok(Json(json!({
            "status": status,
            "entry_count": entry_count,
            "indexed_at": indexed_at,
            "total_size_bytes": total_size_bytes,
            "partial": partial,
            "policy": policy.as_str(),
            "visible": visible.unwrap_or_else(|| !policy.is_ignore()),
            "job": job,
        }))),
        None => Ok(Json(json!({
            "status": "missing",
            "entry_count": 0,
            "indexed_at": null,
            "total_size_bytes": 0,
            "partial": false,
            "policy": policy.as_str(),
            "visible": visible.unwrap_or_else(|| !policy.is_ignore()),
            "job": job,
        }))),
    }
}

#[derive(Debug, Deserialize)]
pub struct SearchQuery {
    q: String,
    root: i64,
    limit: Option<i64>,
    cursor: Option<String>,
    min_size: Option<u64>,
    max_size: Option<u64>,
    modified_after: Option<i64>,
    modified_before: Option<i64>,
    is_dir: Option<bool>,
    kind: Option<String>,
    path: Option<String>,
}

async fn filter_missing_entries(
    state: &Arc<AppState>,
    entries: Vec<crate::db::IndexEntry>,
) -> Vec<crate::db::IndexEntry> {
    if entries.is_empty() {
        return entries;
    }
    let checks = entries.iter().map(|entry| {
        let path = entry.real_path.clone();
        async move {
            match tokio::fs::symlink_metadata(&path).await {
                Ok(_) => true,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
                // Permission or transient IO errors are not proof of deletion.
                Err(_) => true,
            }
        }
    });
    let Ok(results) = tokio::time::timeout(
        Duration::from_millis(2000),
        futures_util::future::join_all(checks),
    )
    .await
    else {
        // A slow network filesystem must not break search; return the index
        // view and let the next scan reconcile it.
        return entries;
    };
    let mut kept = Vec::with_capacity(entries.len());
    let mut missing = Vec::new();
    for (entry, exists) in entries.into_iter().zip(results) {
        if exists {
            kept.push(entry);
        } else {
            missing.push((entry.real_path.clone(), entry.is_dir));
        }
    }
    if !missing.is_empty() {
        schedule_missing_cleanup(state, missing);
    }
    kept
}

fn schedule_missing_cleanup(state: &Arc<AppState>, missing: Vec<(String, bool)>) {
    let state = Arc::clone(state);
    tokio::spawn(async move {
        let paths: Vec<String> = missing.iter().map(|(path, _)| path.clone()).collect();
        if let Err(error) = state.db.delete_index_entries_by_path(paths).await {
            tracing::warn!(%error, "failed to drop stale search entries");
        }
        let dirs: Vec<std::path::PathBuf> = missing
            .iter()
            .filter(|(_, is_dir)| *is_dir)
            .map(|(path, _)| std::path::PathBuf::from(path))
            .collect();
        if !dirs.is_empty() {
            state.schedule_cache_cleanup(dirs);
        }
    });
}

pub async fn search(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<SearchQuery>,
) -> Result<Json<Value>, AppError> {
    let current = auth::current_user(&state, &headers).await?;
    let preferences = state
        .db
        .get_user_preferences(current.user.id)
        .await
        .map_err(AppError::internal)?;
    let root = load_root(&state, current.user.id, query.root).await?;
    let query_text = query.q.trim();
    let short_query = query_text.chars().count() < 3;
    let spec = match parse_search_spec(query_text) {
        Ok(spec) => Some(spec),
        Err(_) if short_query => None,
        Err(error) => return Err(error),
    };
    if let (Some(min), Some(max)) = (query.min_size, query.max_size)
        && min > max
    {
        return Err(AppError::bad_request("min_size must not exceed max_size"));
    }
    let filters = search_query_filters(&query);
    let limit = query.limit.unwrap_or(100).clamp(1, 200);
    if root.is_remote() {
        let Json(value) = crate::federation::proxy::search(
            &state,
            current.user.id,
            &root,
            crate::federation::client::PeerSearch {
                query: query_text,
                limit: limit as usize,
                cursor: query.cursor.as_deref(),
                path: query.path.as_deref(),
                kind: query.kind.as_deref(),
                min_size: query.min_size,
                max_size: query.max_size,
                modified_after: query.modified_after,
                modified_before: query.modified_before,
                is_dir: filters.is_dir,
            },
            "",
        )
        .await?;
        let index_state = value
            .get("index_state")
            .cloned()
            .unwrap_or_else(|| json!("ready"));
        let indexed = value
            .get("indexed")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        return Ok(Json(json!({
            "entries": value.get("entries").cloned().unwrap_or_else(|| json!([])),
            "next_cursor": value.get("next_cursor").cloned().unwrap_or(Value::Null),
            "scope": "current",
            "scope_index_state": index_state,
            "sources": [{
                "root_id": root.id,
                "kind": "remote",
                "status": if indexed { "ok" } else { "not_indexed" },
                "index_state": value.get("index_state").cloned().unwrap_or_else(|| json!("ready")),
                "degraded_query": value.get("degraded_query").cloned().unwrap_or(json!(false)),
            }],
        })));
    }
    let started = std::time::Instant::now();
    let requested_path = query.path.clone().unwrap_or_default();
    let resolved = authz::resolve(&state, current.user.id, root.id, &requested_path, false).await?;
    let absolute = resolved.absolute.to_string_lossy().to_string();
    let scope_path = resolved.relative.clone();
    let (index_state, _partial) = local_scope_index_state(&state, &absolute).await?;
    let decoded_cursor = query
        .cursor
        .as_deref()
        .filter(|value| !value.is_empty())
        .map(decode_search_cursor)
        .transpose()?;
    if let Some(cursor) = &decoded_cursor {
        let matches = matches!(
            &cursor.scope,
            CursorScope::CurrentLocal { root_id, path } if *root_id == root.id && path == &scope_path
        );
        if !matches {
            return Err(AppError::bad_request("cursor does not match search scope"));
        }
    }

    if matches!(index_state, "indexing" | "missing" | "error") {
        return Ok(Json(json!({
            "entries": [],
            "next_cursor": null,
            "scope": "current",
            "scope_index_state": index_state,
            "sources": [{
                "root_id": root.id,
                "kind": root.kind,
                "status": if index_state == "missing" { "not_indexed" } else { "ok" },
                "index_state": index_state,
            }],
        })));
    }

    let Some(spec) = spec else {
        // Legacy short query (one or two non-CJK characters). Keep the old
        // LIKE behavior for single-root clients; the unified endpoint still
        // requires three characters or two CJK characters.
        let entries = state
            .db
            .search_entries(
                query_text,
                &absolute,
                preferences.show_hidden,
                limit,
                filters.clone(),
            )
            .await
            .map_err(AppError::internal)?;
        let mut entries = filter_missing_entries(&state, entries).await;
        let terms = vec![query_text.to_owned()];
        for entry in &mut entries {
            entry.rank = rank_for_name(&entry.name, query_text, &terms);
        }
        let results = search_results_json(&state, entries, std::slice::from_ref(&root)).await?;
        return Ok(Json(json!({
            "entries": results,
            "next_cursor": null,
            "scope": "current",
            "scope_index_state": index_state,
            "sources": [{
                "root_id": root.id,
                "kind": root.kind,
                "status": "ok",
                "index_state": index_state,
            }],
        })));
    };

    let ranges = root_path_bounds(&absolute);
    let (entries, next_cursor) = state
        .db
        .search_entries_all(
            spec.clone(),
            ranges,
            preferences.show_hidden,
            limit,
            decoded_cursor.as_ref().and_then(|cursor| cursor.local),
            filters,
        )
        .await
        .map_err(AppError::internal)?;
    let entries = filter_missing_entries(&state, entries).await;
    let results = search_results_json(&state, entries, std::slice::from_ref(&root)).await?;

    if started.elapsed().as_millis() >= 500 {
        tracing::warn!(
            root_id = root.id,
            path = %scope_path,
            query_len = spec.full_query.chars().count(),
            duration_ms = started.elapsed().as_millis() as u64,
            "slow search"
        );
    }
    Ok(Json(json!({
        "entries": results,
        "next_cursor": next_cursor.map(|cursor| encode_search_cursor(&current_local_cursor(
            root.id,
            scope_path,
            cursor,
        ))),
        "scope": "current",
        "scope_index_state": index_state,
        "sources": [{
            "root_id": root.id,
            "kind": root.kind,
            "status": "ok",
            "index_state": index_state,
        }],
    })))
}

#[derive(Debug, Deserialize)]
pub struct SearchAllQuery {
    q: String,
    limit: Option<i64>,
    min_size: Option<u64>,
    max_size: Option<u64>,
    modified_after: Option<i64>,
    modified_before: Option<i64>,
    kind: Option<String>,
    cursor: Option<String>,
    scope_root: Option<i64>,
    scope_path: Option<String>,
    fallback: Option<String>,
    include_remote: Option<u8>,
}

fn is_cjk(character: char) -> bool {
    let code = character as u32;
    (0x3400..=0x4DBF).contains(&code)
        || (0x4E00..=0x9FFF).contains(&code)
        || (0xF900..=0xFAFF).contains(&code)
}

pub(crate) fn root_path_bounds(path: &str) -> Vec<(String, String)> {
    let mut bounds = Vec::new();
    for (separator, upper) in [("/", "0"), ("\\", "]")] {
        let base = path.trim_end_matches(['/', '\\']);
        let start = format!("{base}{separator}");
        let end = format!("{base}{upper}");
        if start < end {
            bounds.push((start, end));
        }
    }
    bounds
}

pub(crate) fn parse_search_spec(query_text: &str) -> Result<IndexSearchSpec, AppError> {
    let full_query = query_text.trim();
    if full_query.is_empty() {
        return Err(AppError::bad_request("search query is empty"));
    }
    if full_query.chars().count() > 200 {
        return Err(AppError::bad_request("search query is too long"));
    }
    let mut terms: Vec<String> = Vec::new();
    for term in full_query.split_whitespace() {
        if !terms.iter().any(|existing| existing == term) {
            terms.push(term.to_owned());
        }
    }
    if terms.is_empty() {
        return Err(AppError::bad_request("search query is empty"));
    }
    if terms.len() > 8 {
        return Err(AppError::bad_request("search query has too many terms"));
    }

    let mut fts_terms = Vec::new();
    let mut bigram_terms = Vec::new();
    for term in &terms {
        let characters: Vec<char> = term.chars().collect();
        let cjk = characters
            .iter()
            .filter(|character| is_cjk(**character))
            .count();
        if characters.len() == 2 && cjk == 2 {
            bigram_terms.push(term.clone());
        } else if characters.len() >= 3 {
            fts_terms.push(term.clone());
        } else {
            return Err(AppError::bad_request(
                "each term must be at least 3 characters, or exactly 2 CJK characters",
            ));
        }
    }

    let fts_query = (!fts_terms.is_empty()).then(|| {
        fts_terms
            .iter()
            .map(|term| format!("\"{}\"", term.replace('"', "\"\"")))
            .collect::<Vec<_>>()
            .join(" AND ")
    });
    let bigram_anchor = bigram_terms.first().cloned();
    let extra_bigrams = bigram_terms.into_iter().skip(1).collect();
    if fts_query.is_none() && bigram_anchor.is_none() {
        return Err(AppError::bad_request("search query is empty"));
    }
    let terms_json = serde_json::to_string(&terms).map_err(AppError::internal)?;
    Ok(IndexSearchSpec {
        full_query: full_query.to_owned(),
        terms_json,
        fts_query,
        bigram_anchor,
        extra_bigrams,
    })
}

#[derive(Debug, Clone)]
enum CursorScope {
    CurrentLocal { root_id: i64, path: String },
    CurrentRemote { root_id: i64, path: String },
    All,
}

#[derive(Debug, Clone)]
struct SearchCursor {
    scope: CursorScope,
    local: Option<IndexCursor>,
    remote: Option<String>,
    peers: std::collections::BTreeMap<i64, String>,
}

fn current_local_cursor(root_id: i64, path: String, inner: IndexCursor) -> SearchCursor {
    SearchCursor {
        scope: CursorScope::CurrentLocal { root_id, path },
        local: Some(inner),
        remote: None,
        peers: std::collections::BTreeMap::new(),
    }
}

fn current_remote_cursor(root_id: i64, path: String, peer: String) -> SearchCursor {
    SearchCursor {
        scope: CursorScope::CurrentRemote { root_id, path },
        local: None,
        remote: Some(peer),
        peers: std::collections::BTreeMap::new(),
    }
}

fn all_cursor(
    local: Option<IndexCursor>,
    peers: std::collections::BTreeMap<i64, String>,
) -> SearchCursor {
    SearchCursor {
        scope: CursorScope::All,
        local,
        remote: None,
        peers,
    }
}

fn encode_search_cursor(cursor: &SearchCursor) -> String {
    let value = match &cursor.scope {
        CursorScope::CurrentLocal { root_id, path } => json!({
            "s": "current",
            "r": root_id,
            "p": path,
            "c": cursor.local.map(|inner| json!({
                "r": inner.rank, "m": inner.mtime, "i": inner.id,
            })),
        }),
        CursorScope::CurrentRemote { root_id, path } => json!({
            "s": "remote",
            "r": root_id,
            "p": path,
            "c": cursor.remote,
        }),
        CursorScope::All => json!({
            "s": "all",
            "l": cursor.local.map(|inner| json!({
                "r": inner.rank, "m": inner.mtime, "i": inner.id,
            })),
            "p": cursor.peers,
        }),
    };
    let raw = serde_json::to_vec(&value).unwrap_or_default();
    URL_SAFE_NO_PAD.encode(raw)
}

fn decode_search_cursor(cursor: &str) -> Result<SearchCursor, AppError> {
    let raw = URL_SAFE_NO_PAD
        .decode(cursor)
        .map_err(|_| AppError::bad_request("invalid cursor"))?;
    let value: Value =
        serde_json::from_slice(&raw).map_err(|_| AppError::bad_request("invalid cursor"))?;
    let parse_inner = |value: &Value| -> Result<IndexCursor, AppError> {
        let rank = value
            .get("r")
            .and_then(Value::as_u64)
            .filter(|rank| *rank <= 3)
            .ok_or_else(|| AppError::bad_request("invalid cursor"))? as u8;
        let mtime = value
            .get("m")
            .and_then(Value::as_i64)
            .ok_or_else(|| AppError::bad_request("invalid cursor"))?;
        let id = value
            .get("i")
            .and_then(Value::as_i64)
            .ok_or_else(|| AppError::bad_request("invalid cursor"))?;
        Ok(IndexCursor { rank, mtime, id })
    };
    let mut result = SearchCursor {
        scope: CursorScope::All,
        local: None,
        remote: None,
        peers: std::collections::BTreeMap::new(),
    };
    match value.get("s").and_then(Value::as_str) {
        Some("current") => {
            let root_id = value
                .get("r")
                .and_then(Value::as_i64)
                .ok_or_else(|| AppError::bad_request("invalid cursor"))?;
            let path = value
                .get("p")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let inner = value
                .get("c")
                .ok_or_else(|| AppError::bad_request("invalid cursor"))?;
            result.scope = CursorScope::CurrentLocal { root_id, path };
            result.local = Some(parse_inner(inner)?);
        }
        Some("remote") => {
            let root_id = value
                .get("r")
                .and_then(Value::as_i64)
                .ok_or_else(|| AppError::bad_request("invalid cursor"))?;
            let path = value
                .get("p")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let inner = value
                .get("c")
                .and_then(Value::as_str)
                .ok_or_else(|| AppError::bad_request("invalid cursor"))?;
            result.scope = CursorScope::CurrentRemote { root_id, path };
            result.remote = Some(inner.to_owned());
        }
        Some("all") => {
            result.scope = CursorScope::All;
            if let Some(local) = value.get("l").filter(|value| !value.is_null()) {
                result.local = Some(parse_inner(local)?);
            }
            if let Some(peers) = value.get("p").and_then(Value::as_object) {
                for (key, cursor) in peers {
                    let root_id = key
                        .parse::<i64>()
                        .map_err(|_| AppError::bad_request("invalid cursor"))?;
                    let cursor = cursor
                        .as_str()
                        .ok_or_else(|| AppError::bad_request("invalid cursor"))?;
                    result.peers.insert(root_id, cursor.to_owned());
                }
            }
        }
        _ => return Err(AppError::bad_request("invalid cursor")),
    }
    Ok(result)
}

fn rank_for_name(name: &str, full_query: &str, terms: &[String]) -> u8 {
    let lower_name = name.to_lowercase();
    let lower_full = full_query.to_lowercase();
    if lower_name == lower_full {
        return 0;
    }
    let mut best = 3_u8;
    for term in terms {
        let lower_term = term.to_lowercase();
        let rank = if lower_name == lower_term {
            0
        } else if lower_name.starts_with(&lower_term) {
            1
        } else if let Some(position) = lower_name.find(&lower_term) {
            if position > 0 {
                let previous = lower_name[..position].chars().next_back().unwrap_or(' ');
                if " ._-([{".contains(previous) { 2 } else { 3 }
            } else {
                1
            }
        } else {
            3
        };
        best = best.min(rank);
    }
    best
}

fn fill_missing_ranks(entries: &mut [Value], full_query: &str) {
    let terms: Vec<String> = full_query.split_whitespace().map(str::to_owned).collect();
    for entry in entries {
        let needs_rank = entry.get("rank").map(Value::is_null).unwrap_or(true);
        if needs_rank {
            let name = entry.get("name").and_then(Value::as_str).unwrap_or("");
            let rank = rank_for_name(name, full_query, &terms);
            if let Some(object) = entry.as_object_mut() {
                object.insert("rank".to_owned(), json!(rank));
            }
        }
    }
}

fn search_query_filters(query: &SearchQuery) -> crate::db::IndexSearchFilters {
    let mut is_dir = query.is_dir;
    let mime_prefix = match query.kind.as_deref() {
        Some("image") => Some("image/%".to_owned()),
        Some("video") => Some("video/%".to_owned()),
        Some("audio") => Some("audio/%".to_owned()),
        Some("text") => Some("text/%".to_owned()),
        Some("pdf") => Some("application/pdf".to_owned()),
        Some("dir") => {
            is_dir = Some(true);
            None
        }
        Some("file") => {
            is_dir = Some(false);
            None
        }
        _ => None,
    };
    crate::db::IndexSearchFilters {
        min_size: query.min_size,
        max_size: query.max_size,
        modified_after: query.modified_after,
        modified_before: query.modified_before,
        is_dir,
        mime_prefix,
    }
}

fn search_filters(query: &SearchAllQuery) -> crate::db::IndexSearchFilters {
    let mut is_dir = None;
    let mime_prefix = match query.kind.as_deref() {
        Some("image") => Some("image/%".to_owned()),
        Some("video") => Some("video/%".to_owned()),
        Some("audio") => Some("audio/%".to_owned()),
        Some("text") => Some("text/%".to_owned()),
        Some("pdf") => Some("application/pdf".to_owned()),
        Some("dir") => {
            is_dir = Some(true);
            None
        }
        Some("file") => {
            is_dir = Some(false);
            None
        }
        _ => None,
    };
    crate::db::IndexSearchFilters {
        min_size: query.min_size,
        max_size: query.max_size,
        modified_after: query.modified_after,
        modified_before: query.modified_before,
        is_dir,
        mime_prefix,
    }
}

fn mount_has_capability(mount: &crate::federation::db::FederationMount, capability: &str) -> bool {
    serde_json::from_str::<Vec<String>>(&mount.capabilities)
        .unwrap_or_default()
        .iter()
        .any(|value| value == capability)
}

async fn local_scope_index_state(
    state: &Arc<AppState>,
    absolute: &str,
) -> Result<(&'static str, bool), AppError> {
    if state
        .jobs
        .active_job_for_path(JobKind::Index, absolute)
        .is_some()
    {
        return Ok(("indexing", false));
    }
    match state
        .db
        .index_status(absolute)
        .await
        .map_err(AppError::internal)?
    {
        Some((status, _, _, _, partial)) => {
            let label = match status.as_str() {
                "ready" if partial => "partial",
                "ready" => "ready",
                "stale" if partial => "partial",
                "stale" => "stale",
                "indexing" => "indexing",
                "error" => "error",
                _ => "missing",
            };
            Ok((label, partial))
        }
        None => Ok(("missing", false)),
    }
}

async fn search_results_json(
    state: &Arc<AppState>,
    entries: Vec<crate::db::IndexEntry>,
    roots: &[Root],
) -> Result<Vec<Value>, AppError> {
    let dir_paths: Vec<String> = entries
        .iter()
        .filter(|entry| entry.is_dir)
        .map(|entry| entry.real_path.clone())
        .collect();
    let dir_stats = if dir_paths.is_empty() {
        std::collections::HashMap::new()
    } else {
        state
            .db
            .dir_index_stats(dir_paths)
            .await
            .map_err(AppError::internal)?
    };
    Ok(entries
        .into_iter()
        .filter_map(|entry| {
            let (root, relative) = roots
                .iter()
                .filter_map(|root| {
                    entry
                        .real_path
                        .strip_prefix(root.real_path.trim_end_matches(['/', '\\']))
                        .map(|relative| (root, relative))
                })
                .min_by_key(|(_, relative)| relative.len())?;
            let path = relative.trim_start_matches(['/', '\\']).replace('\\', "/");
            if path.is_empty() {
                return None;
            }
            let stat = if entry.is_dir {
                dir_stats.get(&entry.real_path)
            } else {
                None
            };
            Some(json!({
                "root_id": root.id,
                "name": entry.name,
                "path": path,
                "is_dir": entry.is_dir,
                "size": entry.size,
                "modified": entry.mtime,
                "created": entry.created_at,
                "mime_type": entry.mime_type,
                "has_preview": entry.has_preview,
                "rank": entry.rank,
                "dir_size": stat.and_then(|value| value.size),
                "dir_size_source": stat.map(|value| value.source.clone()),
                "dir_size_stale": stat.is_some_and(|value| value.stale),
                "entry_count": stat.and_then(|value| value.entry_count),
            }))
        })
        .collect())
}

struct RemoteSearchOutcome {
    root_id: i64,
    alias: String,
    status: &'static str,
    entries: Vec<Value>,
    next_cursor: Option<String>,
    index_state: String,
    degraded_query: bool,
}

#[allow(clippy::too_many_arguments)]
async fn search_remote_root(
    state: &Arc<AppState>,
    user_id: i64,
    root: Root,
    query: &str,
    limit: usize,
    cursor: Option<String>,
    kind: Option<String>,
    filters: crate::db::IndexSearchFilters,
    timeout_ms: u64,
    multi_term: bool,
) -> RemoteSearchOutcome {
    let root_id = root.id;
    let alias = root.alias.clone();
    let unavailable = |status: &'static str, index_state: &str| RemoteSearchOutcome {
        root_id,
        alias: alias.clone(),
        status,
        entries: Vec::new(),
        next_cursor: None,
        index_state: index_state.to_owned(),
        degraded_query: false,
    };
    let Some(mount) = state
        .db
        .federation_mount_by_root(root_id, user_id)
        .await
        .ok()
        .flatten()
    else {
        return unavailable("error", "missing");
    };
    if !mount_has_capability(&mount, "search") {
        return unavailable("unsupported", "unsupported");
    }
    if mount.last_error_code.is_some() {
        return unavailable("offline", "offline");
    }
    let degraded_query = multi_term && !mount_has_capability(&mount, "search-terms");
    let request = crate::federation::client::PeerSearch {
        query,
        limit,
        cursor: cursor.as_deref(),
        path: None,
        kind: kind.as_deref(),
        min_size: filters.min_size,
        max_size: filters.max_size,
        modified_after: filters.modified_after,
        modified_before: filters.modified_before,
        is_dir: filters.is_dir,
    };
    let outcome = tokio::time::timeout(
        Duration::from_millis(timeout_ms),
        crate::federation::proxy::search(state, user_id, &root, request, ""),
    )
    .await;
    let Json(value) = match outcome {
        Err(_) => return unavailable("timeout", "timeout"),
        Ok(Err(error)) => {
            let status = if matches!(error, AppError::TooManyRequests) {
                "rate_limited"
            } else {
                "error"
            };
            return unavailable(status, status);
        }
        Ok(Ok(value)) => value,
    };
    let indexed = value
        .get("indexed")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let index_state = value
        .get("index_state")
        .and_then(Value::as_str)
        .unwrap_or(if indexed { "ready" } else { "missing" })
        .to_owned();
    let entries: Vec<Value> = value
        .get("entries")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .cloned()
        .collect();
    let next_cursor = value
        .get("next_cursor")
        .and_then(Value::as_str)
        .filter(|cursor| !cursor.is_empty())
        .map(str::to_owned);
    let degraded = degraded_query
        || value
            .get("degraded_query")
            .and_then(Value::as_bool)
            .unwrap_or(false);
    RemoteSearchOutcome {
        root_id,
        alias,
        status: if indexed { "ok" } else { "not_indexed" },
        entries,
        next_cursor,
        index_state,
        degraded_query: degraded,
    }
}

#[allow(clippy::too_many_arguments)]
async fn global_search(
    state: &Arc<AppState>,
    user_id: i64,
    show_hidden: bool,
    spec: IndexSearchSpec,
    limit: i64,
    cursor: Option<SearchCursor>,
    filters: crate::db::IndexSearchFilters,
    fallback_reason: Option<String>,
    scope_index_state: Option<String>,
    kind: Option<String>,
    multi_term: bool,
    include_remote: bool,
) -> Result<Json<Value>, AppError> {
    let all_roots = state
        .db
        .list_roots(user_id)
        .await
        .map_err(AppError::internal)?;
    let roots: Vec<Root> = all_roots
        .iter()
        .filter(|root| {
            !all_roots.iter().any(|other| {
                other.id != root.id
                    && other.real_path.len() < root.real_path.len()
                    && crate::platform::path_within(
                        std::path::Path::new(&root.real_path),
                        std::path::Path::new(&other.real_path),
                    )
            })
        })
        .cloned()
        .collect();
    let local_roots: Vec<Root> = roots
        .iter()
        .filter(|root| !root.is_remote())
        .cloned()
        .collect();
    let remote_roots: Vec<Root> = roots
        .iter()
        .filter(|root| root.is_remote())
        .cloned()
        .collect();
    let first_page = cursor.is_none();
    let local_cursor = cursor.as_ref().and_then(|cursor| cursor.local);
    let local_active = first_page || local_cursor.is_some();
    let peer_cursors = cursor
        .as_ref()
        .map(|cursor| cursor.peers.clone())
        .unwrap_or_default();
    let ranges: Vec<(String, String)> = local_roots
        .iter()
        .flat_map(|root| root_path_bounds(&root.real_path))
        .collect();
    let (entries, local_next) = if local_active {
        let (entries, next) = state
            .db
            .search_entries_all(
                spec.clone(),
                ranges,
                show_hidden,
                limit,
                local_cursor,
                filters.clone(),
            )
            .await
            .map_err(AppError::internal)?;
        (filter_missing_entries(state, entries).await, next)
    } else {
        (Vec::new(), None)
    };
    let mut merged = search_results_json(state, entries, &roots).await?;

    let mut outcomes: Vec<RemoteSearchOutcome> = Vec::new();
    if include_remote && !remote_roots.is_empty() {
        let remote_roots: Vec<Root> = if first_page {
            remote_roots
        } else {
            remote_roots
                .into_iter()
                .filter(|root| peer_cursors.contains_key(&root.id))
                .collect()
        };
        let timeout_ms = state
            .settings()
            .settings
            .federation
            .search_interactive_timeout_ms;
        let checks = remote_roots.into_iter().map(|root| {
            let state = Arc::clone(state);
            let query = spec.full_query.clone();
            let kind = kind.clone();
            let filters = filters.clone();
            let peer_cursor = peer_cursors.get(&root.id).cloned();
            async move {
                search_remote_root(
                    &state,
                    user_id,
                    root,
                    &query,
                    limit as usize,
                    peer_cursor,
                    kind,
                    filters,
                    timeout_ms,
                    multi_term,
                )
                .await
            }
        });
        outcomes = futures_util::future::join_all(checks).await;
    }

    for outcome in &outcomes {
        merged.extend(outcome.entries.iter().cloned());
    }
    fill_missing_ranks(&mut merged, &spec.full_query);
    let mut seen = std::collections::HashSet::new();
    merged.retain(|entry| {
        let root_id = entry.get("root_id").and_then(Value::as_i64).unwrap_or(0);
        let path = entry.get("path").and_then(Value::as_str).unwrap_or("");
        seen.insert((root_id, path.to_owned()))
    });
    merged.sort_by(|left, right| {
        let rank = |value: &Value| value.get("rank").and_then(Value::as_u64).unwrap_or(3);
        let modified = |value: &Value| value.get("modified").and_then(Value::as_i64).unwrap_or(0);
        rank(left)
            .cmp(&rank(right))
            .then_with(|| modified(right).cmp(&modified(left)))
            .then_with(|| {
                let root =
                    |value: &Value| value.get("root_id").and_then(Value::as_i64).unwrap_or(0);
                root(left).cmp(&root(right))
            })
            .then_with(|| {
                let path = |value: &Value| {
                    value
                        .get("path")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned()
                };
                path(left).cmp(&path(right))
            })
    });

    let mut sources: Vec<Value> = local_roots
        .iter()
        .map(|root| {
            json!({
                "root_id": root.id,
                "kind": root.kind,
                "status": "ok",
            })
        })
        .collect();
    for outcome in &outcomes {
        sources.push(json!({
            "root_id": outcome.root_id,
            "kind": "remote",
            "alias": outcome.alias,
            "status": outcome.status,
            "index_state": outcome.index_state,
            "degraded_query": outcome.degraded_query,
        }));
    }

    let peers: std::collections::BTreeMap<i64, String> = outcomes
        .iter()
        .filter_map(|outcome| {
            outcome
                .next_cursor
                .clone()
                .map(|cursor| (outcome.root_id, cursor))
        })
        .collect();
    let next_cursor = (local_next.is_some() || !peers.is_empty())
        .then(|| encode_search_cursor(&all_cursor(local_next, peers)));
    Ok(Json(json!({
        "entries": merged,
        "next_cursor": next_cursor,
        "scope": "all",
        "scope_index_state": scope_index_state,
        "fallback": fallback_reason.is_some(),
        "fallback_reason": fallback_reason,
        "sources": sources,
    })))
}

pub async fn search_all(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<SearchAllQuery>,
) -> Result<Json<Value>, AppError> {
    let current = auth::current_user(&state, &headers).await?;
    let preferences = state
        .db
        .get_user_preferences(current.user.id)
        .await
        .map_err(AppError::internal)?;
    let query_text = query.q.trim();
    let spec = parse_search_spec(query_text)?;
    if let (Some(min), Some(max)) = (query.min_size, query.max_size)
        && min > max
    {
        return Err(AppError::bad_request("min_size must not exceed max_size"));
    }
    let filters = search_filters(&query);
    let limit = query.limit.unwrap_or(100).clamp(1, 200);
    let include_remote = query.include_remote.unwrap_or(1) != 0;
    let kind = query.kind.clone();
    let multi_term = spec.full_query.split_whitespace().count() > 1;
    let started = std::time::Instant::now();
    let decoded_cursor = query
        .cursor
        .as_deref()
        .filter(|value| !value.is_empty())
        .map(decode_search_cursor)
        .transpose()?;
    let fallback_allowed = query.fallback.as_deref() != Some("none");

    // A cursor is authoritative; scope params are ignored on later pages.
    let requested_scope = decoded_cursor
        .as_ref()
        .map(|cursor| cursor.scope.clone())
        .or_else(|| {
            query.scope_root.map(|root_id| CursorScope::CurrentLocal {
                root_id,
                path: query.scope_path.clone().unwrap_or_default(),
            })
        });

    let current_request = match requested_scope {
        Some(CursorScope::CurrentLocal { root_id, path })
        | Some(CursorScope::CurrentRemote { root_id, path }) => Some((root_id, path)),
        _ => None,
    };
    if let Some((root_id, path)) = current_request {
        let root = load_root(&state, current.user.id, root_id).await?;
        if root.is_remote() {
            let Some(mount) = state
                .db
                .federation_mount_by_root(root.id, current.user.id)
                .await
                .map_err(AppError::internal)?
            else {
                return Err(AppError::NotFound);
            };
            let fallback = |reason: &str, index_state: Option<&str>| {
                global_search(
                    &state,
                    current.user.id,
                    preferences.show_hidden,
                    spec.clone(),
                    limit,
                    None,
                    filters.clone(),
                    Some(reason.to_owned()),
                    index_state.map(str::to_owned),
                    kind.clone(),
                    multi_term,
                    include_remote,
                )
            };
            if !mount_has_capability(&mount, "search") {
                if fallback_allowed && decoded_cursor.is_none() {
                    return fallback("scope_unsupported", None).await;
                }
                return Ok(Json(json!({
                    "entries": [],
                    "next_cursor": null,
                    "scope": "current",
                    "scope_index_state": "unsupported",
                    "fallback": false,
                    "fallback_reason": null,
                    "sources": [{
                        "root_id": root.id,
                        "kind": "remote",
                        "alias": root.alias,
                        "status": "unsupported",
                    }],
                })));
            }
            if mount.last_error_code.is_some() {
                if fallback_allowed && decoded_cursor.is_none() {
                    return fallback("offline", None).await;
                }
                return Ok(Json(json!({
                    "entries": [],
                    "next_cursor": null,
                    "scope": "current",
                    "scope_index_state": "offline",
                    "fallback": false,
                    "fallback_reason": null,
                    "sources": [{
                        "root_id": root.id,
                        "kind": "remote",
                        "alias": root.alias,
                        "status": "offline",
                        "error_code": mount.last_error_code,
                    }],
                })));
            }
            if !mount_has_capability(&mount, "search-path") {
                crate::federation::mounts::refresh_capabilities_now(&state, &mount);
                if fallback_allowed && decoded_cursor.is_none() {
                    return fallback("scope_unsupported", None).await;
                }
                return Ok(Json(json!({
                    "entries": [],
                    "next_cursor": null,
                    "scope": "current",
                    "scope_index_state": "unsupported",
                    "fallback": false,
                    "fallback_reason": null,
                    "sources": [{
                        "root_id": root.id,
                        "kind": "remote",
                        "alias": root.alias,
                        "status": "unsupported",
                    }],
                })));
            }

            let timeout_ms = state
                .settings()
                .settings
                .federation
                .search_interactive_timeout_ms;
            let request = crate::federation::client::PeerSearch {
                query: query_text,
                limit: limit as usize,
                cursor: decoded_cursor
                    .as_ref()
                    .and_then(|cursor| cursor.remote.as_deref()),
                path: Some(path.as_str()),
                kind: query.kind.as_deref(),
                min_size: query.min_size,
                max_size: query.max_size,
                modified_after: query.modified_after,
                modified_before: query.modified_before,
                is_dir: filters.is_dir,
            };
            let outcome = tokio::time::timeout(
                Duration::from_millis(timeout_ms),
                crate::federation::proxy::search(&state, current.user.id, &root, request, ""),
            )
            .await;
            let Json(value) = match outcome {
                Err(_) => {
                    if fallback_allowed && decoded_cursor.is_none() {
                        return fallback("timeout", None).await;
                    }
                    return Ok(Json(json!({
                        "entries": [],
                        "next_cursor": null,
                        "scope": "current",
                        "scope_index_state": "timeout",
                        "fallback": false,
                        "fallback_reason": null,
                        "sources": [{
                            "root_id": root.id,
                            "kind": "remote",
                            "alias": root.alias,
                            "status": "timeout",
                        }],
                    })));
                }
                Ok(Err(error)) => {
                    let status = if matches!(error, AppError::TooManyRequests) {
                        "rate_limited"
                    } else {
                        "error"
                    };
                    if fallback_allowed && decoded_cursor.is_none() {
                        return fallback("error", None).await;
                    }
                    return Ok(Json(json!({
                        "entries": [],
                        "next_cursor": null,
                        "scope": "current",
                        "scope_index_state": status,
                        "fallback": false,
                        "fallback_reason": null,
                        "sources": [{
                            "root_id": root.id,
                            "kind": "remote",
                            "alias": root.alias,
                            "status": status,
                        }],
                    })));
                }
                Ok(Ok(value)) => value,
            };
            if value
                .get("scope_unsupported")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
                crate::federation::mounts::refresh_capabilities_now(&state, &mount);
                if fallback_allowed && decoded_cursor.is_none() {
                    return fallback("scope_unsupported", None).await;
                }
            }
            let index_state = value
                .get("index_state")
                .and_then(Value::as_str)
                .unwrap_or("ready");
            let indexed = value
                .get("indexed")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let fallback_reason = match index_state {
                "indexing" => Some("indexing"),
                "missing" => Some("not_indexed"),
                "error" => Some("index_error"),
                _ if !indexed => Some("not_indexed"),
                _ => None,
            };
            if let Some(reason) = fallback_reason
                && fallback_allowed
                && decoded_cursor.is_none()
            {
                return fallback(reason, Some(index_state)).await;
            }
            let scope_prefix = if path.is_empty() {
                String::new()
            } else {
                format!("{path}/")
            };
            let mut entries: Vec<Value> = value
                .get("entries")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter(|item| {
                    let result_path = item.get("path").and_then(Value::as_str).unwrap_or("");
                    path.is_empty() || result_path == path || result_path.starts_with(&scope_prefix)
                })
                .cloned()
                .collect();
            fill_missing_ranks(&mut entries, &spec.full_query);
            if entries.is_empty() && decoded_cursor.is_none() && fallback_allowed {
                return fallback("empty", Some(index_state)).await;
            }
            let next_cursor = value
                .get("next_cursor")
                .and_then(Value::as_str)
                .filter(|cursor| !cursor.is_empty())
                .map(|cursor| {
                    encode_search_cursor(&current_remote_cursor(
                        root.id,
                        path.clone(),
                        cursor.to_owned(),
                    ))
                });
            return Ok(Json(json!({
                "entries": entries,
                "next_cursor": next_cursor,
                "scope": "current",
                "scope_index_state": index_state,
                "fallback": false,
                "fallback_reason": null,
                "sources": [{
                    "root_id": root.id,
                    "kind": "remote",
                    "alias": root.alias,
                    "status": if indexed { "ok" } else { "not_indexed" },
                    "index_state": index_state,
                    "degraded_query": value.get("degraded_query").cloned().unwrap_or(json!(false)),
                }],
            })));
        }
        if matches!(
            decoded_cursor.as_ref().map(|cursor| &cursor.scope),
            Some(CursorScope::CurrentRemote { .. })
        ) {
            return Err(AppError::bad_request("cursor does not match search scope"));
        }
        let resolved = authz::resolve(&state, current.user.id, root.id, &path, false).await?;
        let absolute = resolved.absolute.to_string_lossy().to_string();
        let (index_state, _partial) = local_scope_index_state(&state, &absolute).await?;
        let fallback_reason = match index_state {
            "indexing" => Some("indexing"),
            "missing" => Some("not_indexed"),
            "error" => Some("index_error"),
            _ => None,
        };
        if let Some(reason) = fallback_reason {
            if fallback_allowed && decoded_cursor.is_none() {
                return global_search(
                    &state,
                    current.user.id,
                    preferences.show_hidden,
                    spec,
                    limit,
                    None,
                    filters,
                    Some(reason.to_owned()),
                    Some(index_state.to_owned()),
                    kind.clone(),
                    multi_term,
                    include_remote,
                )
                .await;
            }
            return Ok(Json(json!({
                "entries": [],
                "next_cursor": null,
                "scope": "current",
                "scope_index_state": index_state,
                "fallback": false,
                "fallback_reason": null,
                "sources": [{
                    "root_id": root.id,
                    "kind": root.kind,
                    "status": if index_state == "missing" { "not_indexed" } else { "ok" },
                    "index_state": index_state,
                }],
            })));
        }

        let ranges = root_path_bounds(&absolute);
        let (entries, next_cursor) = state
            .db
            .search_entries_all(
                spec.clone(),
                ranges,
                preferences.show_hidden,
                limit,
                decoded_cursor.as_ref().and_then(|cursor| cursor.local),
                filters.clone(),
            )
            .await
            .map_err(AppError::internal)?;
        let entries = filter_missing_entries(&state, entries).await;
        if entries.is_empty() && decoded_cursor.is_none() && fallback_allowed {
            return global_search(
                &state,
                current.user.id,
                preferences.show_hidden,
                spec,
                limit,
                None,
                filters,
                Some("empty".to_owned()),
                Some(index_state.to_owned()),
                kind.clone(),
                multi_term,
                include_remote,
            )
            .await;
        }
        if started.elapsed().as_millis() >= 500 {
            tracing::warn!(
                root_id = root.id,
                path = %path,
                query_len = query_text.chars().count(),
                duration_ms = started.elapsed().as_millis() as u64,
                "slow scoped search"
            );
        }
        let results = search_results_json(&state, entries, std::slice::from_ref(&root)).await?;
        return Ok(Json(json!({
            "entries": results,
            "next_cursor": next_cursor.map(|cursor| encode_search_cursor(&current_local_cursor(
                root.id,
                path.clone(),
                cursor,
            ))),
            "scope": "current",
            "scope_index_state": index_state,
            "fallback": false,
            "fallback_reason": null,
            "sources": [{
                "root_id": root.id,
                "kind": root.kind,
                "status": "ok",
                "index_state": index_state,
            }],
        })));
    }

    if started.elapsed().as_millis() >= 500 {
        tracing::warn!(
            query_len = query_text.chars().count(),
            duration_ms = started.elapsed().as_millis() as u64,
            "slow unified search"
        );
    }
    global_search(
        &state,
        current.user.id,
        preferences.show_hidden,
        spec,
        limit,
        decoded_cursor,
        filters,
        None,
        None,
        kind,
        multi_term,
        include_remote,
    )
    .await
}

async fn load_root(state: &Arc<AppState>, user_id: i64, root_id: i64) -> Result<Root, AppError> {
    state
        .db
        .find_root(root_id, user_id)
        .await
        .map_err(AppError::internal)?
        .ok_or(AppError::NotFound)
}

pub async fn index_metrics(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<Value>, AppError> {
    let _current = crate::auth::current_user(&state, &headers).await?;
    let quick = state.db.scan_state("quick").await.ok().flatten();
    let full = state.db.scan_state("full").await.ok().flatten();
    let full_pending = state.db.frontier_len("full").await.unwrap_or(0);
    let jobs = state.jobs.summary();
    Ok(Json(serde_json::json!({
        "gate_pending": state.gate.pending_len(),
        "gate_oldest_ms": state.gate.oldest_pending_age().map(|age| age.as_millis()),
        "quick": quick.map(|state| serde_json::json!({
            "cursor": state.cursor,
            "pass_id": state.pass_id,
            "pass_started_at": state.pass_started_at,
            "last_progress_at": state.last_progress_at,
        })),
        "full": full.map(|state| serde_json::json!({
            "pass_id": state.pass_id,
            "pass_started_at": state.pass_started_at,
            "last_progress_at": state.last_progress_at,
        })),
        "full_frontier": full_pending,
        "jobs": jobs,
    })))
}

#[cfg(test)]
mod tests {
    use super::{
        CursorScope, IndexCursor, all_cursor, current_local_cursor, current_remote_cursor,
        decode_search_cursor, encode_search_cursor, parse_search_spec,
    };

    #[test]
    fn parses_multi_term_and_short_cjk_queries() {
        let spec = parse_search_spec("report 2024").unwrap();
        assert_eq!(spec.fts_query.as_deref(), Some("\"report\" AND \"2024\""));
        assert!(spec.bigram_anchor.is_none());

        let spec = parse_search_spec("报告 2024").unwrap();
        assert_eq!(spec.fts_query.as_deref(), Some("\"2024\""));
        assert_eq!(spec.bigram_anchor.as_deref(), Some("报告"));
        assert!(spec.extra_bigrams.is_empty());

        let spec = parse_search_spec("报告 总结").unwrap();
        assert!(spec.fts_query.is_none());
        assert_eq!(spec.bigram_anchor.as_deref(), Some("报告"));
        assert_eq!(spec.extra_bigrams, vec!["总结"]);
    }

    #[test]
    fn rejects_short_or_too_many_terms() {
        assert!(parse_search_spec("a report").is_err());
        assert!(parse_search_spec("ab").is_err());
        assert!(parse_search_spec("one two three four five six seven eight nine").is_err());
    }

    #[test]
    fn cursor_roundtrips() {
        let inner = IndexCursor {
            rank: 2,
            mtime: 1_765_000_000,
            id: 42,
        };
        let cursor = current_local_cursor(3, "文档".to_owned(), inner);
        let encoded = encode_search_cursor(&cursor);
        let decoded = decode_search_cursor(&encoded).unwrap();
        assert_eq!(decoded.local.unwrap().rank, inner.rank);
        assert_eq!(decoded.local.unwrap().mtime, inner.mtime);
        assert_eq!(decoded.local.unwrap().id, inner.id);
        match decoded.scope {
            CursorScope::CurrentLocal { root_id, path } => {
                assert_eq!(root_id, 3);
                assert_eq!(path, "文档");
            }
            _ => panic!("expected current local scope"),
        }

        let remote = current_remote_cursor(7, String::new(), "peer-cursor".to_owned());
        let decoded = decode_search_cursor(&encode_search_cursor(&remote)).unwrap();
        assert_eq!(decoded.remote.as_deref(), Some("peer-cursor"));

        let all = all_cursor(
            Some(inner),
            std::collections::BTreeMap::from([(9, "next".to_owned())]),
        );
        let decoded = decode_search_cursor(&encode_search_cursor(&all)).unwrap();
        assert!(matches!(decoded.scope, CursorScope::All));
        assert_eq!(decoded.peers.get(&9).map(String::as_str), Some("next"));
        assert!(decode_search_cursor("not-a-cursor").is_err());
    }
}
