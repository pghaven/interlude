use std::env;
use std::path::PathBuf;

use anyhow::Context;
use url::Url;

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct PodcastConfig {
    pub staging_dir: PathBuf,
    pub media_dir: PathBuf,
    pub check_interval_minutes: u32,
    pub max_episodes_per_feed: i32,
    pub max_age_days: i32,
    pub max_concurrent_downloads: usize,
    pub max_retry_attempts: u32,
    pub retry_backoff_base_minutes: u32,
    pub feed_fetch_timeout_seconds: u64,
    pub download_timeout_seconds: u64,
    pub whisper_model: String,
    pub originals_dir: Option<PathBuf>,
    /// Navidrome's own root path for the podcast library (what `libraryPath`
    /// reports), which differs from `media_dir` when Interlude runs elsewhere.
    pub navidrome_library_path: String,
    /// `off`, `dry-run` (default) or `live`.
    pub missing_purge_mode: crate::common::navidrome::PurgeMode,
    /// Refuse to purge when more records than this are missing at once.
    pub missing_purge_max: usize,
}

#[derive(Clone)]
#[allow(dead_code)]
pub struct Config {
    pub app_env: String,
    pub http_timeout_secs: u64,
    pub http_user_agent: String,
    /// Lets feed fetches reach private and loopback addresses (#33). Never read from
    /// the environment: only the test config turns it on, for wiremock on 127.0.0.1.
    pub allow_private_fetch: bool,

    pub navidrome_base_url: Url,
    pub navidrome_username: String,
    pub navidrome_password: String,
    pub navidrome_client_name: String,
    pub navidrome_subsonic_version: String,
    pub navidrome_insecure_tls: bool,

    // Library holding Interlude's podcasts, so podcast changes can scan only
    // that library instead of the whole music collection.
    pub navidrome_podcast_library_id: Option<u32>,

    pub postgres_url: Option<String>,

    pub transcriber_base_url: Url,

    pub podcast_config: PodcastConfig,
}

fn redact<T>(value: &Option<T>) -> &'static str {
    if value.is_some() {
        "Some(\"<redacted>\")"
    } else {
        "None"
    }
}

struct Raw(&'static str);

impl std::fmt::Debug for Raw {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

// Hand-written so secrets (passwords, tokens, URLs that can embed passwords)
// never reach logs. Add every new field here; a test enforces it.
impl std::fmt::Debug for Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let secret = |o: &Option<String>| Raw(redact(o));
        f.debug_struct("Config")
            .field("app_env", &self.app_env)
            .field("http_timeout_secs", &self.http_timeout_secs)
            .field("http_user_agent", &self.http_user_agent)
            .field("allow_private_fetch", &self.allow_private_fetch)
            .field("navidrome_base_url", &self.navidrome_base_url)
            .field("navidrome_username", &self.navidrome_username)
            .field("navidrome_password", &Raw("<redacted>"))
            .field("navidrome_client_name", &self.navidrome_client_name)
            .field(
                "navidrome_subsonic_version",
                &self.navidrome_subsonic_version,
            )
            .field("navidrome_insecure_tls", &self.navidrome_insecure_tls)
            .field(
                "navidrome_podcast_library_id",
                &self.navidrome_podcast_library_id,
            )
            .field("postgres_url", &secret(&self.postgres_url))
            .field("transcriber_base_url", &self.transcriber_base_url)
            .field("podcast_config", &self.podcast_config)
            .finish()
    }
}

