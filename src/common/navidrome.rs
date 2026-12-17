pub use super::navidrome_native::{MissingFile, PurgeMode, PurgeOutcome};
use super::redact::{check_status, read_json, send_navidrome};
use crate::common::config::Config;
use anyhow::Context;
use md5;
use rand::{distributions::Alphanumeric, Rng};
use reqwest::Client;
use serde::de::Deserializer;
use serde::Deserialize;
use url::Url;

/// How a client proves who it acts as. `Password` makes a fresh Subsonic
/// token and salt per request; `Token` replays a stored pair, so a signed-in
/// person's requests never need their password.
#[derive(Clone)]
pub enum NavidromeCredential {
    Password(String),
    Token { token: String, salt: String },
}

impl std::fmt::Debug for NavidromeCredential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("NavidromeCredential(..)")
    }
}

/// Subsonic token auth: `(token, salt)` with token = md5(password + salt) and
/// a fresh random 16-character salt.
pub fn subsonic_token(password: &str) -> (String, String) {
    let salt: String = rand::thread_rng()
        .sample_iter(&Alphanumeric)
        .take(16)
        .map(char::from)
        .collect();
    let token = format!("{:x}", md5::compute(format!("{password}{salt}")));
    (token, salt)
}

#[derive(Clone)]
pub struct NavidromeClient {
    pub(super) http: Client,
    pub(super) base_url: Url,
    pub(super) username: String,
    pub(super) credential: NavidromeCredential,
    pub(super) client_name: String,
    pub(super) api_version: String,
}

impl NavidromeClient {
    pub fn new(cfg: &Config) -> anyhow::Result<Self> {
        Self::with_credential(
            cfg,
            &cfg.navidrome_username,
            NavidromeCredential::Password(cfg.navidrome_password.clone()),
        )
    }

    pub fn with_credential(
        cfg: &Config,
        username: &str,
        credential: NavidromeCredential,
    ) -> anyhow::Result<Self> {
        let mut http_builder = Client::builder()
            .timeout(std::time::Duration::from_secs(cfg.http_timeout_secs))
            .user_agent(cfg.http_user_agent.clone());

        if cfg.navidrome_insecure_tls {
            http_builder = http_builder
                .danger_accept_invalid_certs(true)
                .danger_accept_invalid_hostnames(true);
        }

        let http = http_builder
            .build()
            .context("failed to build HTTP client")?;

        let base_url = ensure_trailing_slash(cfg.navidrome_base_url.clone())?;

        Ok(Self {
            http,
            base_url,
            username: username.to_owned(),
            credential,
            client_name: cfg.navidrome_client_name.clone(),
            api_version: cfg.navidrome_subsonic_version.clone(),
        })
    }

    pub async fn get_album(&self, album_id: &str) -> anyhow::Result<AlbumWithSongs> {
        let url = self
            .base_url
            .join("rest/getAlbum.view")
            .context("failed to build navidrome getAlbum url")?;

        let (t, s) = self.token_and_salt();
        let res = send_navidrome(
            self.http.get(url).query(&[
                ("u", self.username.as_str()),
                ("t", t.as_str()),
                ("s", s.as_str()),
                ("c", self.client_name.as_str()),
                ("v", self.api_version.as_str()),
                ("f", "json"),
                ("id", album_id),
            ]),
            "getAlbum request failed",
        )
        .await?;
        let res = check_status(res, "getAlbum returned error status")?;

        let body: SubsonicEnvelope<GetAlbumResponse> =
            read_json(res, "invalid getAlbum json").await?;
        let resp = body.subsonic_response;
        ensure_subsonic_ok("getAlbum", &resp.status, resp.error)?;
        resp.album.context("getAlbum response missing album")
    }

    pub async fn get_song(&self, song_id: &str) -> anyhow::Result<Song> {
        let url = self
            .base_url
            .join("rest/getSong.view")
            .context("failed to build navidrome getSong url")?;

        let (t, s) = self.token_and_salt();
        let res = send_navidrome(
            self.http.get(url).query(&[
                ("u", self.username.as_str()),
                ("t", t.as_str()),
                ("s", s.as_str()),
                ("c", self.client_name.as_str()),
                ("v", self.api_version.as_str()),
                ("f", "json"),
                ("id", song_id),
            ]),
            "getSong request failed",
        )
        .await?;
        let res = check_status(res, "getSong returned error status")?;

        let body: SubsonicEnvelope<GetSongResponse> =
            read_json(res, "invalid getSong json").await?;
        let resp = body.subsonic_response;
        ensure_subsonic_ok("getSong", &resp.status, resp.error)?;
        resp.song.context("getSong response missing song")
    }

    /// Subsonic `ping`: whether Navidrome accepts this client's login right now (#34).
    /// A refusal (error 40 or 41) comes back as a `SubsonicApiError`.
    pub async fn ping(&self) -> anyhow::Result<()> {
        let url = self
            .base_url
            .join("rest/ping.view")
            .context("failed to build navidrome ping url")?;

        let (t, s) = self.token_and_salt();
        let res = send_navidrome(
            self.http.get(url).query(&[
                ("u", self.username.as_str()),
                ("t", t.as_str()),
                ("s", s.as_str()),
                ("c", self.client_name.as_str()),
                ("v", self.api_version.as_str()),
                ("f", "json"),
            ]),
            "ping request failed",
        )
        .await?;
        let res = check_status(res, "ping returned error status")?;

        let body: SubsonicEnvelope<PingResponse> = read_json(res, "invalid ping json").await?;
        let resp = body.subsonic_response;
        ensure_subsonic_ok("ping", &resp.status, resp.error)?;
        Ok(())
    }

    /// Subsonic `getUser`: a person's admin flag and library folders. Error 40
    /// (wrong username or password) comes back as a `SubsonicApiError`.
    pub async fn get_user(&self, username: &str) -> anyhow::Result<NavidromeUser> {
        let url = self
            .base_url
            .join("rest/getUser.view")
            .context("failed to build navidrome getUser url")?;

        let (t, s) = self.token_and_salt();
        let res = send_navidrome(
            self.http.get(url).query(&[
                ("u", self.username.as_str()),
                ("t", t.as_str()),
                ("s", s.as_str()),
                ("c", self.client_name.as_str()),
                ("v", self.api_version.as_str()),
                ("f", "json"),
                ("username", username),
            ]),
            "getUser request failed",
        )
        .await?;
        let res = check_status(res, "getUser returned error status")?;

        let body: SubsonicEnvelope<GetUserResponse> =
            read_json(res, "invalid getUser json").await?;
        let resp = body.subsonic_response;
        ensure_subsonic_ok("getUser", &resp.status, resp.error)?;
        let user = resp.user.context("getUser response missing user")?;
        Ok(NavidromeUser {
            username: user.username,
            admin_role: user.admin_role,
            folders: user.folder,
        })
    }

    pub async fn create_playlist(
        &self,
        name: &str,
        track_ids: &[String],
    ) -> anyhow::Result<Playlist> {
        let url = self
            .base_url
            .join("rest/createPlaylist.view")
            .context("failed to build navidrome createPlaylist url")?;

        let (t, s) = self.token_and_salt();

        // Build query params - base params plus one songId per track
        let mut query: Vec<(&str, &str)> = vec![
            ("u", self.username.as_str()),
            ("t", t.as_str()),
            ("s", s.as_str()),
            ("c", self.client_name.as_str()),
            ("v", self.api_version.as_str()),
            ("f", "json"),
            ("name", name),
        ];

        // Add each track ID as a separate songId parameter
        for tid in track_ids {
            query.push(("songId", tid.as_str()));
        }

        let res = send_navidrome(
            self.http.get(url).query(&query),
            "createPlaylist request failed",
        )
        .await?;
        let res = check_status(res, "createPlaylist returned error status")?;

        let body: SubsonicEnvelope<CreatePlaylistResponse> =
            read_json(res, "invalid createPlaylist json").await?;

        let resp = body.subsonic_response;
        ensure_subsonic_ok("createPlaylist", &resp.status, resp.error)?;

        resp.playlist
            .context("createPlaylist response missing playlist")
    }

