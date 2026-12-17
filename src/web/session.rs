//! Who is asking (#20): every `/api/*` handler takes a `CurrentUser` (or an `AdminUser`),
//! so a request without a session cookie or the API key never reaches handler code.
//! This is the one place that decides; a sign-in proxy would plug in here.

use axum::{
    async_trait,
    extract::{FromRequestParts, Request, State},
    http::{header, request::Parts, HeaderMap, HeaderValue, Method},
    middleware::Next,
    response::Response,
};

use super::auth_routes::navidrome_auth_failed;
use super::state::AppState;
use crate::common::auth::{extract_bearer, keys_match};
use crate::common::error::{AppError, RefusedSession};
use crate::common::navidrome::{NavidromeClient, NavidromeCredential};
use crate::sessions::{lookup_session, SESSION_COOKIE};
use crate::users::set_admin;

/// The signed-in person, or the env account for an API-key request.
#[derive(Clone)]
pub struct CurrentUser {
    pub user_id: i32,
    pub username: String,
    pub is_admin: bool,
    pub can_see_podcasts: bool,
    /// Acts as this person in Navidrome: their stored token for a session, the env
    /// account's password for the API key.
    pub navidrome: NavidromeClient,
    /// True for the env account acting through `INTERLUDE_API_KEY`.
    pub via_api_key: bool,
}

/// A `CurrentUser` who is a Navidrome admin right now; anyone else gets 403. Taken by
/// every route that changes the shared library (feeds and episodes).
#[derive(Clone)]
pub struct AdminUser(pub CurrentUser);

/// The value of the cookie called `name`, looking through every `Cookie` header.
pub fn cookie_value<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(n, _)| *n == name)
        .map(|(_, value)| value)
}

/// True for a write (not GET, HEAD or OPTIONS) that a browser says came from another
/// site. The session cookie is `SameSite=Lax`, and Lax counts sibling hosts under one
/// domain (`*.example.org`) as the same site, so a plain form POST from one would carry the cookie.
/// `Sec-Fetch-Site` decides when sent (only `same-origin` passes); without it, an
/// `Origin` whose host[:port] differs from `Host` is refused. Neither header: allowed.
pub fn cross_site_write(method: &Method, headers: &HeaderMap) -> bool {
    if matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS) {
        return false;
    }
    let text = |name: header::HeaderName| headers.get(name).map(|v| v.to_str().unwrap_or(""));
    if let Some(site) = text(header::HeaderName::from_static("sec-fetch-site")) {
        return site != "same-origin";
    }
    let Some(origin) = text(header::ORIGIN) else {
        return false;
    };
    // "scheme://host[:port]"; anything else (such as "null") has no host to match.
    let origin_host = origin.split_once("://").map(|(_, rest)| rest);
    match (origin_host, text(header::HOST)) {
        (Some(o), Some(h)) => !o.eq_ignore_ascii_case(h),
        _ => true,
    }
}

#[async_trait]
impl FromRequestParts<AppState> for CurrentUser {
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, AppError> {
        if let Some(cookie) = cookie_value(&parts.headers, SESSION_COOKIE) {
            if let Some(session) = lookup_session(&state.pool, &state.secret, cookie).await? {
                if cross_site_write(&parts.method, &parts.headers) {
                    return Err(AppError::Forbidden(
                        "Cross-site request refused".to_string(),
                    ));
                }
                let navidrome = NavidromeClient::with_credential(
                    &state.config,
                    &session.username,
                    NavidromeCredential::Token {
                        token: session.token,
                        salt: session.salt,
                    },
                )?;
                return Ok(CurrentUser {
                    user_id: session.user_id,
                    username: session.username,
                    is_admin: session.is_admin,
                    can_see_podcasts: session.can_see_podcasts,
                    navidrome,
                    via_api_key: false,
                });
            }
            // A cookie `lookup_session` rejects (unknown, expired) falls through to the
            // bearer check; a valid session always wins over the API key.
        }

        // The API key is exempt from the cross-site check: a browser never adds it.
        let provided = parts
            .headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok());
        if let (Some(expected), Some(given)) = (state.api_key.as_deref(), extract_bearer(provided))
        {
            if keys_match(expected, given) {
                // The env account: the API key acts as the owner, with the owner's
                // Navidrome rights (an admin in production).
                return Ok(CurrentUser {
                    user_id: state.owner.id,
                    username: state.owner.navidrome_username.clone(),
                    is_admin: state.owner.is_admin,
                    can_see_podcasts: true,
                    navidrome: NavidromeClient::new(&state.config)?,
                    via_api_key: true,
                });
            }
        }

