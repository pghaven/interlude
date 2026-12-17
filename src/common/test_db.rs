//! The throwaway Postgres that database tests run against (#89).
//!
//! `scripts/ci/with-test-postgres.sh` makes the server and names its folder in
//! `INTERLUDE_TEST_PG_DIR`. CI runs on the production machine as its owner, so this
//! module connects only after proving the server is that one: the folder carries the
//! script's marker, the connection is the socket inside it, and the server's own data
//! directory is there too.
//!
//! Database tests live in `db_tests` files, are marked
//! `#[ignore = "needs the test Postgres"]`, and use `test_config`, never
//! `Config::from_env`.

use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU32, Ordering},
};

use sqlx::{
    postgres::{PgConnectOptions, PgPoolOptions, PgSslMode},
    PgPool,
};
use tokio::sync::OnceCell;
use url::Url;

use crate::{
    common::config::{Config, PodcastConfig},
    common::db,
    common::navidrome::PurgeMode,
};

const PREFIX: &str = "interlude-test-pg";
const ROOT: &str = "/tmp";
const USER: &str = "interlude_test";

/// The canonical path of `dir`, if it is a folder the script made directly under
/// `allowed_root`; otherwise why not.
pub fn verify_dir(dir: &Path, allowed_root: &Path) -> Result<PathBuf, String> {
    let shown = dir.display();
    let meta = fs::symlink_metadata(dir).map_err(|e| format!("{shown} is not a folder: {e}"))?;
    if meta.file_type().is_symlink() {
        return Err(format!("{shown} is a symlink"));
    }
    if !meta.is_dir() {
        return Err(format!("{shown} is not a folder"));
    }
    let real = dir
        .canonicalize()
        .map_err(|e| format!("{shown} cannot be resolved: {e}"))?;
    let root = allowed_root
        .canonicalize()
        .map_err(|e| format!("{} cannot be resolved: {e}", allowed_root.display()))?;
    if real.parent() != Some(root.as_path()) {
        return Err(format!("{shown} is not directly under {}", root.display()));
    }
    let name = real.file_name().and_then(|n| n.to_str()).unwrap_or("");
    if !name.starts_with(&format!("{PREFIX}.")) {
        return Err(format!("{shown} does not have the expected name"));
    }
    let marker = fs::read_to_string(real.join("marker")).unwrap_or_default();
    if marker.lines().next() != Some(PREFIX) {
        return Err(format!("{shown} has no valid marker"));
    }
    Ok(real)
}

/// The names that start with `PG`. sqlx reads those variables whatever the options
/// say, so a test refuses to run while any is set.
pub fn pg_vars_set<'a>(names: impl Iterator<Item = &'a str>) -> Vec<String> {
    names
        .filter(|n| n.starts_with("PG"))
        .map(str::to_string)
        .collect()
}

fn server_dir() -> PathBuf {
    let dir = std::env::var_os("INTERLUDE_TEST_PG_DIR").expect(
        "INTERLUDE_TEST_PG_DIR is not set: run database tests through \
         scripts/ci/with-test-postgres.sh",
    );
    let names: Vec<String> = std::env::vars_os()
        .map(|(k, _)| k.to_string_lossy().into_owned())
        .collect();
    let set = pg_vars_set(names.iter().map(String::as_str));
    assert!(
        set.is_empty(),
        "refusing to run database tests while {set:?} are set"
    );
    verify_dir(Path::new(&dir), Path::new(ROOT))
        .unwrap_or_else(|e| panic!("refusing to use the test Postgres: {e}"))
}

/// A pool on one database of the verified test server.
async fn connect(database: &str) -> PgPool {
    let dir = server_dir();
    let options = PgConnectOptions::new_without_pgpass()
        .socket(dir.join("sock"))
        .port(5432)
        .username(USER)
        .database(database)
        .ssl_mode(PgSslMode::Disable);
    let pool = PgPoolOptions::new()
        .max_connections(5)
        .connect_with(options)
        .await
        .expect("failed to connect to the test Postgres");
    let data: String = sqlx::query_scalar("SHOW data_directory")
        .fetch_one(&pool)
        .await
        .expect("failed to read the server's data directory");
    let data = Path::new(&data)
        .canonicalize()
        .expect("the server's data directory cannot be resolved");
    assert_eq!(
        data,
        dir.join("data"),
        "the server on the test socket is not the test server"
    );
    pool
}

async fn run_on_server(sql: &str) {
    let admin = connect("postgres").await;
    sqlx::query(sql)
        .execute(&admin)
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"));
    admin.close().await;
}

/// A database name no other test in this run uses.
fn fresh_name(kind: &str) -> String {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    format!("{kind}_{}_{n}", std::process::id())
}