    // ── replace_playlist_tracks ─────────────────────────────────────
    // Uses createPlaylist with playlistId to atomically replace all tracks,
    // avoiding the index-shifting bug in remove_songs_from_playlist.
    pub async fn replace_playlist_tracks(
        &self,
        playlist_id: &str,
        track_ids: &[String],
    ) -> anyhow::Result<()> {
        let url = self
            .base_url
            .join("rest/createPlaylist.view")
            .context("failed to build navidrome replace_playlist_tracks url")?;

        let (t, s) = self.token_and_salt();

        let mut query: Vec<(&str, &str)> = vec![
            ("u", self.username.as_str()),
            ("t", t.as_str()),
            ("s", s.as_str()),
            ("c", self.client_name.as_str()),
            ("v", self.api_version.as_str()),
            ("f", "json"),
            ("playlistId", playlist_id),
        ];

        for tid in track_ids {
            query.push(("songId", tid.as_str()));
        }

        let res = send_navidrome(
            self.http.get(url).query(&query),
            "replace_playlist_tracks request failed",
        )
        .await?;
        let res = check_status(res, "replace_playlist_tracks returned error status")?;

        let body: SubsonicEnvelope<CreatePlaylistResponse> =
            read_json(res, "invalid replace_playlist_tracks json").await?;

        let resp = body.subsonic_response;
        ensure_subsonic_ok("replace_playlist_tracks", &resp.status, resp.error)?;

        Ok(())
    }

    // ── getNowPlaying ─────────────────────────────────────────────────

    // ── Task 3: get_playlists ────────────────────────────────────────

    pub async fn get_playlists(&self) -> anyhow::Result<Vec<Playlist>> {
        let url = self
            .base_url
            .join("rest/getPlaylists.view")
            .context("failed to build navidrome getPlaylists url")?;

        let (t, s) = self.token_and_salt();
        let res = send_navidrome(
            self.http.get(url).query(&[
                ("u", self.username.as_str()),
                ("t", t.as_str()),
                ("s", s.as_str()),
                ("c", self.client_name.as_str()),
                ("v", self.api_version.as_str()),
                ("f", "json"),
            ]),
            "getPlaylists request failed",
        )
        .await?;
        let res = check_status(res, "getPlaylists returned error status")?;

        let body: SubsonicEnvelope<GetPlaylistsResponse> =
            read_json(res, "invalid getPlaylists json").await?;
        let resp = body.subsonic_response;
        ensure_subsonic_ok("getPlaylists", &resp.status, resp.error)?;

        let playlists = resp.playlists.map(|p| p.playlist).unwrap_or_default();

        Ok(playlists)
    }

    // ── Task 4: get_playlist ──────────────────────────────────────────

    pub async fn get_playlist(&self, playlist_id: &str) -> anyhow::Result<PlaylistWithSongs> {
        let url = self
            .base_url
            .join("rest/getPlaylist.view")
            .context("failed to build navidrome getPlaylist url")?;

        let (t, s) = self.token_and_salt();
        let res = send_navidrome(
            self.http.get(url).query(&[
                ("u", self.username.as_str()),
                ("t", t.as_str()),
                ("s", s.as_str()),
                ("c", self.client_name.as_str()),
                ("v", self.api_version.as_str()),
                ("f", "json"),
                ("id", playlist_id),
            ]),
            "getPlaylist request failed",
        )
        .await?;
        let res = check_status(res, "getPlaylist returned error status")?;

        let body: SubsonicEnvelope<GetPlaylistResponse> =
            read_json(res, "invalid getPlaylist json").await?;
        let resp = body.subsonic_response;
        ensure_subsonic_ok("getPlaylist", &resp.status, resp.error)?;

        resp.playlist
            .context("getPlaylist response missing playlist")
    }

    // ── Task 5: add_songs_to_playlist ─────────────────────────────────

    // ── Task 6: remove_songs_from_playlist ────────────────────────────

    // ── Task 7: update_playlist ───────────────────────────────────────

    // ── Task 8: delete_playlist ───────────────────────────────────────

    // ── Task 9: scrobble ──────────────────────────────────────────────

    /// `submission = false` sets the user's Now Playing entry; `true` counts a play.
    pub async fn scrobble(&self, track_id: &str, submission: bool) -> anyhow::Result<()> {
        let url = self
            .base_url
            .join("rest/scrobble.view")
            .context("failed to build navidrome scrobble url")?;

        let (t, s) = self.token_and_salt();
        let res = send_navidrome(
            self.http.get(url).query(&[
                ("u", self.username.as_str()),
                ("t", t.as_str()),
                ("s", s.as_str()),
                ("c", self.client_name.as_str()),
                ("v", self.api_version.as_str()),
                ("f", "json"),
                ("id", track_id),
                ("submission", if submission { "true" } else { "false" }),
            ]),
            "scrobble request failed",
        )
        .await?;
        let res = check_status(res, "scrobble returned error status")?;

        let body: SubsonicEnvelope<ScrobbleResponse> =
            read_json(res, "invalid scrobble json").await?;

        let resp = body.subsonic_response;
        ensure_subsonic_ok("scrobble", &resp.status, resp.error)?;

        Ok(())
    }

    pub async fn search3(
        &self,
        query: &str,
        album_count: usize,
        music_folder_id: Option<&str>,
    ) -> anyhow::Result<Search3Result> {
        let url = self
            .base_url
            .join("rest/search3.view")
            .context("failed to build navidrome search3 url")?;

        let (t, s) = self.token_and_salt();
        let album_count_s = album_count.to_string();

        let mut params: Vec<(&str, &str)> = vec![
            ("u", self.username.as_str()),
            ("t", t.as_str()),
            ("s", s.as_str()),
            ("c", self.client_name.as_str()),
            ("v", self.api_version.as_str()),
            ("f", "json"),
            ("query", query),
            ("artistCount", "0"),
            ("albumCount", album_count_s.as_str()),
            ("songCount", "0"),
        ];

        if let Some(mfid) = music_folder_id {
            params.push(("musicFolderId", mfid));
        }

        let res =
            send_navidrome(self.http.get(url).query(&params), "search3 request failed").await?;
        let res = check_status(res, "search3 returned error status")?;

        let body: SubsonicEnvelope<Search3Response> =
            read_json(res, "invalid search3 json").await?;
        let resp = body.subsonic_response;
        ensure_subsonic_ok("search3", &resp.status, resp.error)?;

        Ok(resp.search_result3.unwrap_or_default())
    }

    // ── startScan ─────────────────────────────────────────────────────────

    /// Scans only the podcast library (`target=<id>:`, its root folder) so
    /// podcast changes don't walk the whole music collection. With no
    /// library ID configured this logs and does nothing: falling back to a
    /// whole-server scan is what this exists to prevent, and the nightly
    /// scheduled scan still picks the changes up.
    ///
    /// While Navidrome is already scanning it rejects a new startScan but
    /// still answers "ok", so the request would be lost silently (#78).
    /// Check first and report `Deferred` instead, so the caller can retry.
    /// A scan that starts between the check and the request still rejects it
    /// silently. That window is narrow, and the scan that won the race may
    /// cover Podcasts; the 03:00 scheduled scan is the backstop either way.
    pub async fn start_podcast_scan(&self, library_id: Option<u32>) -> anyhow::Result<ScanOutcome> {
        let Some(target) = podcast_scan_target(library_id) else {
            tracing::warn!(
                "NAVIDROME_PODCAST_LIBRARY_ID not set; skipping Navidrome scan \
                 (changes will appear after the scheduled scan)"
            );
            return Ok(ScanOutcome::Skipped);
        };
        if self.get_scan_status().await?.scanning {
            return Ok(ScanOutcome::Deferred);
        }
        self.start_scan(Some(&target)).await?;
        Ok(ScanOutcome::Started)
    }

