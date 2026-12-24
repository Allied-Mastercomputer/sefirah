//! `/api/docs`: the API's documentation as a page, drawn from `/api/openapi.json` by a viewer the program carries. The
//! page is read only, and its content policy lets it reach this server and nothing else, so it works with no network
//! and tells nobody that it was opened.

use crate::App;
use axum::extract::State;
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::{json, Value};
use std::sync::Arc;

/// Where the page finds its script.
pub(crate) const SCRIPT: &str = "/api/docs/viewer.js";

/// The page may load its script, styles and pictures from here and call only this server.
const POLICY: &str = "default-src 'none'; script-src 'self' 'unsafe-inline'; style-src 'self' 'unsafe-inline'; \
    img-src 'self' data: blob:; font-src 'self' data:; connect-src 'self'; base-uri 'none'; form-action 'none'; \
    frame-ancestors 'none'";

/// What the viewer shows: the document, with nothing that sends, asks or loads from elsewhere.
fn config(title: &str) -> Value {
    json!({
        "url": "/api/openapi.json",
        "metaData": { "title": title },
        "operationTitleSource": "path",
        "modelsSectionLabel": "Types",
        "withDefaultFonts": false,
        "telemetry": false,
        "agent": { "disabled": true },
        "mcp": { "disabled": true },
        "hideClientButton": true,
        "hideTestRequestButton": true,
        "showDeveloperTools": "never",
    })
}

pub(crate) async fn page(State(app): State<Arc<App>>) -> Response {
    let html = scalar_api_reference::scalar_html(&config(&app.title), Some(SCRIPT));
    let headers = [
        (header::CONTENT_TYPE, HeaderValue::from_static("text/html; charset=utf-8")),
        (header::CONTENT_SECURITY_POLICY, HeaderValue::from_static(POLICY)),
    ];
    (headers, html).into_response()
}

pub(crate) async fn script() -> Response {
    match scalar_api_reference::get_asset("scalar.js") {
        Some(bytes) => {
            let headers = [
                (header::CONTENT_TYPE, HeaderValue::from_static("text/javascript; charset=utf-8")),
                (header::CACHE_CONTROL, HeaderValue::from_static("private, max-age=86400")),
            ];
            (headers, bytes).into_response()
        }
        None => crate::text(StatusCode::NOT_FOUND, "the viewer is not in this build"),
    }
}