impl Config {
    pub fn from_env() -> anyhow::Result<Self> {
        let app_env = env_var("APP_ENV").unwrap_or_else(|_| "development".to_string());
        let http_timeout_secs = env_var("HTTP_TIMEOUT_SECS")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(30);
        let http_user_agent =
            env_var("HTTP_USER_AGENT").unwrap_or_else(|_| "interlude/0.1".to_string());

        let navidrome_base_url = parse_url_required("NAVIDROME_BASE_URL")?;
        let navidrome_username =
            env_var("NAVIDROME_USERNAME").context("NAVIDROME_USERNAME is required")?;
        let navidrome_password =
            env_var("NAVIDROME_PASSWORD").context("NAVIDROME_PASSWORD is required")?;
        let navidrome_client_name =
            env_var("NAVIDROME_CLIENT_NAME").unwrap_or_else(|_| "interlude".to_string());
        let navidrome_subsonic_version =
            env_var("NAVIDROME_SUBSONIC_VERSION").unwrap_or_else(|_| "1.16.1".to_string());
        let navidrome_insecure_tls = env_var("NAVIDROME_INSECURE_TLS")
            .ok()
            .map(|v| matches!(v.as_str(), "1" | "true" | "TRUE" | "yes" | "YES"))
            .unwrap_or(false);

        let navidrome_podcast_library_id = parse_u32_optional("NAVIDROME_PODCAST_LIBRARY_ID")?;

        let postgres_url = env_var("POSTGRES_URL").ok().filter(|s| !s.is_empty());
        let transcriber_base_url =
            parse_url_required_with_default("TRANSCRIBER_BASE_URL", "http://127.0.0.1:8089")?;

        let podcast_config = PodcastConfig {
            staging_dir: env_var("PODCAST_STAGING_DIR")
                .ok()
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("/tmp/podcast-staging")),
            media_dir: env_var("PODCAST_MEDIA_DIR")
                .ok()
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("/music/Podcasts")),
            check_interval_minutes: env_var("PODCAST_CHECK_INTERVAL_MINUTES")
                .ok()
                .and_then(|s| s.parse().ok())
                .unwrap_or(30),
            max_episodes_per_feed: env_var("PODCAST_MAX_EPISODES_PER_FEED")
                .ok()
                .and_then(|s| s.parse().ok())
                .unwrap_or(10),
            max_age_days: env_var("PODCAST_MAX_AGE_DAYS")
                .ok()
                .and_then(|s| s.parse().ok())
                .unwrap_or(30),
            max_concurrent_downloads: env_var("PODCAST_MAX_CONCURRENT_DOWNLOADS")
                .ok()
                .and_then(|s| s.parse().ok())
                .unwrap_or(5),
            max_retry_attempts: env_var("PODCAST_MAX_RETRY_ATTEMPTS")
                .ok()
                .and_then(|s| s.parse().ok())
                .unwrap_or(4),
            retry_backoff_base_minutes: env_var("PODCAST_RETRY_BACKOFF_BASE_MINUTES")
                .ok()
                .and_then(|s| s.parse().ok())
                .unwrap_or(5),
            feed_fetch_timeout_seconds: env_var("PODCAST_FEED_FETCH_TIMEOUT_SECONDS")
                .ok()
                .and_then(|s| s.parse().ok())
                .unwrap_or(30),
            download_timeout_seconds: env_var("PODCAST_DOWNLOAD_TIMEOUT_SECONDS")
                .ok()
                .and_then(|s| s.parse().ok())
                .unwrap_or(600),
            whisper_model: env_var("WHISPER_MODEL")
                .ok()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "large-v3".to_string()),
            originals_dir: env_var("PODCAST_ORIGINALS_DIR")
                .ok()
                .filter(|s| !s.is_empty())
                .map(PathBuf::from),
            navidrome_library_path: env_var("NAVIDROME_PODCAST_LIBRARY_PATH")
                .ok()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "/podcasts".to_string()),
            missing_purge_mode: crate::common::navidrome::PurgeMode::parse(
                &env_var("NAVIDROME_PURGE_MISSING_PODCASTS").unwrap_or_default(),
            ),
            missing_purge_max: env_var("NAVIDROME_PURGE_MISSING_MAX")
                .ok()
                .and_then(|s| s.parse().ok())
                .unwrap_or(100),
        };

        Ok(Self {
            app_env,
            http_timeout_secs,
            http_user_agent,
            allow_private_fetch: false,

            navidrome_base_url,
            navidrome_username,
            navidrome_password,
            navidrome_client_name,
            navidrome_subsonic_version,
            navidrome_insecure_tls,

            navidrome_podcast_library_id,

            postgres_url,

            transcriber_base_url,

            podcast_config,
        })
    }
}

fn env_var(key: &str) -> Result<String, env::VarError> {
    env::var(key)
}

fn parse_url_required(key: &str) -> anyhow::Result<Url> {
    let s = env_var(key).with_context(|| format!("{} is required", key))?;
    Url::parse(&s).with_context(|| format!("{} must be a valid URL", key))
}

fn parse_url_required_with_default(key: &str, default: &str) -> anyhow::Result<Url> {
    let s = env_var(key).unwrap_or_else(|_| default.to_string());
    Url::parse(&s).with_context(|| format!("{} must be a valid URL", key))
}

fn parse_u32_optional(key: &str) -> anyhow::Result<Option<u32>> {
    let s = env_var(key).ok().filter(|s| !s.trim().is_empty());
    match s {
        None => Ok(None),
        Some(s) => s
            .trim()
            .parse()
            .map(Some)
            .with_context(|| format!("{} must be a non-negative integer", key)),
    }
}