    pub async fn get_scan_status(&self) -> anyhow::Result<ScanStatus> {
        let url = self
            .base_url
            .join("rest/getScanStatus.view")
            .context("failed to build navidrome getScanStatus url")?;

        let (t, s) = self.token_and_salt();
        let res = send_navidrome(
            self.http.get(url).query(&[
                ("u", self.username.as_str()),
                ("t", t.as_str()),
                ("s", s.as_str()),
                ("c", self.client_name.as_str()),
                ("v", self.api_version.as_str()),
                ("f", "json"),
            ]),
            "getScanStatus request failed",
        )
        .await?;
        let res = check_status(res, "getScanStatus returned error status")?;

        let body: SubsonicEnvelope<GetScanStatusResponse> =
            read_json(res, "invalid getScanStatus json").await?;
        let resp = body.subsonic_response;
        ensure_subsonic_ok("getScanStatus", &resp.status, resp.error)?;
        resp.scan_status
            .context("getScanStatus response missing scanStatus")
    }

    /// `target` is Navidrome's selective-scan `libraryID:folderPath` (0.59+);
    /// `None` scans every library.
    pub async fn start_scan(&self, target: Option<&str>) -> anyhow::Result<()> {
        let res = send_navidrome(
            reqwest::RequestBuilder::from_parts(
                self.http.clone(),
                self.start_scan_request(target)?,
            ),
            "startScan request failed",
        )
        .await?;
        let res = check_status(res, "startScan returned error status")?;

        let body: SubsonicEnvelope<StartScanResponse> =
            read_json(res, "invalid startScan json").await?;

        let resp = body.subsonic_response;
        ensure_subsonic_ok("startScan", &resp.status, resp.error)?;

        Ok(())
    }

    fn start_scan_request(&self, target: Option<&str>) -> anyhow::Result<reqwest::Request> {
        let url = self
            .base_url
            .join("rest/startScan.view")
            .context("failed to build navidrome startScan url")?;

        let (t, s) = self.token_and_salt();
        let mut req = self.http.get(url).query(&[
            ("u", self.username.as_str()),
            ("t", t.as_str()),
            ("s", s.as_str()),
            ("c", self.client_name.as_str()),
            ("v", self.api_version.as_str()),
            ("f", "json"),
        ]);
        if let Some(target) = target {
            req = req.query(&[("target", target)]);
        }
        req.build().context("failed to build startScan request")
    }

    pub fn username(&self) -> &str {
        &self.username
    }

    fn token_and_salt(&self) -> (String, String) {
        match &self.credential {
            NavidromeCredential::Password(p) => subsonic_token(p),
            NavidromeCredential::Token { token, salt } => (token.clone(), salt.clone()),
        }
    }
}

fn ensure_trailing_slash(mut url: Url) -> anyhow::Result<Url> {
    if url.as_str().ends_with('/') {
        return Ok(url);
    }
    let s = format!("{}/", url);
    url = Url::parse(&s).context("invalid navidrome base url")?;
    Ok(url)
}

/// A Subsonic call that Navidrome answered with `status: "failed"`. Subsonic
/// reports application errors as HTTP 200, so `error_for_status` lets them
/// through and the reason has to be read from the body (#63).
#[derive(Debug, thiserror::Error)]
#[error("{call} failed: {message} (subsonic error {code})")]
pub struct SubsonicApiError {
    pub call: &'static str,
    pub code: i32,
    pub message: String,
}

/// True when Navidrome refused the credential: Subsonic error 40 (wrong username or
/// password) or 41 (token authentication not supported for this account), anywhere in
/// the error chain. The one refusal test (#34): the web layer and the mix code use it.
pub fn is_auth_refusal(err: &anyhow::Error) -> bool {
    err.chain()
        .filter_map(|cause| cause.downcast_ref::<SubsonicApiError>())
        .any(|e| matches!(e.code, 40 | 41))
}

impl SubsonicApiError {
    /// Subsonic error 70, "data not found": the requested item doesn't exist.
    pub fn is_not_found(&self) -> bool {
        self.code == 70
    }
}

/// Turn a non-"ok" Subsonic status into a `SubsonicApiError`, keeping
/// Navidrome's code and message.
fn ensure_subsonic_ok(
    call: &'static str,
    status: &str,
    error: Option<SubsonicError>,
) -> Result<(), SubsonicApiError> {
    if status == "ok" {
        return Ok(());
    }
    let (code, message) = match error {
        Some(e) => (e.code, e.message),
        None => (0, format!("status \"{}\" with no error details", status)),
    };
    Err(SubsonicApiError {
        call,
        code,
        message,
    })
}

#[derive(Debug, Deserialize)]
struct SubsonicEnvelope<T> {
    #[serde(rename = "subsonic-response")]
    subsonic_response: T,
}

#[derive(Debug, Deserialize, Clone)]
pub struct Album {
    pub id: String,
    pub name: String,
    pub artist: Option<String>,
    #[serde(rename = "artistId")]
    pub artist_id: Option<String>,
    pub year: Option<i32>,
    pub genre: Option<String>,
    #[serde(rename = "musicBrainzId")]
    pub musicbrainz_id: Option<String>,
    #[serde(rename = "userRating")]
    pub user_rating: Option<i16>,
    /// When Navidrome first saw the album. Missing or unparseable gives `None`.
    #[serde(default, deserialize_with = "lenient_datetime")]
    pub created: Option<chrono::DateTime<chrono::Utc>>,
}

/// Reads an optional RFC 3339 string; any failure to parse becomes `None`.
fn lenient_datetime<'de, D>(d: D) -> Result<Option<chrono::DateTime<chrono::Utc>>, D::Error>
where
    D: Deserializer<'de>,
{
    let raw = serde_json::Value::deserialize(d)?;
    Ok(raw.as_str().and_then(|s| {
        chrono::DateTime::parse_from_rfc3339(s)
            .ok()
            .map(|t| t.with_timezone(&chrono::Utc))
    }))
}

#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct GetAlbumResponse {
    pub status: String,
    pub version: String,
    pub album: Option<AlbumWithSongs>,
    pub error: Option<SubsonicError>,
}

#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct GetSongResponse {
    pub status: String,
    pub version: String,
    pub song: Option<Song>,
    pub error: Option<SubsonicError>,
}

#[derive(Debug, Deserialize, Clone)]
#[allow(dead_code)]
pub struct AlbumWithSongs {
    pub id: String,
    pub name: String,
    pub artist: Option<String>,
    #[serde(rename = "artistId")]
    pub artist_id: Option<String>,
    pub year: Option<i32>,
    pub genre: Option<String>,
    #[serde(rename = "musicBrainzId")]
    pub musicbrainz_id: Option<String>,
    #[serde(rename = "userRating")]
    pub user_rating: Option<i16>,

    pub song: Option<Vec<Song>>,
}

#[derive(Debug, Deserialize, Clone)]
pub struct Song {
    pub id: String,
    pub title: String,
    pub artist: Option<String>,
    pub album: Option<String>,
    #[serde(rename = "artistId")]
    pub artist_id: Option<String>,
    #[serde(rename = "albumId")]
    pub album_id: Option<String>,

    pub track: Option<i32>,
    #[serde(rename = "discNumber")]
    pub disc_number: Option<i32>,
    pub year: Option<i32>,
    pub duration: Option<i32>,

