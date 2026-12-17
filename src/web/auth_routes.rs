//! Sign-in and sign-out (#20): a person signs in with their Navidrome login. Navidrome
//! checks the password; Interlude keeps only a Subsonic token and salt in a session.

use axum::{
    extract::State,
    http::{header, HeaderMap, Method, StatusCode},
    response::{IntoResponse, Response},
    Json,
};

use super::extract::JsonBody;
use serde::Deserialize;

use super::session::{cookie_value, cross_site_write, CurrentUser};
use super::state::AppState;
use crate::common::error::AppError;
use crate::common::navidrome::{subsonic_token, NavidromeClient, NavidromeCredential};
use crate::sessions::{create_session, delete_session, SESSION_COOKIE, SESSION_DAYS};
use crate::users::{record_login, upsert_user};

/// True when Navidrome refused the credential: Subsonic error 40 (wrong username or
/// password) or 41 (token authentication not supported for this account).
pub fn navidrome_auth_failed(err: &anyhow::Error) -> bool {
    crate::common::navidrome::is_auth_refusal(err)
}

/// The 502 text when a request never reached Navidrome (connect, timeout, transport).
pub(crate) const NOT_ANSWERING: &str = "Navidrome is not answering, try again soon";
/// The 502 text when Navidrome answered, but with an error that is not a refusal or
/// with something unreadable (#34).
pub(crate) const COULD_NOT_CHECK: &str = "Navidrome could not check your account, try again soon";

/// True when the request never reached Navidrome: a `reqwest` connect, timeout or
/// request error anywhere in the chain (the redacting helpers keep it, without the URL),
/// or a 502, 503 or 504 from a proxy in front of it (#34).
pub(crate) fn navidrome_unreachable(err: &anyhow::Error) -> bool {
    err.chain().any(|c| {
        c.downcast_ref::<reqwest::Error>()
            .is_some_and(|r| r.is_connect() || r.is_timeout() || r.is_request())
            || c.downcast_ref::<crate::common::redact::HttpStatusError>()
                .is_some_and(|h| matches!(h.status, 502..=504))
    })
}

/// The 502 for a Navidrome failure that is not a refusal, with the honest text.
pub(crate) fn navidrome_unavailable(err: &anyhow::Error) -> AppError {
    AppError::BadGateway(
        if navidrome_unreachable(err) {
            NOT_ANSWERING
        } else {
            COULD_NOT_CHECK
        }
        .to_string(),
    )
}

/// Navidrome's spelling of the account when it is the requested one ignoring case.
/// Usernames match case-insensitively in Navidrome but not in `interlude_users`, so
/// the reported spelling is the one stored, used and logged.
fn canonical_username<'a>(requested: &str, reported: &'a str) -> Option<&'a str> {
    requested.eq_ignore_ascii_case(reported).then_some(reported)
}

/// The `Set-Cookie` value for the session cookie; `max_age` 0 with an empty value
/// clears it.
pub(crate) fn session_cookie(value: &str, max_age: i64) -> String {
    format!("{SESSION_COOKIE}={value}; HttpOnly; Secure; SameSite=Lax; Path=/; Max-Age={max_age}")
}

fn refuse_cross_site(method: &Method, headers: &HeaderMap) -> Result<(), AppError> {
    if cross_site_write(method, headers) {
        return Err(AppError::Forbidden(
            "Cross-site request refused".to_string(),
        ));
    }
    Ok(())
}

#[derive(Deserialize)]
pub struct LoginRequest {
    username: String,
    password: String,
}

