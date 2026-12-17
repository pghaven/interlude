//! Tests against a real Postgres. See `test_db`.

use crate::common::{db, test_db::TestDb};

#[tokio::test]
#[ignore = "needs the test Postgres"]
async fn the_server_matches_production() {
    let db = TestDb::blank().await;
    let show = |name: &'static str| {
        let pool = db.pool.clone();
        async move {
            sqlx::query_scalar::<_, String>(&format!("SHOW {name}"))
                .fetch_one(&pool)
                .await
                .unwrap()
        }
    };
    assert!(show("server_version_num").await.starts_with("16"));
    assert_eq!(show("server_encoding").await, "UTF8");
    assert_eq!(show("listen_addresses").await, "");

    let (collate, ctype, provider): (String, String, String) = sqlx::query_as(
        "SELECT datcollate, datctype, datlocprovider::text
         FROM pg_database WHERE datname = current_database()",
    )
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert_eq!(
        (collate.as_str(), ctype.as_str(), provider.as_str()),
        ("en_US.UTF-8", "en_US.UTF-8", "c")
    );

    let lowered: String = sqlx::query_scalar("SELECT lower('ÉTUDE')")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(lowered, "étude");
    db.close().await;
}

#[tokio::test]
#[ignore = "needs the test Postgres"]
async fn migrations_apply_and_a_second_run_changes_nothing() {
    let files = std::fs::read_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/migrations"))
        .unwrap()
        .filter(|f| f.as_ref().unwrap().path().extension() == Some("sql".as_ref()))
        .count() as i64;
    assert!(files >= 1, "{files} migration files");

    let db = TestDb::blank().await;
    for _ in 0..2 {
        db::migrate(&db.pool).await.unwrap();
        let (applied, succeeded): (i64, i64) = sqlx::query_as(
            "SELECT count(*), count(*) FILTER (WHERE success) FROM _sqlx_migrations",
        )
        .fetch_one(&db.pool)
        .await
        .unwrap();
        assert_eq!((applied, succeeded), (files, files));
    }
    db.close().await;
}

#[tokio::test]
#[ignore = "needs the test Postgres"]
async fn each_test_gets_its_own_database() {
    let (one, two) = (TestDb::migrated().await, TestDb::migrated().await);
    sqlx::query("INSERT INTO interlude_users (navidrome_username) VALUES ('u')")
        .execute(&one.pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO podcast_subscriptions (name, album_id, user_id) \
         SELECT 'A', 'a', id FROM interlude_users",
    )
    .execute(&one.pool)
    .await
    .unwrap();
    for (db, expected) in [(&one, 1), (&two, 0)] {
        let n: i64 = sqlx::query_scalar("SELECT count(*) FROM podcast_subscriptions")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        assert_eq!(n, expected);
    }
    one.close().await;
    two.close().await;
}

/// A connection that outlives the test, or a slow machine closing one, must not fail it.
#[tokio::test]
#[ignore = "needs the test Postgres"]
async fn closing_does_not_wait_for_other_connections() {
    let db = TestDb::migrated().await;
    let other = db.second_pool().await;
    db.close().await;
    let one: i32 = sqlx::query_scalar("SELECT 1")
        .fetch_one(&other)
        .await
        .unwrap();
    assert_eq!(one, 1);
    other.close().await;
}