/// The migrated database the others are copied from; one per test binary. Its pool is
/// closed first, because Postgres will not copy a database that is in use.
async fn template() -> &'static str {
    static TEMPLATE: OnceCell<String> = OnceCell::const_new();
    TEMPLATE
        .get_or_init(|| async {
            let name = fresh_name("template");
            run_on_server(&format!("CREATE DATABASE {name}")).await;
            let pool = connect(&name).await;
            db::migrate(&pool).await.expect("migrations failed");
            pool.close().await;
            name
        })
        .await
}

/// One test's own database, which stays until the server is removed. Call `close` at the
/// end.
pub struct TestDb {
    pub pool: PgPool,
    name: String,
}

impl TestDb {
    /// A database with every migration applied.
    pub async fn migrated() -> TestDb {
        let template = template().await;
        Self::create(&format!(" TEMPLATE {template}")).await
    }

    /// An empty database.
    pub async fn blank() -> TestDb {
        Self::create("").await
    }

    async fn create(clause: &str) -> TestDb {
        let name = fresh_name("test");
        run_on_server(&format!("CREATE DATABASE {name}{clause}")).await;
        let pool = connect(&name).await;
        TestDb { pool, name }
    }

    /// Another pool on the same database.
    pub async fn second_pool(&self) -> PgPool {
        connect(&self.name).await
    }

    /// Gives the connections back. The database is not dropped: that fails if a
    /// connection to it lingers, and the server is removed after the run anyway.
    pub async fn close(self) {
        self.pool.close().await;
    }
}

fn is_test_attribute(line: &str) -> bool {
    line.starts_with("#[tokio::test") || line == "#[test]"
}