/// POST /auth/login: check the login with Navidrome, then start a session.
pub async fn login(
    State(state): State<AppState>,
    method: Method,
    headers: HeaderMap,
    JsonBody(req): JsonBody<LoginRequest>,
) -> Result<Response, AppError> {
    // Login CSRF would sign a victim in as the attacker.
    refuse_cross_site(&method, &headers)?;
    let wrong = || AppError::Unauthorized("Wrong username or password".to_string());
    let LoginRequest { username, password } = req;
    let username = username.trim();
    if username.is_empty() || password.is_empty() {
        return Err(wrong());
    }

    let client = NavidromeClient::with_credential(
        &state.config,
        username,
        NavidromeCredential::Password(password.clone()),
    )?;
    let nd_user = match client.get_user(username).await {
        Ok(user) => user,
        Err(e) if navidrome_auth_failed(&e) => {
            tracing::info!("sign-in refused for {username:?}");
            return Err(wrong());
        }
        Err(e) => {
            tracing::warn!("sign-in for {username:?}: Navidrome: {e:#}");
            return Err(navidrome_unavailable(&e));
        }
    };

    let Some(username) = canonical_username(username, &nd_user.username) else {
        tracing::warn!("sign-in for {username:?}: Navidrome reported a different account");
        return Err(wrong());
    };

    // Only the token and salt outlive this request; the password goes here.
    let (token, salt) = subsonic_token(&password);
    drop(password);
    drop(client);

    let can_see_podcasts = state
        .config
        .navidrome_podcast_library_id
        .is_none_or(|id| nd_user.folders.contains(&id));
    let user = upsert_user(&state.pool, username, nd_user.admin_role).await?;
    crate::podcast_config::ensure_default_mix(&state.pool, user.id).await?;
    record_login(&state.pool, user.id).await?;
    let cookie = create_session(
        &state.pool,
        &state.secret,
        user.id,
        &token,
        &salt,
        can_see_podcasts,
    )
    .await?;
    tracing::info!("{username:?} signed in");
    Ok((
        StatusCode::NO_CONTENT,
        [(
            header::SET_COOKIE,
            session_cookie(&cookie, SESSION_DAYS * 86_400),
        )],
    )
        .into_response())
}

/// POST /auth/logout: end the session, if any, and always clear the cookie.
pub async fn logout(
    State(state): State<AppState>,
    method: Method,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    refuse_cross_site(&method, &headers)?;
    let clear = [(header::SET_COOKIE, session_cookie("", 0))];
    // The cookie is cleared even when the row cannot be deleted (#34): the browser
    // must not keep it. The reply still says the server-side end failed, since the row
    // works until it expires.
    if let Some(cookie) = cookie_value(&headers, SESSION_COOKIE) {
        if let Err(e) = delete_session(&state.pool, cookie).await {
            tracing::error!("logout: ending the session failed: {e:#}");
            let failed = AppError::ServiceUnavailable(
                "Sign-out did not finish on the server, try again soon".to_string(),
            );
            return Ok((clear, failed).into_response());
        }
    }
    Ok((StatusCode::NO_CONTENT, clear).into_response())
}

