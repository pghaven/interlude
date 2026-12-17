pub mod assets;
pub mod auth_routes;
pub mod extract;
pub mod handlers;
pub mod session;
pub mod state;

use axum::{
    http::StatusCode,
    routing::{delete, get, post, put},
    Router,
};

use state::AppState;

async fn health_check() -> StatusCode {
    StatusCode::OK
}

/// Parse the INTERLUDE_API_KEY env var. Absent -> None (only a signed-in session
/// gets in). Present but blank/whitespace-only -> Err, to fail startup loudly
/// instead of silently turning the key off.
pub fn parse_api_key(raw: Option<std::ffi::OsString>) -> anyhow::Result<Option<String>> {
    match raw {
        None => Ok(None),
        Some(v) => {
            let s = v.to_string_lossy().to_string();
            if s.trim().is_empty() {
                anyhow::bail!(
                    "INTERLUDE_API_KEY is set but empty: unset it so only a signed-in session gets in, or provide a real key"
                );
            }
            Ok(Some(s))
        }
    }
}

/// Parse the INTERLUDE_SECRET_KEY env var. Unlike the API key it is required:
/// absent or blank fails startup, because sessions cannot be sealed without it.
pub fn parse_secret_key(
    raw: Option<std::ffi::OsString>,
) -> anyhow::Result<crate::common::secret::SecretKey> {
    const HELP: &str =
        "INTERLUDE_SECRET_KEY must be set: generate one with openssl rand -base64 32";
    match raw {
        Some(v) if !v.to_string_lossy().trim().is_empty() => {
            crate::common::secret::SecretKey::from_env_value(&v.to_string_lossy())
                .map_err(|e| anyhow::anyhow!("{HELP} ({e})"))
        }
        _ => anyhow::bail!(HELP),
    }
}

/// The Content-Security-Policy on every response (#34): script only from Interlude's
/// own files (the pages carry no inline handlers or scripts), images also from any
/// http(s) site (podcast artwork comes from feeds and the directory), inline styles
/// allowed, no framing, plugins or base-URL changes.
const CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data: https: http:; connect-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'self'";

async fn set_csp(mut resp: axum::response::Response) -> axum::response::Response {
    resp.headers_mut().insert(
        axum::http::header::CONTENT_SECURITY_POLICY,
        axum::http::HeaderValue::from_static(CSP),
    );
    resp
}