/// Environment helper shared by tests that build a `Config`.
#[cfg(test)]
pub(crate) mod test_env {
    // Config tests read the process environment, so they run one at a time.
    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    // Variables a test may set, or a developer's shell may hold, that change a default.
    const CLEARED_VARS: &[&str] = &["HTTP_USER_AGENT", "NAVIDROME_CLIENT_NAME"];

    pub(crate) fn with_clean_env<T>(vars: &[(&str, &str)], f: impl FnOnce() -> T) -> T {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        std::env::set_var("NAVIDROME_BASE_URL", "http://navidrome.test");
        std::env::set_var("NAVIDROME_USERNAME", "user");
        std::env::set_var("NAVIDROME_PASSWORD", "pw");
        for k in CLEARED_VARS {
            std::env::remove_var(k);
        }
        for (k, v) in vars {
            std::env::set_var(k, v);
        }
        let out = f();
        for k in CLEARED_VARS {
            std::env::remove_var(k);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::test_env::with_clean_env;
    use super::*;

    #[test]
    fn parse_u32_optional_absent_is_none() {
        std::env::remove_var("INTERLUDE_TEST_U32_OPT");
        assert_eq!(parse_u32_optional("INTERLUDE_TEST_U32_OPT").unwrap(), None);
    }

    #[test]
    fn parse_u32_optional_blank_is_none() {
        std::env::set_var("INTERLUDE_TEST_U32_OPT_BLANK", "  ");
        assert_eq!(
            parse_u32_optional("INTERLUDE_TEST_U32_OPT_BLANK").unwrap(),
            None
        );
        std::env::remove_var("INTERLUDE_TEST_U32_OPT_BLANK");
    }

    #[test]
    fn parse_u32_optional_valid_is_some() {
        std::env::set_var("INTERLUDE_TEST_U32_OPT_VALID", "2");
        assert_eq!(
            parse_u32_optional("INTERLUDE_TEST_U32_OPT_VALID").unwrap(),
            Some(2)
        );
        std::env::remove_var("INTERLUDE_TEST_U32_OPT_VALID");
    }

    // A typo must fail startup, not silently disable podcast scans.
    #[test]
    fn parse_u32_optional_invalid_errors() {
        std::env::set_var("INTERLUDE_TEST_U32_OPT_INVALID", "podcasts");
        let err = parse_u32_optional("INTERLUDE_TEST_U32_OPT_INVALID").unwrap_err();
        assert!(err.to_string().contains("INTERLUDE_TEST_U32_OPT_INVALID"));
        std::env::remove_var("INTERLUDE_TEST_U32_OPT_INVALID");
    }

    #[test]
    fn defaults_name_interlude() {
        let cfg = with_clean_env(&[], || Config::from_env().unwrap());
        assert_eq!(cfg.http_user_agent, "interlude/0.1");
        assert_eq!(cfg.navidrome_client_name, "interlude");
    }

    fn sentinel_config() -> Config {
        let mut cfg = with_clean_env(&[], || Config::from_env().unwrap());
        cfg.navidrome_password = "SENTINEL-nav-pw".into();
        cfg.postgres_url = Some("postgres://u:SENTINEL-pg@h/db".into());
        cfg
    }

    #[test]
    fn debug_output_contains_no_secret_values() {
        let cfg = sentinel_config();
        for out in [format!("{:?}", cfg), format!("{:#?}", cfg)] {
            assert!(!out.contains("SENTINEL"), "secret leaked: {out}");
            assert!(out.contains("<redacted>"));
        }
    }

    #[test]
    fn debug_impl_names_every_field() {
        let src = include_str!("config.rs");
        let struct_start = src
            .find(concat!("pub struct ", "Config {"))
            .expect("struct Config");
        let struct_body = &src[struct_start..];
        let struct_body = &struct_body[..struct_body.find("\n}\n").expect("struct end")];
        let fields: Vec<&str> = struct_body
            .lines()
            .map(str::trim)
            .filter_map(|l| l.strip_prefix("pub "))
            .filter(|l| !l.starts_with("struct "))
            .filter_map(|l| l.split(':').next())
            .collect();
        assert!(fields.len() > 10, "field extraction broke: {fields:?}");

        let impl_start = src
            .find(concat!("impl std::fmt::", "Debug for Config"))
            .expect("Debug impl");
        let impl_body = &src[impl_start..];
        let impl_body = &impl_body[..impl_body.find("\n}\n").expect("impl end")];
        // rustfmt may wrap `.field(` across lines, so compare without whitespace.
        let impl_body: String = impl_body.split_whitespace().collect();
        for f in fields {
            assert!(
                impl_body.contains(&format!(".field(\"{f}\"")),
                "Debug impl for Config is missing field {f}"
            );
        }
    }
}
