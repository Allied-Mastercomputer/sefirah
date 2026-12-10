//! The web app's files: a path names a file under the assets folder, and every other path gets `index.html`, so
//! the app's own routes load it.

use crate::{text, App};
use axum::extract::State;
use axum::http::{header, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

pub(crate) async fn serve(State(app): State<Arc<App>>, uri: Uri) -> Response {
    let Some(assets) = &app.assets else {
        return text(
            StatusCode::NOT_FOUND,
            "This host serves the API only: no web build was found. Build the web app, then start the host with its dist folder.",
        );
    };
    let wanted = file_under(assets, uri.path()).filter(|p| p.is_file());
    let path = wanted.unwrap_or_else(|| assets.join("index.html"));
    match tokio::fs::read(&path).await {
        Ok(bytes) => ([(header::CONTENT_TYPE, content_type(&path))], bytes).into_response(),
        Err(_) => text(StatusCode::NOT_FOUND, "no such file, and the web build has no index.html"),
    }
}

/// The file `path` names under `root`; none for a path that leaves it.
fn file_under(root: &Path, path: &str) -> Option<PathBuf> {
    let relative = Path::new(path.trim_start_matches('/'));
    relative.components().all(|c| matches!(c, Component::Normal(_))).then(|| root.join(relative))
}

fn content_type(path: &Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()).unwrap_or_default() {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" | "map" => "application/json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "ico" => "image/x-icon",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        "txt" => "text/plain; charset=utf-8",
        "wasm" => "application/wasm",
        _ => "application/octet-stream",
    }
}