        Err(AppError::Unauthorized("Sign in".to_string()))
    }
}

#[async_trait]
impl FromRequestParts<AppState> for AdminUser {
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, AppError> {
        let user = CurrentUser::from_request_parts(parts, state).await?;
        if !admin_now(state, &user).await? {
            return Err(AppError::Forbidden(
                "Only a Navidrome admin can do this".to_string(),
            ));
        }
        Ok(AdminUser(user))
    }
}

/// Whether `user` is a Navidrome admin right now: the stored owner row for the API
/// key, else Navidrome's live answer, written back when the stored flag differs. The
/// one admin check, used by `AdminUser` and by a feed add that carries settings (R23).
pub async fn admin_now(state: &AppState, user: &CurrentUser) -> Result<bool, AppError> {
    if user.via_api_key {
        return Ok(user.is_admin);
    }
    let live = live_admin(user).await?;
    if live != user.is_admin {
        set_admin(&state.pool, user.user_id, live).await?;
    }
    Ok(live)
}

/// The `/api` layer (#34): when a handler answered `AppError::SessionRefused`
/// (Navidrome refused the person's stored token), every session of that person ends
/// and the browser's cookie is cleared, so a removed or re-passworded account is out
/// on every device at once. The 401 goes out even if the delete fails: the token is
/// already dead in Navidrome.
pub async fn end_refused_sessions(
    State(state): State<AppState>,
    req: Request,
    next: Next,
) -> Response {
    let started = chrono::Utc::now();
    let mut resp = next.run(req).await;
    let Some(RefusedSession(user_id)) = resp.extensions().get::<RefusedSession>().copied() else {
        return resp;
    };
    match crate::sessions::delete_user_sessions_before(&state.pool, user_id, started).await {
        Ok(n) => tracing::info!("Navidrome refused user {user_id}: ended {n} session(s)"),
        Err(e) => {
            tracing::error!("Navidrome refused user {user_id}: ending sessions failed: {e:#}")
        }
    }
    // The browser shares one cookie across tabs: if the person signed in again while
    // this request was in flight, the cookie it now holds is the fresh one, so leave
    // it alone (#34 review). The stale cookie this request carried points at a
    // deleted row and simply answers 401 from now on.
    let fresh = crate::sessions::has_session_since(&state.pool, user_id, started)
        .await
        .unwrap_or_else(|e| {
            tracing::error!(
                "Navidrome refused user {user_id}: checking for a fresh sign-in failed: {e:#}"
            );
            false
        });
    if !fresh {
        let cleared = super::auth_routes::session_cookie("", 0);
        if let Ok(value) = HeaderValue::from_str(&cleared) {
            resp.headers_mut().append(header::SET_COOKIE, value);
        }
    }
    resp
}

