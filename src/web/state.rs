use crate::common::config::Config;
use crate::common::secret::SecretKey;
use crate::users::User;
use sqlx::PgPool;
use std::sync::Arc;

/// Shared application state for the interlude web server
#[derive(Clone)]
pub struct AppState {
    pub pool: PgPool,
    pub config: Arc<Config>,
    /// Opens the sealed Subsonic credential of a session.
    pub secret: Arc<SecretKey>,
    /// The env account (`NAVIDROME_USERNAME`); an API-key request acts as it. Its
    /// `is_admin` is captured at start-up and refreshed on the next restart.
    pub owner: User,
    /// `INTERLUDE_API_KEY`; `None` means only a session cookie gets in.
    pub api_key: Option<String>,
}

impl AppState {
    pub fn new(
        pool: PgPool,
        config: Config,
        secret: SecretKey,
        owner: User,
        api_key: Option<String>,
    ) -> Self {
        Self {
            pool,
            config: Arc::new(config),
            secret: Arc::new(secret),
            owner,
            api_key,
        }
    }
}