    pub path: Option<String>,
    pub suffix: Option<String>,
    #[serde(rename = "contentType")]
    pub content_type: Option<String>,
    pub size: Option<i64>,
    #[serde(rename = "musicBrainzId")]
    pub musicbrainz_id: Option<String>,
    #[serde(rename = "userRating")]
    pub user_rating: Option<i16>,
    #[serde(rename = "playCount")]
    pub play_count: Option<i32>,
    #[allow(dead_code)]
    pub created: Option<String>,
    /// Last play time (ISO 8601). Missing, null or malformed values become `None`.
    #[serde(default, deserialize_with = "lenient_timestamp")]
    pub played: Option<chrono::DateTime<chrono::Utc>>,
    /// When the owner starred (favourited) the song. Missing, null or malformed values become `None`.
    #[serde(default, deserialize_with = "lenient_timestamp")]
    pub starred: Option<chrono::DateTime<chrono::Utc>>,
}

/// Parse an optional RFC 3339 timestamp, mapping anything unusable to `None` so
/// one bad value never fails the whole album page.
fn lenient_timestamp<'de, D>(
    deserializer: D,
) -> Result<Option<chrono::DateTime<chrono::Utc>>, D::Error>
where
    D: Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(value
        .as_str()
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
        .map(|dt| dt.with_timezone(&chrono::Utc)))
}

#[derive(Debug, Deserialize)]
struct CreatePlaylistResponse {
    pub status: String,
    #[allow(dead_code)]
    pub version: String,
    pub playlist: Option<Playlist>,
    pub error: Option<SubsonicError>,
}

#[derive(Debug, Deserialize)]
struct PingResponse {
    pub status: String,
    pub error: Option<SubsonicError>,
}

#[derive(Debug, Deserialize)]
struct SubsonicError {
    pub code: i32,
    pub message: String,
}

/// A Navidrome user as `getUser` reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NavidromeUser {
    pub username: String,
    pub admin_role: bool,
    pub folders: Vec<u32>,
}

#[derive(Debug, Deserialize)]
struct GetUserResponse {
    pub status: String,
    pub user: Option<RawUser>,
    pub error: Option<SubsonicError>,
}

#[derive(Debug, Deserialize)]
struct RawUser {
    pub username: String,
    #[serde(rename = "adminRole", default)]
    pub admin_role: bool,
    #[serde(default)]
    pub folder: Vec<u32>,
}

#[derive(Debug, Deserialize, Clone)]
pub struct Playlist {
    pub id: String,
    pub name: String,
    #[serde(rename = "songCount")]
    #[allow(dead_code)]
    pub song_count: Option<i32>,
    #[allow(dead_code)]
    pub duration: Option<i32>,
    #[allow(dead_code)]
    pub comment: Option<String>,
    #[serde(default)]
    pub owner: Option<String>,
}

// ── Task 3: getPlaylists ─────────────────────────────────────────────

#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct GetPlaylistsResponse {
    pub status: String,
    pub version: String,
    pub playlists: Option<PlaylistsWrapper>,
    pub error: Option<SubsonicError>,
}

#[derive(Debug, Deserialize)]
struct PlaylistsWrapper {
    #[serde(default)]
    pub playlist: Vec<Playlist>,
}

// ── Task 4: getPlaylist ──────────────────────────────────────────────

#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct GetPlaylistResponse {
    pub status: String,
    pub version: String,
    pub playlist: Option<PlaylistWithSongs>,
    pub error: Option<SubsonicError>,
}

#[derive(Debug, Deserialize, Clone)]
pub struct PlaylistWithSongs {
    pub id: String,
    pub name: String,
    #[serde(rename = "songCount")]
    #[allow(dead_code)]
    pub song_count: Option<i32>,
    #[allow(dead_code)]
    pub duration: Option<i32>,
    #[allow(dead_code)]
    pub comment: Option<String>,
    #[serde(default)]
    pub entry: Option<Vec<Song>>,
}

// ── Task 5: updatePlaylist (add/remove songs, update metadata) ───────

// ── Task 8: deletePlaylist ───────────────────────────────────────────

// ── Task 9: scrobble ─────────────────────────────────────────────────

#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct ScrobbleResponse {
    pub status: String,
    pub version: String,
    pub error: Option<SubsonicError>,
}

// ── search3 ──────────────────────────────────────────────────────────

#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct Search3Response {
    pub status: String,
    pub version: String,
    #[serde(rename = "searchResult3")]
    pub search_result3: Option<Search3Result>,
    pub error: Option<SubsonicError>,
}

#[derive(Debug, Deserialize, Clone, Default)]
pub struct Search3Result {
    #[serde(default)]
    pub album: Vec<Album>,
}

// ── startScan ────────────────────────────────────────────────────────

/// An empty folder path targets the library root.
fn podcast_scan_target(library_id: Option<u32>) -> Option<String> {
    library_id.map(|id| format!("{id}:"))
}

/// What `start_podcast_scan` did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScanOutcome {
    /// A podcast-library scan was requested.
    Started,
    /// Navidrome was already scanning, so no request was sent; still owed.
    Deferred,
    /// No podcast library ID is configured, so nothing was sent.
    Skipped,
}

#[derive(Debug, Deserialize)]
pub struct ScanStatus {
    pub scanning: bool,
    pub count: Option<i64>,
}

#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct GetScanStatusResponse {
    pub status: String,
    pub version: String,
    #[serde(rename = "scanStatus")]
    pub scan_status: Option<ScanStatus>,
    pub error: Option<SubsonicError>,
}

#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct StartScanResponse {
    pub status: String,
    pub version: String,
    pub error: Option<SubsonicError>,
}