/// Panics if a `db_tests` file breaks a rule: it must hold tests, every test must carry
/// the ignore mark on the line after its attribute, and it must not read the
/// environment's configuration or make its own connection. Call it from a plain test.
pub fn check_db_test_source(file: &str, src: &str) {
    check_isolation(file, src);
    let lines: Vec<&str> = src.lines().map(str::trim).collect();
    let mut tests = 0;
    for (i, line) in lines.iter().enumerate() {
        if is_test_attribute(line) {
            tests += 1;
            assert_eq!(
                lines.get(i + 1).copied(),
                Some(r#"#[ignore = "needs the test Postgres"]"#),
                "{file}: the test at line {} lacks the ignore mark",
                i + 1
            );
        }
    }
    assert!(tests > 0, "{file}: no database tests");
}

/// Panics if a file of rows that database tests share breaks the same rules. It must hold
/// no tests, since nothing checks that they carry the ignore mark.
pub fn check_db_fixture_source(file: &str, src: &str) {
    check_isolation(file, src);
    assert!(
        !src.lines().any(|l| is_test_attribute(l.trim())),
        "{file}: put database tests in a file of their own"
    );
}

fn check_isolation(file: &str, src: &str) {
    assert!(
        !src.contains("from_env"),
        "{file}: database tests must not use from_env; use test_config"
    );
    for own in [
        "db::connect",
        "PgPool::connect",
        "PgConnection",
        "PgConnectOptions",
        "PgPoolOptions",
        "postgres://",
        "postgresql://",
    ] {
        assert!(
            !src.contains(own),
            "{file}: database tests must use TestDb, not {own}"
        );
    }
}

/// A `Config` that reaches nothing: every URL is a closed port, there are no secrets,
/// and the podcast folders are inside `tmp`. Written out in full, so a new field does
/// not compile until it has a safe value here.
pub fn test_config(tmp: &Path) -> Config {
    let closed: Url = "http://127.0.0.1:9".parse().unwrap();
    Config {
        app_env: "test".into(),
        http_timeout_secs: 5,
        http_user_agent: "interlude-test".into(),
        allow_private_fetch: true,
        navidrome_base_url: closed.clone(),
        navidrome_username: "test".into(),
        navidrome_password: "test".into(),
        navidrome_client_name: "interlude-test".into(),
        navidrome_subsonic_version: "1.16.1".into(),
        navidrome_insecure_tls: false,
        navidrome_podcast_library_id: None,
        postgres_url: None,
        transcriber_base_url: closed,
        podcast_config: PodcastConfig {
            staging_dir: tmp.join("staging"),
            media_dir: tmp.join("media"),
            check_interval_minutes: 30,
            max_episodes_per_feed: 10,
            max_age_days: 30,
            max_concurrent_downloads: 1,
            max_retry_attempts: 3,
            retry_backoff_base_minutes: 1,
            feed_fetch_timeout_seconds: 5,
            download_timeout_seconds: 5,
            whisper_model: "test".into(),
            originals_dir: None,
            navidrome_library_path: "/test/podcasts".into(),
            missing_purge_mode: PurgeMode::Off,
            missing_purge_max: 0,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::symlink;

    /// A folder `name` under `root`, with `marker` as its marker text if given.
    fn folder(root: &Path, name: &str, marker: Option<&str>) -> PathBuf {
        let d = root.join(name);
        fs::create_dir(&d).unwrap();
        if let Some(text) = marker {
            fs::write(d.join("marker"), text).unwrap();
        }
        d
    }

    #[test]
    fn verify_dir_accepts_a_marked_folder() {
        let root = tempfile::tempdir().unwrap();
        let d = folder(
            root.path(),
            "interlude-test-pg.abc",
            Some("interlude-test-pg\n1\n"),
        );
        assert_eq!(
            verify_dir(&d, root.path()).unwrap(),
            d.canonicalize().unwrap()
        );
    }

    #[test]
    fn verify_dir_rejects() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let ok = Some("interlude-test-pg\n1\n");
        let r = root.path();

        let real = folder(r, "postgres-data", None);
        let link = r.join("interlude-test-pg.link");
        symlink(&real, &link).unwrap();
        let marked = folder(r, "interlude-test-pg.real", ok);
        let good_link = r.join("interlude-test-pg.good-link");
        symlink(&marked, &good_link).unwrap();
        let nested = folder(&marked, "interlude-test-pg.nested", ok);

        let cases = [
            (r.join("interlude-test-pg.gone"), "not a folder"),
            (folder(r, "other.abc", ok), "name"),
            (folder(r, "interlude-test-pg.nomark", None), "marker"),
            (
                folder(r, "interlude-test-pg.badmark", Some("something\n")),
                "marker",
            ),
            (link, "symlink"),
            (good_link, "symlink"),
            (
                folder(outside.path(), "interlude-test-pg.out", ok),
                "not directly under",
            ),
            (nested, "not directly under"),
        ];
        for (path, reason) in cases {
            let e = verify_dir(&path, r).unwrap_err();
            assert!(e.contains(reason), "{}: {e}", path.display());
        }
    }

    #[test]
    fn db_test_files_follow_the_rules() {
        check_db_test_source("db_tests.rs", include_str!("db_tests.rs"));
    }

    #[test]
    #[should_panic(expected = "must not use from_env")]
    fn a_db_test_using_the_environment_config_is_refused() {
        check_db_test_source("x.rs", "let cfg = Config::from_env();");
    }

    #[test]
    fn a_db_test_making_its_own_connection_is_refused() {
        for bad in [
            "db::connect(&cfg)",
            "PgPool::connect(url)",
            "PgConnectOptions::new()",
            "PgPoolOptions::new()",
            "PgConnection::connect(url)",
            "let u = \"postgres://h/db\";",
        ] {
            let src = format!("{bad}\n#[tokio::test]\n#[ignore = \"needs the test Postgres\"]\n");
            let r = std::panic::catch_unwind(|| check_db_test_source("x.rs", &src));
            assert!(r.is_err(), "{bad} was accepted");
        }
    }

    #[test]
    fn a_fixture_file_needs_no_tests_but_the_same_care() {
        check_db_fixture_source("x.rs", "pub async fn insert_track() {}");
        for bad in [
            "Config::from_env()",
            "PgPool::connect(url)",
            "    #[tokio::test]\n    async fn t() {}",
            "#[tokio::test(flavor = \"multi_thread\")]",
            "#[test]\nfn t() {}",
        ] {
            let r = std::panic::catch_unwind(|| check_db_fixture_source("x.rs", bad));
            assert!(r.is_err(), "{bad} was accepted");
        }
    }

    #[test]
    #[should_panic(expected = "line 2")]
    fn a_db_test_without_the_ignore_mark_is_refused() {
        check_db_test_source("x.rs", "\n#[tokio::test]\nasync fn t() {}\n");
    }

    #[test]
    #[should_panic(expected = "no database tests")]
    fn a_db_test_file_without_tests_is_refused() {
        check_db_test_source("x.rs", "//! Nothing here.");
    }

    #[test]
    fn any_pg_variable_is_reported() {
        let names = ["PATH", "PGHOST", "XPGHOST", "PGOPTIONS"];
        assert_eq!(pg_vars_set(names.into_iter()), ["PGHOST", "PGOPTIONS"]);
        assert!(pg_vars_set(["PATH"].into_iter()).is_empty());
    }

    #[test]
    fn the_test_config_cannot_reach_anything() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = test_config(tmp.path());
        for url in [&cfg.navidrome_base_url, &cfg.transcriber_base_url] {
            assert_eq!(url.as_str(), "http://127.0.0.1:9/");
        }
        assert_eq!(cfg.postgres_url, None);
        let p = &cfg.podcast_config;
        assert!(p.staging_dir.starts_with(tmp.path()) && p.media_dir.starts_with(tmp.path()));
        assert_eq!(p.originals_dir, None);
        assert!(matches!(p.missing_purge_mode, PurgeMode::Off));
        assert_ne!(p.staging_dir, p.media_dir);
    }
}