/// GET /api/me: who is signed in.
pub async fn me(user: CurrentUser) -> Json<serde_json::Value> {
    Json(serde_json::json!({
        "username": user.username,
        "is_admin": user.is_admin,
        "can_see_podcasts": user.can_see_podcasts,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::web::session::tests::test_state_with;
    use axum::{body::Body, http::Request};
    use tower::ServiceExt;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    async fn post(
        state: crate::web::state::AppState,
        uri: &str,
        headers: &[(&str, &str)],
        body: &str,
    ) -> (u16, Vec<String>, String) {
        let mut req = Request::builder()
            .method("POST")
            .uri(uri)
            .header("content-type", "application/json");
        for (n, v) in headers {
            req = req.header(*n, *v);
        }
        let resp = crate::web::create_router(state)
            .oneshot(req.body(Body::from(body.to_string())).unwrap())
            .await
            .unwrap();
        let status = resp.status().as_u16();
        let cookies = resp
            .headers()
            .get_all("set-cookie")
            .iter()
            .map(|v| v.to_str().unwrap().to_string())
            .collect();
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, cookies, String::from_utf8(bytes.to_vec()).unwrap())
    }

    const LOGIN: &str = r#"{"username":"kid","password":"hunter2"}"#;

    /// #42: a malformed sign-in body is a JSON 400 the page can read, not axum's text.
    #[tokio::test]
    async fn a_malformed_sign_in_body_is_a_json_400() {
        let state = test_state_with("http://127.0.0.1:9");
        let (status, _, body) = post(state, "/auth/login", &[], "{").await;
        assert_eq!(status, 400, "{body}");
        let v: serde_json::Value = serde_json::from_str(&body).expect(&body);
        assert!(v["errors"].is_array(), "{body}");
    }

    #[tokio::test]
    async fn login_with_wrong_password_is_401() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/rest/getUser.view"))
            .respond_with(ResponseTemplate::new(200).set_body_string(
                r#"{"subsonic-response":{"status":"failed","error":{"code":40,"message":"Wrong username or password"}}}"#,
            ))
            .mount(&server)
            .await;
        let state = test_state_with(&server.uri());
        let (status, cookies, body) = post(state, "/auth/login", &[], LOGIN).await;
        assert_eq!(status, 401);
        assert_eq!(body, r#"{"error":"Wrong username or password"}"#);
        assert!(cookies.is_empty(), "{cookies:?}");
    }

    #[tokio::test]
    async fn login_is_refused_when_navidrome_reports_another_account() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/rest/getUser.view"))
            .respond_with(ResponseTemplate::new(200).set_body_string(
                r#"{"subsonic-response":{"status":"ok","user":{"username":"other","adminRole":true}}}"#,
            ))
            .mount(&server)
            .await;
        let (status, cookies, body) =
            post(test_state_with(&server.uri()), "/auth/login", &[], LOGIN).await;
        assert_eq!(status, 401);
        assert_eq!(body, r#"{"error":"Wrong username or password"}"#);
        assert!(cookies.is_empty());
    }

    #[tokio::test]
    async fn login_when_navidrome_is_unreachable_is_502() {
        let state = test_state_with("http://127.0.0.1:9");
        let (status, cookies, body) = post(state, "/auth/login", &[], LOGIN).await;
        assert_eq!(status, 502, "{body}");
        assert!(cookies.is_empty());
        assert!(!body.contains("hunter2"), "{body}");
    }

    #[tokio::test]
    async fn login_with_a_blank_field_is_401_without_asking_navidrome() {
        let state = test_state_with("http://127.0.0.1:9");
        let (status, _, _) = post(
            state,
            "/auth/login",
            &[],
            r#"{"username":" ","password":"x"}"#,
        )
        .await;
        assert_eq!(status, 401);
    }

    #[tokio::test]
    async fn cross_site_login_and_logout_are_403() {
        for uri in ["/auth/login", "/auth/logout"] {
            let state = test_state_with("http://127.0.0.1:9");
            let (status, cookies, body) =
                post(state, uri, &[("sec-fetch-site", "cross-site")], LOGIN).await;
            assert_eq!(status, 403, "{uri}");
            assert_eq!(body, r#"{"error":"Cross-site request refused"}"#);
            assert!(cookies.is_empty(), "{uri}");
        }
    }

    /// #34: Navidrome answered, but with an error that is not a refusal: the person is
    /// told Navidrome could not check them, not that it is down, and gets no session.
    #[tokio::test]
    async fn sign_in_with_a_navidrome_error_says_could_not_check() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/rest/getUser.view"))
            .respond_with(ResponseTemplate::new(200).set_body_string(
                r#"{"subsonic-response":{"status":"failed","version":"1.16.1","error":{"code":50,"message":"x"}}}"#,
            ))
            .mount(&server)
            .await;
        let (status, cookies, body) =
            post(test_state_with(&server.uri()), "/auth/login", &[], LOGIN).await;
        assert_eq!(status, 502, "{body}");
        assert_eq!(
            body,
            r#"{"error":"Navidrome could not check your account, try again soon"}"#
        );
        assert!(cookies.is_empty(), "{cookies:?}");
    }

    /// #34: a proxy in front of Navidrome answering 502, 503 or 504 means Navidrome
    /// is down, so the person is told it is not answering.
    #[tokio::test]
    async fn sign_in_through_a_proxy_503_says_not_answering() {
        for code in [502, 503, 504] {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/rest/getUser.view"))
                .respond_with(ResponseTemplate::new(code))
                .mount(&server)
                .await;
            let (status, _, body) =
                post(test_state_with(&server.uri()), "/auth/login", &[], LOGIN).await;
            assert_eq!(status, 502, "{code}: {body}");
            assert_eq!(
                body, r#"{"error":"Navidrome is not answering, try again soon"}"#,
                "{code}"
            );
        }
    }

    /// #34: an HTTP 500 is Navidrome answering badly, not a proxy with nothing behind.
    #[tokio::test]
    async fn sign_in_with_a_navidrome_500_says_could_not_check() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/rest/getUser.view"))
            .respond_with(ResponseTemplate::new(500))
            .mount(&server)
            .await;
        let (status, _, body) =
            post(test_state_with(&server.uri()), "/auth/login", &[], LOGIN).await;
        assert_eq!(status, 502, "{body}");
        assert_eq!(
            body,
            r#"{"error":"Navidrome could not check your account, try again soon"}"#
        );
    }

    /// #34: a request that never reached Navidrome still says it is not answering.
    #[tokio::test]
    async fn sign_in_with_navidrome_down_says_not_answering() {
        let (status, _, body) = post(
            test_state_with("http://127.0.0.1:9"),
            "/auth/login",
            &[],
            LOGIN,
        )
        .await;
        assert_eq!(status, 502, "{body}");
        assert_eq!(
            body,
            r#"{"error":"Navidrome is not answering, try again soon"}"#
        );
    }

    /// #34: logout clears the cookie even when the session row cannot be deleted
    /// (`test_state_with`'s pool points at a closed port), but does not claim success:
    /// the row still works until it expires.
    #[tokio::test]
    async fn logout_clears_the_cookie_when_the_database_fails() {
        let state = test_state_with("http://127.0.0.1:9");
        let (status, cookies, body) = post(
            state,
            "/auth/logout",
            &[("cookie", "interlude_session=abc")],
            "",
        )
        .await;
        assert_eq!(status, 503, "{body}");
        assert_eq!(
            body,
            r#"{"error":"Sign-out did not finish on the server, try again soon"}"#
        );
        assert_eq!(
            cookies,
            vec!["interlude_session=; HttpOnly; Secure; SameSite=Lax; Path=/; Max-Age=0"]
        );
    }

    /// #34: a username is logged escaped (`{username:?}`), so one holding a newline
    /// cannot forge a log line.
    #[test]
    fn usernames_are_logged_escaped() {
        let src = include_str!("auth_routes.rs");
        let code = &src[..src.find("#[cfg(test)]").unwrap()];
        for raw in ["for {username}", "\"{username} signed in"] {
            assert!(!code.contains(raw), "{raw}");
        }
        assert!(code.contains("{username:?} signed in"));
    }

    #[tokio::test]
    async fn logout_clears_the_cookie() {
        let state = test_state_with("http://127.0.0.1:9");
        let (status, cookies, _) = post(state, "/auth/logout", &[], "").await;
        assert_eq!(status, 204);
        assert_eq!(
            cookies,
            vec!["interlude_session=; HttpOnly; Secure; SameSite=Lax; Path=/; Max-Age=0"]
        );
    }

    #[test]
    fn canonical_username_takes_navidromes_spelling_or_refuses() {
        assert_eq!(canonical_username("KID", "kid"), Some("kid"));
        assert_eq!(canonical_username("kid", "kid"), Some("kid"));
        assert_eq!(canonical_username("kid", "other"), None);
    }

    #[test]
    fn the_session_cookie_has_the_fixed_attributes() {
        assert_eq!(
            session_cookie("abc", SESSION_DAYS * 86_400),
            "interlude_session=abc; HttpOnly; Secure; SameSite=Lax; Path=/; Max-Age=2592000"
        );
    }

    #[test]
    fn subsonic_codes_40_and_41_are_auth_failures() {
        use crate::common::navidrome::SubsonicApiError;
        for (code, expected) in [(40, true), (41, true), (70, false), (0, false)] {
            let err = anyhow::Error::new(SubsonicApiError {
                call: "getUser",
                code,
                message: "m".into(),
            })
            .context("outer");
            assert_eq!(navidrome_auth_failed(&err), expected, "{code}");
        }
        assert!(!navidrome_auth_failed(&anyhow::anyhow!(
            "subsonic error 40 in a string only"
        )));
    }
}