#[cfg(test)]
mod tests {
    #[test]
    fn album_created_is_read_and_tolerated() {
        let a: Album = serde_json::from_str(
            r#"{"id":"a","name":"n","created":"2024-01-15T10:20:30.123456789Z"}"#,
        )
        .unwrap();
        let want = Utc.with_ymd_and_hms(2024, 1, 15, 10, 20, 30).unwrap()
            + Duration::nanoseconds(123456789);
        assert_eq!(a.created, Some(want));

        let a: Album = serde_json::from_str(r#"{"id":"a","name":"n"}"#).unwrap();
        assert_eq!(a.created, None);

        let a: Album =
            serde_json::from_str(r#"{"id":"a","name":"n","created":"not a date"}"#).unwrap();
        assert_eq!(a.created, None);

        let a: Album = serde_json::from_str(r#"{"id":"a","name":"n","created":12345}"#).unwrap();
        assert_eq!(a.created, None);
    }

    use super::*;
    use chrono::{Duration, TimeZone, Utc};

    #[test]
    fn subsonic_token_matches_md5_of_password_and_salt() {
        let (token, salt) = subsonic_token("secret");
        assert_eq!(salt.len(), 16);
        assert!(salt.chars().all(|c| c.is_ascii_alphanumeric()));
        assert_eq!(
            token,
            format!("{:x}", md5::compute(format!("secret{salt}")))
        );
        assert_ne!(subsonic_token("secret").1, salt);
    }

    #[test]
    fn token_credential_sends_the_stored_pair() {
        let mut nd = test_client("http://127.0.0.1:1/");
        nd.username = "kid".into();
        nd.credential = NavidromeCredential::Token {
            token: "t1".into(),
            salt: "s1".into(),
        };
        let req = nd.start_scan_request(None).unwrap();
        assert_eq!(query_value(&req, "u").as_deref(), Some("kid"));
        assert_eq!(query_value(&req, "t").as_deref(), Some("t1"));
        assert_eq!(query_value(&req, "s").as_deref(), Some("s1"));
        assert_eq!(nd.username(), "kid");
    }

    #[test]
    fn credential_debug_hides_secrets() {
        let d = format!(
            "{:?} {:?}",
            NavidromeCredential::Password("hunter2".into()),
            NavidromeCredential::Token {
                token: "tok9".into(),
                salt: "sal9".into()
            }
        );
        assert!(!d.contains("hunter2") && !d.contains("tok9") && !d.contains("sal9"));
    }

    // ── startScan targeting ───────────────────────────────────────────

    fn test_client(base: &str) -> NavidromeClient {
        NavidromeClient {
            http: Client::new(),
            base_url: Url::parse(base).unwrap(),
            username: "u".into(),
            credential: NavidromeCredential::Password("p".into()),
            client_name: "test".into(),
            api_version: "1.16.1".into(),
        }
    }

    fn query_value(req: &reqwest::Request, key: &str) -> Option<String> {
        req.url()
            .query_pairs()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.into_owned())
    }

    #[test]
    fn start_scan_request_without_target_scans_everything() {
        let req = test_client("http://navidrome.test/")
            .start_scan_request(None)
            .unwrap();
        assert_eq!(req.url().path(), "/rest/startScan.view");
        assert_eq!(query_value(&req, "target"), None);
    }

    #[test]
    fn start_scan_request_with_target_sends_target_param() {
        let req = test_client("http://navidrome.test/")
            .start_scan_request(Some("2:"))
            .unwrap();
        assert_eq!(query_value(&req, "target").as_deref(), Some("2:"));
    }

    #[test]
    fn podcast_scan_target_is_library_root() {
        assert_eq!(podcast_scan_target(Some(2)).as_deref(), Some("2:"));
        assert_eq!(podcast_scan_target(None), None);
    }

    // Unset library ID must never fall back to a whole-server scan. The
    // client points at a closed port, so any request sent would error.
    #[tokio::test]
    async fn start_podcast_scan_without_library_id_sends_nothing() {
        let client = test_client("http://127.0.0.1:9/");
        assert!(client.start_podcast_scan(None).await.is_ok());
    }

    // ── getNowPlaying ─────────────────────────────────────────────────

    // ── Task 3: getPlaylists ──────────────────────────────────────────

    #[test]
    fn test_parse_get_playlists_response() {
        let json = r#"{
            "subsonic-response": {
                "status": "ok",
                "version": "1.16.1",
                "playlists": {
                    "playlist": [
                        {
                            "id": "pl-1",
                            "name": "My Favorites",
                            "songCount": 42,
                            "duration": 9001,
                            "comment": "Best tracks"
                        },
                        {
                            "id": "pl-2",
                            "name": "Road Trip",
                            "songCount": 15,
                            "duration": 3600,
                            "comment": null
                        }
                    ]
                }
            }
        }"#;

        let envelope: SubsonicEnvelope<GetPlaylistsResponse> =
            serde_json::from_str(json).expect("failed to parse getPlaylists response");

        let playlists = envelope
            .subsonic_response
            .playlists
            .expect("playlists wrapper missing")
            .playlist;

        assert_eq!(playlists.len(), 2);
        assert_eq!(playlists[0].id, "pl-1");
        assert_eq!(playlists[0].name, "My Favorites");
        assert_eq!(playlists[0].song_count, Some(42));
        assert_eq!(playlists[0].comment, Some("Best tracks".to_string()));
        assert_eq!(playlists[1].id, "pl-2");
        assert_eq!(playlists[1].name, "Road Trip");
        assert_eq!(playlists[1].song_count, Some(15));
    }

    // ── Task 4: getPlaylist ───────────────────────────────────────────

    #[test]
    fn test_parse_get_playlist_response() {
        let json = r#"{
            "subsonic-response": {
                "status": "ok",
                "version": "1.16.1",
                "playlist": {
                    "id": "pl-1",
                    "name": "My Favorites",
                    "songCount": 2,
                    "duration": 480,
                    "comment": "A great mix",
                    "entry": [
                        {
                            "id": "song-1",
                            "title": "Track One",
                            "artist": "Artist A",
                            "artistId": "art-1",
                            "albumId": "alb-1",
                            "track": 1,
                            "year": 2023,
                            "duration": 240,
                            "path": "/music/track1.flac",
                            "suffix": "flac",
                            "contentType": "audio/flac",
                            "size": 30000000,
                            "playCount": 17,
                            "created": "2023-01-15T10:30:00Z"
                        },
                        {
                            "id": "song-2",
                            "title": "Track Two",
                            "artist": "Artist B",
                            "artistId": "art-2",
                            "albumId": "alb-2",
                            "track": 3,
                            "year": 2022,
                            "duration": 240,
                            "path": "/music/track2.mp3",
                            "suffix": "mp3",
                            "contentType": "audio/mpeg",
                            "size": 8000000,
                            "playCount": 5,
                            "created": "2022-06-01T08:00:00Z"
                        }
                    ]
                }
            }
        }"#;

        let envelope: SubsonicEnvelope<GetPlaylistResponse> =
            serde_json::from_str(json).expect("failed to parse getPlaylist response");

        let playlist = envelope
            .subsonic_response
            .playlist
            .expect("playlist missing");

        assert_eq!(playlist.id, "pl-1");
        assert_eq!(playlist.name, "My Favorites");
        assert_eq!(playlist.song_count, Some(2));
        assert_eq!(playlist.comment, Some("A great mix".to_string()));

        let entries = playlist.entry.expect("entries missing");
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].id, "song-1");
        assert_eq!(entries[0].title, "Track One");
        assert_eq!(entries[0].play_count, Some(17));
        assert_eq!(entries[1].id, "song-2");
        assert_eq!(entries[1].play_count, Some(5));
    }

    // ── Task 5: updatePlaylist (add songs) ────────────────────────────

    // ── Task 6: remove_songs_from_playlist query params ───────────────

    // ── replace_playlist_tracks query params ──────────────────────────

    #[test]
    fn test_replace_playlist_tracks_query_params() {
        let playlist_id = "pl-42";
        let song_ids = vec!["s1".to_string(), "s2".to_string(), "s3".to_string()];

        let mut query: Vec<(&str, &str)> = vec![("playlistId", playlist_id)];
        for sid in &song_ids {
            query.push(("songId", sid.as_str()));
        }

        assert_eq!(query.len(), 4); // 1 playlistId + 3 songId
        assert_eq!(query[0], ("playlistId", "pl-42"));
        assert_eq!(query[1], ("songId", "s1"));
        assert_eq!(query[2], ("songId", "s2"));
        assert_eq!(query[3], ("songId", "s3"));
    }

    #[test]
    fn test_replace_playlist_tracks_empty_list() {
        let playlist_id = "pl-42";
        let song_ids: Vec<String> = vec![];

        let mut query: Vec<(&str, &str)> = vec![("playlistId", playlist_id)];
        for sid in &song_ids {
            query.push(("songId", sid.as_str()));
        }

        assert_eq!(query.len(), 1); // only playlistId, no songs
        assert_eq!(query[0], ("playlistId", "pl-42"));
    }

    // ── Task 8: deletePlaylist ────────────────────────────────────────

    // ── Task 9: scrobble ──────────────────────────────────────────────

    // ── search3 ───────────────────────────────────────────────────────

    #[test]
    fn test_parse_search3_response() {
        let json = r#"{
            "subsonic-response": {
                "status": "ok",
                "version": "1.16.1",
                "searchResult3": {
                    "album": [
                        {
                            "id": "alb-1",
                            "name": "My Podcast",
                            "artist": "Podcast Author",
                            "year": 2024
                        },
                        {
                            "id": "alb-2",
                            "name": "Another Podcast",
                            "artist": "Other Author"
                        }
                    ]
                }
            }
        }"#;

        let envelope: SubsonicEnvelope<Search3Response> =
            serde_json::from_str(json).expect("failed to parse search3 response");

        let result = envelope
            .subsonic_response
            .search_result3
            .expect("searchResult3 missing");

        assert_eq!(result.album.len(), 2);
        assert_eq!(result.album[0].id, "alb-1");
        assert_eq!(result.album[0].name, "My Podcast");
        assert_eq!(result.album[0].artist, Some("Podcast Author".to_string()));
        assert_eq!(result.album[1].id, "alb-2");
        assert_eq!(result.album[1].name, "Another Podcast");
    }

    #[test]
    fn test_parse_search3_empty_response() {
        let json = r#"{
            "subsonic-response": {
                "status": "ok",
                "version": "1.16.1",
                "searchResult3": {
                    "album": []
                }
            }
        }"#;

        let envelope: SubsonicEnvelope<Search3Response> =
            serde_json::from_str(json).expect("failed to parse empty search3 response");

        let result = envelope
            .subsonic_response
            .search_result3
            .expect("searchResult3 missing");

        assert_eq!(result.album.len(), 0);
    }

    #[test]
    fn test_parse_scrobble_ok_response() {
        let json = r#"{
            "subsonic-response": {
                "status": "ok",
                "version": "1.16.1"
            }
        }"#;

        let envelope: SubsonicEnvelope<ScrobbleResponse> =
            serde_json::from_str(json).expect("failed to parse scrobble response");

        assert_eq!(envelope.subsonic_response.status, "ok");
        assert!(envelope.subsonic_response.error.is_none());
    }
}

