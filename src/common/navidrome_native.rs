//! Navidrome's native REST API (`/auth/login`, `/api/missing`), as opposed to
//! the Subsonic API in `navidrome.rs`. Used to purge "missing" file records,
//! which Subsonic cannot do. Authenticates with a bearer token in a header, so
//! no request URL carries a secret, but every call still goes through the
//! redacting helpers like the rest of the client.

use super::navidrome::{NavidromeClient, NavidromeCredential};
use super::redact::{check_status, read_json, send_navidrome};
use anyhow::Context;
use serde::Deserialize;

/// A media file record from Navidrome's native `/api/missing` endpoint.
#[derive(Debug, Clone, Deserialize)]
pub struct MissingFile {
    pub id: String,
    #[serde(rename = "libraryPath", default)]
    pub library_path: String,
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub missing: bool,
}

/// How aggressively `purge_missing_files` acts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PurgeMode {
    Off,
    DryRun,
    Live,
}

impl PurgeMode {
    /// Unrecognised values fall back to `DryRun`, never to `Live`.
    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "off" | "false" | "0" | "disabled" => PurgeMode::Off,
            "live" | "on" | "true" | "1" => PurgeMode::Live,
            _ => PurgeMode::DryRun,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PurgeOutcome {
    Disabled,
    NothingMissing,
    /// Dry run: these paths would have been purged.
    WouldPurge(Vec<String>),
    /// More candidates than the safety cap allows; nothing was deleted.
    Refused {
        candidates: usize,
        max: usize,
    },
    /// Records deleted, as the Navidrome-relative paths that were purged.
    Purged(Vec<String>),
}

impl NavidromeClient {
    /// Log in to Navidrome's native API and return a bearer token.
    async fn native_login(&self) -> anyhow::Result<String> {
        let url = self
            .base_url
            .join("auth/login")
            .context("failed to build navidrome login url")?;
        let NavidromeCredential::Password(password) = &self.credential else {
            anyhow::bail!("native login needs a password credential");
        };
        let res = send_navidrome(
            self.http.post(url).json(&serde_json::json!({
                "username": self.username,
                "password": password,
            })),
            "navidrome login request failed",
        )
        .await?;
        let res = check_status(res, "navidrome login returned error status")?;
        let body: serde_json::Value = read_json(res, "invalid login json").await?;
        body["token"]
            .as_str()
            .map(str::to_owned)
            .context("navidrome login response had no token")
    }

    /// List every media file Navidrome currently flags as missing.
    /// Requires an admin account.
    pub async fn list_missing_files(&self) -> anyhow::Result<Vec<MissingFile>> {
        const PAGE: usize = 200;
        let token = self.native_login().await?;
        let url = self
            .base_url
            .join("api/missing")
            .context("failed to build navidrome missing url")?;

        let mut all: Vec<MissingFile> = Vec::new();
        loop {
            let start = all.len();
            let res = send_navidrome(
                self.http
                    .get(url.clone())
                    .header("x-nd-authorization", format!("Bearer {token}"))
                    .query(&[
                        ("_start", start.to_string()),
                        ("_end", (start + PAGE).to_string()),
                    ]),
                "list missing request failed",
            )
            .await?;
            let res = check_status(
                res,
                "list missing returned error status (admin account required)",
            )?;
            let total: usize = res
                .headers()
                .get("x-total-count")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.parse().ok())
                .unwrap_or(0);
            let page: Vec<MissingFile> = read_json(res, "invalid missing json").await?;
            let got = page.len();
            all.extend(page);
            if got == 0 || all.len() >= total {
                break;
            }
        }
        Ok(all)
    }

    async fn delete_missing_files(&self, ids: &[String]) -> anyhow::Result<()> {
        let token = self.native_login().await?;
        let url = self
            .base_url
            .join("api/missing")
            .context("failed to build navidrome missing url")?;
        // Batches keep the query string well under proxy URL-length limits.
        for chunk in ids.chunks(50) {
            let query: Vec<(&str, &str)> = chunk.iter().map(|id| ("id", id.as_str())).collect();
            let res = send_navidrome(
                self.http
                    .delete(url.clone())
                    .header("x-nd-authorization", format!("Bearer {token}"))
                    .query(&query),
                "delete missing request failed",
            )
            .await?;
            check_status(res, "delete missing returned error status")?;
        }
        Ok(())
    }

