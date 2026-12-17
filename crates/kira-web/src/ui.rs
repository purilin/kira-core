//! Static management console assets, served only on the loopback admin listener.

use super::AdminState;
use axum::{
    Router,
    http::header,
    response::{IntoResponse, Redirect},
    routing::get,
};

pub(super) fn router() -> Router<AdminState> {
    const CSS: &str = "text/css; charset=utf-8";
    const JS: &str = "text/javascript; charset=utf-8";
    let mut router = Router::new()
        .route("/", get(|| async { Redirect::temporary("/admin/") }))
        .route("/admin", get(|| async { Redirect::temporary("/admin/") }))
        .route(
            "/admin/",
            get(|| async { asset("text/html; charset=utf-8", include_str!("ui/index.html")) }),
        );
    for (path, mime, content) in [
        ("/admin/console.css", CSS, include_str!("ui/console.css")),
        ("/admin/design.css", CSS, include_str!("ui/design.css")),
        ("/admin/chat.css", CSS, include_str!("ui/chat.css")),
        (
            "/admin/credentials.js",
            JS,
            include_str!("ui/credentials.js"),
        ),
        ("/admin/console.js", JS, include_str!("ui/console.js")),
        (
            "/admin/settings-guide.js",
            JS,
            include_str!("ui/settings-guide.js"),
        ),
        ("/admin/settings.js", JS, include_str!("ui/settings.js")),
        ("/admin/themes.js", JS, include_str!("ui/themes.js")),
        (
            "/admin/preferences.css",
            CSS,
            include_str!("ui/preferences.css"),
        ),
        ("/admin/library.js", JS, include_str!("ui/library.js")),
        ("/admin/behavior.js", JS, include_str!("ui/behavior.js")),
        ("/admin/life.js", JS, include_str!("ui/life.js")),
        ("/admin/life.css", CSS, include_str!("ui/life.css")),
        ("/admin/clients.js", JS, include_str!("ui/clients.js")),
        (
            "/admin/adapter-config.js",
            JS,
            include_str!("ui/adapter-config.js"),
        ),
        (
            "/admin/adapter-config.css",
            CSS,
            include_str!("ui/adapter-config.css"),
        ),
        (
            "/admin/permissions.js",
            JS,
            include_str!("ui/permissions.js"),
        ),
        ("/admin/memory.js", JS, include_str!("ui/memory.js")),
        ("/admin/operations.js", JS, include_str!("ui/operations.js")),
        (
            "/admin/web-adapter.js",
            JS,
            include_str!("ui/web-adapter.js"),
        ),
        ("/admin/expression.js", JS, include_str!("ui/expression.js")),
        ("/admin/chat.js", JS, include_str!("ui/chat.js")),
        ("/admin/navigation.js", JS, include_str!("ui/navigation.js")),
    ] {
        router = router.route(path, get(move || async move { asset(mime, content) }));
    }
    router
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
                "default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; img-src 'self' data: blob:; media-src blob:; base-uri 'none'; frame-ancestors 'none'; form-action 'none'",
            ),
        ],
        body,
    )
}