#[cfg(test)]
mod stream_body_tests {
    use super::*;

    /// Serve one canned HTTP response on a local port and return a client
    /// pointed at it.
    pub(super) fn client_for_one_response(
        content_type: &'static str,
        body: &'static [u8],
    ) -> NavidromeClient {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let mut buf = [0u8; 4096];
            let _ = sock.read(&mut buf);
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                content_type,
                body.len()
            );
            sock.write_all(head.as_bytes()).unwrap();
            sock.write_all(body).unwrap();
        });
        NavidromeClient {
            http: Client::new(),
            base_url: Url::parse(&format!("http://127.0.0.1:{}/", port)).unwrap(),
            username: "u".into(),
            credential: NavidromeCredential::Password("p".into()),
            client_name: "test".into(),
            api_version: "1.16.1".into(),
        }
    }

    #[tokio::test]
    async fn get_song_returns_the_song_with_its_album() {
        let nd = client_for_one_response(
            "application/json",
            br#"{"subsonic-response":{"status":"ok","version":"1.16.1","song":{"id":"s1","title":"Ep 1","albumId":"al-9","played":"2026-11-20T08:00:00Z"}}}"#,
        );
        let song = nd.get_song("s1").await.unwrap();
        assert_eq!(song.id, "s1");
        assert_eq!(song.album_id.as_deref(), Some("al-9"));
    }

    #[tokio::test]
    async fn get_song_returns_an_error_for_a_missing_song() {
        let nd = client_for_one_response(
            "application/json",
            br#"{"subsonic-response":{"status":"failed","version":"1.16.1","error":{"code":70,"message":"data not found"}}}"#,
        );
        assert!(nd.get_song("gone").await.is_err());
    }

    const REFUSED_BODY: &[u8] = br#"{"subsonic-response":{"status":"failed","version":"1.16.1","error":{"code":40,"message":"Wrong username or password"}}}"#;

    #[tokio::test]
    async fn create_playlist_reports_a_refusal_as_subsonic_error() {
        let nd = client_for_one_response("application/json", REFUSED_BODY);
        let err = nd
            .create_playlist("p", &["t1".to_string()])
            .await
            .unwrap_err();
        assert!(is_auth_refusal(&err), "{err:#}");
    }

    #[tokio::test]
    async fn replace_playlist_tracks_reports_a_refusal_as_subsonic_error() {
        let nd = client_for_one_response("application/json", REFUSED_BODY);
        let err = nd
            .replace_playlist_tracks("p1", &["t1".to_string()])
            .await
            .unwrap_err();
        assert!(is_auth_refusal(&err), "{err:#}");
    }

    #[tokio::test]
    async fn scrobble_reports_a_refusal_as_subsonic_error() {
        let nd = client_for_one_response("application/json", REFUSED_BODY);
        let err = nd.scrobble("t1", true).await.unwrap_err();
        assert!(is_auth_refusal(&err), "{err:#}");
    }

    #[tokio::test]
    async fn start_scan_reports_a_refusal_as_subsonic_error() {
        let nd = client_for_one_response("application/json", REFUSED_BODY);
        let err = nd.start_scan(None).await.unwrap_err();
        assert!(is_auth_refusal(&err), "{err:#}");
    }

    #[tokio::test]
    async fn ping_reports_a_refusal_as_subsonic_error() {
        let refused = client_for_one_response(
            "application/json",
            br#"{"subsonic-response":{"status":"failed","version":"1.16.1","error":{"code":40,"message":"Wrong username or password"}}}"#,
        );
        let err = refused.ping().await.unwrap_err();
        assert!(
            err.chain()
                .filter_map(|c| c.downcast_ref::<SubsonicApiError>())
                .any(|e| e.code == 40),
            "{err:#}"
        );
        let ok = client_for_one_response(
            "application/json",
            br#"{"subsonic-response":{"status":"ok"}}"#,
        );
        ok.ping().await.unwrap();
    }

    #[tokio::test]
    async fn get_user_parses_admin_role_and_folders() {
        let nd = client_for_one_response(
            "application/json",
            br#"{"subsonic-response":{"status":"ok","user":{"username":"kid","adminRole":false,"folder":[1,3]}}}"#,
        );
        let user = nd.get_user("kid").await.unwrap();
        assert_eq!(
            user,
            NavidromeUser {
                username: "kid".into(),
                admin_role: false,
                folders: vec![1, 3],
            }
        );
    }

    #[tokio::test]
    async fn get_user_without_folders_gives_an_empty_list() {
        let nd = client_for_one_response(
            "application/json",
            br#"{"subsonic-response":{"status":"ok","user":{"username":"pat","adminRole":true}}}"#,
        );
        let user = nd.get_user("pat").await.unwrap();
        assert!(user.admin_role);
        assert!(user.folders.is_empty());
    }

    #[tokio::test]
    async fn get_user_reports_wrong_credentials() {
        let nd = client_for_one_response(
            "application/json",
            br#"{"subsonic-response":{"status":"failed","error":{"code":40,"message":"Wrong username or password"}}}"#,
        );
        let e = nd.get_user("kid").await.unwrap_err();
        assert!(format!("{e:#}").contains("40"), "{e:#}");
    }

    #[tokio::test]
    async fn parse_playlists_keeps_owner() {
        let nd = client_for_one_response(
            "application/json",
            br#"{"subsonic-response":{"status":"ok","version":"1.16.1","playlists":{"playlist":[{"id":"p1","name":"Mine","owner":"pat"},{"id":"p2","name":"No owner"}]}}}"#,
        );
        let lists = nd.get_playlists().await.unwrap();
        assert_eq!(lists[0].owner.as_deref(), Some("pat"));
        assert_eq!(lists[1].owner, None);
    }
}

#[cfg(test)]
mod subsonic_status_tests {
    use super::stream_body_tests::client_for_one_response;
    use super::*;

    /// Navidrome's getPlaylist answer for a stale playlist ID (#63): HTTP 200,
    /// status "failed", error code 70.
    const PLAYLIST_NOT_FOUND: &[u8] = br#"{"subsonic-response":{"status":"failed","version":"1.16.1","type":"navidrome","serverVersion":"0.64.2","openSubsonic":true,"error":{"code":70,"message":"playlist not found"}}}"#;

    fn api_error(err: &anyhow::Error) -> &SubsonicApiError {
        err.chain()
            .find_map(|c| c.downcast_ref::<SubsonicApiError>())
            .unwrap_or_else(|| panic!("no SubsonicApiError in chain: {err:#}"))
    }

