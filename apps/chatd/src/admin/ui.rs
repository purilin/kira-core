//! Static management console assets, served only on the loopback admin listener.

use super::AdminState;
use axum::{
    Router,
    http::header,
    response::{IntoResponse, Redirect},
    routing::get,
};

pub(super) fn router() -> Router<AdminState> {
    Router::new()
        .route("/", get(|| async { Redirect::temporary("/admin/") }))
        .route("/admin", get(|| async { Redirect::temporary("/admin/") }))
        .route(
            "/admin/",
            get(|| async { asset("text/html; charset=utf-8", include_str!("ui/index.html")) }),
        )
        .route(
            "/admin/console.css",
            get(|| async { asset("text/css; charset=utf-8", include_str!("ui/console.css")) }),
        )
        .route(
            "/admin/memory.js",
            get(|| async {
                asset(
                    "text/javascript; charset=utf-8",
                    include_str!("ui/memory.js"),
                )
            }),
        )
        .route(
            "/admin/operations.js",
            get(|| async {
                asset(
                    "text/javascript; charset=utf-8",
                    include_str!("ui/operations.js"),
                )
            }),
        )
        .route(
            "/admin/console.js",
            get(|| async {
                asset(
                    "text/javascript; charset=utf-8",
                    include_str!("ui/console.js"),
                )
            }),
        )
}

fn asset(content_type: &'static str, body: &'static str) -> impl IntoResponse {
    (
        [
            (header::CONTENT_TYPE, content_type),
            (header::CACHE_CONTROL, "no-store"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (header::REFERRER_POLICY, "no-referrer"),
            (
                header::CONTENT_SECURITY_POLICY,
                "default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; img-src 'self' data:; base-uri 'none'; frame-ancestors 'none'; form-action 'none'",
            ),
        ],
        body,
    )
}