/// Create the Axum router with interlude podcast routes.
/// Every `/api/*` handler takes a `session::CurrentUser` (or `AdminUser`), so it needs a
/// session cookie or the API key. No CORS layer: the UI is same-origin only.
pub fn create_router(state: AppState) -> Router {
    let api_router: Router<AppState> = Router::new()
        .route("/api/me", get(auth_routes::me))
        .route("/api/podcasts", get(handlers::list_podcasts))
        .route("/api/podcasts", post(handlers::add_podcast))
        .route("/api/podcasts/:id", put(handlers::update_podcast))
        .route("/api/podcasts/:id", delete(handlers::delete_podcast))
        .route("/api/podcasts/reorder", post(handlers::reorder_podcasts))
        .route(
            "/api/podcast-mixer/config",
            get(handlers::get_podcast_mixer_config),
        )
        .route(
            "/api/podcast-mixer/config",
            put(handlers::update_podcast_mixer_config),
        )
        .route("/api/podcast-mixer/run", post(handlers::run_podcast_mixer))
        .route(
            "/api/podcast-mixer/preview",
            get(handlers::preview_podcast_mixer),
        )
        .route(
            "/api/podcast-mixer/mark-played",
            post(handlers::mark_podcast_played),
        )
        .route(
            "/api/podcast-mixer/status",
            get(handlers::podcast_mixer_status),
        )
        .route(
            "/api/podcast-mixer/tracks",
            get(handlers::podcast_mixer_tracks),
        )
        .route(
            "/api/navidrome/albums/search",
            get(handlers::search_navidrome_albums),
        )
        .route(
            "/api/navidrome/playlists",
            get(handlers::list_navidrome_playlists),
        )
        .route("/api/podcast-search", get(handlers::search_podcasts))
        .route("/api/podcast-trending", get(handlers::trending_podcasts))
        .route(
            "/api/podcast-feeds",
            get(handlers::list_podcast_feeds).post(handlers::add_podcast_feed),
        )
        .route(
            "/api/podcast-feeds/events",
            get(handlers::podcast_feeds_events),
        )
        .route(
            "/api/podcast-feeds/:id",
            delete(handlers::remove_podcast_feed).patch(handlers::update_podcast_feed),
        )
        .route(
            "/api/podcast-feeds/:id/episodes",
            get(handlers::list_feed_episodes),
        )
        .route("/api/episode-hides", get(handlers::list_episode_hides))
        .route(
            "/api/episode-hides/:song_id",
            put(handlers::hide_episode).delete(handlers::unhide_episode),
        )
        .route(
            "/api/podcast-episodes/:id",
            delete(handlers::delete_podcast_episode),
        )
        .route(
            "/api/podcast-episodes/:id/cancel-delete",
            post(handlers::cancel_podcast_episode_delete),
        )
        .route(
            "/api/podcast-mixes",
            get(handlers::list_mixes).post(handlers::create_mix),
        )
        .route(
            "/api/podcast-mixes/:id",
            get(handlers::get_mix)
                .put(handlers::update_mix)
                .delete(handlers::delete_mix),
        )
        .route(
            "/api/podcast-mixes/:id/default",
            put(handlers::set_default_mix),
        )
        .route(
            "/api/podcast-mixes/:id/subscriptions",
            get(handlers::list_mix_subscriptions).post(handlers::add_mix_subscription),
        )
        .route(
            "/api/podcast-mixes/:id/subscriptions/reorder",
            post(handlers::reorder_mix_subscriptions),
        )
        .route(
            "/api/podcast-mixes/:id/subscriptions/:sub_id",
            delete(handlers::remove_mix_subscription).put(handlers::update_mix_subscription),
        )
        .route(
            "/api/podcast-mixes/:id/tracks",
            get(handlers::get_mix_tracks),
        )
        .route("/api/podcast-mixes/:id/run", post(handlers::run_mix))
        .route("/api/podcast-mixes/:id/preview", get(handlers::preview_mix))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            session::end_refused_sessions,
        ));

    Router::new()
        .route("/", get(assets::serve_index))
        .route("/login", get(assets::serve_login))
        .route("/style.css", get(assets::serve_style))
        .route("/app.js", get(assets::serve_app_js))
        .route("/theme.js", get(assets::serve_theme_js))
        .route("/login.js", get(assets::serve_login_js))
        .route(
            "/podcast-downloads.js",
            get(assets::serve_podcast_downloads_js),
        )
        .route("/icon.svg", get(assets::serve_icon))
        .route("/favicon.svg", get(assets::serve_favicon))
        .route("/health", get(health_check))
        .route("/auth/login", post(auth_routes::login))
        .route("/auth/logout", post(auth_routes::logout))
        .merge(api_router)
        .with_state(state)
        // Outermost, so every response carries it, errors included (#34).
        .layer(axum::middleware::map_response(set_csp))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #34: the layer that ends a refused person's sessions wraps `api_router`
    /// only; an `/api/` route added after it would escape it.
    #[test]
    fn every_api_route_is_inside_the_refusal_layer() {
        let src = include_str!("mod.rs");
        let body = src.split("pub fn create_router").nth(1).unwrap();
        let body = &body[..body.find("#[cfg(test)]").unwrap()];
        let layer = body.find("session::end_refused_sessions").unwrap();
        assert!(
            !body[layer..].contains("\"/api/"),
            "an /api/ route sits outside the end_refused_sessions layer"
        );
    }

    /// Violations of the username logging rule in `code`: every `tracing::` call (up
    /// to its `);`) that mentions `username` prints it as an inline `{username:?}` and
    /// never passes `.username` as an argument, so the escaped placeholder is the
    /// username's own (#34, tightened in #42).
    fn username_log_violations(code: &str) -> Vec<String> {
        let mut bad = Vec::new();
        for (i, _) in code.match_indices("tracing::") {
            let call = &code[i..i + code[i..].find(");").unwrap()];
            // The name may appear only escaped and inline: nothing named `username`
            // is left once every `{username:?}` is taken out (#42).
            if call.contains("username") && call.replace("{username:?}", "").contains("username") {
                bad.push(call.to_string());
            }
        }
        bad
    }

    /// Handler arguments that use axum's own `Json`/`Query`, whose rejections are plain
    /// text the page cannot read (#42).
    fn bare_extractor_sites(code: &str) -> Vec<String> {
        code.lines()
            .filter(|l| {
                [
                    "): Json<",
                    "): Query<",
                    "): axum::Json<",
                    "): axum::extract::Query<",
                ]
                .iter()
                .any(|bare| l.contains(bare))
            })
            .map(|l| l.trim().to_string())
            .collect()
    }

    /// #42: a malformed body or query string answers JSON, like any other bad input.
    #[test]
    fn handlers_use_the_json_rejecting_extractors() {
        assert_eq!(bare_extractor_sites("    Json(req): Json<X>,").len(), 1);
        assert_eq!(bare_extractor_sites("    Query(p): Query<X>,").len(), 1);
        assert!(bare_extractor_sites("    JsonBody(req): JsonBody<X>,").is_empty());
        // The fully qualified spellings, the style handlers.rs uses for `Path`.
        assert_eq!(
            bare_extractor_sites("    axum::extract::Query(p): axum::extract::Query<X>,").len(),
            1
        );
        assert_eq!(
            bare_extractor_sites("    axum::Json(b): axum::Json<X>,").len(),
            1
        );
        for (name, src) in [
            ("auth_routes.rs", include_str!("auth_routes.rs")),
            ("handlers.rs", include_str!("handlers.rs")),
            ("mod.rs", include_str!("mod.rs")),
            ("session.rs", include_str!("session.rs")),
            ("state.rs", include_str!("state.rs")),
        ] {
            let code = src.split("#[cfg(test)]").next().unwrap();
            assert!(
                bare_extractor_sites(code).is_empty(),
                "{name}: {:?}",
                bare_extractor_sites(code)
            );
        }
    }

    /// `let` bindings that hold a username under another name (#42).
    fn username_binding_violations(code: &str) -> Vec<String> {
        let mut bad = Vec::new();
        for (i, _) in code.match_indices("let ") {
            // The binding and the rest of its line: enough for `let x = &u.username;`.
            let end = code[i..].find([';', '\n']).unwrap_or(code.len() - i);
            let stmt = &code[i..i + end];
            let Some((name, init)) = stmt[4..].split_once('=') else {
                continue;
            };
            let name = name.trim().trim_start_matches("mut ").trim();
            // A pattern such as `Some(username)` still binds the name `username`.
            if init.contains(".username") && !name.contains("username") {
                bad.push(stmt.to_string());
            }
        }
        bad
    }

    /// #34: a log line naming a person prints the name escaped (`{:?}`), so a
    /// username holding a newline cannot forge a log line. Every module in `src/web/`.
    #[test]
    fn handler_logs_escape_usernames() {
        assert_eq!(
            username_log_violations(r#"tracing::warn!("{} by {:?}", id, user.username);"#).len(),
            1
        );
        assert_eq!(
            username_log_violations(r#"tracing::info!("{}", username);"#).len(),
            1
        );
        assert!(username_log_violations(r#"tracing::info!("{username:?} signed in");"#).is_empty());
        // #42: a second, positional copy beside the escaped one.
        assert_eq!(
            username_log_violations(r#"tracing::info!("{username:?} and {}", username);"#).len(),
            1
        );
        // #42: a username kept under another name would slip past the log check.
        assert_eq!(
            username_binding_violations("let name = &user.username;\n").len(),
            1
        );
        assert!(username_binding_violations("let username = &user.username;\n").is_empty());
        assert!(
            username_binding_violations("let Some(username) = f(&u.username) else {};").is_empty()
        );
        for (name, src) in [
            ("assets.rs", include_str!("assets.rs")),
            ("auth_routes.rs", include_str!("auth_routes.rs")),
            ("handlers.rs", include_str!("handlers.rs")),
            ("mod.rs", include_str!("mod.rs")),
            ("session.rs", include_str!("session.rs")),
            ("state.rs", include_str!("state.rs")),
        ] {
            let code = src.split("#[cfg(test)]").next().unwrap();
            assert!(
                username_log_violations(code).is_empty(),
                "{name}: {:?}",
                username_log_violations(code)
            );
            assert!(
                username_binding_violations(code).is_empty(),
                "{name}: {:?}",
                username_binding_violations(code)
            );
        }
    }

    /// #34: every response carries the Content-Security-Policy: pages, assets,
    /// open routes and an API refusal alike.
    #[tokio::test]
    async fn every_response_carries_the_csp() {
        use tower::ServiceExt;
        const WANT: &str = "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data: https: http:; connect-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'self'";
        for (uri, status) in [
            ("/", 200),
            ("/login", 200),
            ("/app.js", 200),
            ("/login.js", 200),
            ("/health", 200),
            ("/api/me", 401),
            ("/no-such-path", 404),
        ] {
            let router = create_router(session::tests::test_state(None, true));
            let resp = router
                .oneshot(
                    axum::http::Request::builder()
                        .uri(uri)
                        .body(axum::body::Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(resp.status().as_u16(), status, "{uri}");
            assert_eq!(
                resp.headers()
                    .get("content-security-policy")
                    .and_then(|v| v.to_str().ok()),
                Some(WANT),
                "{uri}"
            );
        }
    }

    /// Every method and path under `/api` that `create_router` registers.
    /// A new `/api` route must be added here; `the_route_list_matches_the_router`
    /// fails until it is, and `every_api_route_needs_a_user` then proves it takes a
    /// `CurrentUser` (or `AdminUser`).
    const API_ROUTES: &[(&str, &str)] = &[
        ("GET", "/api/me"),
        ("GET", "/api/podcasts"),
        ("POST", "/api/podcasts"),
        ("PUT", "/api/podcasts/:id"),
        ("DELETE", "/api/podcasts/:id"),
        ("POST", "/api/podcasts/reorder"),
        ("GET", "/api/podcast-mixer/config"),
        ("PUT", "/api/podcast-mixer/config"),
        ("POST", "/api/podcast-mixer/run"),
        ("GET", "/api/podcast-mixer/preview"),
        ("POST", "/api/podcast-mixer/mark-played"),
        ("GET", "/api/podcast-mixer/status"),
        ("GET", "/api/podcast-mixer/tracks"),
        ("GET", "/api/navidrome/albums/search"),
        ("GET", "/api/navidrome/playlists"),
        ("GET", "/api/podcast-search"),
        ("GET", "/api/podcast-trending"),
        ("GET", "/api/podcast-feeds"),
        ("POST", "/api/podcast-feeds"),
        ("GET", "/api/podcast-feeds/events"),
        ("DELETE", "/api/podcast-feeds/:id"),
        ("PATCH", "/api/podcast-feeds/:id"),
        ("GET", "/api/podcast-feeds/:id/episodes"),
        ("GET", "/api/episode-hides"),
        ("PUT", "/api/episode-hides/:song_id"),
        ("DELETE", "/api/episode-hides/:song_id"),
        ("DELETE", "/api/podcast-episodes/:id"),
        ("POST", "/api/podcast-episodes/:id/cancel-delete"),
        ("GET", "/api/podcast-mixes"),
        ("POST", "/api/podcast-mixes"),
        ("GET", "/api/podcast-mixes/:id"),
        ("PUT", "/api/podcast-mixes/:id"),
        ("DELETE", "/api/podcast-mixes/:id"),
        ("PUT", "/api/podcast-mixes/:id/default"),
        ("GET", "/api/podcast-mixes/:id/subscriptions"),
        ("POST", "/api/podcast-mixes/:id/subscriptions"),
        ("POST", "/api/podcast-mixes/:id/subscriptions/reorder"),
        ("DELETE", "/api/podcast-mixes/:id/subscriptions/:sub_id"),
        ("PUT", "/api/podcast-mixes/:id/subscriptions/:sub_id"),
        ("GET", "/api/podcast-mixes/:id/tracks"),
        ("POST", "/api/podcast-mixes/:id/run"),
        ("GET", "/api/podcast-mixes/:id/preview"),
    ];

    /// The (method, path) pairs written in `create_router`'s source, so a route added
    /// there and not to `API_ROUTES` fails the test.
    fn routes_in_source() -> Vec<(String, String)> {
        let src = include_str!("mod.rs");
        let body = src
            .split("pub fn create_router")
            .nth(1)
            .unwrap()
            .split("#[cfg(test)]")
            .next()
            .unwrap();
        let mut found = Vec::new();
        for chunk in body.split(".route(").skip(1) {
            let path = chunk.split('"').nth(1).unwrap();
            if !path.starts_with("/api") {
                continue;
            }
            for method in ["get", "post", "put", "delete", "patch"] {
                if chunk.contains(&format!("{method}(handlers::"))
                    || chunk.contains(&format!("{method}(auth_routes::"))
                {
                    found.push((method.to_uppercase(), path.to_string()));
                }
            }
        }
        found.sort();
        found
    }

    #[test]
    fn the_route_list_matches_the_router() {
        let mut listed: Vec<(String, String)> = API_ROUTES
            .iter()
            .map(|(m, p)| (m.to_string(), p.to_string()))
            .collect();
        listed.sort();
        assert_eq!(routes_in_source(), listed);
    }

    #[tokio::test]
    async fn every_api_route_needs_a_user() {
        use axum::{body::Body, http::Request};
        use tower::ServiceExt;

        for (method, path) in API_ROUTES {
            let uri = path
                .replace(":sub_id", "2")
                .replace(":song_id", "s1")
                .replace(":id", "1");
            let router = create_router(session::tests::test_state(Some("k"), true));
            let req = Request::builder()
                .method(*method)
                .uri(&uri)
                .header("content-type", "application/json")
                .body(Body::from("{}"))
                .unwrap();
            let resp = router.oneshot(req).await.unwrap();
            assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "{method} {uri}");
        }
    }

    /// The web process has no Full Disk Access (only interlude-worker does, and
    /// `interlude` is re-signed on every deploy so it can never keep a grant).
    /// On macOS an NFS `unlink` from such a process hangs forever instead of
    /// failing, pinning a request and a blocking-pool thread (#128). Web code
    /// must record intent in Postgres and leave file I/O to the worker.
    #[test]
    fn web_handlers_do_no_filesystem_io() {
        let sources = [
            ("mod.rs", include_str!("mod.rs")),
            ("handlers.rs", include_str!("handlers.rs")),
            ("state.rs", include_str!("state.rs")),
            ("session.rs", include_str!("session.rs")),
            ("auth_routes.rs", include_str!("auth_routes.rs")),
            ("assets.rs", include_str!("assets.rs")),
        ];
        let banned = [
            "tokio::fs",
            "std::fs",
            "fs::remove",
            "fs::rename",
            "fs::copy",
            "fs::write",
            "File::create",
            "OpenOptions",
        ];
        for (name, src) in sources {
            let prod = src.split("#[cfg(test)]").next().unwrap();
            for (i, line) in prod.lines().enumerate() {
                if line.trim_start().starts_with("//") {
                    continue;
                }
                for b in banned {
                    assert!(
                        !line.contains(b),
                        "web/{name}:{}: `{b}` — web handlers must not touch the filesystem \
                         (the web process has no Full Disk Access and NFS calls hang, #128). \
                         Record the request in Postgres and let interlude-worker do the I/O.",
                        i + 1
                    );
                }
            }
        }
    }

    #[test]
    fn parse_api_key_absent_is_none() {
        assert!(parse_api_key(None).unwrap().is_none());
    }

    #[test]
    fn parse_api_key_present_is_some() {
        assert_eq!(
            parse_api_key(Some("abc".into())).unwrap(),
            Some("abc".to_string())
        );
    }

    #[test]
    fn parse_api_key_explicit_empty_errors() {
        assert!(parse_api_key(Some("".into())).is_err());
        assert!(parse_api_key(Some("   ".into())).is_err());
    }

    #[test]
    fn parse_secret_key_refuses_missing_and_blank() {
        for raw in [None, Some("  ".into())] {
            let err = parse_secret_key(raw).unwrap_err().to_string();
            assert!(err.contains("INTERLUDE_SECRET_KEY"), "{err}");
        }
    }

    #[test]
    fn parse_secret_key_accepts_a_good_key() {
        let raw = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";
        assert!(parse_secret_key(Some(raw.into())).is_ok());
    }
}