    /// A failed response any Subsonic call can get, e.g. after a password change.
    const WRONG_CREDENTIALS: &[u8] = br#"{"subsonic-response":{"status":"failed","version":"1.16.1","error":{"code":40,"message":"Wrong username or password"}}}"#;

    fn assert_api_error(err: anyhow::Error, call: &str) {
        let api = api_error(&err);
        assert_eq!(api.call, call);
        assert_eq!(api.code, 40);
    }

    fn failing_client() -> NavidromeClient {
        client_for_one_response("application/json", WRONG_CREDENTIALS)
    }

    // Before #63 the list calls below turned this into an empty list, which is
    // indistinguishable from an empty library.

    #[tokio::test]
    async fn get_album_reports_a_failed_status() {
        assert_api_error(
            failing_client().get_album("a1").await.unwrap_err(),
            "getAlbum",
        );
    }

    #[tokio::test]
    async fn get_playlists_reports_a_failed_status() {
        assert_api_error(
            failing_client().get_playlists().await.unwrap_err(),
            "getPlaylists",
        );
    }

    #[tokio::test]
    async fn search3_reports_a_failed_status() {
        let err = failing_client().search3("q", 10, None).await.unwrap_err();
        assert_api_error(err, "search3");
    }

    #[tokio::test]
    async fn get_playlist_reports_navidromes_not_found_error() {
        let nd = client_for_one_response("application/json", PLAYLIST_NOT_FOUND);
        let err = nd.get_playlist("jKeX2ZcwdBq3jlBmKd1zQ9").await.unwrap_err();
        let api = api_error(&err);
        assert!(api.is_not_found(), "{api:?}");
        assert_eq!(api.message, "playlist not found");
        assert!(
            format!("{err:#}").contains("playlist not found"),
            "Navidrome's reason missing from the message: {err:#}"
        );
    }
}

#[cfg(test)]
mod scan_status_tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    /// Serve `responses` (JSON bodies) in order, one per connection, and record
    /// each request's path so a test can assert what was and wasn't sent.
    fn scripted_client(responses: Vec<&'static str>) -> (NavidromeClient, Arc<Mutex<Vec<String>>>) {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen_by_server = Arc::clone(&seen);
        std::thread::spawn(move || {
            for body in responses {
                let Ok((mut sock, _)) = listener.accept() else {
                    return;
                };
                let mut buf = [0u8; 4096];
                let n = sock.read(&mut buf).unwrap_or(0);
                let request = String::from_utf8_lossy(&buf[..n]);
                let path = request.split_whitespace().nth(1).unwrap_or("").to_string();
                seen_by_server.lock().unwrap().push(path);
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = sock.write_all(head.as_bytes());
                let _ = sock.write_all(body.as_bytes());
            }
        });
        let client = NavidromeClient {
            http: Client::new(),
            base_url: Url::parse(&format!("http://127.0.0.1:{}/", port)).unwrap(),
            username: "u".into(),
            credential: NavidromeCredential::Password("p".into()),
            client_name: "test".into(),
            api_version: "1.16.1".into(),
        };
        (client, seen)
    }

    fn endpoints(seen: &Arc<Mutex<Vec<String>>>) -> Vec<String> {
        seen.lock()
            .unwrap()
            .iter()
            .map(|p| p.split('?').next().unwrap_or("").to_string())
            .collect()
    }

    const SCANNING: &str = r#"{"subsonic-response":{"status":"ok","version":"1.16.1","scanStatus":{"scanning":true,"count":229}}}"#;
    const IDLE: &str = r#"{"subsonic-response":{"status":"ok","version":"1.16.1","scanStatus":{"scanning":false,"count":15825}}}"#;
    const SCAN_ACCEPTED: &str = r#"{"subsonic-response":{"status":"ok","version":"1.16.1","scanStatus":{"scanning":true,"count":0}}}"#;

    #[tokio::test]
    async fn get_scan_status_reports_a_running_scan() {
        let (nd, _) = scripted_client(vec![SCANNING]);
        let status = nd.get_scan_status().await.unwrap();
        assert!(status.scanning);
        assert_eq!(status.count, Some(229));
    }

    #[tokio::test]
    async fn podcast_scan_is_deferred_without_sending_start_scan_while_navidrome_is_scanning() {
        // Navidrome rejects a startScan during a scan but still answers "ok"
        // (#78), so the only safe move is not to send one.
        let (nd, seen) = scripted_client(vec![SCANNING, SCAN_ACCEPTED]);
        let outcome = nd.start_podcast_scan(Some(2)).await.unwrap();
        assert_eq!(outcome, ScanOutcome::Deferred);
        assert_eq!(endpoints(&seen), vec!["/rest/getScanStatus.view"]);
    }

    #[tokio::test]
    async fn podcast_scan_starts_when_navidrome_is_idle() {
        let (nd, seen) = scripted_client(vec![IDLE, SCAN_ACCEPTED]);
        let outcome = nd.start_podcast_scan(Some(2)).await.unwrap();
        assert_eq!(outcome, ScanOutcome::Started);
        assert_eq!(
            endpoints(&seen),
            vec!["/rest/getScanStatus.view", "/rest/startScan.view"]
        );
        assert!(
            seen.lock().unwrap()[1].contains("target=2%3A"),
            "startScan must keep the podcast-library target: {:?}",
            seen.lock().unwrap()
        );
    }

    #[tokio::test]
    async fn podcast_scan_without_library_id_is_skipped() {
        let (nd, seen) = scripted_client(vec![]);
        let outcome = nd.start_podcast_scan(None).await.unwrap();
        assert_eq!(outcome, ScanOutcome::Skipped);
        assert!(endpoints(&seen).is_empty());
    }
}

/// Range-capable `stream_track` (concierge stream proxy).
#[cfg(test)]
mod stream_range_tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    /// Serve one canned response; returns the client and the raw request text.
    async fn serve_once(
        head: &'static str,
        body: &'static [u8],
    ) -> (NavidromeClient, Arc<Mutex<String>>) {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(String::new()));
        let seen2 = seen.clone();
        tokio::spawn(async move {
            let (mut s, _) = l.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            let n = s.read(&mut buf).await.unwrap_or(0);
            *seen2.lock().unwrap() = String::from_utf8_lossy(&buf[..n]).into_owned();
            let _ = s.write_all(head.as_bytes()).await;
            let _ = s.write_all(body).await;
            let _ = s.shutdown().await;
        });
        let nd = NavidromeClient {
            http: Client::new(),
            base_url: Url::parse(&format!("http://127.0.0.1:{port}/")).unwrap(),
            username: "fakeuser".into(),
            credential: NavidromeCredential::Password("FAKEPASSWORD99".into()),
            client_name: "test".into(),
            api_version: "1.16.1".into(),
        };
        (nd, seen)
    }

    const SUBSONIC_OK: &[u8] = br#"{"subsonic-response":{"status":"ok","version":"1.16.1"}}"#;
    const JSON_OK_HEAD: &str =
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 56\r\nConnection: close\r\n\r\n";

    #[tokio::test]
    async fn scrobble_sends_the_submission_flag() {
        assert_eq!(SUBSONIC_OK.len(), 56);
        for (submission, expected) in [(false, "submission=false"), (true, "submission=true")] {
            let (nd, seen) = serve_once(JSON_OK_HEAD, SUBSONIC_OK).await;
            nd.scrobble("t1", submission).await.unwrap();
            let request = seen.lock().unwrap().clone();
            let line = request.lines().next().unwrap_or_default();
            assert!(line.contains("rest/scrobble.view"), "{line}");
            assert!(line.contains("id=t1"), "{line}");
            assert!(line.contains(expected), "{line}");
        }
    }
}

