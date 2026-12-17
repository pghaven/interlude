//! Helpers that keep credentials out of error messages.
//!
//! Navidrome (Subsonic) authenticates through the URL query string (`u`, `t` and `s`),
//! and a `reqwest::Error` prints the full request URL in its `Display`. An `anyhow`
//! chain built from one therefore carries the secrets, and any `{:#}` or `{:?}`
//! format writes them to the logs. Every Navidrome request goes through these
//! helpers, which strip the URL with `reqwest::Error::without_url` (keeping the
//! useful cause text, for example "Connection refused") before adding context.

use anyhow::Context;
use serde::de::DeserializeOwned;

/// Send a request; on failure the error carries `what` and the cause, never
/// the request URL. The stripping rule lives here; the named wrappers below
/// exist so that a source-level guard can count call sites per service.
pub(crate) async fn send_redacted(
    req: reqwest::RequestBuilder,
    what: &str,
) -> anyhow::Result<reqwest::Response> {
    req.send()
        .await
        .map_err(|e| anyhow::Error::new(e.without_url()))
        .context(what.to_string())
}

/// Send a Navidrome (Subsonic) request (see `send_redacted`).
pub(crate) async fn send_navidrome(
    req: reqwest::RequestBuilder,
    what: &str,
) -> anyhow::Result<reqwest::Response> {
    send_redacted(req, what).await
}

/// A non-success HTTP status, with `what` and the number only (no URL). Typed so
/// callers can tell a proxy with nothing behind it (502/503/504) from a server
/// error (#34).
#[derive(Debug)]
pub struct HttpStatusError {
    pub what: String,
    pub status: u16,
}

impl std::fmt::Display for HttpStatusError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: HTTP status {}", self.what, self.status)
    }
}

impl std::error::Error for HttpStatusError {}

/// Fail on a non-success status with `what` and the numeric status only.
/// (`Response::error_for_status` embeds the URL.)
pub(crate) fn check_status(
    res: reqwest::Response,
    what: &str,
) -> anyhow::Result<reqwest::Response> {
    let status = res.status();
    if status.is_success() {
        Ok(res)
    } else {
        Err(HttpStatusError {
            what: what.to_string(),
            status: status.as_u16(),
        }
        .into())
    }
}

/// Read a JSON body; a failed read cannot carry the URL.
pub(crate) async fn read_json<T: DeserializeOwned>(
    res: reqwest::Response,
    what: &str,
) -> anyhow::Result<T> {
    res.json::<T>()
        .await
        .map_err(|e| anyhow::Error::new(e.without_url()))
        .context(what.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    const KEY: &str = "SECRETKEY123";
    const SK: &str = "SESSIONSECRET456";

    fn url(port: u16) -> String {
        format!("http://127.0.0.1:{port}/rest/?method=probe&api_key={KEY}&sk={SK}")
    }

    /// A port with nothing listening.
    async fn closed_port() -> u16 {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let p = l.local_addr().unwrap().port();
        drop(l);
        p
    }

    /// Serve one canned raw response, then close.
    async fn serve_once(raw: &'static str) -> u16 {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (mut s, _) = l.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            let _ = s.read(&mut buf).await;
            s.write_all(raw.as_bytes()).await.unwrap();
            let _ = s.shutdown().await;
        });
        port
    }

    fn assert_clean(e: &anyhow::Error) {
        for s in [format!("{e}"), format!("{e:#}"), format!("{e:?}")] {
            assert!(!s.contains(KEY), "leaked api key: {s}");
            assert!(!s.contains(SK), "leaked session key: {s}");
            assert!(!s.contains("api_key="), "leaked query: {s}");
            assert!(!s.contains("sk="), "leaked query: {s}");
        }
    }

    #[tokio::test]
    async fn bare_reqwest_error_leaks_url() {
        // Pins the premise: if reqwest stops printing URLs this fails.
        let port = closed_port().await;
        let err = reqwest::Client::new()
            .get(url(port))
            .send()
            .await
            .unwrap_err();
        let e = anyhow::Error::new(err).context("request failed");
        assert!(format!("{e:#}").contains(KEY));
    }

    #[tokio::test]
    async fn send_failure_has_no_secrets_but_keeps_cause() {
        let port = closed_port().await;
        let req = reqwest::Client::new().get(url(port));
        let e = send_redacted(req, "request failed").await.unwrap_err();
        assert_clean(&e);
        let full = format!("{e:#}");
        assert!(full.contains("request failed"));
        assert!(
            full.contains("Connection refused") || full.contains("onnect"),
            "no connect hint: {full}"
        );
    }

    #[tokio::test]
    async fn error_status_has_no_secrets_and_names_status() {
        let port = serve_once("HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\n\r\n").await;
        let req = reqwest::Client::new().get(url(port));
        let res = send_redacted(req, "send").await.unwrap();
        let e = check_status(res, "probe returned error status").unwrap_err();
        assert_clean(&e);
        assert!(format!("{e:#}").contains("401"));
        assert!(format!("{e:#}").contains("probe"));
    }

    #[tokio::test]
    async fn truncated_body_has_no_secrets() {
        let port = serve_once("HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n{\"a\":").await;
        let req = reqwest::Client::new().get(url(port));
        let res = send_redacted(req, "send").await.unwrap();
        let e = read_json::<serde_json::Value>(res, "invalid json")
            .await
            .unwrap_err();
        assert_clean(&e);
    }
}