/// Asks Navidrome, as the person, whether they are an admin right now (R16): a role
/// taken away in Navidrome must not outlive the stored flag.
async fn live_admin(user: &CurrentUser) -> Result<bool, AppError> {
    match user.navidrome.get_user(&user.username).await {
        Ok(nd) => Ok(nd.admin_role),
        Err(e) if navidrome_auth_failed(&e) => Err(AppError::SessionRefused(user.user_id)),
        Err(e) => {
            let username = &user.username;
            tracing::warn!("admin check for {username:?}: Navidrome: {e:#}");
            Err(super::auth_routes::navidrome_unavailable(&e))
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::web::state::AppState;
    use axum::{body::Body, http::Request, routing::get, Router};
    use tower::ServiceExt;

    const KEY: &str = "test-api-key";

    fn owner(is_admin: bool) -> crate::users::User {
        crate::users::User {
            id: 7,
            navidrome_username: "owner".into(),
            is_admin,
            created_at: chrono::Utc::now(),
            last_login_at: None,
        }
    }

    /// A state whose pool never connects (no Postgres on the laptop): every request
    /// here is decided before a query would run.
    pub(crate) fn test_state(api_key: Option<&str>, owner_is_admin: bool) -> AppState {
        let tmp = std::env::temp_dir();
        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://interlude@127.0.0.1:9/none")
            .unwrap();
        AppState::new(
            pool,
            crate::common::test_db::test_config(&tmp),
            crate::common::secret::SecretKey::for_tests(),
            owner(owner_is_admin),
            api_key.map(str::to_string),
        )
    }

    /// Like `test_state`, with Navidrome at `base_url`.
    pub(crate) fn test_state_with(base_url: &str) -> AppState {
        let tmp = std::env::temp_dir();
        // A short wait: the logout test reaches the pool and must fail fast.
        let pool = sqlx::postgres::PgPoolOptions::new()
            .acquire_timeout(std::time::Duration::from_secs(1))
            .connect_lazy("postgres://interlude@127.0.0.1:9/none")
            .unwrap();
        let mut config = crate::common::test_db::test_config(&tmp);
        config.navidrome_base_url = base_url.parse().unwrap();
        AppState::new(
            pool,
            config,
            crate::common::secret::SecretKey::for_tests(),
            owner(true),
            None,
        )
    }

    async fn probe(user: CurrentUser) -> String {
        user.username
    }

    async fn admin_probe(AdminUser(user): AdminUser) -> String {
        user.username
    }

    fn session_user(base_url: &str) -> CurrentUser {
        let cfg = test_state_with(base_url).config;
        CurrentUser {
            user_id: 9,
            username: "kid".into(),
            is_admin: true,
            can_see_podcasts: true,
            navidrome: NavidromeClient::with_credential(
                &cfg,
                "kid",
                NavidromeCredential::Token {
                    token: "t".into(),
                    salt: "s".into(),
                },
            )
            .unwrap(),
            via_api_key: false,
        }
    }

    async fn fake_get_user(body: &'static str) -> wiremock::MockServer {
        use wiremock::{matchers::path, Mock, MockServer, ResponseTemplate};
        let server = MockServer::start().await;
        Mock::given(path("/rest/getUser.view"))
            .respond_with(ResponseTemplate::new(200).set_body_string(body))
            .mount(&server)
            .await;
        server
    }

    #[tokio::test]
    async fn live_admin_reads_the_role_from_navidrome() {
        let s = fake_get_user(
            r#"{"subsonic-response":{"status":"ok","user":{"username":"kid","adminRole":false}}}"#,
        )
        .await;
        assert!(!live_admin(&session_user(&s.uri())).await.unwrap());
        let s = fake_get_user(
            r#"{"subsonic-response":{"status":"ok","user":{"username":"kid","adminRole":true}}}"#,
        )
        .await;
        assert!(live_admin(&session_user(&s.uri())).await.unwrap());
    }

    #[tokio::test]
    async fn live_admin_maps_a_rejected_token_and_an_outage() {
        let s = fake_get_user(
            r#"{"subsonic-response":{"status":"failed","error":{"code":40,"message":"x"}}}"#,
        )
        .await;
        let user = session_user(&s.uri());
        let e = live_admin(&user).await.unwrap_err();
        assert!(matches!(e, AppError::SessionRefused(id) if id == user.user_id));
        let e = live_admin(&session_user("http://127.0.0.1:9"))
            .await
            .unwrap_err();
        assert!(matches!(e, AppError::BadGateway(_)));
    }

    fn probe_router(state: AppState) -> Router {
        Router::new()
            .route("/api/__probe", get(probe))
            .route("/api/__admin_probe", get(admin_probe))
            .with_state(state)
    }

    async fn call(router: Router, uri: &str, headers: &[(&str, &str)]) -> (u16, String) {
        let mut req = Request::builder().uri(uri);
        for (name, value) in headers {
            req = req.header(*name, *value);
        }
        let resp = router
            .oneshot(req.body(Body::empty()).unwrap())
            .await
            .unwrap();
        let status = resp.status().as_u16();
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, String::from_utf8(bytes.to_vec()).unwrap())
    }

    #[tokio::test]
    async fn no_cookie_and_no_key_is_401() {
        let (status, body) = call(
            probe_router(test_state(Some(KEY), true)),
            "/api/__probe",
            &[],
        )
        .await;
        assert_eq!(status, 401);
        assert_eq!(body, r#"{"error":"Sign in"}"#);
    }

    #[tokio::test]
    async fn no_configured_key_is_401_even_with_a_bearer() {
        let router = probe_router(test_state(None, true));
        let (status, _) = call(router, "/api/__probe", &[("authorization", "Bearer ")]).await;
        assert_eq!(status, 401);
    }

    #[tokio::test]
    async fn api_key_acts_as_the_owner() {
        let router = probe_router(test_state(Some(KEY), true));
        let auth = format!("Bearer {KEY}");
        let (status, body) = call(router, "/api/__probe", &[("authorization", &auth)]).await;
        assert_eq!((status, body.as_str()), (200, "owner"));
    }

    #[tokio::test]
    async fn wrong_api_key_is_401() {
        let router = probe_router(test_state(Some(KEY), true));
        let (status, _) = call(
            router,
            "/api/__probe",
            &[("authorization", "Bearer not-the-key")],
        )
        .await;
        assert_eq!(status, 401);
    }

    #[tokio::test]
    async fn the_owner_by_api_key_passes_the_admin_check() {
        let router = probe_router(test_state(Some(KEY), true));
        let auth = format!("Bearer {KEY}");
        let (status, body) = call(router, "/api/__admin_probe", &[("authorization", &auth)]).await;
        assert_eq!((status, body.as_str()), (200, "owner"));
    }

    #[tokio::test]
    async fn a_non_admin_is_403_on_an_admin_route() {
        let router = probe_router(test_state(Some(KEY), false));
        let auth = format!("Bearer {KEY}");
        let (status, body) = call(router, "/api/__admin_probe", &[("authorization", &auth)]).await;
        assert_eq!(status, 403);
        assert_eq!(body, r#"{"error":"Only a Navidrome admin can do this"}"#);
    }

    #[tokio::test]
    async fn admin_route_without_credentials_is_401_not_403() {
        let (status, _) = call(
            probe_router(test_state(Some(KEY), true)),
            "/api/__admin_probe",
            &[],
        )
        .await;
        assert_eq!(status, 401);
    }

    fn headers(pairs: &[(&'static str, &'static str)]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for (name, value) in pairs {
            h.insert(*name, value.parse().unwrap());
        }
        h
    }

    #[test]
    fn same_origin_post_is_allowed() {
        let h = headers(&[("sec-fetch-site", "same-origin")]);
        assert!(!cross_site_write(&Method::POST, &h));
    }

    #[test]
    fn same_site_and_cross_site_posts_are_refused() {
        for site in ["same-site", "cross-site", "none"] {
            let mut h = HeaderMap::new();
            h.insert("sec-fetch-site", site.parse().unwrap());
            assert!(cross_site_write(&Method::POST, &h), "{site}");
            assert!(cross_site_write(&Method::DELETE, &h), "{site}");
        }
    }

    #[test]
    fn reads_are_never_refused() {
        let h = headers(&[
            ("sec-fetch-site", "cross-site"),
            ("origin", "https://evil.example.org"),
            ("host", "interlude.example.org"),
        ]);
        for m in [Method::GET, Method::HEAD, Method::OPTIONS] {
            assert!(!cross_site_write(&m, &h), "{m}");
        }
    }

    #[test]
    fn without_sec_fetch_site_a_foreign_origin_is_refused() {
        let h = headers(&[
            ("origin", "https://evil.example.org"),
            ("host", "interlude.example.org"),
        ]);
        assert!(cross_site_write(&Method::POST, &h));
        let other_port = headers(&[
            ("origin", "http://interlude.example.org:8080"),
            ("host", "interlude.example.org"),
        ]);
        assert!(cross_site_write(&Method::POST, &other_port));
        let opaque = headers(&[("origin", "null"), ("host", "interlude.example.org")]);
        assert!(cross_site_write(&Method::POST, &opaque));
    }

    #[test]
    fn without_sec_fetch_site_a_matching_origin_is_allowed() {
        let h = headers(&[
            ("origin", "https://interlude.example.org"),
            ("host", "interlude.example.org"),
        ]);
        assert!(!cross_site_write(&Method::POST, &h));
        let dev = headers(&[
            ("origin", "http://localhost:3001"),
            ("host", "localhost:3001"),
        ]);
        assert!(!cross_site_write(&Method::PUT, &dev));
    }

    #[test]
    fn neither_header_is_allowed() {
        assert!(!cross_site_write(&Method::POST, &HeaderMap::new()));
        let host_only = headers(&[("host", "interlude.example.org")]);
        assert!(!cross_site_write(&Method::POST, &host_only));
    }

    #[test]
    fn cookie_value_finds_the_named_cookie() {
        let mut headers = HeaderMap::new();
        headers.insert(
            axum::http::header::COOKIE,
            "a=1; interlude_session=xyz; b=2".parse().unwrap(),
        );
        assert_eq!(cookie_value(&headers, "interlude_session"), Some("xyz"));
        assert_eq!(cookie_value(&headers, "absent"), None);
        assert_eq!(cookie_value(&HeaderMap::new(), "interlude_session"), None);
    }

    #[test]
    fn cookie_value_matches_whole_names_and_every_cookie_header() {
        let mut headers = HeaderMap::new();
        headers.append(
            axum::http::header::COOKIE,
            "xinterlude_session=no; a=1".parse().unwrap(),
        );
        headers.append(
            axum::http::header::COOKIE,
            "interlude_session=yes".parse().unwrap(),
        );
        assert_eq!(cookie_value(&headers, "interlude_session"), Some("yes"));
    }

    // ── the real router ──────────────────────────────────────────────

    #[tokio::test]
    async fn health_and_the_page_stay_open() {
        for uri in [
            "/health",
            "/",
            "/style.css",
            "/app.js",
            "/theme.js",
            "/login.js",
        ] {
            let router = crate::web::create_router(test_state(Some(KEY), true));
            let (status, _) = call(router, uri, &[]).await;
            assert_eq!(status, 200, "{uri}");
        }
    }

    #[tokio::test]
    async fn cors_headers_are_not_sent() {
        let auth = format!("Bearer {KEY}");
        for uri in ["/health", "/api/me"] {
            let router = crate::web::create_router(test_state(Some(KEY), true));
            let req = Request::builder()
                .uri(uri)
                .header("origin", "https://evil.example")
                .header("authorization", &auth)
                .body(Body::empty())
                .unwrap();
            let resp = router.oneshot(req).await.unwrap();
            assert_eq!(resp.status(), 200, "{uri}");
            assert!(
                resp.headers().get("access-control-allow-origin").is_none(),
                "{uri}: {:?}",
                resp.headers()
            );
        }
    }

    #[tokio::test]
    async fn the_api_key_reaches_the_real_routes() {
        let router = crate::web::create_router(test_state(Some(KEY), true));
        let auth = format!("Bearer {KEY}");
        let (status, body) = call(router, "/api/me", &[("authorization", &auth)]).await;
        assert_eq!(status, 200, "{body}");
    }
}