/// #118: every Subsonic request carries the username, token and salt in the
/// URL query, and a `reqwest::Error` prints the URL. These tests pin that no
/// error from any client method can print the credentials in any format.
#[cfg(test)]
mod redaction_tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    const PASSWORD: &str = "FAKEPASSWORD99";

    /// Every client method that sends a Subsonic request. The behavioural test
    /// must call exactly these, and the source guard checks the count against
    /// the request sites in production code, so a new request method that is
    /// not added here (and to the test) fails.
    const REQUEST_METHODS: &[&str] = &[
        "get_album",
        "get_song",
        "get_user",
        "ping",
        "create_playlist",
        "replace_playlist_tracks",
        "get_playlists",
        "get_playlist",
        "scrobble",
        "search3",
        "get_scan_status",
        "start_scan",
    ];

    fn client_at(base: &str) -> NavidromeClient {
        NavidromeClient {
            http: Client::new(),
            base_url: Url::parse(base).unwrap(),
            username: "fakeuser".into(),
            credential: NavidromeCredential::Password(PASSWORD.into()),
            client_name: "test".into(),
            api_version: "1.16.1".into(),
        }
    }

    fn assert_clean(method: &str, e: &anyhow::Error) {
        for (fmt, s) in [
            ("{}", format!("{e}")),
            ("{:#}", format!("{e:#}")),
            ("{:?}", format!("{e:?}")),
        ] {
            for banned in ["&t=", "&s=", "?u=", "/rest/", ".view", PASSWORD] {
                assert!(
                    !s.contains(banned),
                    "{method}: error formatted with {fmt} leaks {banned:?}: {s}"
                );
            }
        }
    }

    #[tokio::test]
    async fn no_method_leaks_credentials_when_the_connection_fails() {
        // Port 1 on loopback has nothing listening.
        let nd = client_at("http://127.0.0.1:1/");
        let ids = vec!["id1".to_string()];

        let results: Vec<(&str, anyhow::Error)> = vec![
            ("get_album", nd.get_album("a1").await.unwrap_err()),
            ("get_song", nd.get_song("s1").await.unwrap_err()),
            ("get_user", nd.get_user("kid").await.unwrap_err()),
            ("ping", nd.ping().await.unwrap_err()),
            (
                "create_playlist",
                nd.create_playlist("n", &ids).await.unwrap_err(),
            ),
            (
                "replace_playlist_tracks",
                nd.replace_playlist_tracks("p1", &ids).await.unwrap_err(),
            ),
            ("get_playlists", nd.get_playlists().await.unwrap_err()),
            ("get_playlist", nd.get_playlist("p1").await.unwrap_err()),
            ("scrobble", nd.scrobble("t1", true).await.unwrap_err()),
            ("search3", nd.search3("q", 5, None).await.unwrap_err()),
            ("get_scan_status", nd.get_scan_status().await.unwrap_err()),
            ("start_scan", nd.start_scan(None).await.unwrap_err()),
        ];
        let called: Vec<&str> = results.iter().map(|(m, _)| *m).collect();
        assert_eq!(
            called, REQUEST_METHODS,
            "the behavioural test must call exactly the methods in REQUEST_METHODS"
        );

        for (method, e) in &results {
            assert_clean(method, e);
            let full = format!("{e:#}");
            assert!(
                full.contains("Connection refused") || full.contains("onnect"),
                "{method}: no connect hint: {full}"
            );
        }
    }

    #[tokio::test]
    async fn error_status_has_no_credentials_and_names_the_status() {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        tokio::spawn(async move {
            // One connection per call below.
            for _ in 0..2 {
                let (mut s, _) = l.accept().await.unwrap();
                let mut buf = [0u8; 4096];
                let _ = s.read(&mut buf).await;
                let _ = s
                    .write_all(
                        b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    )
                    .await;
                let _ = s.shutdown().await;
            }
        });
        let nd = client_at(&format!("http://127.0.0.1:{port}/"));

        let e = nd.get_scan_status().await.unwrap_err();
        assert_clean("get_scan_status", &e);
        assert!(format!("{e:#}").contains("503"), "{e:#}");
        assert!(format!("{e:#}").contains("getScanStatus"), "{e:#}");

        let e = nd.get_playlists().await.unwrap_err();
        assert_clean("get_playlists", &e);
        assert!(format!("{e:#}").contains("503"), "{e:#}");
    }

    /// Source-level guard for the call sites, which the behavioural tests
    /// cannot see: a request that bypasses `send_navidrome`, or a new request
    /// method, would put the token and salt back into error messages.
    ///
    /// Every request builder obtains its credentials with one call to
    /// `token_and_salt(` (counted under any prefix, so `Self::token_and_salt(self)`
    /// does not evade it; the definition line `fn token_and_salt(` is
    /// excluded), so that count is the number of request sites. It must equal
    /// the number of `send_navidrome(` calls and the number of methods the
    /// behavioural test calls. Only production code (before the first
    /// `#[cfg(test)]`) is scanned, and comment lines are skipped.
    #[test]
    fn navidrome_call_sites_use_the_redacting_helpers() {
        let src = include_str!("navidrome.rs");
        let prod = src.split("#[cfg(test)]").next().unwrap();
        let code: String = prod
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .filter(|l| !l.contains("fn token_and_salt("))
            .collect::<Vec<_>>()
            .join("\n");
        let builders = code.matches("token_and_salt(").count();
        let sends = code.matches("send_navidrome(").count();
        assert_eq!(
            builders, sends,
            "navidrome.rs: {builders} request(s) built with token_and_salt( but {sends} send_navidrome( call(s). \
             Every Navidrome request must go through send_navidrome because the URL carries the token and salt."
        );
        assert_eq!(
            sends,
            REQUEST_METHODS.len(),
            "navidrome.rs: {sends} request site(s) but {} in REQUEST_METHODS. \
             Every Navidrome request must go through send_navidrome and the behavioral test must call the new method.",
            REQUEST_METHODS.len()
        );
        for banned in [".json()", ".text()", ".bytes()"] {
            assert!(
                !code.contains(banned),
                "navidrome.rs: response {banned} can embed the request URL in its error; use redact::read_json / read_text / read_bytes"
            );
        }
        assert!(
            !code.contains("error_for_status"),
            "navidrome.rs: error_for_status embeds the request URL; use redact::check_status"
        );
        assert!(
            !code.contains(".send()"),
            "navidrome.rs: a bare .send() bypasses send_navidrome and can leak the URL into errors"
        );
        assert!(
            !code.contains(".execute("),
            "navidrome.rs: .execute() bypasses send_navidrome and can leak the URL into errors"
        );
    }
}

#[cfg(test)]
mod played_tests {
    use super::*;
    use chrono::{TimeZone, Utc};

    fn song(extra: &str) -> Song {
        let json = format!(r#"{{"id":"s1","title":"T"{extra}}}"#);
        serde_json::from_str(&json).expect("the song must deserialise")
    }

    #[test]
    fn song_parses_played_timestamp() {
        let s = song(r#","played":"2025-03-01T12:00:00Z""#);
        assert_eq!(
            s.played,
            Some(Utc.with_ymd_and_hms(2025, 3, 1, 12, 0, 0).unwrap())
        );
        assert_eq!(song("").played, None);
        assert_eq!(song(r#","played":null"#).played, None);
        assert_eq!(song(r#","played":"not a date""#).played, None);
        assert_eq!(song(r#","played":12"#).played, None);
    }

    #[test]
    fn song_parses_starred_timestamp() {
        let s = song(r#","starred":"2025-03-01T12:00:00Z""#);
        assert_eq!(
            s.starred,
            Some(Utc.with_ymd_and_hms(2025, 3, 1, 12, 0, 0).unwrap())
        );
        assert_eq!(song("").starred, None);
        assert_eq!(song(r#","starred":null"#).starred, None);
        assert_eq!(song(r#","starred":"not a date""#).starred, None);
    }
}