    /// Purge Navidrome's "missing" records for one library.
    ///
    /// Only records flagged missing whose `libraryPath` equals `library_path`
    /// exactly are candidates, so music libraries are never touched. If there
    /// are more than `max_purge` candidates nothing is deleted: a NAS outage
    /// marks everything missing at once, and purging would destroy play
    /// counts and ratings for files that are only temporarily unreachable.
    ///
    /// With `only_paths` set, a record must also be on that list (paths
    /// relative to the library root, as in `MissingFile::path`), so a mass
    /// "missing" event for files Interlude never deleted purges nothing.
    pub async fn purge_missing_files(
        &self,
        library_path: &str,
        mode: PurgeMode,
        max_purge: usize,
        only_paths: Option<&std::collections::HashSet<String>>,
    ) -> anyhow::Result<PurgeOutcome> {
        if mode == PurgeMode::Off {
            return Ok(PurgeOutcome::Disabled);
        }
        let candidates: Vec<MissingFile> = self
            .list_missing_files()
            .await?
            .into_iter()
            .filter(|m| m.missing && m.library_path == library_path)
            .filter(|m| only_paths.is_none_or(|set| set.contains(&m.path)))
            .collect();
        if candidates.is_empty() {
            return Ok(PurgeOutcome::NothingMissing);
        }
        if candidates.len() > max_purge {
            return Ok(PurgeOutcome::Refused {
                candidates: candidates.len(),
                max: max_purge,
            });
        }
        if mode == PurgeMode::DryRun {
            return Ok(PurgeOutcome::WouldPurge(
                candidates.into_iter().map(|m| m.path).collect(),
            ));
        }
        let ids: Vec<String> = candidates.iter().map(|m| m.id.clone()).collect();
        self.delete_missing_files(&ids).await?;
        Ok(PurgeOutcome::Purged(
            candidates.into_iter().map(|m| m.path).collect(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        extract::{RawQuery, State},
        http::{HeaderMap, StatusCode},
        routing::{delete, get, post},
        Json, Router,
    };
    use reqwest::Client;
    use std::sync::{Arc, Mutex};
    use url::Url;

    #[derive(Default)]
    struct Mock {
        records: Vec<serde_json::Value>,
        deleted: Vec<String>,
        logins: usize,
    }
    type Shared = Arc<Mutex<Mock>>;

    fn rec(id: &str, lib: &str, path: &str, missing: bool) -> serde_json::Value {
        serde_json::json!({"id": id, "libraryPath": lib, "path": path, "missing": missing})
    }

    async fn start(records: Vec<serde_json::Value>) -> (NavidromeClient, Shared) {
        let state: Shared = Arc::new(Mutex::new(Mock {
            records,
            ..Default::default()
        }));
        let app = Router::new()
            .route(
                "/auth/login",
                post(
                    |State(st): State<Shared>, Json(b): Json<serde_json::Value>| async move {
                        st.lock().unwrap().logins += 1;
                        if b["username"] == "u" && b["password"] == "p" {
                            (StatusCode::OK, Json(serde_json::json!({"token": "tok"})))
                        } else {
                            (StatusCode::UNAUTHORIZED, Json(serde_json::json!({})))
                        }
                    },
                ),
            )
            .route(
                "/api/missing",
                get(
                    |State(st): State<Shared>, h: HeaderMap, RawQuery(q): RawQuery| async move {
                        if h.get("x-nd-authorization").and_then(|v| v.to_str().ok())
                            != Some("Bearer tok")
                        {
                            return (StatusCode::UNAUTHORIZED, HeaderMap::new(), Json(vec![]));
                        }
                        let q = q.unwrap_or_default();
                        let num = |k: &str, d: usize| {
                            q.split('&')
                                .find_map(|kv| kv.strip_prefix(&format!("{k}=")))
                                .and_then(|v| v.parse().ok())
                                .unwrap_or(d)
                        };
                        let (start, end) = (num("_start", 0), num("_end", usize::MAX));
                        let g = st.lock().unwrap();
                        let page: Vec<_> = g
                            .records
                            .iter()
                            .skip(start)
                            .take(end.saturating_sub(start))
                            .cloned()
                            .collect();
                        let mut hdr = HeaderMap::new();
                        hdr.insert(
                            "x-total-count",
                            g.records.len().to_string().parse().unwrap(),
                        );
                        (StatusCode::OK, hdr, Json(page))
                    },
                ),
            )
            .route(
                "/api/missing",
                delete(
                    |State(st): State<Shared>, h: HeaderMap, RawQuery(q): RawQuery| async move {
                        if h.get("x-nd-authorization").and_then(|v| v.to_str().ok())
                            != Some("Bearer tok")
                        {
                            return StatusCode::UNAUTHORIZED;
                        }
                        let mut g = st.lock().unwrap();
                        for kv in q.unwrap_or_default().split('&') {
                            if let Some(id) = kv.strip_prefix("id=") {
                                g.deleted.push(id.to_string());
                            }
                        }
                        StatusCode::OK
                    },
                ),
            )
            .with_state(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = NavidromeClient {
            http: Client::new(),
            base_url: Url::parse(&format!("http://{addr}/")).unwrap(),
            username: "u".into(),
            credential: NavidromeCredential::Password("p".into()),
            client_name: "t".into(),
            api_version: "1.16.1".into(),
        };
        (client, state)
    }

    #[tokio::test]
    async fn lists_all_pages_of_missing_files() {
        let recs: Vec<_> = (0..450)
            .map(|i| rec(&format!("m{i}"), "/podcasts", &format!("a/{i}.mp3"), true))
            .collect();
        let (c, _) = start(recs).await;
        assert_eq!(c.list_missing_files().await.unwrap().len(), 450);
    }

    #[tokio::test]
    async fn bad_credentials_is_an_error() {
        let (mut c, _) = start(vec![]).await;
        c.credential = NavidromeCredential::Password("wrong".into());
        assert!(c.list_missing_files().await.is_err());
    }

    #[tokio::test]
    async fn live_purges_only_missing_records_in_the_named_library() {
        let (c, st) = start(vec![
            rec("p1", "/podcasts", "NPR/a.mp3", true),
            rec("p2", "/podcasts", "NPR/b.mp3", true),
            rec("music", "/music", "Artist/x.flac", true),
            rec("present", "/podcasts", "NPR/c.mp3", false),
        ])
        .await;
        let out = c
            .purge_missing_files("/podcasts", PurgeMode::Live, 100, None)
            .await
            .unwrap();
        assert_eq!(
            out,
            PurgeOutcome::Purged(vec!["NPR/a.mp3".into(), "NPR/b.mp3".into()])
        );
        let mut deleted = st.lock().unwrap().deleted.clone();
        deleted.sort();
        assert_eq!(deleted, vec!["p1", "p2"]);
    }

    #[tokio::test]
    async fn library_match_is_exact_not_a_prefix() {
        let (c, st) = start(vec![rec("x", "/podcasts-archive", "a.mp3", true)]).await;
        let out = c
            .purge_missing_files("/podcasts", PurgeMode::Live, 100, None)
            .await
            .unwrap();
        assert_eq!(out, PurgeOutcome::NothingMissing);
        assert!(st.lock().unwrap().deleted.is_empty());
    }

    #[tokio::test]
    async fn dry_run_reports_paths_and_deletes_nothing() {
        let (c, st) = start(vec![rec("p1", "/podcasts", "NPR/a.mp3", true)]).await;
        let out = c
            .purge_missing_files("/podcasts", PurgeMode::DryRun, 100, None)
            .await
            .unwrap();
        assert_eq!(out, PurgeOutcome::WouldPurge(vec!["NPR/a.mp3".into()]));
        assert!(st.lock().unwrap().deleted.is_empty());
    }

    #[tokio::test]
    async fn off_does_not_even_log_in() {
        let (c, st) = start(vec![rec("p1", "/podcasts", "a.mp3", true)]).await;
        let out = c
            .purge_missing_files("/podcasts", PurgeMode::Off, 100, None)
            .await
            .unwrap();
        assert_eq!(out, PurgeOutcome::Disabled);
        assert_eq!(st.lock().unwrap().logins, 0);
    }

    #[tokio::test]
    async fn refuses_when_candidates_exceed_the_cap() {
        let recs: Vec<_> = (0..5)
            .map(|i| rec(&format!("m{i}"), "/podcasts", &format!("{i}.mp3"), true))
            .collect();
        let (c, st) = start(recs).await;
        let out = c
            .purge_missing_files("/podcasts", PurgeMode::Live, 4, None)
            .await
            .unwrap();
        assert_eq!(
            out,
            PurgeOutcome::Refused {
                candidates: 5,
                max: 4
            }
        );
        assert!(st.lock().unwrap().deleted.is_empty());
    }

    #[tokio::test]
    async fn only_paths_leaves_missing_records_interlude_did_not_delete() {
        let (c, st) = start(vec![
            rec("ours", "/podcasts", "NPR/a.mp3", true),
            rec("outage", "/podcasts", "NPR/b.mp3", true),
        ])
        .await;
        let only: std::collections::HashSet<String> = ["NPR/a.mp3".to_string()].into();
        let out = c
            .purge_missing_files("/podcasts", PurgeMode::Live, 100, Some(&only))
            .await
            .unwrap();
        assert_eq!(out, PurgeOutcome::Purged(vec!["NPR/a.mp3".into()]));
        assert_eq!(st.lock().unwrap().deleted, vec!["ours"]);
    }

    #[tokio::test]
    async fn empty_only_paths_purges_nothing() {
        let (c, st) = start(vec![rec("x", "/podcasts", "NPR/a.mp3", true)]).await;
        let only = std::collections::HashSet::new();
        let out = c
            .purge_missing_files("/podcasts", PurgeMode::Live, 100, Some(&only))
            .await
            .unwrap();
        assert_eq!(out, PurgeOutcome::NothingMissing);
        assert!(st.lock().unwrap().deleted.is_empty());
    }

    #[test]
    fn purge_mode_parsing_defaults_to_dry_run() {
        assert_eq!(PurgeMode::parse("live"), PurgeMode::Live);
        assert_eq!(PurgeMode::parse("OFF"), PurgeMode::Off);
        assert_eq!(PurgeMode::parse(""), PurgeMode::DryRun);
        assert_eq!(PurgeMode::parse("lve"), PurgeMode::DryRun);
    }
}
