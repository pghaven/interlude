//! Tests against a real Postgres (#89). See `crate::common::test_db`.

use std::path::Path;

use crate::common::test_db::TestDb;
use chrono::{DateTime, Duration, Utc};
use sqlx::PgPool;

use crate::podcast_worker_navidrome::{
    mark_episode_completed, record_move_failure, MoveFailureAction,
};

#[derive(Debug, PartialEq, sqlx::FromRow)]
struct Episode {
    status: String,
    retry_count: i32,
    error_message: Option<String>,
    staging_path: Option<String>,
    final_path: Option<String>,
    downloaded_at: Option<DateTime<Utc>>,
}

/// Two processed episodes that failed once before. Returns their ids.
async fn two_episodes(pool: &PgPool) -> (i32, i32) {
    let feed: i32 = sqlx::query_scalar(
        "INSERT INTO podcast_feeds (rss_url) VALUES ('http://127.0.0.1:9/feed') RETURNING id",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    let mut ids = Vec::new();
    for guid in ["moved", "other"] {
        let id: i32 = sqlx::query_scalar(
            "INSERT INTO podcast_episodes
               (feed_id, guid, status, retry_count, error_message, staging_path)
             VALUES ($1, $2, 'processed', 1, 'before', '/staging/e.mp3') RETURNING id",
        )
        .bind(feed)
        .bind(guid)
        .fetch_one(pool)
        .await
        .unwrap();
        ids.push(id);
    }
    (ids[0], ids[1])
}

async fn episode(pool: &PgPool, id: i32) -> Episode {
    sqlx::query_as(
        "SELECT status, retry_count, error_message, staging_path, final_path, downloaded_at
         FROM podcast_episodes WHERE id = $1",
    )
    .bind(id)
    .fetch_one(pool)
    .await
    .unwrap()
}

fn timeout() -> anyhow::Error {
    anyhow::Error::from(std::io::Error::from(std::io::ErrorKind::TimedOut)).context("copying")
}

#[tokio::test]
#[ignore = "needs the test Postgres"]
async fn a_retryable_move_stays_processed() {
    let db = TestDb::migrated().await;
    let (id, other) = two_episodes(&db.pool).await;
    let before = episode(&db.pool, other).await;

    let retry = MoveFailureAction::Retry { attempt: 2 };
    record_move_failure(&db.pool, id, &retry, &timeout())
        .await
        .unwrap();

    let expected = Episode {
        retry_count: 2,
        error_message: Some("Move timed out (attempt 2): copying: timed out".into()),
        ..episode(&db.pool, other).await
    };
    assert_eq!(episode(&db.pool, id).await, expected);
    assert_eq!(episode(&db.pool, other).await, before);
    db.close().await;
}

#[tokio::test]
#[ignore = "needs the test Postgres"]
async fn a_failed_move_is_marked_failed() {
    let db = TestDb::migrated().await;
    let (id, other) = two_episodes(&db.pool).await;
    let before = episode(&db.pool, other).await;

    record_move_failure(&db.pool, id, &MoveFailureAction::Fail, &timeout())
        .await
        .unwrap();

    let expected = Episode {
        status: "failed".into(),
        retry_count: 2,
        error_message: Some("Move failed: copying: timed out".into()),
        ..episode(&db.pool, other).await
    };
    assert_eq!(episode(&db.pool, id).await, expected);
    assert_eq!(episode(&db.pool, other).await, before);
    db.close().await;
}

#[tokio::test]
#[ignore = "needs the test Postgres"]
async fn a_completed_episode_resets_its_retries() {
    let db = TestDb::migrated().await;
    let (id, other) = two_episodes(&db.pool).await;
    let before = episode(&db.pool, other).await;

    mark_episode_completed(&db.pool, id, Path::new("/media/Show/e.mp3"))
        .await
        .unwrap();

    let done = episode(&db.pool, id).await;
    let downloaded_at = done.downloaded_at.expect("downloaded_at is set");
    assert!((Utc::now() - downloaded_at).abs() < Duration::seconds(30));
    let expected = Episode {
        status: "completed".into(),
        retry_count: 0,
        error_message: None,
        staging_path: Some("/staging/e.mp3".into()),
        final_path: Some("/media/Show/e.mp3".into()),
        downloaded_at: Some(downloaded_at),
    };
    assert_eq!(done, expected);
    assert_eq!(episode(&db.pool, other).await, before);
    db.close().await;
}

/// #72 item 3. A completed episode whose audio is gone loses its row and its
/// `.lrc` sidecar; an episode whose audio is still there keeps both.
#[tokio::test]
#[ignore = "needs the test Postgres"]
async fn a_stale_episode_loses_its_lrc_sidecar() {
    let db = TestDb::migrated().await;
    let dir = tempfile::tempdir().unwrap();
    let stale_audio = dir.path().join("stale.mp3");
    let stale_lrc = dir.path().join("stale.lrc");
    let kept_audio = dir.path().join("kept.mp3");
    let kept_lrc = dir.path().join("kept.lrc");
    std::fs::write(&stale_lrc, "[00:00.00] stale").unwrap();
    std::fs::write(&kept_audio, b"audio").unwrap();
    std::fs::write(&kept_lrc, "[00:00.00] kept").unwrap();

    let feed: i32 = sqlx::query_scalar(
        "INSERT INTO podcast_feeds (rss_url) VALUES ('http://127.0.0.1:9/feed') RETURNING id",
    )
    .fetch_one(&db.pool)
    .await
    .unwrap();
    for (guid, path) in [("stale", &stale_audio), ("kept", &kept_audio)] {
        sqlx::query(
            "INSERT INTO podcast_episodes (feed_id, guid, status, final_path)
             VALUES ($1, $2, 'completed', $3)",
        )
        .bind(feed)
        .bind(guid)
        .bind(path.to_str().unwrap())
        .execute(&db.pool)
        .await
        .unwrap();
    }

    let removed =
        crate::podcast_worker_cleanup::remove_stale_completed_episodes(&db.pool, dir.path())
            .await
            .unwrap();

    assert_eq!(removed, 1);
    let guids: Vec<String> = sqlx::query_scalar("SELECT guid FROM podcast_episodes")
        .fetch_all(&db.pool)
        .await
        .unwrap();
    assert_eq!(guids, vec!["kept".to_string()]);
    assert!(
        !stale_lrc.exists(),
        "the stale episode's sidecar is removed"
    );
    assert!(kept_lrc.exists(), "a live episode's sidecar is kept");
    assert!(kept_audio.exists(), "a live episode's audio is kept");
    db.close().await;
}

/// #262. When the media folder is missing (an unmounted NAS) every file looks
/// gone, so the stale cleanup must remove nothing rather than forget and
/// tombstone every episode.
#[tokio::test]
#[ignore = "needs the test Postgres"]
async fn a_missing_media_dir_removes_no_stale_episode() {
    let db = TestDb::migrated().await;
    let dir = tempfile::tempdir().unwrap();
    let media_dir = dir.path().join("Podcasts");
    let feed: i32 = sqlx::query_scalar(
        "INSERT INTO podcast_feeds (rss_url) VALUES ('http://127.0.0.1:9/feed') RETURNING id",
    )
    .fetch_one(&db.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO podcast_episodes (feed_id, guid, status, final_path)
         VALUES ($1, 'gone', 'completed', $2)",
    )
    .bind(feed)
    .bind(media_dir.join("Show/gone.mp3").to_str().unwrap())
    .execute(&db.pool)
    .await
    .unwrap();

    let removed =
        crate::podcast_worker_cleanup::remove_stale_completed_episodes(&db.pool, &media_dir)
            .await
            .unwrap();

    assert_eq!(removed, 0);
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM podcast_episodes")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(rows, 1, "the episode row is kept");
    let tombstones: i64 = sqlx::query_scalar("SELECT count(*) FROM podcast_episode_tombstones")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(tombstones, 0, "no tombstone is written");
    db.close().await;
}

/// #262. A completed episode whose stored path is outside the media folder
/// (the old mount after a NAS move) is left alone; a missing file inside the
/// folder is still removed.
#[tokio::test]
#[ignore = "needs the test Postgres"]
async fn a_stale_cleanup_leaves_paths_outside_the_media_dir_alone() {
    let db = TestDb::migrated().await;
    let dir = tempfile::tempdir().unwrap();
    let media_dir = dir.path().join("Podcasts");
    std::fs::create_dir_all(media_dir.join("Show")).unwrap();
    std::fs::write(media_dir.join("Show/kept.mp3"), b"audio").unwrap();
    let feed: i32 = sqlx::query_scalar(
        "INSERT INTO podcast_feeds (rss_url) VALUES ('http://127.0.0.1:9/feed') RETURNING id",
    )
    .fetch_one(&db.pool)
    .await
    .unwrap();
    for (guid, path) in [
        ("outside", dir.path().join("OldMount/Show/outside.mp3")),
        ("inside", media_dir.join("Show/inside.mp3")),
    ] {
        sqlx::query(
            "INSERT INTO podcast_episodes (feed_id, guid, status, final_path)
             VALUES ($1, $2, 'completed', $3)",
        )
        .bind(feed)
        .bind(guid)
        .bind(path.to_str().unwrap())
        .execute(&db.pool)
        .await
        .unwrap();
    }

    let removed =
        crate::podcast_worker_cleanup::remove_stale_completed_episodes(&db.pool, &media_dir)
            .await
            .unwrap();

    assert_eq!(removed, 1);
    let guids: Vec<String> = sqlx::query_scalar("SELECT guid FROM podcast_episodes")
        .fetch_all(&db.pool)
        .await
        .unwrap();
    assert_eq!(guids, vec!["outside".to_string()]);
    let tombstoned: Vec<String> = sqlx::query_scalar("SELECT guid FROM podcast_episode_tombstones")
        .fetch_all(&db.pool)
        .await
        .unwrap();
    assert_eq!(tombstoned, vec!["inside".to_string()]);
    db.close().await;
}

/// #72 item 2. Every row with a `final_path` claims its file, whatever its
/// status; a row without one (still downloading) claims nothing.
#[tokio::test]
#[ignore = "needs the test Postgres"]
async fn every_stored_final_path_is_tracked() {
    let db = TestDb::migrated().await;
    let feed: i32 = sqlx::query_scalar(
        "INSERT INTO podcast_feeds (rss_url) VALUES ('http://127.0.0.1:9/feed') RETURNING id",
    )
    .fetch_one(&db.pool)
    .await
    .unwrap();
    for (guid, status, path) in [
        ("done", "completed", Some("/media/Show/done.mp3")),
        ("redo", "reprocessing", Some("/media/Show/redo.mp3")),
        ("new", "downloading", None),
    ] {
        sqlx::query(
            "INSERT INTO podcast_episodes (feed_id, guid, status, final_path)
             VALUES ($1, $2, $3, $4)",
        )
        .bind(feed)
        .bind(guid)
        .bind(status)
        .bind(path)
        .execute(&db.pool)
        .await
        .unwrap();
    }

    let mut paths = crate::podcast_untracked::tracked_final_paths(&db.pool)
        .await
        .unwrap();
    paths.sort();

    assert_eq!(paths, vec!["/media/Show/done.mp3", "/media/Show/redo.mp3"]);
    db.close().await;
}

// ── #261 feed removal ─────────────────────────────────────────────────────────

/// A feed, with `rss_url` made unique by `name`. Returns its id.
async fn feed_named(pool: &PgPool, name: &str) -> i32 {
    sqlx::query_scalar("INSERT INTO podcast_feeds (rss_url, title) VALUES ($1, $2) RETURNING id")
        .bind(format!("http://127.0.0.1:9/{name}"))
        .bind(name)
        .fetch_one(pool)
        .await
        .unwrap()
}

/// An episode of `feed`; `final_path` set means it has a file on the NAS.
async fn episode_of(pool: &PgPool, feed: i32, guid: &str, final_path: Option<&str>) -> i32 {
    sqlx::query_scalar(
        "INSERT INTO podcast_episodes (feed_id, guid, status, final_path)
         VALUES ($1, $2, $3, $4) RETURNING id",
    )
    .bind(feed)
    .bind(guid)
    .bind(if final_path.is_some() {
        "completed"
    } else {
        "pending"
    })
    .bind(final_path)
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn remove_requested_at(pool: &PgPool, feed: i32) -> Option<DateTime<Utc>> {
    sqlx::query_scalar("SELECT remove_requested_at FROM podcast_feeds WHERE id = $1")
        .bind(feed)
        .fetch_one(pool)
        .await
        .unwrap()
}

/// Requesting a removal marks only that feed, counts its episodes, keeps the
/// time of an earlier request, and finds nothing for an unknown feed.
#[tokio::test]
#[ignore = "needs the test Postgres"]
async fn request_removal_marks_only_that_feed() {
    use crate::podcast_feed_removal::{request_removal, RemovalSummary};
    let db = TestDb::migrated().await;
    let gone = feed_named(&db.pool, "gone").await;
    let kept = feed_named(&db.pool, "kept").await;
    episode_of(&db.pool, gone, "a", Some("/media/Gone/a.mp3")).await;
    episode_of(&db.pool, gone, "b", None).await;
    episode_of(&db.pool, kept, "c", Some("/media/Kept/c.mp3")).await;

    let summary = request_removal(&db.pool, gone).await.unwrap();

    assert_eq!(
        summary,
        Some(RemovalSummary {
            title: Some("gone".into()),
            episodes: 2
        })
    );
    let first = remove_requested_at(&db.pool, gone)
        .await
        .expect("gone is marked");
    assert_eq!(remove_requested_at(&db.pool, kept).await, None);
    request_removal(&db.pool, gone).await.unwrap();
    assert_eq!(remove_requested_at(&db.pool, gone).await, Some(first));
    assert_eq!(request_removal(&db.pool, kept + 100).await.unwrap(), None);
    db.close().await;
}

/// The preview counts the feed's episodes and those with a file, and changes
/// nothing.
#[tokio::test]
#[ignore = "needs the test Postgres"]
async fn removal_preview_counts_and_changes_nothing() {
    use crate::podcast_feed_removal::{removal_preview, RemovalPreview};
    let db = TestDb::migrated().await;
    let gone = feed_named(&db.pool, "gone").await;
    let other = feed_named(&db.pool, "other").await;
    episode_of(&db.pool, gone, "a", Some("/media/Gone/a.mp3")).await;
    episode_of(&db.pool, gone, "b", None).await;
    episode_of(&db.pool, other, "c", Some("/media/Other/c.mp3")).await;

    let preview = removal_preview(&db.pool, gone).await.unwrap();

    assert_eq!(
        preview,
        Some(RemovalPreview {
            title: Some("gone".into()),
            episodes: 2,
            files: 1
        })
    );
    assert_eq!(remove_requested_at(&db.pool, gone).await, None);
    assert_eq!(removal_preview(&db.pool, other + 100).await.unwrap(), None);
    db.close().await;
}

/// The worker phase marks every episode of a removing feed for deletion,
/// keeping an earlier request's time, and touches no other feed's episodes.
#[tokio::test]
#[ignore = "needs the test Postgres"]
async fn process_feed_removals_marks_every_episode_of_a_removing_feed() {
    let db = TestDb::migrated().await;
    let gone = feed_named(&db.pool, "gone").await;
    let kept = feed_named(&db.pool, "kept").await;
    let a = episode_of(&db.pool, gone, "a", Some("/media/Gone/a.mp3")).await;
    let b = episode_of(&db.pool, gone, "b", None).await;
    let c = episode_of(&db.pool, kept, "c", Some("/media/Kept/c.mp3")).await;
    let earlier = Utc::now() - Duration::hours(2);
    sqlx::query("UPDATE podcast_episodes SET delete_requested_at = $1 WHERE id = $2")
        .bind(earlier)
        .bind(a)
        .execute(&db.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE podcast_feeds SET remove_requested_at = now() WHERE id = $1")
        .bind(gone)
        .execute(&db.pool)
        .await
        .unwrap();

    let deleted = crate::podcast_feed_removal::process_feed_removals(&db.pool)
        .await
        .unwrap();

    assert_eq!(deleted, 0, "the feed still has episodes");
    let requested = |id: i32| {
        let pool = db.pool.clone();
        async move {
            sqlx::query_scalar::<_, Option<DateTime<Utc>>>(
                "SELECT delete_requested_at FROM podcast_episodes WHERE id = $1",
            )
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };
    let a_at = requested(a).await.expect("a stays requested");
    assert!(
        (a_at - earlier).abs() < Duration::seconds(1),
        "a keeps its time"
    );
    assert!(requested(b).await.is_some(), "b is marked");
    assert_eq!(
        requested(c).await,
        None,
        "another feed's episode is untouched"
    );
    db.close().await;
}

/// A removing feed with no episodes left is deleted; a feed with no episodes
/// that is not being removed is kept.
#[tokio::test]
#[ignore = "needs the test Postgres"]
async fn process_feed_removals_deletes_an_emptied_feed() {
    let db = TestDb::migrated().await;
    let gone = feed_named(&db.pool, "gone").await;
    let quiet = feed_named(&db.pool, "quiet").await;
    sqlx::query("UPDATE podcast_feeds SET remove_requested_at = now() WHERE id = $1")
        .bind(gone)
        .execute(&db.pool)
        .await
        .unwrap();

    let deleted = crate::podcast_feed_removal::process_feed_removals(&db.pool)
        .await
        .unwrap();

    assert_eq!(deleted, 1);
    let ids: Vec<i32> = sqlx::query_scalar("SELECT id FROM podcast_feeds ORDER BY id")
        .fetch_all(&db.pool)
        .await
        .unwrap();
    assert_eq!(ids, vec![quiet]);
    db.close().await;
}

/// A feed being removed is never due for a check; a feed that is not is.
#[tokio::test]
#[ignore = "needs the test Postgres"]
async fn feeds_due_skips_a_removing_feed() {
    let db = TestDb::migrated().await;
    let gone = feed_named(&db.pool, "gone").await;
    let due = feed_named(&db.pool, "due").await;
    sqlx::query("UPDATE podcast_feeds SET remove_requested_at = now() WHERE id = $1")
        .bind(gone)
        .execute(&db.pool)
        .await
        .unwrap();

    let feeds = crate::podcast_worker_feed::feeds_due(&db.pool)
        .await
        .unwrap();

    let ids: Vec<i32> = feeds.iter().map(|f| f.id).collect();
    assert_eq!(ids, vec![due]);
    db.close().await;
}

/// Only a URL whose feed is being removed counts as being removed.
#[tokio::test]
#[ignore = "needs the test Postgres"]
async fn is_being_removed_matches_only_a_removing_feed() {
    use crate::podcast_feed_removal::is_being_removed;
    let db = TestDb::migrated().await;
    let gone = feed_named(&db.pool, "gone").await;
    feed_named(&db.pool, "kept").await;
    sqlx::query("UPDATE podcast_feeds SET remove_requested_at = now() WHERE id = $1")
        .bind(gone)
        .execute(&db.pool)
        .await
        .unwrap();

    assert!(is_being_removed(&db.pool, "http://127.0.0.1:9/gone")
        .await
        .unwrap());
    assert!(!is_being_removed(&db.pool, "http://127.0.0.1:9/kept")
        .await
        .unwrap());
    assert!(!is_being_removed(&db.pool, "http://127.0.0.1:9/never")
        .await
        .unwrap());
    db.close().await;
}

/// `last_episode_played_at` of a subscription's (only) mix row.
async fn last_played(pool: &PgPool, subscription_id: i32) -> Option<DateTime<Utc>> {
    sqlx::query_scalar(
        "SELECT last_episode_played_at FROM podcast_mix_subscriptions WHERE subscription_id = $1",
    )
    .bind(subscription_id)
    .fetch_one(pool)
    .await
    .unwrap()
}

/// Discovery subscriptions on the given albums, all in one new mix of one new user.
/// Returns the user's id and the subscription ids.
async fn discovery_subscriptions(pool: &PgPool, albums: &[&str]) -> (i32, Vec<i32>) {
    use crate::podcast_config::{add_subscription, add_subscription_to_mix, create_mix};
    let user = crate::users::upsert_user(pool, "listener", false)
        .await
        .unwrap()
        .id;
    let mix = create_mix(
        pool,
        user,
        "Test mix",
        "pl-music",
        "Podcasts - Test",
        1,
        3,
        2,
    )
    .await
    .unwrap();
    let mut ids = Vec::new();
    for album in albums {
        let sub = add_subscription(pool, user, album, album, "latest")
            .await
            .unwrap();
        add_subscription_to_mix(pool, user, mix.id, sub.id, "discovery")
            .await
            .unwrap();
        ids.push(sub.id);
    }
    (user, ids)
}

/// Mark-played stamps the subscriptions on the played albums, once each, and no other.
#[tokio::test]
#[ignore = "needs the test Postgres"]
async fn update_last_played_for_albums_touches_only_those_albums() {
    use crate::podcast_config::update_last_played_for_albums;
    let db = TestDb::migrated().await;
    let (user, subs) = discovery_subscriptions(&db.pool, &["al-played", "al-other"]).await;
    let (played_sub, other_sub) = (subs[0], subs[1]);

    let before = Utc::now() - Duration::seconds(5);
    let n = update_last_played_for_albums(
        &db.pool,
        user,
        &["al-played".to_string(), "al-played".to_string()],
    )
    .await
    .unwrap();
    assert_eq!(n, 1);
    assert!(last_played(&db.pool, played_sub).await.unwrap() >= before);
    assert_eq!(last_played(&db.pool, other_sub).await, None);
    assert_eq!(
        update_last_played_for_albums(&db.pool, user, &[])
            .await
            .unwrap(),
        0
    );
    db.close().await;
}

fn at(s: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
}

async fn set_last_played(pool: &PgPool, subscription_id: i32, when: DateTime<Utc>) {
    sqlx::query(
        "UPDATE podcast_mix_subscriptions SET last_episode_played_at = $2 WHERE subscription_id = $1",
    )
    .bind(subscription_id)
    .bind(when)
    .execute(pool)
    .await
    .unwrap();
}

/// A play from Navidrome fills an empty or older time, never replaces a newer one, and
/// leaves subscriptions it has no play for alone.
#[tokio::test]
#[ignore = "needs the test Postgres"]
async fn record_discovery_plays_never_moves_a_time_backwards() {
    use crate::podcast_config::record_discovery_plays;
    use std::collections::HashMap;
    let db = TestDb::migrated().await;
    let (_user, subs) = discovery_subscriptions(
        &db.pool,
        &["al-unset", "al-older", "al-newer", "al-untouched"],
    )
    .await;
    let (unset, older, newer, untouched) = (subs[0], subs[1], subs[2], subs[3]);
    set_last_played(&db.pool, older, at("2026-11-01T00:00:00Z")).await;
    set_last_played(&db.pool, newer, at("2026-11-25T00:00:00Z")).await;
    set_last_played(&db.pool, untouched, at("2026-11-10T00:00:00Z")).await;

    let played = at("2026-11-20T00:00:00Z");
    let latest = HashMap::from([(unset, played), (older, played), (newer, played)]);
    record_discovery_plays(&db.pool, &latest).await.unwrap();

    assert_eq!(last_played(&db.pool, unset).await, Some(played));
    assert_eq!(last_played(&db.pool, older).await, Some(played));
    assert_eq!(
        last_played(&db.pool, newer).await,
        Some(at("2026-11-25T00:00:00Z"))
    );
    assert_eq!(
        last_played(&db.pool, untouched).await,
        Some(at("2026-11-10T00:00:00Z"))
    );
    db.close().await;
}

/// The baseline migration builds exactly the schema in `migrations/baseline-schema.txt`,
/// which the cutover diffs against production (Resonance #33). On a mismatch the
/// whole actual output is printed, so a red run shows the schema to check.
#[tokio::test]
#[ignore = "needs the test Postgres"]
async fn baseline_matches_the_schema_snapshot() {
    let db = TestDb::migrated().await;
    let actual: Vec<String> =
        sqlx::query_scalar(include_str!("../scripts/schema/podcast-schema.sql"))
            .fetch_all(&db.pool)
            .await
            .unwrap();
    let expected: Vec<&str> = include_str!("../migrations/baseline-schema.txt")
        .lines()
        .collect();
    if actual != expected {
        panic!(
            "the schema differs from migrations/baseline-schema.txt; actual ({} lines):\n{}",
            actual.len(),
            actual.join("\n")
        );
    }
    db.close().await;
}

/// The schema query must see what a hand change in production could differ by besides
/// tables, columns, constraints and indexes: a trigger, a column's collation, and the
/// sequences behind the serial ids (deferred minor from the #33 stage 2 review).
#[tokio::test]
#[ignore = "needs the test Postgres"]
async fn schema_query_reports_triggers_collations_and_sequences() {
    let db = TestDb::migrated().await;
    for stmt in [
        "CREATE FUNCTION podcast_touch() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RETURN NEW; END $$",
        "CREATE TRIGGER podcast_feeds_touch BEFORE UPDATE ON podcast_feeds \
         FOR EACH ROW EXECUTE FUNCTION podcast_touch()",
        r#"ALTER TABLE podcast_feeds ALTER COLUMN title TYPE text COLLATE "C""#,
        "ALTER SEQUENCE podcast_feeds_id_seq INCREMENT BY 2",
    ] {
        sqlx::query(stmt).execute(&db.pool).await.unwrap();
    }
    let lines: Vec<String> =
        sqlx::query_scalar(include_str!("../scripts/schema/podcast-schema.sql"))
            .fetch_all(&db.pool)
            .await
            .unwrap();
    let has = |needle: &str| lines.iter().any(|l| l.contains(needle));
    assert!(
        has("trigger CREATE TRIGGER podcast_feeds_touch"),
        "no trigger line:\n{}",
        lines.join("\n")
    );
    assert!(
        has(r#"column podcast_feeds.title text null collate "C""#),
        "no collation on podcast_feeds.title:\n{}",
        lines.join("\n")
    );
    assert!(
        has("sequence podcast_feeds_id_seq integer start 1 increment 2 owned by podcast_feeds.id"),
        "no sequence line for podcast_feeds_id_seq:\n{}",
        lines.join("\n")
    );
    db.close().await;
}

#[tokio::test]
#[ignore = "needs the test Postgres"]
async fn baseline_creates_only_interlude_tables_and_its_migration_rows() {
    let db = TestDb::migrated().await;
    let others: Vec<String> = sqlx::query_scalar(
        "SELECT tablename::text FROM pg_tables
         WHERE schemaname = 'public' AND tablename NOT LIKE 'podcast\\_%'
         ORDER BY tablename",
    )
    .fetch_all(&db.pool)
    .await
    .unwrap();
    assert_eq!(
        others,
        ["_sqlx_migrations", "interlude_sessions", "interlude_users"]
    );
    let versions: Vec<i64> =
        sqlx::query_scalar("SELECT version FROM _sqlx_migrations ORDER BY version")
            .fetch_all(&db.pool)
            .await
            .unwrap();
    assert_eq!(versions, [1, 2, 3, 4]);
    db.close().await;
}

/// The baseline seeds one unowned default mix, "Daily Drive", id 1. Migration 003 makes
/// the owner required, so on a database with no people it removes that seed. Proves the
/// seed is gone and that owned rows with the old ids load.
#[tokio::test]
#[ignore = "needs the test Postgres"]
async fn a_migrated_empty_database_has_no_seeded_mix_and_a_copy_loads_owned_mixes() {
    let db = TestDb::migrated().await;
    let mixes = || async {
        sqlx::query_as::<_, (i32, String, bool)>(
            "SELECT id, name, is_default FROM podcast_mixes ORDER BY id",
        )
        .fetch_all(&db.pool)
        .await
        .unwrap()
    };
    // Migration 003 drops the baseline's unowned seed when no one has signed in.
    assert_eq!(mixes().await, []);

    let owner = crate::users::upsert_user(&db.pool, "owner", false)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO podcast_mixes (id, name, is_default, user_id) VALUES (1, 'Daily Drive', true, $1), (2, 'Commute', false, $1)",
    )
    .bind(owner.id)
    .execute(&db.pool)
    .await
    .unwrap();
    assert_eq!(
        mixes().await,
        [
            (1, "Daily Drive".to_string(), true),
            (2, "Commute".to_string(), false)
        ]
    );
    db.close().await;
}

async fn sized_episode(pool: &PgPool, feed: i32, guid: &str, status: &str, bytes: i64) {
    sqlx::query(
        "INSERT INTO podcast_episodes (feed_id, guid, status, file_size_bytes)
         VALUES ($1, $2, $3, $4)",
    )
    .bind(feed)
    .bind(guid)
    .bind(status)
    .bind(bytes)
    .execute(pool)
    .await
    .unwrap();
}

/// `podcast-feed status` once failed: Postgres returns SUM of a
/// BIGINT as NUMERIC, which does not decode into an i64.
#[tokio::test]
#[ignore = "needs the test Postgres"]
async fn stored_bytes_sums_staged_and_completed_episodes_only() {
    let db = TestDb::migrated().await;
    assert_eq!(
        crate::podcast_feed_cli::stored_bytes(&db.pool)
            .await
            .unwrap(),
        None
    );
    let feed = feed_named(&db.pool, "sizes").await;
    sized_episode(&db.pool, feed, "a", "completed", 100).await;
    sized_episode(&db.pool, feed, "b", "staged", 50).await;
    sized_episode(&db.pool, feed, "c", "failed", 1000).await;
    assert_eq!(
        crate::podcast_feed_cli::stored_bytes(&db.pool)
            .await
            .unwrap(),
        Some(150)
    );
    db.close().await;
}

async fn count_users(pool: &PgPool) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM interlude_users")
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn new_mix(pool: &PgPool, name: &str, user: i32) -> i32 {
    sqlx::query_scalar("INSERT INTO podcast_mixes (name, user_id) VALUES ($1, $2) RETURNING id")
        .bind(name)
        .bind(user)
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn new_subscription(pool: &PgPool, album: &str, user: i32) -> i32 {
    sqlx::query_scalar(
        "INSERT INTO podcast_subscriptions (name, album_id, user_id) VALUES ($1, $1, $2) RETURNING id",
    )
    .bind(album)
    .bind(user)
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn mix_owner(pool: &PgPool, id: i32) -> Option<i32> {
    sqlx::query_scalar("SELECT user_id FROM podcast_mixes WHERE id = $1")
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn subscription_owner(pool: &PgPool, id: i32) -> Option<i32> {
    sqlx::query_scalar("SELECT user_id FROM podcast_subscriptions WHERE id = $1")
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test]
#[ignore = "needs the test Postgres"]
async fn upsert_user_creates_then_updates_admin() {
    let db = TestDb::migrated().await;
    crate::users::upsert_user(&db.pool, "other", false)
        .await
        .unwrap();
    let first = crate::users::upsert_user(&db.pool, "kid", false)
        .await
        .unwrap();
    assert!(!first.is_admin);
    let second = crate::users::upsert_user(&db.pool, "kid", true)
        .await
        .unwrap();
    assert_eq!(second.id, first.id);
    assert!(second.is_admin);
    assert_eq!(count_users(&db.pool).await, 2);
    let stored: bool = sqlx::query_scalar(
        "SELECT is_admin FROM interlude_users WHERE navidrome_username = 'other'",
    )
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert!(!stored);
    db.close().await;
}

#[tokio::test]
#[ignore = "needs the test Postgres"]
async fn ensure_owner_creates_user_and_default_mix_when_navidrome_is_unreachable() {
    let db = TestDb::migrated().await;
    let tmp = tempfile::tempdir().unwrap();
    let cfg = crate::common::test_db::test_config(tmp.path());
    let client = crate::common::navidrome::NavidromeClient::new(&cfg).unwrap();
    let other = crate::users::upsert_user(&db.pool, "other", false)
        .await
        .unwrap();
    let other_mix = new_mix(&db.pool, "theirs", other.id).await;
    let other_sub = new_subscription(&db.pool, "theirs-album", other.id).await;

    let user = crate::users::ensure_owner(&db.pool, &client, "pat")
        .await
        .unwrap();
    assert_eq!(user.navidrome_username, "pat");
    assert!(!user.is_admin);
    let mine = crate::podcast_config::get_default_mix(&db.pool, user.id)
        .await
        .unwrap();
    assert_eq!(mix_owner(&db.pool, mine.id).await, Some(user.id));
    // The other person's rows are untouched and no default was made for them.
    assert_eq!(mix_owner(&db.pool, other_mix).await, Some(other.id));
    assert_eq!(
        subscription_owner(&db.pool, other_sub).await,
        Some(other.id)
    );
    let paul_mixes: i64 =
        sqlx::query_scalar("SELECT count(*) FROM podcast_mixes WHERE user_id = $1")
            .bind(user.id)
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(paul_mixes, 1);
    db.close().await;
}

async fn session_row_count(pool: &PgPool) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM interlude_sessions")
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test]
#[ignore = "needs the test Postgres"]
async fn create_then_lookup_session_returns_the_user() {
    let db = TestDb::migrated().await;
    let key = crate::common::secret::SecretKey::for_tests();
    let user = crate::users::upsert_user(&db.pool, "ada", true)
        .await
        .unwrap();
    let cookie =
        crate::sessions::create_session(&db.pool, &key, user.id, "tok123", "salt456", false)
            .await
            .unwrap();

    let active = crate::sessions::lookup_session(&db.pool, &key, &cookie)
        .await
        .unwrap()
        .expect("a live session");
    assert_eq!(active.user_id, user.id);
    assert_eq!(active.username, "ada");
    assert!(active.is_admin);
    assert_eq!(active.token, "tok123");
    assert_eq!(active.salt, "salt456");
    assert!(!active.can_see_podcasts);

    let stored: String = sqlx::query_scalar("SELECT id_hash FROM interlude_sessions")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_ne!(stored, cookie);
    db.close().await;
}

#[tokio::test]
#[ignore = "needs the test Postgres"]
async fn lookup_session_ignores_expired_and_unknown() {
    let db = TestDb::migrated().await;
    let key = crate::common::secret::SecretKey::for_tests();
    let ada = crate::users::upsert_user(&db.pool, "ada", false)
        .await
        .unwrap();
    let bob = crate::users::upsert_user(&db.pool, "bob", false)
        .await
        .unwrap();
    let expired = crate::sessions::create_session(&db.pool, &key, ada.id, "t", "s", true)
        .await
        .unwrap();
    let live = crate::sessions::create_session(&db.pool, &key, bob.id, "t2", "s2", true)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE interlude_sessions SET expires_at = now() - interval '1 minute' WHERE user_id = $1",
    )
    .bind(ada.id)
    .execute(&db.pool)
    .await
    .unwrap();

    assert!(crate::sessions::lookup_session(&db.pool, &key, &expired)
        .await
        .unwrap()
        .is_none());
    assert!(
        crate::sessions::lookup_session(&db.pool, &key, "ab".repeat(32).as_str())
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(session_row_count(&db.pool).await, 1);
    let still = crate::sessions::lookup_session(&db.pool, &key, &live)
        .await
        .unwrap()
        .expect("bob's session is untouched");
    assert_eq!(still.username, "bob");
    db.close().await;
}

#[tokio::test]
#[ignore = "needs the test Postgres"]
async fn lookup_session_ignores_a_credential_sealed_with_another_key() {
    let db = TestDb::migrated().await;
    let key_a = crate::common::secret::SecretKey::for_tests();
    let key_b = crate::common::secret::SecretKey::other_for_tests();
    let user = crate::users::upsert_user(&db.pool, "ada", false)
        .await
        .unwrap();
    let cookie = crate::sessions::create_session(&db.pool, &key_a, user.id, "t", "s", true)
        .await
        .unwrap();
    assert!(crate::sessions::lookup_session(&db.pool, &key_b, &cookie)
        .await
        .unwrap()
        .is_none());
    assert_eq!(session_row_count(&db.pool).await, 0);
    db.close().await;
}

#[tokio::test]
#[ignore = "needs the test Postgres"]
async fn delete_session_removes_only_that_session() {
    let db = TestDb::migrated().await;
    let key = crate::common::secret::SecretKey::for_tests();
    let ada = crate::users::upsert_user(&db.pool, "ada", false)
        .await
        .unwrap();
    let bob = crate::users::upsert_user(&db.pool, "bob", false)
        .await
        .unwrap();
    let first = crate::sessions::create_session(&db.pool, &key, ada.id, "t1", "s1", true)
        .await
        .unwrap();
    let second = crate::sessions::create_session(&db.pool, &key, ada.id, "t2", "s2", true)
        .await
        .unwrap();
    let other = crate::sessions::create_session(&db.pool, &key, bob.id, "t3", "s3", true)
        .await
        .unwrap();

    crate::sessions::delete_session(&db.pool, &first)
        .await
        .unwrap();
    assert!(crate::sessions::lookup_session(&db.pool, &key, &first)
        .await
        .unwrap()
        .is_none());
    for cookie in [&second, &other] {
        assert!(crate::sessions::lookup_session(&db.pool, &key, cookie)
            .await
            .unwrap()
            .is_some());
    }
    crate::sessions::delete_session(&db.pool, "unknown")
        .await
        .unwrap();
    assert_eq!(session_row_count(&db.pool).await, 2);
    db.close().await;
}

#[tokio::test]
#[ignore = "needs the test Postgres"]
async fn create_session_removes_only_that_users_expired_sessions() {
    let db = TestDb::migrated().await;
    let key = crate::common::secret::SecretKey::for_tests();
    let ada = crate::users::upsert_user(&db.pool, "ada", false)
        .await
        .unwrap();
    let bob = crate::users::upsert_user(&db.pool, "bob", false)
        .await
        .unwrap();
    let ada_live = crate::sessions::create_session(&db.pool, &key, ada.id, "t2", "s2", true)
        .await
        .unwrap();
    // Expired rows are inserted directly so that creating them cannot clean up others.
    for (name, user) in [("ada-old", ada.id), ("bob-old", bob.id)] {
        sqlx::query(
            "INSERT INTO interlude_sessions (id_hash, user_id, subsonic_credential_enc, expires_at) \
             VALUES ($1, $2, $3, now() - interval '1 minute')",
        )
        .bind(name)
        .bind(user)
        .bind(vec![0u8])
        .execute(&db.pool)
        .await
        .unwrap();
    }
    assert_eq!(session_row_count(&db.pool).await, 3);

    crate::sessions::create_session(&db.pool, &key, ada.id, "t4", "s4", true)
        .await
        .unwrap();

    let count = |user: i32, expired: bool| {
        let pool = db.pool.clone();
        async move {
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM interlude_sessions \
                 WHERE user_id = $1 AND (expires_at <= now()) = $2",
            )
            .bind(user)
            .bind(expired)
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };
    assert_eq!(count(ada.id, true).await, 0, "ada's expired row is gone");
    assert_eq!(count(ada.id, false).await, 2, "ada's live rows remain");
    assert!(crate::sessions::lookup_session(&db.pool, &key, &ada_live)
        .await
        .unwrap()
        .is_some());
    assert_eq!(count(bob.id, true).await, 1, "bob's expired row remains");
    db.close().await;
}

// ---- sign-in and session round trip (#20, Stage 3) ----

/// #33: an episode whose file URL is on the local network fails its download with
/// the refusal message, which names the host and not the address it resolved to.
#[tokio::test]
#[ignore = "needs the test Postgres"]
async fn a_private_episode_download_records_the_refusal() {
    let db = TestDb::migrated().await;
    let tmp = tempfile::tempdir().unwrap();
    let mut config = crate::common::test_db::test_config(tmp.path());
    config.allow_private_fetch = false;
    let feed = feed_named(&db.pool, "show").await;
    let private: i32 = sqlx::query_scalar(
        "INSERT INTO podcast_episodes (feed_id, guid, status, audio_url) \
         VALUES ($1, 'private', 'pending', 'http://localhost:9/x.mp3') RETURNING id",
    )
    .bind(feed)
    .fetch_one(&db.pool)
    .await
    .unwrap();
    let other: i32 = sqlx::query_scalar(
        "INSERT INTO podcast_episodes (feed_id, guid, status, audio_url) \
         VALUES ($1, 'done', 'completed', 'http://localhost:9/y.mp3') RETURNING id",
    )
    .bind(feed)
    .fetch_one(&db.pool)
    .await
    .unwrap();

    crate::podcast_worker_download::download_episodes(&db.pool, &config)
        .await
        .unwrap();

    let (status, message): (String, Option<String>) =
        sqlx::query_as("SELECT status, error_message FROM podcast_episodes WHERE id = $1")
            .bind(private)
            .fetch_one(&db.pool)
            .await
            .unwrap();
    let message = message.unwrap_or_default();
    assert!(
        message.contains("points at a private or local network address"),
        "{status}: {message}"
    );
    assert!(
        !message.contains("127.0.0.1"),
        "no resolved address: {message}"
    );
    let untouched: (String, Option<String>) =
        sqlx::query_as("SELECT status, error_message FROM podcast_episodes WHERE id = $1")
            .bind(other)
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(untouched, ("completed".to_string(), None));
    db.close().await;
}

mod signin {
    use super::*;
    use crate::common::navidrome::NavidromeClient;
    use crate::common::secret::SecretKey;
    use crate::common::test_db::test_config;
    use crate::sessions::create_session;
    use crate::users::{ensure_owner, upsert_user, User};
    use crate::web::session::{AdminUser, CurrentUser};
    use crate::web::state::AppState;
    use axum::{
        body::Body,
        http::Request,
        routing::{get, post},
        Router,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use tower::ServiceExt;
    use wiremock::matchers::path;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn config(navidrome: &str) -> crate::common::config::Config {
        let mut config = test_config(&std::env::temp_dir());
        config.navidrome_base_url = navidrome.parse().unwrap();
        config
    }

    /// A fake Navidrome that answers every `getUser` with `user` (a JSON object) and
    /// every `ping` with ok.
    async fn fake_navidrome(user: &str) -> MockServer {
        let server = MockServer::start().await;
        let body = format!(r#"{{"subsonic-response":{{"status":"ok","user":{user}}}}}"#);
        Mock::given(path("/rest/getUser.view"))
            .respond_with(ResponseTemplate::new(200).set_body_string(body))
            .mount(&server)
            .await;
        Mock::given(path("/rest/ping.view"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_string(r#"{"subsonic-response":{"status":"ok","version":"1.16.1"}}"#),
            )
            .with_priority(5)
            .mount(&server)
            .await;
        server
    }

    fn state(pool: &PgPool, navidrome: &str, owner: User) -> AppState {
        AppState::new(
            pool.clone(),
            config(navidrome),
            SecretKey::for_tests(),
            owner,
            None,
        )
    }

    async fn send(
        router: Router,
        method: &str,
        uri: &str,
        headers: &[(&str, &str)],
        body: &str,
    ) -> (u16, Vec<String>, String) {
        let mut req = Request::builder()
            .method(method)
            .uri(uri)
            .header("content-type", "application/json");
        for (name, value) in headers {
            req = req.header(*name, *value);
        }
        let resp = router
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

    async fn probe(user: CurrentUser) -> String {
        user.username
    }

    async fn admin_probe(AdminUser(user): AdminUser) -> String {
        user.username
    }

    async fn stored(pool: &PgPool, name: &str) -> Option<(i32, bool, bool)> {
        sqlx::query_as::<_, (i32, bool, bool)>(
            "SELECT id, is_admin, last_login_at IS NOT NULL FROM interlude_users \
             WHERE navidrome_username = $1",
        )
        .bind(name)
        .fetch_optional(pool)
        .await
        .unwrap()
    }

    #[tokio::test]
    #[ignore = "needs the test Postgres"]
    async fn signed_in_cookie_resolves_to_that_user() {
        let db = TestDb::migrated().await;
        let key = SecretKey::for_tests();
        let a = upsert_user(&db.pool, "a", false).await.unwrap();
        let b = upsert_user(&db.pool, "b", false).await.unwrap();
        let a_cookie = create_session(&db.pool, &key, a.id, "t", "s", true)
            .await
            .unwrap();
        let b_cookie = create_session(&db.pool, &key, b.id, "t", "s", true)
            .await
            .unwrap();
        let gone = create_session(&db.pool, &key, b.id, "t", "s", true)
            .await
            .unwrap();
        let router = || {
            Router::new()
                .route("/api/__probe", get(probe))
                .with_state(state(&db.pool, "http://127.0.0.1:9", a.clone()))
        };

        let cookie = |c: &str| format!("interlude_session={c}");
        let (status, _, body) = send(
            router(),
            "GET",
            "/api/__probe",
            &[("cookie", &cookie(&b_cookie))],
            "",
        )
        .await;
        assert_eq!((status, body.as_str()), (200, "b"));
        let (status, _, body) = send(
            router(),
            "GET",
            "/api/__probe",
            &[("cookie", &cookie(&a_cookie))],
            "",
        )
        .await;
        assert_eq!((status, body.as_str()), (200, "a"));

        crate::sessions::delete_session(&db.pool, &gone)
            .await
            .unwrap();
        let (status, _, _) = send(
            router(),
            "GET",
            "/api/__probe",
            &[("cookie", &cookie(&gone))],
            "",
        )
        .await;
        assert_eq!(status, 401, "a deleted session's cookie is refused");
        let (status, _, _) = send(
            router(),
            "GET",
            "/api/__probe",
            &[("cookie", &cookie(&b_cookie))],
            "",
        )
        .await;
        assert_eq!(status, 200, "b's other session is untouched");
        db.close().await;
    }

    #[tokio::test]
    #[ignore = "needs the test Postgres"]
    async fn login_stores_navidromes_spelling() {
        let db = TestDb::migrated().await;
        let other = upsert_user(&db.pool, "other", true).await.unwrap();
        let nd = fake_navidrome(r#"{"username":"kid","adminRole":false,"folder":[1]}"#).await;
        let router = crate::web::create_router(state(&db.pool, &nd.uri(), other.clone()));

        let (status, cookies, body) = send(
            router.clone(),
            "POST",
            "/auth/login",
            &[],
            r#"{"username":"KID","password":"hunter2"}"#,
        )
        .await;
        assert_eq!(status, 204, "{body}");
        let (_, is_admin, logged_in) = stored(&db.pool, "kid").await.expect("row named kid");
        assert!(!is_admin);
        assert!(logged_in, "last_login_at is set");
        assert!(stored(&db.pool, "KID").await.is_none(), "no row for KID");

        let cookie = cookies[0].split(';').next().unwrap().to_string();
        let (status, _, body) = send(router, "GET", "/api/me", &[("cookie", &cookie)], "").await;
        assert_eq!(status, 200, "{body}");
        let me: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(me["username"], "kid");

        let (id, is_admin, logged_in) = stored(&db.pool, "other").await.unwrap();
        assert_eq!((id, is_admin, logged_in), (other.id, true, false));
        db.close().await;
    }

    #[tokio::test]
    #[ignore = "needs the test Postgres"]
    async fn admin_user_refreshes_the_stored_flag() {
        let db = TestDb::migrated().await;
        let key = SecretKey::for_tests();
        let boss = upsert_user(&db.pool, "boss", true).await.unwrap();
        let root = upsert_user(&db.pool, "root", true).await.unwrap();
        let cookie = create_session(&db.pool, &key, boss.id, "t", "s", true)
            .await
            .unwrap();
        // Navidrome now says boss is not an admin.
        let nd = fake_navidrome(r#"{"username":"boss","adminRole":false,"folder":[1]}"#).await;
        let router = Router::new()
            .route("/api/__admin_probe", get(admin_probe))
            .with_state(state(&db.pool, &nd.uri(), root.clone()));

        let (status, _, body) = send(
            router,
            "GET",
            "/api/__admin_probe",
            &[("cookie", &format!("interlude_session={cookie}"))],
            "",
        )
        .await;
        assert_eq!(status, 403, "{body}");
        assert!(!stored(&db.pool, "boss").await.unwrap().1);
        assert!(stored(&db.pool, "root").await.unwrap().1);
        db.close().await;
    }

    #[tokio::test]
    #[ignore = "needs the test Postgres"]
    async fn ensure_owner_uses_navidromes_spelling() {
        let db = TestDb::migrated().await;
        let pat = upsert_user(&db.pool, "pat", true).await.unwrap();
        upsert_user(&db.pool, "ada", false).await.unwrap();
        let nd = fake_navidrome(r#"{"username":"pat","adminRole":true,"folder":[1]}"#).await;
        let client = NavidromeClient::new(&config(&nd.uri())).unwrap();

        let owner = ensure_owner(&db.pool, &client, "Pat").await.unwrap();

        assert_eq!(owner.id, pat.id);
        assert_eq!(owner.navidrome_username, "pat");
        let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM interlude_users")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        assert_eq!(rows, 2, "pat and ada only");
        assert!(stored(&db.pool, "Pat").await.is_none());
        assert!(!stored(&db.pool, "ada").await.unwrap().1);
        db.close().await;
    }

    #[tokio::test]
    #[ignore = "needs the test Postgres"]
    async fn cross_site_post_with_a_live_session_is_403() {
        let db = TestDb::migrated().await;
        let key = SecretKey::for_tests();
        let a = upsert_user(&db.pool, "a", false).await.unwrap();
        let b = upsert_user(&db.pool, "b", false).await.unwrap();
        let cookie = create_session(&db.pool, &key, a.id, "t", "s", true)
            .await
            .unwrap();
        create_session(&db.pool, &key, b.id, "t", "s", true)
            .await
            .unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = calls.clone();
        let router = Router::new()
            .route(
                "/api/__write",
                post(move |_user: CurrentUser| {
                    let counter = counter.clone();
                    async move {
                        counter.fetch_add(1, Ordering::SeqCst);
                        "done"
                    }
                }),
            )
            .with_state(state(&db.pool, "http://127.0.0.1:9", a.clone()));
        let cookie = format!("interlude_session={cookie}");

        let (status, _, _) = send(
            router.clone(),
            "POST",
            "/api/__write",
            &[("cookie", &cookie), ("sec-fetch-site", "same-origin")],
            "",
        )
        .await;
        assert_eq!(status, 200, "a same-origin write goes through");
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        let (status, _, _) = send(
            router,
            "POST",
            "/api/__write",
            &[("cookie", &cookie), ("sec-fetch-site", "cross-site")],
            "",
        )
        .await;
        assert_eq!(status, 403);
        assert_eq!(calls.load(Ordering::SeqCst), 1, "the handler did not run");
        db.close().await;
    }

    // ---- open sign-in and admin gating (#20, Stage 5) ----

    /// Anyone with a Navidrome account may sign in: a second account gets its own
    /// user row and its own default mix, and the owner's row and mix are untouched.
    #[tokio::test]
    #[ignore = "needs the test Postgres"]
    async fn a_second_account_signs_in_with_its_own_row_and_mix() {
        use crate::podcast_config::{ensure_default_mix, get_default_mix};
        let db = TestDb::migrated().await;
        let pat = upsert_user(&db.pool, "pat", true).await.unwrap();
        let paul_mix = ensure_default_mix(&db.pool, pat.id).await.unwrap();
        let nd = fake_navidrome(r#"{"username":"ada","adminRole":false,"folder":[1]}"#).await;
        let router = crate::web::create_router(state(&db.pool, &nd.uri(), pat.clone()));

        let (status, cookies, body) = send(
            router.clone(),
            "POST",
            "/auth/login",
            &[],
            r#"{"username":"ada","password":"hunter2"}"#,
        )
        .await;
        assert_eq!(status, 204, "{body}");
        let (ada, is_admin, logged_in) = stored(&db.pool, "ada").await.expect("a row for ada");
        assert_ne!(ada, pat.id);
        assert!(!is_admin);
        assert!(logged_in, "last_login_at is set");

        let ada_mix = get_default_mix(&db.pool, ada).await.unwrap();
        assert_eq!(ada_mix.name, "Daily Drive");
        assert_eq!(ada_mix.user_id, ada);
        assert_ne!(ada_mix.id, paul_mix.id);
        let mixes_of = |user: i32| {
            let pool = db.pool.clone();
            async move {
                sqlx::query_scalar::<_, i64>(
                    "SELECT count(*) FROM podcast_mixes WHERE user_id = $1",
                )
                .bind(user)
                .fetch_one(&pool)
                .await
                .unwrap()
            }
        };
        assert_eq!(mixes_of(ada).await, 1);
        assert_eq!(mixes_of(pat.id).await, 1);
        assert_eq!(
            get_default_mix(&db.pool, pat.id).await.unwrap().id,
            paul_mix.id
        );
        let (_, paul_admin, paul_logged_in) = stored(&db.pool, "pat").await.unwrap();
        assert!(paul_admin);
        assert!(!paul_logged_in, "the owner's row is not touched");

        let cookie = cookies[0].split(';').next().unwrap().to_string();
        let (status, _, body) = send(router, "GET", "/api/me", &[("cookie", &cookie)], "").await;
        assert_eq!(status, 200, "{body}");
        let me: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(me["username"], "ada");
        assert_eq!(me["is_admin"], false);
        db.close().await;
    }

    /// The rows the admin routes change, each with a twin they must leave alone.
    struct Library {
        feed: i32,
        other_feed: i32,
        episode: i32,
        pending_delete: i32,
        other_episode: i32,
    }

    async fn library(pool: &PgPool) -> Library {
        let feed = feed_named(pool, "shared").await;
        let other_feed = feed_named(pool, "other").await;
        sqlx::query(
            "UPDATE podcast_feeds SET max_episodes_override = 5, check_interval_minutes = 60",
        )
        .execute(pool)
        .await
        .unwrap();
        let episode = episode_of(pool, feed, "e1", Some("/m/shared/e1.mp3")).await;
        let pending_delete = episode_of(pool, feed, "e2", Some("/m/shared/e2.mp3")).await;
        let other_episode = episode_of(pool, other_feed, "o1", Some("/m/other/o1.mp3")).await;
        sqlx::query("UPDATE podcast_episodes SET delete_requested_at = now() WHERE id = $1")
            .bind(pending_delete)
            .execute(pool)
            .await
            .unwrap();
        Library {
            feed,
            other_feed,
            episode,
            pending_delete,
            other_episode,
        }
    }

    /// Per feed: (id, max_episodes_override, check_interval_minutes, removal requested);
    /// per episode: (id, delete requested). Ordered by id.
    #[derive(Debug, PartialEq)]
    struct Snapshot {
        feeds: Vec<(i32, Option<i32>, i32, bool)>,
        episodes: Vec<(i32, bool)>,
    }

    async fn snapshot(pool: &PgPool) -> Snapshot {
        Snapshot {
            feeds: sqlx::query_as(
                "SELECT id, max_episodes_override, check_interval_minutes, \
                 remove_requested_at IS NOT NULL FROM podcast_feeds ORDER BY id",
            )
            .fetch_all(pool)
            .await
            .unwrap(),
            episodes: sqlx::query_as(
                "SELECT id, delete_requested_at IS NOT NULL FROM podcast_episodes ORDER BY id",
            )
            .fetch_all(pool)
            .await
            .unwrap(),
        }
    }

    /// Every route that changes the shared library: (method, uri, body).
    fn admin_calls(lib: &Library) -> Vec<(&'static str, String, &'static str)> {
        vec![
            (
                "PATCH",
                format!("/api/podcast-feeds/{}", lib.feed),
                r#"{"max_episodes_override":9,"check_interval_minutes":120}"#,
            ),
            (
                "DELETE",
                format!("/api/podcast-episodes/{}", lib.episode),
                "",
            ),
            (
                "POST",
                format!("/api/podcast-episodes/{}/cancel-delete", lib.pending_delete),
                "",
            ),
            ("DELETE", format!("/api/podcast-feeds/{}", lib.feed), ""),
        ]
    }

    async fn signed_in(pool: &PgPool, name: &str, stored_admin: bool) -> String {
        let user = upsert_user(pool, name, stored_admin).await.unwrap();
        let cookie = create_session(pool, &SecretKey::for_tests(), user.id, "t", "s", true)
            .await
            .unwrap();
        format!("interlude_session={cookie}")
    }

    /// A signed-in person whom Navidrome calls a non-admin is refused on every route
    /// that changes the shared library, and nothing changes.
    #[tokio::test]
    #[ignore = "needs the test Postgres"]
    async fn admin_routes_refuse_non_admins() {
        let db = TestDb::migrated().await;
        let pat = upsert_user(&db.pool, "pat", true).await.unwrap();
        let cookie = signed_in(&db.pool, "kid", false).await;
        let lib = library(&db.pool).await;
        let before = snapshot(&db.pool).await;
        let nd = fake_navidrome(r#"{"username":"kid","adminRole":false,"folder":[1]}"#).await;
        let router = crate::web::create_router(state(&db.pool, &nd.uri(), pat));

        for (method, uri, body) in admin_calls(&lib) {
            let (status, _, resp) =
                send(router.clone(), method, &uri, &[("cookie", &cookie)], body).await;
            assert_eq!(status, 403, "{method} {uri}: {resp}");
            assert_eq!(resp, r#"{"error":"Only a Navidrome admin can do this"}"#);
        }
        assert_eq!(snapshot(&db.pool).await, before, "nothing changed");
        assert!(!stored(&db.pool, "kid").await.unwrap().1);
        db.close().await;
    }

    /// When Navidrome cannot say whether the person is an admin, the stored flag is not
    /// trusted: the admin routes answer 502 and nothing changes.
    #[tokio::test]
    #[ignore = "needs the test Postgres"]
    async fn admin_routes_refuse_when_navidrome_is_unreachable() {
        let db = TestDb::migrated().await;
        let pat = upsert_user(&db.pool, "pat", true).await.unwrap();
        let cookie = signed_in(&db.pool, "boss", true).await;
        let lib = library(&db.pool).await;
        let before = snapshot(&db.pool).await;
        let router = crate::web::create_router(state(&db.pool, "http://127.0.0.1:9", pat));

        for (method, uri, body) in admin_calls(&lib) {
            let (status, _, resp) =
                send(router.clone(), method, &uri, &[("cookie", &cookie)], body).await;
            assert_eq!(status, 502, "{method} {uri}: {resp}");
        }
        assert_eq!(snapshot(&db.pool).await, before, "nothing changed");
        db.close().await;
    }

    /// A Navidrome admin gets through, and each route changes only its own row.
    #[tokio::test]
    #[ignore = "needs the test Postgres"]
    async fn admin_routes_allow_a_navidrome_admin() {
        let db = TestDb::migrated().await;
        let pat = upsert_user(&db.pool, "pat", true).await.unwrap();
        // Stored as a non-admin; Navidrome's answer decides and is written back.
        let cookie = signed_in(&db.pool, "boss", false).await;
        let lib = library(&db.pool).await;
        let nd = fake_navidrome(r#"{"username":"boss","adminRole":true,"folder":[1]}"#).await;
        let router = crate::web::create_router(state(&db.pool, &nd.uri(), pat));

        let expected = [204, 202, 204, 202];
        for ((method, uri, body), want) in admin_calls(&lib).into_iter().zip(expected) {
            let (status, _, resp) =
                send(router.clone(), method, &uri, &[("cookie", &cookie)], body).await;
            assert_eq!(status, want, "{method} {uri}: {resp}");
        }
        let mut feeds = vec![
            (lib.feed, Some(9), 120, true),
            (lib.other_feed, Some(5), 60, false),
        ];
        feeds.sort();
        let mut episodes = vec![
            (lib.episode, true),
            (lib.pending_delete, false),
            (lib.other_episode, false),
        ];
        episodes.sort();
        assert_eq!(snapshot(&db.pool).await, Snapshot { feeds, episodes });
        assert!(stored(&db.pool, "boss").await.unwrap().1, "flag refreshed");
        db.close().await;
    }

    // ---- a refused Navidrome login ends the person's sessions (#34) ----

    const REFUSED: &str = r#"{"subsonic-response":{"status":"failed","version":"1.16.1","error":{"code":40,"message":"Wrong username or password"}}}"#;
    const CLEARED: &str = "interlude_session=; HttpOnly; Secure; SameSite=Lax; Path=/; Max-Age=0";

    /// A fake Navidrome that refuses every call with Subsonic error 40.
    async fn refusing_navidrome() -> MockServer {
        let server = MockServer::start().await;
        Mock::given(wiremock::matchers::any())
            .respond_with(ResponseTemplate::new(200).set_body_string(REFUSED))
            .mount(&server)
            .await;
        server
    }

    async fn sessions_of(pool: &PgPool, user_id: i32) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM interlude_sessions WHERE user_id = $1")
            .bind(user_id)
            .fetch_one(pool)
            .await
            .unwrap()
    }

    async fn session_for(pool: &PgPool, user_id: i32) -> String {
        let cookie = create_session(pool, &SecretKey::for_tests(), user_id, "t", "s", true)
            .await
            .unwrap();
        format!("interlude_session={cookie}")
    }

    /// #34: a refusal ends only the sessions that existed when the refused request
    /// began, so signing in again while it is in flight is not undone.
    #[tokio::test]
    #[ignore = "needs the test Postgres"]
    async fn a_sign_in_during_a_refused_request_survives() {
        let db = TestDb::migrated().await;
        let pat = upsert_user(&db.pool, "pat", true).await.unwrap();
        let a = upsert_user(&db.pool, "a", false).await.unwrap();
        let b = upsert_user(&db.pool, "b", false).await.unwrap();
        // The tracks route reads A's default mix before it asks Navidrome.
        crate::podcast_config::ensure_default_mix(&db.pool, a.id)
            .await
            .unwrap();
        let a_cookie = session_for(&db.pool, a.id).await;
        session_for(&db.pool, b.id).await;
        let nd = MockServer::start().await;
        Mock::given(wiremock::matchers::any())
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_string(REFUSED)
                    .set_delay(std::time::Duration::from_millis(800)),
            )
            .mount(&nd)
            .await;
        let router = crate::web::create_router(state(&db.pool, &nd.uri(), pat));

        let refused = tokio::spawn(async move {
            send(
                router,
                "GET",
                "/api/podcast-mixer/tracks",
                &[("cookie", &a_cookie)],
                "",
            )
            .await
        });
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        session_for(&db.pool, a.id).await;
        let (status, cookies, body) = refused.await.unwrap();
        assert_eq!(status, 401, "{body}");
        // The browser holds the fresh cookie by now (cookies are shared across
        // tabs); clearing it would undo the new sign-in (#34 review).
        assert!(!cookies.iter().any(|c| c == CLEARED), "{cookies:?}");

        assert_eq!(
            sessions_of(&db.pool, a.id).await,
            1,
            "only the fresh sign-in is left"
        );
        assert_eq!(sessions_of(&db.pool, b.id).await, 1);
        db.close().await;
    }

    #[tokio::test]
    #[ignore = "needs the test Postgres"]
    async fn refused_token_ends_only_that_persons_sessions() {
        let db = TestDb::migrated().await;
        let pat = upsert_user(&db.pool, "pat", true).await.unwrap();
        let a = upsert_user(&db.pool, "a", false).await.unwrap();
        let b = upsert_user(&db.pool, "b", false).await.unwrap();
        let a_cookie = session_for(&db.pool, a.id).await;
        session_for(&db.pool, a.id).await;
        session_for(&db.pool, b.id).await;
        let nd = refusing_navidrome().await;
        let router = crate::web::create_router(state(&db.pool, &nd.uri(), pat));

        let (status, cookies, body) = send(
            router,
            "GET",
            "/api/navidrome/playlists",
            &[("cookie", &a_cookie)],
            "",
        )
        .await;
        assert_eq!(status, 401, "{body}");
        assert_eq!(body, r#"{"error":"Sign in again"}"#);
        assert!(cookies.iter().any(|c| c == CLEARED), "{cookies:?}");
        assert_eq!(
            sessions_of(&db.pool, a.id).await,
            0,
            "both of a's sessions end"
        );
        assert_eq!(sessions_of(&db.pool, b.id).await, 1, "b's session stays");
        db.close().await;
    }

    #[tokio::test]
    #[ignore = "needs the test Postgres"]
    async fn refused_admin_check_ends_sessions() {
        let db = TestDb::migrated().await;
        let pat = upsert_user(&db.pool, "pat", true).await.unwrap();
        let a = upsert_user(&db.pool, "a", true).await.unwrap();
        let b = upsert_user(&db.pool, "b", false).await.unwrap();
        let a_cookie = session_for(&db.pool, a.id).await;
        session_for(&db.pool, b.id).await;
        let lib = library(&db.pool).await;
        let before = snapshot(&db.pool).await;
        let nd = refusing_navidrome().await;
        let router = crate::web::create_router(state(&db.pool, &nd.uri(), pat));

        let (status, cookies, body) = send(
            router,
            "DELETE",
            &format!("/api/podcast-episodes/{}", lib.episode),
            &[("cookie", &a_cookie)],
            "",
        )
        .await;
        assert_eq!(status, 401, "{body}");
        assert_eq!(body, r#"{"error":"Sign in again"}"#);
        assert!(cookies.iter().any(|c| c == CLEARED), "{cookies:?}");
        assert_eq!(sessions_of(&db.pool, a.id).await, 0);
        assert_eq!(sessions_of(&db.pool, b.id).await, 1);
        assert_eq!(snapshot(&db.pool).await, before, "the episode is untouched");
        db.close().await;
    }

    #[tokio::test]
    #[ignore = "needs the test Postgres"]
    async fn navidrome_outage_ends_no_session() {
        let db = TestDb::migrated().await;
        let pat = upsert_user(&db.pool, "pat", true).await.unwrap();
        let a = upsert_user(&db.pool, "a", false).await.unwrap();
        let a_cookie = session_for(&db.pool, a.id).await;
        session_for(&db.pool, a.id).await;
        let router = crate::web::create_router(state(&db.pool, "http://127.0.0.1:9", pat));

        let (status, cookies, body) = send(
            router,
            "GET",
            "/api/navidrome/playlists",
            &[("cookie", &a_cookie)],
            "",
        )
        .await;
        assert_ne!(status, 401, "{body}");
        assert!(!cookies.iter().any(|c| c == CLEARED), "{cookies:?}");
        assert_eq!(sessions_of(&db.pool, a.id).await, 2);
        db.close().await;
    }

    #[tokio::test]
    #[ignore = "needs the test Postgres"]
    async fn api_key_refusal_deletes_nothing() {
        let db = TestDb::migrated().await;
        let pat = upsert_user(&db.pool, "pat", true).await.unwrap();
        let a = upsert_user(&db.pool, "a", false).await.unwrap();
        session_for(&db.pool, pat.id).await;
        session_for(&db.pool, a.id).await;
        let nd = refusing_navidrome().await;
        let state = AppState::new(
            db.pool.clone(),
            config(&nd.uri()),
            SecretKey::for_tests(),
            pat.clone(),
            Some("test-api-key".to_string()),
        );
        let router = crate::web::create_router(state);

        let (status, cookies, body) = send(
            router,
            "GET",
            "/api/navidrome/playlists",
            &[("authorization", "Bearer test-api-key")],
            "",
        )
        .await;
        assert_eq!(status, 500, "{body}");
        assert!(!cookies.iter().any(|c| c == CLEARED), "{cookies:?}");
        assert_eq!(sessions_of(&db.pool, pat.id).await, 1);
        assert_eq!(sessions_of(&db.pool, a.id).await, 1);
        db.close().await;
    }

    // ---- adding a feed: everyone may, only an admin may pick its settings (R23) ----

    /// A fake Navidrome that also serves a three-episode RSS feed at `/feed.xml`.
    async fn navidrome_with_feed(user: &str) -> MockServer {
        let server = fake_navidrome(user).await;
        let items: String = (1..=3)
            .map(|n| {
                format!(
                    "<item><title>Ep {n}</title><guid>ep-{n}</guid>\
                     <enclosure url=\"http://127.0.0.1:9/ep{n}.mp3\" length=\"1\" type=\"audio/mpeg\"/></item>"
                )
            })
            .collect();
        let rss = format!(
            "<?xml version=\"1.0\"?><rss version=\"2.0\"><channel><title>Shared Show</title>\
             <link>http://127.0.0.1:9/</link><description>d</description>{items}</channel></rss>"
        );
        Mock::given(path("/feed.xml"))
            .respond_with(ResponseTemplate::new(200).set_body_string(rss))
            .mount(&server)
            .await;
        server
    }

    /// Every setting an add may store, as (speed, silence, transcription, max episodes,
    /// max age, interval, sponsorblock, categories, youtube), and the episode count.
    type FeedSettings = (
        Option<f32>,
        bool,
        bool,
        Option<i32>,
        Option<i32>,
        i32,
        bool,
        Vec<String>,
        Option<String>,
        i64,
    );

    async fn feed_settings(pool: &PgPool, rss_url: &str) -> Option<FeedSettings> {
        sqlx::query_as(
            "SELECT f.playback_speed, f.silence_removal_enabled, f.transcription_enabled, \
             f.max_episodes_override, f.max_age_days_override, f.check_interval_minutes, \
             f.sponsorblock_enabled, f.sponsorblock_categories, f.youtube_channel_url, \
             (SELECT count(*) FROM podcast_episodes e WHERE e.feed_id = f.id) \
             FROM podcast_feeds f WHERE f.rss_url = $1",
        )
        .bind(rss_url)
        .fetch_optional(pool)
        .await
        .unwrap()
    }

    /// A feed added earlier with its own settings; no add may change it.
    async fn earlier_feed(pool: &PgPool) -> (String, FeedSettings) {
        let id = feed_named(pool, "earlier").await;
        sqlx::query(
            "UPDATE podcast_feeds SET playback_speed = 1.25, transcription_enabled = true, \
             max_episodes_override = 4, check_interval_minutes = 90 WHERE id = $1",
        )
        .bind(id)
        .execute(pool)
        .await
        .unwrap();
        let url = "http://127.0.0.1:9/earlier".to_string();
        let settings = feed_settings(pool, &url).await.unwrap();
        (url, settings)
    }

    fn add_body(rss_url: &str, max_episodes: i32) -> String {
        serde_json::json!({
            "rss_url": rss_url,
            "playback_speed": 1.5,
            "silence_removal_enabled": true,
            "transcription_enabled": true,
            "max_episodes_override": max_episodes,
            "max_age_days_override": 30,
            "check_interval_minutes": 5,
            "sponsorblock_enabled": true,
            "sponsorblock_categories": ["sponsor", "intro"],
            "youtube_channel_url": "https://www.youtube.com/@show",
        })
        .to_string()
    }

    /// A non-admin may add a feed, but every setting they send is dropped: the feed
    /// gets the install's defaults (10 episodes from `test_config`, so all 3).
    #[tokio::test]
    #[ignore = "needs the test Postgres"]
    async fn non_admin_feed_add_uses_install_defaults() {
        let db = TestDb::migrated().await;
        let pat = upsert_user(&db.pool, "pat", true).await.unwrap();
        let cookie = signed_in(&db.pool, "kid", false).await;
        let (earlier, earlier_settings) = earlier_feed(&db.pool).await;
        let nd = navidrome_with_feed(r#"{"username":"kid","adminRole":false,"folder":[1]}"#).await;
        let router = crate::web::create_router(state(&db.pool, &nd.uri(), pat));
        let url = format!("{}/feed.xml", nd.uri());

        let (status, _, body) = send(
            router,
            "POST",
            "/api/podcast-feeds",
            &[("cookie", &cookie)],
            &add_body(&url, 1),
        )
        .await;
        assert_eq!(status, 200, "{body}");
        assert_eq!(
            feed_settings(&db.pool, &url)
                .await
                .expect("the feed was added"),
            (
                None,
                false,
                false,
                None,
                None,
                30,
                false,
                vec!["sponsor".to_string()],
                None,
                3
            )
        );
        assert_eq!(
            feed_settings(&db.pool, &earlier).await.unwrap(),
            earlier_settings
        );
        db.close().await;
    }

    /// When Navidrome cannot confirm the role, the settings are dropped too (fail closed)
    /// and the plain add still goes through.
    #[tokio::test]
    #[ignore = "needs the test Postgres"]
    async fn feed_add_drops_settings_when_navidrome_cannot_confirm_an_admin() {
        let db = TestDb::migrated().await;
        let pat = upsert_user(&db.pool, "pat", true).await.unwrap();
        let cookie = signed_in(&db.pool, "boss", true).await;
        // Accepts the login (ping), but cannot answer getUser. A refused login is
        // not this case: it ends the sessions and stores nothing (#34).
        let nd = MockServer::start().await;
        Mock::given(path("/rest/ping.view"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_string(r#"{"subsonic-response":{"status":"ok","version":"1.16.1"}}"#),
            )
            .mount(&nd)
            .await;
        Mock::given(path("/rest/getUser.view"))
            .respond_with(ResponseTemplate::new(500))
            .mount(&nd)
            .await;
        let feed = navidrome_with_feed(r#"{"username":"boss","adminRole":true}"#).await;
        let router = crate::web::create_router(state(&db.pool, &nd.uri(), pat));
        let url = format!("{}/feed.xml", feed.uri());

        let (status, _, body) = send(
            router,
            "POST",
            "/api/podcast-feeds",
            &[("cookie", &cookie)],
            &add_body(&url, 1),
        )
        .await;
        assert_eq!(status, 200, "{body}");
        let stored = feed_settings(&db.pool, &url)
            .await
            .expect("the feed was added");
        assert_eq!(
            (stored.0, stored.3, stored.5, stored.9),
            (None, None, 30, 3)
        );
        db.close().await;
    }

    /// A Navidrome admin's settings are stored as sent.
    #[tokio::test]
    #[ignore = "needs the test Postgres"]
    async fn admin_feed_add_keeps_its_settings() {
        let db = TestDb::migrated().await;
        let pat = upsert_user(&db.pool, "pat", true).await.unwrap();
        let cookie = signed_in(&db.pool, "boss", false).await;
        let (earlier, earlier_settings) = earlier_feed(&db.pool).await;
        let nd = navidrome_with_feed(r#"{"username":"boss","adminRole":true,"folder":[1]}"#).await;
        let router = crate::web::create_router(state(&db.pool, &nd.uri(), pat));
        let url = format!("{}/feed.xml", nd.uri());

        let (status, _, body) = send(
            router,
            "POST",
            "/api/podcast-feeds",
            &[("cookie", &cookie)],
            &add_body(&url, 1),
        )
        .await;
        assert_eq!(status, 200, "{body}");
        assert_eq!(
            feed_settings(&db.pool, &url)
                .await
                .expect("the feed was added"),
            (
                Some(1.5),
                true,
                true,
                Some(1),
                Some(30),
                5,
                true,
                vec!["sponsor".to_string(), "intro".to_string()],
                Some("https://www.youtube.com/@show".to_string()),
                1
            )
        );
        assert_eq!(
            feed_settings(&db.pool, &earlier).await.unwrap(),
            earlier_settings
        );
        db.close().await;
    }

    /// Retention bounds hold for everyone, admins included, on add and on edit: out of
    /// range is 400 and nothing is stored or changed.
    #[tokio::test]
    #[ignore = "needs the test Postgres"]
    async fn feed_retention_out_of_bounds_is_400() {
        let db = TestDb::migrated().await;
        let pat = upsert_user(&db.pool, "pat", true).await.unwrap();
        let cookie = signed_in(&db.pool, "boss", true).await;
        let (earlier, earlier_settings) = earlier_feed(&db.pool).await;
        let earlier_id: i32 = sqlx::query_scalar("SELECT id FROM podcast_feeds WHERE rss_url = $1")
            .bind(&earlier)
            .fetch_one(&db.pool)
            .await
            .unwrap();
        let nd = navidrome_with_feed(r#"{"username":"boss","adminRole":true,"folder":[1]}"#).await;
        let router = crate::web::create_router(state(&db.pool, &nd.uri(), pat));
        let url = format!("{}/feed.xml", nd.uri());

        for bad in [-1, 0, 1001] {
            let (status, _, body) = send(
                router.clone(),
                "POST",
                "/api/podcast-feeds",
                &[("cookie", &cookie)],
                &add_body(&url, bad),
            )
            .await;
            assert_eq!(status, 400, "add with max_episodes_override {bad}: {body}");
        }
        for patch in [
            r#"{"max_episodes_override":-1}"#,
            r#"{"max_age_days_override":0}"#,
            r#"{"max_age_days_override":3651}"#,
        ] {
            let (status, _, body) = send(
                router.clone(),
                "PATCH",
                &format!("/api/podcast-feeds/{earlier_id}"),
                &[("cookie", &cookie)],
                patch,
            )
            .await;
            assert_eq!(status, 400, "{patch}: {body}");
        }
        assert!(
            feed_settings(&db.pool, &url).await.is_none(),
            "nothing added"
        );
        assert_eq!(
            feed_settings(&db.pool, &earlier).await.unwrap(),
            earlier_settings
        );
        db.close().await;
    }

    // ---- feed setting bounds hold for the CLI too, and the YouTube URL (#34) ----

    /// `podcast-feed add --max-episodes -1` is refused before anything is stored.
    #[tokio::test]
    #[ignore = "needs the test Postgres"]
    async fn cli_add_refuses_negative_retention() {
        let db = TestDb::migrated().await;
        let config = test_config(&std::env::temp_dir());
        let err = crate::podcast_feed_cli::handle_add(
            &db.pool,
            &config,
            "http://127.0.0.1:9/feed.xml".to_string(),
            None,
            false,
            false,
            Some(-1),
            None,
            None,
            false,
            None,
            None,
        )
        .await
        .expect_err("a negative max episodes is refused");
        assert!(format!("{err:#}").contains("must be 1-1000"), "{err:#}");
        assert_eq!(feed_count(&db.pool).await, 0);
        db.close().await;
    }

    /// `podcast-feed edit --check-interval 4` is refused and the feed is unchanged;
    /// another feed is untouched either way.
    #[tokio::test]
    #[ignore = "needs the test Postgres"]
    async fn cli_edit_refuses_a_short_interval() {
        let db = TestDb::migrated().await;
        let (earlier, earlier_settings) = earlier_feed(&db.pool).await;
        let id: i32 = sqlx::query_scalar("SELECT id FROM podcast_feeds WHERE rss_url = $1")
            .bind(&earlier)
            .fetch_one(&db.pool)
            .await
            .unwrap();
        let err = crate::podcast_feed_cli::handle_edit(
            &db.pool,
            id,
            None,
            None,
            None,
            None,
            None,
            Some(4),
            None,
            None,
            None,
        )
        .await
        .expect_err("an interval under 5 is refused");
        assert!(format!("{err:#}").contains("must be 5-10080"), "{err:#}");
        assert_eq!(
            feed_settings(&db.pool, &earlier).await.unwrap(),
            earlier_settings
        );
        db.close().await;
    }

    /// Adding a feed checks the YouTube channel URL as PATCH does; an empty one is none.
    #[tokio::test]
    #[ignore = "needs the test Postgres"]
    async fn add_feed_refuses_a_non_http_youtube_url() {
        let db = TestDb::migrated().await;
        let pat = upsert_user(&db.pool, "pat", true).await.unwrap();
        let cookie = signed_in(&db.pool, "boss", true).await;
        let nd = navidrome_with_feed(r#"{"username":"boss","adminRole":true,"folder":[1]}"#).await;
        let router = crate::web::create_router(state(&db.pool, &nd.uri(), pat));
        let url = format!("{}/feed.xml", nd.uri());

        let body = serde_json::json!({"rss_url": url, "youtube_channel_url": "ftp://x/c"});
        let (status, _, resp) = send(
            router.clone(),
            "POST",
            "/api/podcast-feeds",
            &[("cookie", &cookie)],
            &body.to_string(),
        )
        .await;
        assert_eq!(status, 400, "{resp}");
        assert!(
            resp.contains("youtube_channel_url: must be an http or https URL"),
            "{resp}"
        );
        assert_eq!(feed_count(&db.pool).await, 0);

        let body = serde_json::json!({"rss_url": url, "youtube_channel_url": ""});
        let (status, _, resp) = send(
            router,
            "POST",
            "/api/podcast-feeds",
            &[("cookie", &cookie)],
            &body.to_string(),
        )
        .await;
        assert_eq!(status, 200, "{resp}");
        let stored = feed_settings(&db.pool, &url)
            .await
            .expect("the feed was added");
        assert_eq!(stored.8, None);
        db.close().await;
    }

    // ---- mix and playlist names hold at most 100 characters (#34) ----

    /// Create and rename refuse a 101-character name or playlist name, and nothing
    /// changes; another person's mix is untouched.
    #[tokio::test]
    #[ignore = "needs the test Postgres"]
    async fn long_mix_names_are_refused() {
        let db = TestDb::migrated().await;
        let pat = upsert_user(&db.pool, "pat", true).await.unwrap();
        let a = upsert_user(&db.pool, "a", false).await.unwrap();
        let b = upsert_user(&db.pool, "b", false).await.unwrap();
        let a_mix = crate::podcast_config::ensure_default_mix(&db.pool, a.id)
            .await
            .unwrap();
        let b_mix = crate::podcast_config::ensure_default_mix(&db.pool, b.id)
            .await
            .unwrap();
        let cookie = session_for(&db.pool, a.id).await;
        let nd = fake_navidrome(r#"{"username":"a","adminRole":false}"#).await;
        let router = crate::web::create_router(state(&db.pool, &nd.uri(), pat));
        let long = "a".repeat(101);

        for body in [
            serde_json::json!({ "name": long }),
            serde_json::json!({ "name": "Commute", "podcast_playlist_name": long }),
        ] {
            let (status, _, resp) = send(
                router.clone(),
                "POST",
                "/api/podcast-mixes",
                &[("cookie", &cookie)],
                &body.to_string(),
            )
            .await;
            assert_eq!(status, 400, "{body}: {resp}");
            assert!(resp.contains("must be 1-100 characters"), "{resp}");
        }
        let (status, _, resp) = send(
            router,
            "PUT",
            &format!("/api/podcast-mixes/{}", a_mix.id),
            &[("cookie", &cookie)],
            &serde_json::json!({ "name": long }).to_string(),
        )
        .await;
        assert_eq!(status, 400, "{resp}");

        let a_mixes = crate::podcast_config::list_mixes(&db.pool, a.id)
            .await
            .unwrap();
        assert_eq!(a_mixes.len(), 1, "no mix was created");
        assert_eq!(a_mixes[0].name, a_mix.name, "the rename did not happen");
        let b_mixes = crate::podcast_config::list_mixes(&db.pool, b.id)
            .await
            .unwrap();
        assert_eq!((b_mixes.len(), &b_mixes[0].name), (1, &b_mix.name));
        db.close().await;
    }

    /// The default mix's settings route refuses a 101-character playlist name with
    /// 400, and the stored name is unchanged.
    #[tokio::test]
    #[ignore = "needs the test Postgres"]
    async fn mixer_config_refuses_a_long_playlist_name() {
        let db = TestDb::migrated().await;
        let pat = upsert_user(&db.pool, "pat", true).await.unwrap();
        let a = upsert_user(&db.pool, "a", false).await.unwrap();
        let before = crate::podcast_config::ensure_default_mix(&db.pool, a.id)
            .await
            .unwrap();
        let cookie = session_for(&db.pool, a.id).await;
        let nd = fake_navidrome(r#"{"username":"a","adminRole":false}"#).await;
        let router = crate::web::create_router(state(&db.pool, &nd.uri(), pat));

        let body = serde_json::json!({ "podcast_playlist_name": "a".repeat(101) });
        let (status, _, resp) = send(
            router,
            "PUT",
            "/api/podcast-mixer/config",
            &[("cookie", &cookie)],
            &body.to_string(),
        )
        .await;
        assert_eq!(status, 400, "{resp}");
        assert!(resp.contains("must be 1-100 characters"), "{resp}");
        let after = crate::podcast_config::ensure_default_mix(&db.pool, a.id)
            .await
            .unwrap();
        assert_eq!(after.podcast_playlist_name, before.podcast_playlist_name);
        db.close().await;
    }

    // ---- the add reply says when settings were dropped (#34) ----

    fn reply(body: &str) -> serde_json::Value {
        serde_json::from_str(body).unwrap_or_else(|e| panic!("{e}: {body}"))
    }

    /// A non-admin's settings are dropped and the reply says so, with the reason.
    #[tokio::test]
    #[ignore = "needs the test Postgres"]
    async fn add_feed_reports_settings_dropped_for_a_non_admin() {
        let db = TestDb::migrated().await;
        let pat = upsert_user(&db.pool, "pat", true).await.unwrap();
        let cookie = signed_in(&db.pool, "kid", false).await;
        let nd = navidrome_with_feed(r#"{"username":"kid","adminRole":false,"folder":[1]}"#).await;
        let router = crate::web::create_router(state(&db.pool, &nd.uri(), pat));
        let url = format!("{}/feed.xml", nd.uri());

        let body = serde_json::json!({ "rss_url": url, "playback_speed": 1.5 });
        let (status, _, resp) = send(
            router,
            "POST",
            "/api/podcast-feeds",
            &[("cookie", &cookie)],
            &body.to_string(),
        )
        .await;
        assert_eq!(status, 200, "{resp}");
        let r = reply(&resp);
        assert_eq!(r["settings_dropped"], true, "{resp}");
        assert_eq!(r["settings_dropped_reason"], "not_admin", "{resp}");
        assert_eq!(r["rss_url"], url, "the feed is still in the reply: {resp}");
        let stored = feed_settings(&db.pool, &url)
            .await
            .expect("the feed was added");
        assert_eq!(stored.0, None);
        db.close().await;
    }

    /// An admin whose live check fails is told so, not that they are not an admin.
    #[tokio::test]
    #[ignore = "needs the test Postgres"]
    async fn add_feed_reports_a_failed_admin_check() {
        let db = TestDb::migrated().await;
        let pat = upsert_user(&db.pool, "pat", true).await.unwrap();
        let cookie = signed_in(&db.pool, "boss", true).await;
        let nd = MockServer::start().await;
        Mock::given(path("/rest/ping.view"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_string(r#"{"subsonic-response":{"status":"ok","version":"1.16.1"}}"#),
            )
            .mount(&nd)
            .await;
        Mock::given(path("/rest/getUser.view"))
            .respond_with(ResponseTemplate::new(500))
            .mount(&nd)
            .await;
        let feed = navidrome_with_feed(r#"{"username":"boss","adminRole":true}"#).await;
        let router = crate::web::create_router(state(&db.pool, &nd.uri(), pat));
        let url = format!("{}/feed.xml", feed.uri());

        let body = serde_json::json!({ "rss_url": url, "playback_speed": 1.5 });
        let (status, _, resp) = send(
            router,
            "POST",
            "/api/podcast-feeds",
            &[("cookie", &cookie)],
            &body.to_string(),
        )
        .await;
        assert_eq!(status, 200, "{resp}");
        let r = reply(&resp);
        assert_eq!(r["settings_dropped"], true, "{resp}");
        assert_eq!(r["settings_dropped_reason"], "admin_check_failed", "{resp}");
        db.close().await;
    }

    /// A plain add drops nothing: the flag is false and there is no reason.
    #[tokio::test]
    #[ignore = "needs the test Postgres"]
    async fn a_plain_add_drops_nothing() {
        let db = TestDb::migrated().await;
        let pat = upsert_user(&db.pool, "pat", true).await.unwrap();
        let cookie = signed_in(&db.pool, "kid", false).await;
        let nd = navidrome_with_feed(r#"{"username":"kid","adminRole":false,"folder":[1]}"#).await;
        let router = crate::web::create_router(state(&db.pool, &nd.uri(), pat));
        let url = format!("{}/feed.xml", nd.uri());

        let body = serde_json::json!({ "rss_url": url });
        let (status, _, resp) = send(
            router,
            "POST",
            "/api/podcast-feeds",
            &[("cookie", &cookie)],
            &body.to_string(),
        )
        .await;
        assert_eq!(status, 200, "{resp}");
        let r = reply(&resp);
        assert_eq!(r["settings_dropped"], false, "{resp}");
        assert!(r.get("settings_dropped_reason").is_none(), "{resp}");
        db.close().await;
    }

    /// #34: an admin who submits the add form untouched (every setting at its
    /// default, interval blank) has nothing to drop, even when the admin check fails.
    #[tokio::test]
    #[ignore = "needs the test Postgres"]
    async fn admin_full_form_with_a_blank_interval_drops_nothing() {
        let db = TestDb::migrated().await;
        let pat = upsert_user(&db.pool, "pat", true).await.unwrap();
        let cookie = signed_in(&db.pool, "boss", true).await;
        let nd = MockServer::start().await;
        Mock::given(path("/rest/ping.view"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_string(r#"{"subsonic-response":{"status":"ok","version":"1.16.1"}}"#),
            )
            .mount(&nd)
            .await;
        Mock::given(path("/rest/getUser.view"))
            .respond_with(ResponseTemplate::new(500))
            .mount(&nd)
            .await;
        let feed = navidrome_with_feed(r#"{"username":"boss","adminRole":true}"#).await;
        let router = crate::web::create_router(state(&db.pool, &nd.uri(), pat));
        let url = format!("{}/feed.xml", feed.uri());

        // What pdAddFeedSettings sends for an untouched form.
        let body = serde_json::json!({
            "rss_url": url,
            "playback_speed": null,
            "silence_removal_enabled": false,
            "transcription_enabled": false,
            "max_episodes_override": null,
            "max_age_days_override": null,
            "check_interval_minutes": null,
            "sponsorblock_enabled": false,
            "sponsorblock_categories": ["sponsor"],
            "youtube_channel_url": null,
        });
        let (status, _, resp) = send(
            router,
            "POST",
            "/api/podcast-feeds",
            &[("cookie", &cookie)],
            &body.to_string(),
        )
        .await;
        assert_eq!(status, 200, "{resp}");
        let r: serde_json::Value = serde_json::from_str(&resp).unwrap();
        assert_eq!(r["settings_dropped"], false, "{resp}");
        db.close().await;
    }

    // ---- feed fetches refuse home-network addresses (#33) ----

    /// Adding a feed whose URL is on the local network is refused with 400 and stores
    /// nothing; the server never fetches it.
    #[tokio::test]
    #[ignore = "needs the test Postgres"]
    async fn adding_a_private_feed_is_refused() {
        let db = TestDb::migrated().await;
        let pat = upsert_user(&db.pool, "pat", true).await.unwrap();
        let cookie = signed_in(&db.pool, "boss", true).await;
        let (earlier, earlier_settings) = earlier_feed(&db.pool).await;
        let nd = navidrome_with_feed(r#"{"username":"boss","adminRole":true,"folder":[1]}"#).await;
        let mut cfg = config(&nd.uri());
        cfg.allow_private_fetch = false;
        let state = AppState::new(db.pool.clone(), cfg, SecretKey::for_tests(), pat, None);
        let router = crate::web::create_router(state);
        let before = feed_count(&db.pool).await;

        let url = format!("{}/feed.xml", nd.uri());
        let (status, _, body) = send(
            router,
            "POST",
            "/api/podcast-feeds",
            &[("cookie", &cookie)],
            &serde_json::json!({ "rss_url": url }).to_string(),
        )
        .await;
        assert_eq!(status, 400, "{body}");
        assert_eq!(
            body, r#"{"errors":["rss_url: points at a private or local network address"]}"#,
            "{body}"
        );
        assert_eq!(feed_count(&db.pool).await, before, "no feed stored");
        assert_eq!(
            feed_settings(&db.pool, &earlier).await.unwrap(),
            earlier_settings
        );
        db.close().await;
    }

    // ---- adding a feed asks Navidrome first (#34) ----

    async fn feed_count(pool: &PgPool) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM podcast_feeds")
            .fetch_one(pool)
            .await
            .unwrap()
    }

    /// A server with the RSS feed at `/feed.xml` whose `ping` answers `ping`.
    async fn feed_server_with_ping(
        ping: ResponseTemplate,
        expected_pings: Option<u64>,
    ) -> MockServer {
        let server =
            navidrome_with_feed(r#"{"username":"a","adminRole":false,"folder":[1]}"#).await;
        let mock = Mock::given(path("/rest/ping.view")).respond_with(ping);
        let mock = match expected_pings {
            Some(n) => mock.expect(n),
            None => mock,
        };
        // Priority 1 beats the fixture's own ping (priority 5): wiremock picks the
        // lowest priority number, whatever the mount order.
        mock.with_priority(1).mount(&server).await;
        server
    }

    #[tokio::test]
    #[ignore = "needs the test Postgres"]
    async fn add_feed_by_a_refused_person_stores_nothing() {
        let db = TestDb::migrated().await;
        let pat = upsert_user(&db.pool, "pat", true).await.unwrap();
        let a = upsert_user(&db.pool, "a", false).await.unwrap();
        let b = upsert_user(&db.pool, "b", false).await.unwrap();
        let a_cookie = session_for(&db.pool, a.id).await;
        session_for(&db.pool, b.id).await;
        let nd =
            feed_server_with_ping(ResponseTemplate::new(200).set_body_string(REFUSED), None).await;
        let router = crate::web::create_router(state(&db.pool, &nd.uri(), pat));
        let before = feed_count(&db.pool).await;

        let (status, cookies, body) = send(
            router,
            "POST",
            "/api/podcast-feeds",
            &[("cookie", &a_cookie)],
            &format!(r#"{{"rss_url":"{}/feed.xml"}}"#, nd.uri()),
        )
        .await;
        assert_eq!(status, 401, "{body}");
        assert_eq!(body, r#"{"error":"Sign in again"}"#);
        assert!(cookies.iter().any(|c| c == CLEARED), "{cookies:?}");
        assert_eq!(sessions_of(&db.pool, a.id).await, 0);
        assert_eq!(sessions_of(&db.pool, b.id).await, 1);
        assert_eq!(feed_count(&db.pool).await, before, "no feed stored");
        db.close().await;
    }

    #[tokio::test]
    #[ignore = "needs the test Postgres"]
    async fn add_feed_while_navidrome_is_down_stores_nothing() {
        let db = TestDb::migrated().await;
        let pat = upsert_user(&db.pool, "pat", true).await.unwrap();
        let a = upsert_user(&db.pool, "a", false).await.unwrap();
        let a_cookie = session_for(&db.pool, a.id).await;
        let feeds = navidrome_with_feed(r#"{"username":"a","adminRole":false,"folder":[1]}"#).await;
        let router = crate::web::create_router(state(&db.pool, "http://127.0.0.1:9", pat));
        let before = feed_count(&db.pool).await;

        let (status, cookies, body) = send(
            router,
            "POST",
            "/api/podcast-feeds",
            &[("cookie", &a_cookie)],
            &format!(r#"{{"rss_url":"{}/feed.xml"}}"#, feeds.uri()),
        )
        .await;
        assert_eq!(status, 502, "{body}");
        assert_eq!(
            body,
            r#"{"error":"Navidrome is not answering, try again soon"}"#
        );
        assert!(!cookies.iter().any(|c| c == CLEARED), "{cookies:?}");
        assert_eq!(sessions_of(&db.pool, a.id).await, 1);
        assert_eq!(feed_count(&db.pool).await, before, "no feed stored");
        db.close().await;
    }

    #[tokio::test]
    #[ignore = "needs the test Postgres"]
    async fn api_key_adds_a_feed_without_a_ping() {
        let db = TestDb::migrated().await;
        let pat = upsert_user(&db.pool, "pat", true).await.unwrap();
        let nd =
            feed_server_with_ping(ResponseTemplate::new(200).set_body_string(REFUSED), Some(0))
                .await;
        let state = AppState::new(
            db.pool.clone(),
            config(&nd.uri()),
            SecretKey::for_tests(),
            pat.clone(),
            Some("test-api-key".to_string()),
        );
        let router = crate::web::create_router(state);
        let before = feed_count(&db.pool).await;

        let (status, _, body) = send(
            router,
            "POST",
            "/api/podcast-feeds",
            &[("authorization", "Bearer test-api-key")],
            &format!(r#"{{"rss_url":"{}/feed.xml"}}"#, nd.uri()),
        )
        .await;
        assert_eq!(status, 200, "{body}");
        assert_eq!(feed_count(&db.pool).await, before + 1, "the feed is stored");
        nd.verify().await;
        db.close().await;
    }

    #[tokio::test]
    #[ignore = "needs the test Postgres"]
    async fn add_feed_refused_by_the_admin_check_stores_nothing() {
        let db = TestDb::migrated().await;
        let pat = upsert_user(&db.pool, "pat", true).await.unwrap();
        let a = upsert_user(&db.pool, "a", true).await.unwrap();
        let b = upsert_user(&db.pool, "b", false).await.unwrap();
        let a_cookie = session_for(&db.pool, a.id).await;
        session_for(&db.pool, b.id).await;
        // Accepts the ping, then refuses getUser: the settings' admin check.
        let nd = navidrome_with_feed(r#"{"username":"a","adminRole":true,"folder":[1]}"#).await;
        Mock::given(path("/rest/getUser.view"))
            .respond_with(ResponseTemplate::new(200).set_body_string(REFUSED))
            .with_priority(1)
            .mount(&nd)
            .await;
        let router = crate::web::create_router(state(&db.pool, &nd.uri(), pat));
        let url = format!("{}/feed.xml", nd.uri());
        let before = feed_count(&db.pool).await;

        let (status, cookies, body) = send(
            router,
            "POST",
            "/api/podcast-feeds",
            &[("cookie", &a_cookie)],
            &add_body(&url, 1),
        )
        .await;
        assert_eq!(status, 401, "{body}");
        assert!(cookies.iter().any(|c| c == CLEARED), "{cookies:?}");
        assert_eq!(sessions_of(&db.pool, a.id).await, 0);
        assert_eq!(sessions_of(&db.pool, b.id).await, 1);
        assert_eq!(feed_count(&db.pool).await, before, "no feed stored");
        db.close().await;
    }

    // ---- the mix and mark-played loops stop at a refusal (#34 part 2) ----

    /// `user`'s default mix with one enabled headline pick of `album`.
    async fn mix_with_pick(pool: &PgPool, user_id: i32, album: &str) {
        let mix = crate::podcast_config::ensure_default_mix(pool, user_id)
            .await
            .unwrap();
        // No music playlist: a preview's only Navidrome calls are the picks', so a
        // refusal there must not turn into a 200 with an empty mix (#34).
        assert_eq!(mix.music_playlist_id, "");
        let sub = crate::podcast_config::add_subscription(pool, user_id, "Show", album, "latest")
            .await
            .unwrap();
        crate::podcast_config::add_subscription_to_mix(pool, user_id, mix.id, sub.id, "headline")
            .await
            .unwrap();
    }

    /// #34: the hidden list deletes a hide whose song Navidrome reports not found (for
    /// that person only), and keeps one it cannot look up, labelled as such.
    #[tokio::test]
    #[ignore = "needs the test Postgres"]
    async fn hide_list_prunes_gone_songs_and_keeps_the_rest() {
        use wiremock::matchers::query_param;
        let db = TestDb::migrated().await;
        let pat = upsert_user(&db.pool, "pat", true).await.unwrap();
        let a = upsert_user(&db.pool, "a", false).await.unwrap();
        let b = upsert_user(&db.pool, "b", false).await.unwrap();
        for (user, song, age) in [
            (a.id, "s-ok", 3),
            (a.id, "s-gone", 2),
            (a.id, "s-down", 1),
            (b.id, "s-gone", 1),
        ] {
            sqlx::query(
                "INSERT INTO podcast_episode_hides (user_id, navidrome_song_id, created_at) \
                 VALUES ($1, $2, now() - make_interval(mins => $3))",
            )
            .bind(user)
            .bind(song)
            .bind(age)
            .execute(&db.pool)
            .await
            .unwrap();
        }
        let cookie = session_for(&db.pool, a.id).await;
        let nd = MockServer::start().await;
        Mock::given(path("/rest/getSong.view"))
            .and(query_param("id", "s-ok"))
            .respond_with(ResponseTemplate::new(200).set_body_string(
                r#"{"subsonic-response":{"status":"ok","version":"1.16.1","song":{"id":"s-ok","title":"Kept"}}}"#,
            ))
            .mount(&nd)
            .await;
        Mock::given(path("/rest/getSong.view"))
            .and(query_param("id", "s-gone"))
            .respond_with(ResponseTemplate::new(200).set_body_string(
                r#"{"subsonic-response":{"status":"failed","version":"1.16.1","error":{"code":70,"message":"Song not found"}}}"#,
            ))
            .mount(&nd)
            .await;
        Mock::given(path("/rest/getSong.view"))
            .and(query_param("id", "s-down"))
            .respond_with(ResponseTemplate::new(500))
            .mount(&nd)
            .await;
        let router = crate::web::create_router(state(&db.pool, &nd.uri(), pat));

        let (status, _, body) = send(
            router,
            "GET",
            "/api/episode-hides",
            &[("cookie", &cookie)],
            "",
        )
        .await;
        assert_eq!(status, 200, "{body}");
        let got: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(
            got,
            serde_json::json!([
                {"song_id": "s-down", "title": "Can't reach Navidrome right now"},
                {"song_id": "s-ok", "title": "Kept"}
            ])
        );
        let rows = |user: i32| {
            let pool = db.pool.clone();
            async move {
                let mut v: Vec<String> = sqlx::query_scalar(
                    "SELECT navidrome_song_id FROM podcast_episode_hides WHERE user_id = $1",
                )
                .bind(user)
                .fetch_all(&pool)
                .await
                .unwrap();
                v.sort();
                v
            }
        };
        assert_eq!(rows(a.id).await, ["s-down", "s-ok"]);
        assert_eq!(rows(b.id).await, ["s-gone"]);
        db.close().await;
    }

    /// #34 review: when every hide looks gone at once (an unmounted NAS whose files a
    /// scan marked missing, or the Podcasts library taken away), that is an outage,
    /// not a cleanup: nothing is deleted and each is listed as not in the library.
    #[tokio::test]
    #[ignore = "needs the test Postgres"]
    async fn hide_list_prunes_nothing_when_every_song_looks_gone() {
        let db = TestDb::migrated().await;
        let pat = upsert_user(&db.pool, "pat", true).await.unwrap();
        let a = upsert_user(&db.pool, "a", false).await.unwrap();
        for song in ["s-1", "s-2"] {
            crate::episode_hides::hide_episode(&db.pool, a.id, song)
                .await
                .unwrap();
        }
        let cookie = session_for(&db.pool, a.id).await;
        let nd = MockServer::start().await;
        Mock::given(path("/rest/getSong.view"))
            .respond_with(ResponseTemplate::new(200).set_body_string(
                r#"{"subsonic-response":{"status":"failed","version":"1.16.1","error":{"code":70,"message":"Song not found"}}}"#,
            ))
            .mount(&nd)
            .await;
        let router = crate::web::create_router(state(&db.pool, &nd.uri(), pat));

        let (status, _, body) = send(
            router,
            "GET",
            "/api/episode-hides",
            &[("cookie", &cookie)],
            "",
        )
        .await;
        assert_eq!(status, 200, "{body}");
        let got: serde_json::Value = serde_json::from_str(&body).unwrap();
        let titles: Vec<&str> = got
            .as_array()
            .unwrap()
            .iter()
            .map(|h| h["title"].as_str().unwrap())
            .collect();
        assert_eq!(titles, ["Not in the library right now"; 2], "{body}");
        assert_eq!(
            crate::episode_hides::hidden_song_ids(&db.pool, a.id)
                .await
                .unwrap()
                .len(),
            2,
            "nothing pruned"
        );
        db.close().await;
    }

    /// #34: the Hide marker on the legacy mixer's tracks (`/api/podcast-mixer/tracks`,
    /// used when no mix is selected) matches what that run blends: every subscription
    /// switched on, whether or not it is a pick in the default mix. A switched-off
    /// subscription's episode offers no Hide.
    #[tokio::test]
    #[ignore = "needs the test Postgres"]
    async fn disabled_picks_get_no_hide_marker() {
        let db = TestDb::migrated().await;
        let pat = upsert_user(&db.pool, "pat", true).await.unwrap();
        let a = upsert_user(&db.pool, "a", false).await.unwrap();
        let mix = crate::podcast_config::ensure_default_mix(&db.pool, a.id)
            .await
            .unwrap();
        // "On" is a pick in the default mix; "Loose" is subscribed but not picked
        // there; "Off" is a pick whose subscription is switched off.
        for (name, album, in_mix, on) in [
            ("On", "al-on", true, true),
            ("Loose", "al-loose", false, true),
            ("Off", "al-off", true, false),
        ] {
            let sub =
                crate::podcast_config::add_subscription(&db.pool, a.id, name, album, "latest")
                    .await
                    .unwrap();
            if in_mix {
                crate::podcast_config::add_subscription_to_mix(
                    &db.pool, a.id, mix.id, sub.id, "headline",
                )
                .await
                .unwrap();
            }
            if !on {
                crate::podcast_config::set_enabled(&db.pool, a.id, album, false)
                    .await
                    .unwrap();
            }
        }
        let cookie = session_for(&db.pool, a.id).await;
        let nd = MockServer::start().await;
        Mock::given(path("/rest/getPlaylists.view"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "subsonic-response": {"status": "ok", "version": "1.16.1", "playlists": {"playlist": [
                    {"id": "p1", "name": mix.podcast_playlist_name, "owner": "a"}
                ]}}
            })))
            .mount(&nd)
            .await;
        Mock::given(path("/rest/getPlaylist.view"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "subsonic-response": {"status": "ok", "version": "1.16.1", "playlist": {
                    "id": "p1", "name": mix.podcast_playlist_name, "entry": [
                        {"id": "s-on", "title": "On ep", "albumId": "al-on"},
                        {"id": "s-loose", "title": "Loose ep", "albumId": "al-loose"},
                        {"id": "s-off", "title": "Off ep", "albumId": "al-off"},
                        {"id": "s-music", "title": "Song", "albumId": "al-music"}
                    ]
                }}
            })))
            .mount(&nd)
            .await;
        let router = crate::web::create_router(state(&db.pool, &nd.uri(), pat));

        let (status, _, body) = send(
            router,
            "GET",
            "/api/podcast-mixer/tracks",
            &[("cookie", &cookie)],
            "",
        )
        .await;
        assert_eq!(status, 200, "{body}");
        let r: serde_json::Value = serde_json::from_str(&body).unwrap();
        let marks: Vec<(String, bool)> = r["tracks"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| {
                (
                    t["id"].as_str().unwrap().to_string(),
                    t["is_podcast"].as_bool().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            marks,
            vec![
                ("s-on".to_string(), true),
                ("s-loose".to_string(), true),
                ("s-off".to_string(), false),
                ("s-music".to_string(), false)
            ]
        );
        db.close().await;
    }

    /// #34: mark-played looks the albums up before it marks anything, so a refusal
    /// there sends no scrobble.
    #[tokio::test]
    #[ignore = "needs the test Postgres"]
    async fn refused_album_lookup_marks_nothing() {
        let db = TestDb::migrated().await;
        let pat = upsert_user(&db.pool, "pat", true).await.unwrap();
        let a = upsert_user(&db.pool, "a", false).await.unwrap();
        crate::podcast_config::ensure_default_mix(&db.pool, a.id)
            .await
            .unwrap();
        let a_cookie = session_for(&db.pool, a.id).await;
        let nd = MockServer::start().await;
        Mock::given(path("/rest/getSong.view"))
            .respond_with(ResponseTemplate::new(200).set_body_string(REFUSED))
            .with_priority(1)
            .mount(&nd)
            .await;
        Mock::given(path("/rest/scrobble.view"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_string(r#"{"subsonic-response":{"status":"ok","version":"1.16.1"}}"#),
            )
            .expect(0)
            .with_priority(1)
            .mount(&nd)
            .await;
        Mock::given(wiremock::matchers::any())
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_string(r#"{"subsonic-response":{"status":"ok","version":"1.16.1"}}"#),
            )
            .with_priority(10)
            .mount(&nd)
            .await;
        let router = crate::web::create_router(state(&db.pool, &nd.uri(), pat));

        let (status, _, body) = send(
            router,
            "POST",
            "/api/podcast-mixer/mark-played",
            &[("cookie", &a_cookie)],
            r#"{"track_ids":["t1"]}"#,
        )
        .await;
        assert_eq!(status, 401, "{body}");
        nd.verify().await;
        db.close().await;
    }

    /// #34: a refused discovery-section pick in a named mix's preview ends the
    /// person's sessions too.
    #[tokio::test]
    #[ignore = "needs the test Postgres"]
    async fn refused_discovery_pick_in_a_named_mix_preview_ends_sessions() {
        let db = TestDb::migrated().await;
        let pat = upsert_user(&db.pool, "pat", true).await.unwrap();
        let a = upsert_user(&db.pool, "a", false).await.unwrap();
        let b = upsert_user(&db.pool, "b", false).await.unwrap();
        let mix = crate::podcast_config::create_mix(
            &db.pool,
            a.id,
            "Commute",
            "",
            "Podcasts - Commute",
            1,
            3,
            4,
        )
        .await
        .unwrap();
        let sub = crate::podcast_config::add_subscription(&db.pool, a.id, "Show", "al-1", "latest")
            .await
            .unwrap();
        crate::podcast_config::add_subscription_to_mix(&db.pool, a.id, mix.id, sub.id, "discovery")
            .await
            .unwrap();
        let a_cookie = session_for(&db.pool, a.id).await;
        session_for(&db.pool, b.id).await;
        let nd = refusing_navidrome().await;
        let router = crate::web::create_router(state(&db.pool, &nd.uri(), pat));

        let (status, cookies, body) = send(
            router,
            "GET",
            &format!("/api/podcast-mixes/{}/preview", mix.id),
            &[("cookie", &a_cookie)],
            "",
        )
        .await;
        assert_eq!(status, 401, "{body}");
        assert!(cookies.iter().any(|c| c == CLEARED), "{cookies:?}");
        assert_eq!(sessions_of(&db.pool, a.id).await, 0);
        assert_eq!(sessions_of(&db.pool, b.id).await, 1);
        db.close().await;
    }

    #[tokio::test]
    #[ignore = "needs the test Postgres"]
    async fn refused_album_fetch_in_a_preview_ends_sessions() {
        let db = TestDb::migrated().await;
        let pat = upsert_user(&db.pool, "pat", true).await.unwrap();
        let a = upsert_user(&db.pool, "a", false).await.unwrap();
        let b = upsert_user(&db.pool, "b", false).await.unwrap();
        mix_with_pick(&db.pool, a.id, "al-1").await;
        let a_cookie = session_for(&db.pool, a.id).await;
        session_for(&db.pool, b.id).await;
        let nd = refusing_navidrome().await;
        let router = crate::web::create_router(state(&db.pool, &nd.uri(), pat));

        let (status, cookies, body) = send(
            router,
            "GET",
            "/api/podcast-mixer/preview",
            &[("cookie", &a_cookie)],
            "",
        )
        .await;
        assert_eq!(status, 401, "{body}");
        assert_eq!(body, r#"{"error":"Sign in again"}"#);
        assert!(cookies.iter().any(|c| c == CLEARED), "{cookies:?}");
        assert_eq!(sessions_of(&db.pool, a.id).await, 0);
        assert_eq!(sessions_of(&db.pool, b.id).await, 1);
        db.close().await;
    }

    #[tokio::test]
    #[ignore = "needs the test Postgres"]
    async fn refused_scrobble_in_mark_played_ends_sessions() {
        let db = TestDb::migrated().await;
        let pat = upsert_user(&db.pool, "pat", true).await.unwrap();
        let a = upsert_user(&db.pool, "a", false).await.unwrap();
        let b = upsert_user(&db.pool, "b", false).await.unwrap();
        mix_with_pick(&db.pool, a.id, "al-1").await;
        let a_cookie = session_for(&db.pool, a.id).await;
        session_for(&db.pool, b.id).await;
        // Only scrobble is refused: the playlist list and the song lookup answer, so
        // today the request would carry on and record the album as played.
        let nd = MockServer::start().await;
        Mock::given(path("/rest/scrobble.view"))
            .respond_with(ResponseTemplate::new(200).set_body_string(REFUSED))
            .mount(&nd)
            .await;
        Mock::given(path("/rest/getPlaylists.view"))
            .respond_with(ResponseTemplate::new(200).set_body_string(
                r#"{"subsonic-response":{"status":"ok","version":"1.16.1","playlists":{"playlist":[]}}}"#,
            ))
            .mount(&nd)
            .await;
        Mock::given(path("/rest/getSong.view"))
            .respond_with(ResponseTemplate::new(200).set_body_string(
                r#"{"subsonic-response":{"status":"ok","version":"1.16.1","song":{"id":"t1","title":"t1","albumId":"al-1"}}}"#,
            ))
            .mount(&nd)
            .await;
        let router = crate::web::create_router(state(&db.pool, &nd.uri(), pat));

        let (status, cookies, body) = send(
            router,
            "POST",
            "/api/podcast-mixer/mark-played",
            &[("cookie", &a_cookie)],
            r#"{"track_ids":["t1"]}"#,
        )
        .await;
        assert_eq!(status, 401, "{body}");
        assert!(cookies.iter().any(|c| c == CLEARED), "{cookies:?}");
        assert_eq!(sessions_of(&db.pool, a.id).await, 0);
        assert_eq!(sessions_of(&db.pool, b.id).await, 1);
        let played: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM podcast_mix_subscriptions WHERE last_episode_played_at IS NOT NULL",
        )
        .fetch_one(&db.pool)
        .await
        .unwrap();
        assert_eq!(played, 0, "nothing recorded as played");
        db.close().await;
    }

    /// A mix with no picks and no music playlist: its blend is empty, so a run only
    /// lists playlists and writes (clears) the person's own one.
    async fn empty_mix(pool: &PgPool, user: i32, name: &str, is_default: bool) -> i32 {
        sqlx::query_scalar(
            "INSERT INTO podcast_mixes (user_id, name, is_default, music_playlist_id, podcast_playlist_name)
             VALUES ($1, $2, $3, '', $4) RETURNING id",
        )
        .bind(user)
        .bind(name)
        .bind(is_default)
        .bind(format!("PL {name}"))
        .fetch_one(pool)
        .await
        .unwrap()
    }

    async fn last_run_of(pool: &PgPool, mix: i32) -> Option<DateTime<Utc>> {
        sqlx::query_scalar("SELECT last_run_at FROM podcast_mixes WHERE id = $1")
            .bind(mix)
            .fetch_one(pool)
            .await
            .unwrap()
    }

    /// Navidrome for a run: `own` lists a playlist named `PL <own>` owned by "a"
    /// (none when `None`), and every playlist write succeeds.
    async fn run_navidrome(own: Option<&str>) -> MockServer {
        let nd = MockServer::start().await;
        let lists = match own {
            Some(name) => {
                serde_json::json!([{"id": "p1", "name": format!("PL {name}"), "owner": "a"}])
            }
            None => serde_json::json!([]),
        };
        Mock::given(path("/rest/getPlaylists.view"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "subsonic-response": {"status": "ok", "version": "1.16.1", "playlists": {"playlist": lists}}
            })))
            .mount(&nd)
            .await;
        Mock::given(path("/rest/createPlaylist.view"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "subsonic-response": {"status": "ok", "version": "1.16.1",
                    "playlist": {"id": "p1", "name": "PL", "owner": "a"}}
            })))
            .mount(&nd)
            .await;
        nd
    }

    /// #42: a run that wrote its playlist records that mix's time, and only that mix's.
    #[tokio::test]
    #[ignore = "needs the test Postgres"]
    async fn a_mix_run_records_only_that_mix() {
        let db = TestDb::migrated().await;
        let pat = upsert_user(&db.pool, "pat", true).await.unwrap();
        let a = upsert_user(&db.pool, "a", false).await.unwrap();
        let m1 = empty_mix(&db.pool, a.id, "One", true).await;
        let m2 = empty_mix(&db.pool, a.id, "Two", false).await;
        let cookie = session_for(&db.pool, a.id).await;
        let nd = run_navidrome(Some("Two")).await;
        let router = crate::web::create_router(state(&db.pool, &nd.uri(), pat));

        let uri = format!("/api/podcast-mixes/{m2}/run");
        let (status, _, body) = send(router, "POST", &uri, &[("cookie", &cookie)], "").await;
        assert_eq!(status, 200, "{body}");
        assert!(last_run_of(&db.pool, m2).await.is_some(), "the run's mix");
        assert!(last_run_of(&db.pool, m1).await.is_none(), "another mix");
        db.close().await;
    }

    /// #42: the default-mix Run records the default mix.
    #[tokio::test]
    #[ignore = "needs the test Postgres"]
    async fn the_default_run_records_the_default_mix() {
        let db = TestDb::migrated().await;
        let pat = upsert_user(&db.pool, "pat", true).await.unwrap();
        let a = upsert_user(&db.pool, "a", false).await.unwrap();
        let m1 = empty_mix(&db.pool, a.id, "One", true).await;
        let m2 = empty_mix(&db.pool, a.id, "Two", false).await;
        let cookie = session_for(&db.pool, a.id).await;
        let nd = run_navidrome(Some("One")).await;
        let router = crate::web::create_router(state(&db.pool, &nd.uri(), pat));

        let (status, _, body) = send(
            router,
            "POST",
            "/api/podcast-mixer/run",
            &[("cookie", &cookie)],
            "",
        )
        .await;
        assert_eq!(status, 200, "{body}");
        assert!(last_run_of(&db.pool, m1).await.is_some(), "the default mix");
        assert!(last_run_of(&db.pool, m2).await.is_none(), "another mix");
        db.close().await;
    }

    /// #42: a refused run (nothing to blend, no playlist to clear) records nothing.
    #[tokio::test]
    #[ignore = "needs the test Postgres"]
    async fn a_refused_run_records_nothing() {
        let db = TestDb::migrated().await;
        let pat = upsert_user(&db.pool, "pat", true).await.unwrap();
        let a = upsert_user(&db.pool, "a", false).await.unwrap();
        let m1 = empty_mix(&db.pool, a.id, "One", true).await;
        let cookie = session_for(&db.pool, a.id).await;
        let nd = run_navidrome(None).await;
        let router = crate::web::create_router(state(&db.pool, &nd.uri(), pat));

        let uri = format!("/api/podcast-mixes/{m1}/run");
        let (status, _, body) = send(router, "POST", &uri, &[("cookie", &cookie)], "").await;
        assert_eq!(status, 409, "{body}");
        assert!(last_run_of(&db.pool, m1).await.is_none());
        db.close().await;
    }

    /// #42: a preview writes nothing to Navidrome and records nothing.
    #[tokio::test]
    #[ignore = "needs the test Postgres"]
    async fn a_preview_records_nothing() {
        let db = TestDb::migrated().await;
        let pat = upsert_user(&db.pool, "pat", true).await.unwrap();
        let a = upsert_user(&db.pool, "a", false).await.unwrap();
        let m1 = empty_mix(&db.pool, a.id, "One", true).await;
        let cookie = session_for(&db.pool, a.id).await;
        let nd = run_navidrome(Some("One")).await;
        let router = crate::web::create_router(state(&db.pool, &nd.uri(), pat));

        let uri = format!("/api/podcast-mixes/{m1}/preview");
        let (status, _, body) = send(router, "GET", &uri, &[("cookie", &cookie)], "").await;
        assert_eq!(status, 200, "{body}");
        assert!(last_run_of(&db.pool, m1).await.is_none());
        db.close().await;
    }

    /// #42: status answers for the asked mix, the default mix without one, and 404 for
    /// another person's mix. The old in-memory log is gone from the reply.
    #[tokio::test]
    #[ignore = "needs the test Postgres"]
    async fn status_reports_the_asked_mix() {
        let db = TestDb::migrated().await;
        let pat = upsert_user(&db.pool, "pat", true).await.unwrap();
        let a = upsert_user(&db.pool, "a", false).await.unwrap();
        let b = upsert_user(&db.pool, "b", false).await.unwrap();
        empty_mix(&db.pool, a.id, "One", true).await;
        let m2 = empty_mix(&db.pool, a.id, "Two", false).await;
        let m3 = empty_mix(&db.pool, b.id, "Three", true).await;
        crate::podcast_config::record_mix_run(&db.pool, m2)
            .await
            .unwrap();
        crate::podcast_config::record_mix_run(&db.pool, m3)
            .await
            .unwrap();
        let cookie = session_for(&db.pool, a.id).await;
        let router = crate::web::create_router(state(&db.pool, "http://127.0.0.1:9", pat));
        let get = |uri: String| {
            let router = router.clone();
            let cookie = cookie.clone();
            async move { send(router, "GET", &uri, &[("cookie", &cookie)], "").await }
        };

        let (status, _, body) = get(format!("/api/podcast-mixer/status?mix_id={m2}")).await;
        assert_eq!(status, 200, "{body}");
        let r: serde_json::Value = serde_json::from_str(&body).unwrap();
        let shown = DateTime::parse_from_rfc3339(r["last_run"].as_str().expect("a time"))
            .unwrap()
            .with_timezone(&Utc);
        assert_eq!(Some(shown), last_run_of(&db.pool, m2).await);
        assert!(r.get("last_log").is_none(), "{body}");

        let (status, _, body) = get("/api/podcast-mixer/status".to_string()).await;
        assert_eq!(status, 200, "{body}");
        let r: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert!(r["last_run"].is_null(), "the default mix never ran: {body}");

        let (status, _, body) = get(format!("/api/podcast-mixer/status?mix_id={m3}")).await;
        assert_eq!(status, 404, "{body}");
        db.close().await;
    }
}

/// Mixes and podcast picks belong to one person (#20, stage 4): a call made for one
/// user neither returns nor changes another user's rows. Rows are set up with plain SQL
/// so a failure here is the isolation assertion, never the setup.
mod scoping {
    use super::*;
    use crate::podcast_config as pc;

    async fn two_users(pool: &PgPool) -> (i32, i32) {
        let a = crate::users::upsert_user(pool, "alice", false)
            .await
            .unwrap();
        let b = crate::users::upsert_user(pool, "bob", false).await.unwrap();
        (a.id, b.id)
    }

    async fn mix(pool: &PgPool, user: i32, name: &str, is_default: bool) -> i32 {
        sqlx::query_scalar(
            "INSERT INTO podcast_mixes (user_id, name, is_default, music_playlist_id)
             VALUES ($1, $2, $3, $4) RETURNING id",
        )
        .bind(user)
        .bind(name)
        .bind(is_default)
        .bind(format!("pl-{name}"))
        .fetch_one(pool)
        .await
        .unwrap()
    }

    async fn sub(pool: &PgPool, user: i32, album: &str, sort_order: i32) -> i32 {
        sqlx::query_scalar(
            "INSERT INTO podcast_subscriptions (user_id, name, album_id, sort_order)
             VALUES ($1, $2, $2, $3) RETURNING id",
        )
        .bind(user)
        .bind(album)
        .bind(sort_order)
        .fetch_one(pool)
        .await
        .unwrap()
    }

    async fn link(pool: &PgPool, mix: i32, sub: i32, sort_order: i32) {
        sqlx::query(
            "INSERT INTO podcast_mix_subscriptions (mix_id, subscription_id, sort_order)
             VALUES ($1, $2, $3)",
        )
        .bind(mix)
        .bind(sub)
        .bind(sort_order)
        .execute(pool)
        .await
        .unwrap();
    }

    async fn mix_row(pool: &PgPool, id: i32) -> pc::PodcastMix {
        sqlx::query_as("SELECT * FROM podcast_mixes WHERE id = $1")
            .bind(id)
            .fetch_one(pool)
            .await
            .unwrap()
    }

    async fn mix_exists(pool: &PgPool, id: i32) -> bool {
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM podcast_mixes WHERE id = $1)")
            .bind(id)
            .fetch_one(pool)
            .await
            .unwrap()
    }

    /// (mode, sort_order, enabled) of a podcast pick.
    async fn sub_row(pool: &PgPool, id: i32) -> (String, i32, bool) {
        sqlx::query_as("SELECT mode, sort_order, enabled FROM podcast_subscriptions WHERE id = $1")
            .bind(id)
            .fetch_one(pool)
            .await
            .unwrap()
    }

    async fn sub_exists(pool: &PgPool, id: i32) -> bool {
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM podcast_subscriptions WHERE id = $1)")
            .bind(id)
            .fetch_one(pool)
            .await
            .unwrap()
    }

    /// (enabled, sort_order, section) of a mix membership, None when there is none.
    async fn link_row(pool: &PgPool, mix: i32, sub: i32) -> Option<(bool, i32, String)> {
        sqlx::query_as(
            "SELECT enabled, sort_order, section FROM podcast_mix_subscriptions
             WHERE mix_id = $1 AND subscription_id = $2",
        )
        .bind(mix)
        .bind(sub)
        .fetch_optional(pool)
        .await
        .unwrap()
    }

    #[tokio::test]
    #[ignore = "needs the test Postgres"]
    async fn list_subscriptions_leaves_other_users_alone() {
        let db = TestDb::migrated().await;
        let (a, b) = two_users(&db.pool).await;
        let sa = sub(&db.pool, a, "al-a", 0).await;
        let sb = sub(&db.pool, b, "al-b", 0).await;
        let ids: Vec<i32> = pc::list_subscriptions(&db.pool, a)
            .await
            .unwrap()
            .iter()
            .map(|s| s.id)
            .collect();
        assert_eq!(ids, vec![sa]);
        assert!(!ids.contains(&sb));
        db.close().await;
    }

    #[tokio::test]
    #[ignore = "needs the test Postgres"]
    async fn add_subscription_leaves_other_users_alone() {
        let db = TestDb::migrated().await;
        let (a, b) = two_users(&db.pool).await;
        sub(&db.pool, b, "al-b", 5).await;
        let added = pc::add_subscription(&db.pool, a, "Pod", "al-a", "latest")
            .await
            .unwrap();
        let owner: Option<i32> =
            sqlx::query_scalar("SELECT user_id FROM podcast_subscriptions WHERE id = $1")
                .bind(added.id)
                .fetch_one(&db.pool)
                .await
                .unwrap();
        assert_eq!(owner, Some(a), "the pick belongs to the caller");
        assert_eq!(
            added.sort_order, 0,
            "the order counts only the caller's picks"
        );
        db.close().await;
    }

    #[tokio::test]
    #[ignore = "needs the test Postgres"]
    async fn remove_subscription_leaves_other_users_alone() {
        let db = TestDb::migrated().await;
        let (a, b) = two_users(&db.pool).await;
        let sa = sub(&db.pool, a, "al", 0).await;
        let sb = sub(&db.pool, b, "al", 0).await;
        assert!(pc::remove_subscription(&db.pool, a, "al").await.unwrap());
        assert!(!sub_exists(&db.pool, sa).await);
        assert!(
            sub_exists(&db.pool, sb).await,
            "the other user's pick stays"
        );
        assert!(
            !pc::remove_subscription(&db.pool, a, "al").await.unwrap(),
            "nothing of A's is left to remove"
        );
        assert!(sub_exists(&db.pool, sb).await);
        db.close().await;
    }

    #[tokio::test]
    #[ignore = "needs the test Postgres"]
    async fn update_mode_leaves_other_users_alone() {
        let db = TestDb::migrated().await;
        let (a, b) = two_users(&db.pool).await;
        let sa = sub(&db.pool, a, "al", 0).await;
        let sb = sub(&db.pool, b, "al", 0).await;
        assert!(pc::update_mode(&db.pool, a, "al", "all_unplayed")
            .await
            .unwrap());
        assert_eq!(sub_row(&db.pool, sa).await.0, "all_unplayed");
        assert_eq!(sub_row(&db.pool, sb).await.0, "latest");
        db.close().await;
    }

    #[tokio::test]
    #[ignore = "needs the test Postgres"]
    async fn update_sort_order_leaves_other_users_alone() {
        let db = TestDb::migrated().await;
        let (a, b) = two_users(&db.pool).await;
        let sa = sub(&db.pool, a, "al", 0).await;
        let sb = sub(&db.pool, b, "al", 0).await;
        assert!(pc::update_sort_order(&db.pool, a, "al", 8).await.unwrap());
        assert_eq!(sub_row(&db.pool, sa).await.1, 8);
        assert_eq!(sub_row(&db.pool, sb).await.1, 0);
        db.close().await;
    }

    #[tokio::test]
    #[ignore = "needs the test Postgres"]
    async fn set_enabled_leaves_other_users_alone() {
        let db = TestDb::migrated().await;
        let (a, b) = two_users(&db.pool).await;
        let sa = sub(&db.pool, a, "al", 0).await;
        let sb = sub(&db.pool, b, "al", 0).await;
        assert!(pc::set_enabled(&db.pool, a, "al", false).await.unwrap());
        assert!(!sub_row(&db.pool, sa).await.2);
        assert!(sub_row(&db.pool, sb).await.2);
        db.close().await;
    }

    #[tokio::test]
    #[ignore = "needs the test Postgres"]
    async fn reorder_subscriptions_leaves_other_users_alone() {
        let db = TestDb::migrated().await;
        let (a, b) = two_users(&db.pool).await;
        let sa = sub(&db.pool, a, "al-a", 0).await;
        let sb = sub(&db.pool, b, "al-b", 3).await;
        pc::reorder_subscriptions(&db.pool, a, &[(sa, 9), (sb, 9)])
            .await
            .unwrap();
        assert_eq!(sub_row(&db.pool, sa).await.1, 9);
        assert_eq!(sub_row(&db.pool, sb).await.1, 3);
        db.close().await;
    }

    #[tokio::test]
    #[ignore = "needs the test Postgres"]
    async fn get_mixer_config_leaves_other_users_alone() {
        let db = TestDb::migrated().await;
        let (a, b) = two_users(&db.pool).await;
        mix(&db.pool, b, "bmix", true).await;
        assert!(
            pc::get_mixer_config(&db.pool, a).await.is_err(),
            "A has no default mix, and must not get B's"
        );
        let am = mix(&db.pool, a, "amix", true).await;
        let config = pc::get_mixer_config(&db.pool, a).await.unwrap();
        assert_eq!(config.music_playlist_id, "pl-amix");
        assert!(mix_exists(&db.pool, am).await);
        db.close().await;
    }

    #[tokio::test]
    #[ignore = "needs the test Postgres"]
    async fn set_mixer_config_leaves_other_users_alone() {
        let db = TestDb::migrated().await;
        let (a, b) = two_users(&db.pool).await;
        let bm = mix(&db.pool, b, "bmix", true).await;
        let am = mix(&db.pool, a, "amix", true).await;
        pc::set_mixer_config(&db.pool, a, "blend_lead_in", "9")
            .await
            .unwrap();
        assert_eq!(mix_row(&db.pool, am).await.blend_lead_in, 9);
        assert_eq!(mix_row(&db.pool, bm).await.blend_lead_in, 4);
        db.close().await;
    }

    #[tokio::test]
    #[ignore = "needs the test Postgres"]
    async fn list_mixes_leaves_other_users_alone() {
        let db = TestDb::migrated().await;
        let (a, b) = two_users(&db.pool).await;
        let am = mix(&db.pool, a, "amix", true).await;
        let bm = mix(&db.pool, b, "bmix", true).await;
        let ids: Vec<i32> = pc::list_mixes(&db.pool, a)
            .await
            .unwrap()
            .iter()
            .map(|m| m.id)
            .collect();
        assert_eq!(ids, vec![am]);
        assert!(!ids.contains(&bm));
        db.close().await;
    }

    #[tokio::test]
    #[ignore = "needs the test Postgres"]
    async fn get_mix_by_id_leaves_other_users_alone() {
        let db = TestDb::migrated().await;
        let (a, b) = two_users(&db.pool).await;
        let am = mix(&db.pool, a, "amix", true).await;
        let bm = mix(&db.pool, b, "bmix", true).await;
        assert!(pc::get_mix_by_id(&db.pool, a, bm).await.unwrap().is_none());
        assert_eq!(
            pc::get_mix_by_id(&db.pool, a, am)
                .await
                .unwrap()
                .unwrap()
                .id,
            am
        );
        db.close().await;
    }

    #[tokio::test]
    #[ignore = "needs the test Postgres"]
    async fn get_mix_by_name_leaves_other_users_alone() {
        let db = TestDb::migrated().await;
        let (a, b) = two_users(&db.pool).await;
        let am = mix(&db.pool, a, "Both", false).await;
        let bm = mix(&db.pool, b, "Both", false).await;
        mix(&db.pool, b, "OnlyB", false).await;
        assert!(pc::get_mix_by_name(&db.pool, a, "OnlyB")
            .await
            .unwrap()
            .is_none());
        let got = pc::get_mix_by_name(&db.pool, a, "Both")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(got.id, am);
        assert_ne!(got.id, bm);
        db.close().await;
    }

    #[tokio::test]
    #[ignore = "needs the test Postgres"]
    async fn get_default_mix_leaves_other_users_alone() {
        let db = TestDb::migrated().await;
        let (a, b) = two_users(&db.pool).await;
        mix(&db.pool, b, "bmix", true).await;
        assert!(
            pc::get_default_mix(&db.pool, a).await.is_err(),
            "A has no default mix, and must not get B's"
        );
        let am = mix(&db.pool, a, "amix", true).await;
        assert_eq!(pc::get_default_mix(&db.pool, a).await.unwrap().id, am);
        db.close().await;
    }

    #[tokio::test]
    #[ignore = "needs the test Postgres"]
    async fn create_mix_leaves_other_users_alone() {
        let db = TestDb::migrated().await;
        let (a, b) = two_users(&db.pool).await;
        mix(&db.pool, b, "bmix", true).await;
        let made = pc::create_mix(&db.pool, a, "Commute", "pl", "Podcasts", 1, 3, 4)
            .await
            .unwrap();
        assert_eq!(made.user_id, a, "the mix belongs to the caller");
        assert!(
            !made.is_default,
            "B's default does not make A's mix default"
        );
        db.close().await;
    }

    #[tokio::test]
    #[ignore = "needs the test Postgres"]
    async fn update_mix_leaves_other_users_alone() {
        let db = TestDb::migrated().await;
        let (a, b) = two_users(&db.pool).await;
        let am = mix(&db.pool, a, "amix", true).await;
        let bm = mix(&db.pool, b, "bmix", true).await;
        let hijack = pc::update_mix(
            &db.pool,
            a,
            bm,
            None,
            Some("pl-hijacked"),
            None,
            None,
            None,
            None,
            None,
            None,
            None,
        )
        .await;
        assert!(hijack.is_err(), "A cannot update B's mix");
        assert_eq!(mix_row(&db.pool, bm).await.music_playlist_id, "pl-bmix");
        let own = pc::update_mix(
            &db.pool,
            a,
            am,
            None,
            Some("pl-new"),
            None,
            None,
            None,
            None,
            None,
            None,
            None,
        )
        .await
        .unwrap();
        assert_eq!(own.music_playlist_id, "pl-new");
        db.close().await;
    }

    #[tokio::test]
    #[ignore = "needs the test Postgres"]
    async fn set_default_mix_leaves_other_users_alone() {
        let db = TestDb::migrated().await;
        let (a, b) = two_users(&db.pool).await;
        let a1 = mix(&db.pool, a, "a1", true).await;
        let a2 = mix(&db.pool, a, "a2", false).await;
        let b1 = mix(&db.pool, b, "b1", true).await;
        let b2 = mix(&db.pool, b, "b2", false).await;
        assert!(
            pc::set_default_mix(&db.pool, a, b2).await.is_err(),
            "A cannot make B's mix default"
        );
        assert!(mix_row(&db.pool, b1).await.is_default);
        assert!(!mix_row(&db.pool, b2).await.is_default);
        assert!(mix_row(&db.pool, a1).await.is_default);
        pc::set_default_mix(&db.pool, a, a2).await.unwrap();
        assert!(mix_row(&db.pool, a2).await.is_default);
        assert!(!mix_row(&db.pool, a1).await.is_default);
        assert!(
            mix_row(&db.pool, b1).await.is_default,
            "B's default is untouched"
        );
        db.close().await;
    }

    #[tokio::test]
    #[ignore = "needs the test Postgres"]
    async fn delete_mix_leaves_other_users_alone() {
        let db = TestDb::migrated().await;
        let (a, b) = two_users(&db.pool).await;
        mix(&db.pool, a, "a1", true).await;
        let a2 = mix(&db.pool, a, "a2", false).await;
        mix(&db.pool, b, "b1", true).await;
        let b2 = mix(&db.pool, b, "b2", false).await;
        assert!(
            pc::delete_mix(&db.pool, a, b2).await.is_err(),
            "A cannot delete B's mix"
        );
        assert!(mix_exists(&db.pool, b2).await);
        pc::delete_mix(&db.pool, a, a2).await.unwrap();
        assert!(!mix_exists(&db.pool, a2).await);
        db.close().await;
    }

    #[tokio::test]
    #[ignore = "needs the test Postgres"]
    async fn list_mix_subscriptions_leaves_other_users_alone() {
        let db = TestDb::migrated().await;
        let (a, b) = two_users(&db.pool).await;
        let am = mix(&db.pool, a, "amix", true).await;
        let bm = mix(&db.pool, b, "bmix", true).await;
        let sa = sub(&db.pool, a, "al-a", 0).await;
        let sb = sub(&db.pool, b, "al-b", 0).await;
        link(&db.pool, am, sa, 0).await;
        link(&db.pool, bm, sb, 0).await;
        assert!(pc::list_mix_subscriptions(&db.pool, a, bm)
            .await
            .unwrap()
            .is_empty());
        let own: Vec<i32> = pc::list_mix_subscriptions(&db.pool, a, am)
            .await
            .unwrap()
            .iter()
            .map(|s| s.id)
            .collect();
        assert_eq!(own, vec![sa]);
        db.close().await;
    }

    #[tokio::test]
    #[ignore = "needs the test Postgres"]
    async fn add_subscription_to_mix_leaves_other_users_alone() {
        let db = TestDb::migrated().await;
        let (a, b) = two_users(&db.pool).await;
        let am = mix(&db.pool, a, "amix", true).await;
        let bm = mix(&db.pool, b, "bmix", true).await;
        let sa = sub(&db.pool, a, "al-a", 0).await;
        let sb = sub(&db.pool, b, "al-b", 0).await;
        assert!(
            pc::add_subscription_to_mix(&db.pool, a, bm, sa, "headline")
                .await
                .is_err(),
            "A cannot add to B's mix"
        );
        assert!(
            pc::add_subscription_to_mix(&db.pool, a, am, sb, "headline")
                .await
                .is_err(),
            "A cannot add B's pick"
        );
        assert!(link_row(&db.pool, bm, sa).await.is_none());
        assert!(link_row(&db.pool, am, sb).await.is_none());
        pc::add_subscription_to_mix(&db.pool, a, am, sa, "headline")
            .await
            .unwrap();
        assert!(link_row(&db.pool, am, sa).await.is_some());
        db.close().await;
    }

    #[tokio::test]
    #[ignore = "needs the test Postgres"]
    async fn add_foreign_or_missing_pick_is_typed_not_found() {
        let db = TestDb::migrated().await;
        let (a, b) = two_users(&db.pool).await;
        let am = mix(&db.pool, a, "amix", true).await;
        let sb = sub(&db.pool, b, "al-b", 0).await;
        for pick in [sb, 999_999] {
            let err = pc::add_subscription_to_mix(&db.pool, a, am, pick, "headline")
                .await
                .unwrap_err();
            assert!(
                err.downcast_ref::<pc::MixOrPodcastNotFound>().is_some(),
                "pick {pick}: expected MixOrPodcastNotFound, got {err:#}"
            );
            assert_eq!(err.to_string(), "mix or podcast not found");
        }
        db.close().await;
    }

    #[tokio::test]
    #[ignore = "needs the test Postgres"]
    async fn create_mix_with_a_name_already_used_is_typed() {
        let db = TestDb::migrated().await;
        let (a, b) = two_users(&db.pool).await;
        let _ = mix(&db.pool, b, "Commute", false).await;
        pc::create_mix(&db.pool, a, "Commute", "", "Podcasts", 1, 3, 4)
            .await
            .unwrap();
        let err = pc::create_mix(&db.pool, a, "Commute", "", "Podcasts", 1, 3, 4)
            .await
            .unwrap_err();
        let taken = err
            .downcast_ref::<pc::MixNameTaken>()
            .unwrap_or_else(|| panic!("expected MixNameTaken, got {err:#}"));
        assert_eq!(taken.name, "Commute");
        assert_eq!(err.to_string(), "You already have a mix called Commute");
        db.close().await;
    }

    #[tokio::test]
    #[ignore = "needs the test Postgres"]
    async fn remove_subscription_from_mix_leaves_other_users_alone() {
        let db = TestDb::migrated().await;
        let (a, b) = two_users(&db.pool).await;
        let am = mix(&db.pool, a, "amix", true).await;
        let bm = mix(&db.pool, b, "bmix", true).await;
        let sa = sub(&db.pool, a, "al-a", 0).await;
        let sb = sub(&db.pool, b, "al-b", 0).await;
        link(&db.pool, am, sa, 0).await;
        link(&db.pool, bm, sb, 0).await;
        pc::remove_subscription_from_mix(&db.pool, a, bm, sb)
            .await
            .unwrap();
        assert!(link_row(&db.pool, bm, sb).await.is_some());
        pc::remove_subscription_from_mix(&db.pool, a, am, sa)
            .await
            .unwrap();
        assert!(link_row(&db.pool, am, sa).await.is_none());
        db.close().await;
    }

    #[tokio::test]
    #[ignore = "needs the test Postgres"]
    async fn update_mix_subscription_leaves_other_users_alone() {
        let db = TestDb::migrated().await;
        let (a, b) = two_users(&db.pool).await;
        let am = mix(&db.pool, a, "amix", true).await;
        let bm = mix(&db.pool, b, "bmix", true).await;
        let sa = sub(&db.pool, a, "al-a", 0).await;
        let sb = sub(&db.pool, b, "al-b", 0).await;
        link(&db.pool, am, sa, 0).await;
        link(&db.pool, bm, sb, 0).await;
        pc::update_mix_subscription(
            &db.pool,
            a,
            bm,
            sb,
            Some(false),
            Some(7),
            Some("discovery".to_string()),
        )
        .await
        .unwrap();
        assert_eq!(
            link_row(&db.pool, bm, sb).await,
            Some((true, 0, "headline".to_string()))
        );
        pc::update_mix_subscription(
            &db.pool,
            a,
            am,
            sa,
            Some(false),
            Some(7),
            Some("discovery".to_string()),
        )
        .await
        .unwrap();
        assert_eq!(
            link_row(&db.pool, am, sa).await,
            Some((false, 7, "discovery".to_string()))
        );
        db.close().await;
    }

    #[tokio::test]
    #[ignore = "needs the test Postgres"]
    async fn reorder_mix_subscriptions_leaves_other_users_alone() {
        let db = TestDb::migrated().await;
        let (a, b) = two_users(&db.pool).await;
        let am = mix(&db.pool, a, "amix", true).await;
        let bm = mix(&db.pool, b, "bmix", true).await;
        let a1 = sub(&db.pool, a, "al-a1", 0).await;
        let a2 = sub(&db.pool, a, "al-a2", 0).await;
        let b1 = sub(&db.pool, b, "al-b1", 0).await;
        let b2 = sub(&db.pool, b, "al-b2", 0).await;
        link(&db.pool, am, a1, 0).await;
        link(&db.pool, am, a2, 1).await;
        link(&db.pool, bm, b1, 0).await;
        link(&db.pool, bm, b2, 1).await;
        pc::reorder_mix_subscriptions(&db.pool, a, bm, &[b2, b1])
            .await
            .unwrap();
        assert_eq!(link_row(&db.pool, bm, b1).await.unwrap().1, 0);
        assert_eq!(link_row(&db.pool, bm, b2).await.unwrap().1, 1);
        pc::reorder_mix_subscriptions(&db.pool, a, am, &[a2, a1])
            .await
            .unwrap();
        assert_eq!(link_row(&db.pool, am, a2).await.unwrap().1, 0);
        assert_eq!(link_row(&db.pool, am, a1).await.unwrap().1, 1);
        db.close().await;
    }

    #[tokio::test]
    #[ignore = "needs the test Postgres"]
    async fn update_last_played_for_albums_leaves_other_users_alone() {
        let db = TestDb::migrated().await;
        let (a, b) = two_users(&db.pool).await;
        let am = mix(&db.pool, a, "amix", true).await;
        let bm = mix(&db.pool, b, "bmix", true).await;
        let sa = sub(&db.pool, a, "al", 0).await;
        let sb = sub(&db.pool, b, "al", 0).await;
        link(&db.pool, am, sa, 0).await;
        link(&db.pool, bm, sb, 0).await;
        let n = pc::update_last_played_for_albums(&db.pool, a, &["al".to_string()])
            .await
            .unwrap();
        assert_eq!(n, 1, "only A's row is stamped");
        assert!(last_played(&db.pool, sa).await.is_some());
        assert_eq!(last_played(&db.pool, sb).await, None);
        db.close().await;
    }

    #[tokio::test]
    #[ignore = "needs the test Postgres"]
    async fn same_mix_name_is_allowed_for_two_users() {
        let db = TestDb::migrated().await;
        let (a, b) = two_users(&db.pool).await;
        let first = pc::create_mix(&db.pool, a, "Commute", "pl", "Podcasts", 1, 3, 4).await;
        let second = pc::create_mix(&db.pool, b, "Commute", "pl", "Podcasts", 1, 3, 4).await;
        assert!(first.is_ok(), "{first:?}");
        assert!(second.is_ok(), "{second:?}");
        assert_eq!(first.unwrap().user_id, a);
        assert_eq!(second.unwrap().user_id, b);
        let again = pc::create_mix(&db.pool, a, "Commute", "pl", "Podcasts", 1, 3, 4).await;
        assert!(again.is_err(), "one person still cannot repeat a name");
        db.close().await;
    }

    #[tokio::test]
    #[ignore = "needs the test Postgres"]
    async fn same_album_pick_is_allowed_for_two_users() {
        let db = TestDb::migrated().await;
        let (a, b) = two_users(&db.pool).await;
        let first = pc::add_subscription(&db.pool, a, "Pod", "al", "latest").await;
        let second = pc::add_subscription(&db.pool, b, "Pod", "al", "latest").await;
        assert!(first.is_ok(), "{first:?}");
        assert!(second.is_ok(), "{second:?}");
        let again = pc::add_subscription(&db.pool, a, "Pod", "al", "latest").await;
        assert!(
            again.is_err(),
            "one person still cannot pick an album twice"
        );
        db.close().await;
    }

    #[tokio::test]
    #[ignore = "needs the test Postgres"]
    async fn mix_routes_answer_404_for_another_persons_mix() {
        use crate::common::error::AppError;
        use crate::web::handlers::require_mix;
        let db = TestDb::migrated().await;
        let (a, b) = two_users(&db.pool).await;
        let am = mix(&db.pool, a, "amix", true).await;
        let bm = mix(&db.pool, b, "bmix", true).await;

        let own = require_mix(&db.pool, a, am).await.unwrap();
        assert_eq!(own.id, am, "a person reaches their own mix");
        assert!(matches!(
            require_mix(&db.pool, a, bm).await,
            Err(AppError::NotFound(_))
        ));
        assert!(matches!(
            require_mix(&db.pool, b, am).await,
            Err(AppError::NotFound(_))
        ));
        assert!(matches!(
            require_mix(&db.pool, a, bm + 1000).await,
            Err(AppError::NotFound(_))
        ));
        db.close().await;
    }

    #[tokio::test]
    #[ignore = "needs the test Postgres"]
    async fn ensure_default_mix_creates_one_only_for_that_user() {
        let db = TestDb::migrated().await;
        let (a, b) = two_users(&db.pool).await;
        let weekend = mix(&db.pool, b, "Weekend", true).await;

        let made = pc::ensure_default_mix(&db.pool, a).await.unwrap();
        assert_eq!(made.name, "Daily Drive");
        assert_eq!(made.podcast_playlist_name, "Podcasts - Daily Drive");
        assert!(made.is_default);
        assert_eq!(made.user_id, a);

        let b_default = pc::get_default_mix(&db.pool, b).await.unwrap();
        assert_eq!(b_default.id, weekend);
        assert_eq!(b_default.name, "Weekend");

        let again = pc::ensure_default_mix(&db.pool, a).await.unwrap();
        assert_eq!(again.id, made.id);
        let count: i64 =
            sqlx::query_scalar("SELECT count(*) FROM podcast_mixes WHERE user_id = $1")
                .bind(a)
                .fetch_one(&db.pool)
                .await
                .unwrap();
        assert_eq!(count, 1);
        db.close().await;
    }

    #[tokio::test]
    #[ignore = "needs the test Postgres"]
    async fn ensure_default_mix_promotes_only_that_users_daily_drive() {
        let db = TestDb::migrated().await;
        let (a, b) = two_users(&db.pool).await;
        let a_drive = mix(&db.pool, a, "Daily Drive", false).await;
        let b_drive = mix(&db.pool, b, "Daily Drive", false).await;

        let got = pc::ensure_default_mix(&db.pool, a).await.unwrap();
        assert!(
            !mix_row(&db.pool, b_drive).await.is_default,
            "another person's Daily Drive must stay as it was"
        );
        assert_eq!(got.id, a_drive);
        assert!(mix_row(&db.pool, a_drive).await.is_default);
        let count: i64 =
            sqlx::query_scalar("SELECT count(*) FROM podcast_mixes WHERE user_id = $1")
                .bind(a)
                .fetch_one(&db.pool)
                .await
                .unwrap();
        assert_eq!(count, 1);
        db.close().await;
    }

    #[tokio::test]
    #[ignore = "needs the test Postgres"]
    async fn hides_belong_to_one_person() {
        use crate::episode_hides as eh;
        let db = TestDb::migrated().await;
        let (a, b) = two_users(&db.pool).await;

        eh::hide_episode(&db.pool, a, "s1").await.unwrap();
        eh::hide_episode(&db.pool, a, "s1").await.unwrap();
        eh::hide_episode(&db.pool, b, "s2").await.unwrap();

        let got_a = eh::hidden_song_ids(&db.pool, a).await.unwrap();
        assert_eq!(got_a, ["s1".to_string()].into_iter().collect());
        let got_b = eh::hidden_song_ids(&db.pool, b).await.unwrap();
        assert_eq!(got_b, ["s2".to_string()].into_iter().collect());

        eh::unhide_episode(&db.pool, a, "s2").await.unwrap();
        assert_eq!(
            eh::hidden_song_ids(&db.pool, b).await.unwrap().len(),
            1,
            "unhiding for one person must not touch another's hide"
        );
        eh::unhide_episode(&db.pool, a, "s1").await.unwrap();
        assert!(eh::hidden_song_ids(&db.pool, a).await.unwrap().is_empty());
        assert!(!eh::hidden_song_ids(&db.pool, b).await.unwrap().is_empty());
        db.close().await;
    }
    #[tokio::test]
    #[ignore = "needs the test Postgres"]
    async fn hidden_song_ids_come_newest_first_for_one_person() {
        use crate::episode_hides as eh;
        let db = TestDb::migrated().await;
        let (a, b) = two_users(&db.pool).await;
        for (user, song, age_days) in [(a, "old", 3), (a, "new", 1), (a, "mid", 2), (b, "bs", 0)] {
            eh::hide_episode(&db.pool, user, song).await.unwrap();
            sqlx::query(
                "UPDATE podcast_episode_hides SET created_at = now() - make_interval(days => $3)
                 WHERE user_id = $1 AND navidrome_song_id = $2",
            )
            .bind(user)
            .bind(song)
            .bind(age_days)
            .execute(&db.pool)
            .await
            .unwrap();
        }
        let got = eh::hidden_song_ids_newest_first(&db.pool, a).await.unwrap();
        assert_eq!(got, ["new", "mid", "old"]);
        db.close().await;
    }

    #[tokio::test]
    #[ignore = "needs the test Postgres"]
    async fn renaming_a_mix_onto_your_own_name_is_typed() {
        let db = TestDb::migrated().await;
        let (a, b) = two_users(&db.pool).await;
        let first = mix(&db.pool, a, "Commute", false).await;
        let second = mix(&db.pool, a, "Workout", false).await;
        let _theirs = mix(&db.pool, b, "Errands", false).await;

        let err = pc::update_mix(
            &db.pool,
            a,
            second,
            Some("Commute"),
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
        )
        .await
        .unwrap_err();
        let taken = err
            .downcast_ref::<pc::MixNameTaken>()
            .unwrap_or_else(|| panic!("expected MixNameTaken, got {err:#}"));
        assert_eq!(taken.name, "Commute");
        assert_eq!(mix_row(&db.pool, second).await.name, "Workout");

        // Another person's mix with the same name does not block a rename.
        let renamed = pc::update_mix(
            &db.pool,
            a,
            first,
            Some("Errands"),
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
        )
        .await
        .unwrap();
        assert_eq!(renamed.name, "Errands");
        db.close().await;
    }

    /// #42: a run's time lands on that mix only, and leaves `updated_at` alone.
    #[tokio::test]
    #[ignore = "needs the test Postgres"]
    async fn record_mix_run_marks_only_that_mix() {
        let db = TestDb::migrated().await;
        let (a, b) = two_users(&db.pool).await;
        let m1 = mix(&db.pool, a, "One", true).await;
        let m2 = mix(&db.pool, a, "Two", false).await;
        let m3 = mix(&db.pool, b, "Three", true).await;
        let before = mix_row(&db.pool, m1).await.updated_at;

        pc::record_mix_run(&db.pool, m1).await.unwrap();

        let one = mix_row(&db.pool, m1).await;
        assert!(one.last_run_at.is_some(), "the run's mix is recorded");
        assert_eq!(one.updated_at, before, "a run is not a settings change");
        assert!(mix_row(&db.pool, m2).await.last_run_at.is_none());
        assert!(mix_row(&db.pool, m3).await.last_run_at.is_none());
        db.close().await;
    }
}

const NO_OWNER_MESSAGE: &str = "Interlude found mixes or podcast picks with no owner. Start Interlude at commit 05e2f94 once so the account in NAVIDROME_USERNAME adopts them, then upgrade.";

/// A database as a pre-#20 install has it: migrations 001 and 002 applied by hand.
async fn blank_through_002() -> TestDb {
    let db = TestDb::blank().await;
    sqlx::raw_sql(include_str!("../migrations/001_baseline.sql"))
        .execute(&db.pool)
        .await
        .unwrap();
    sqlx::raw_sql(include_str!("../migrations/002_users.sql"))
        .execute(&db.pool)
        .await
        .unwrap();
    db
}

async fn run_003(pool: &PgPool) -> Result<(), sqlx::Error> {
    sqlx::raw_sql(include_str!("../migrations/003_owners_required.sql"))
        .execute(pool)
        .await
        .map(|_| ())
}

async fn count_rows(pool: &PgPool, table: &str) -> i64 {
    sqlx::query_scalar(&format!("SELECT count(*) FROM {table}"))
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test]
#[ignore = "needs the test Postgres"]
async fn migration_003_clears_an_untouched_seed_and_requires_owners() {
    let db = blank_through_002().await;
    assert_eq!(count_rows(&db.pool, "podcast_mixes").await, 1);
    run_003(&db.pool).await.unwrap();
    assert_eq!(count_rows(&db.pool, "podcast_mixes").await, 0);
    let nullable: Vec<(String, String)> = sqlx::query_as(
        "SELECT table_name::text, is_nullable::text FROM information_schema.columns
         WHERE column_name = 'user_id' AND table_name IN ('podcast_mixes', 'podcast_subscriptions')
         ORDER BY table_name",
    )
    .fetch_all(&db.pool)
    .await
    .unwrap();
    assert_eq!(
        nullable,
        [
            ("podcast_mixes".to_string(), "NO".to_string()),
            ("podcast_subscriptions".to_string(), "NO".to_string())
        ]
    );
    db.close().await;
}

#[tokio::test]
#[ignore = "needs the test Postgres"]
async fn migration_003_refuses_a_used_seed_mix_with_no_users() {
    let db = blank_through_002().await;
    sqlx::query("UPDATE podcast_mixes SET music_playlist_id = 'pl1'")
        .execute(&db.pool)
        .await
        .unwrap();
    let err = run_003(&db.pool).await.unwrap_err();
    assert!(err.to_string().contains(NO_OWNER_MESSAGE), "{err}");
    assert_eq!(count_rows(&db.pool, "podcast_mixes").await, 1);
    db.close().await;
}

#[tokio::test]
#[ignore = "needs the test Postgres"]
async fn migration_003_refuses_an_unowned_pick_with_no_users() {
    let db = blank_through_002().await;
    sqlx::query("INSERT INTO podcast_subscriptions (name, album_id) VALUES ('A', 'a')")
        .execute(&db.pool)
        .await
        .unwrap();
    let err = run_003(&db.pool).await.unwrap_err();
    assert!(err.to_string().contains(NO_OWNER_MESSAGE), "{err}");
    assert_eq!(count_rows(&db.pool, "podcast_subscriptions").await, 1);
    assert_eq!(count_rows(&db.pool, "podcast_mixes").await, 1);
    db.close().await;
}

#[tokio::test]
#[ignore = "needs the test Postgres"]
async fn migration_003_keeps_the_seed_mix_when_a_user_exists() {
    let db = blank_through_002().await;
    sqlx::query("INSERT INTO interlude_users (navidrome_username) VALUES ('pat')")
        .execute(&db.pool)
        .await
        .unwrap();
    let err = run_003(&db.pool).await.unwrap_err();
    assert!(err.to_string().contains(NO_OWNER_MESSAGE), "{err}");
    assert_eq!(count_rows(&db.pool, "podcast_mixes").await, 1);
    db.close().await;
}

#[tokio::test]
#[ignore = "needs the test Postgres"]
async fn migration_003_keeps_both_mixes_when_there_are_two_unowned() {
    let db = blank_through_002().await;
    sqlx::query("INSERT INTO podcast_mixes (name, music_playlist_id) VALUES ('Commute', '')")
        .execute(&db.pool)
        .await
        .unwrap();
    let err = run_003(&db.pool).await.unwrap_err();
    assert!(err.to_string().contains(NO_OWNER_MESSAGE), "{err}");
    assert_eq!(count_rows(&db.pool, "podcast_mixes").await, 2);
    db.close().await;
}

/// Regression guard: an adopted install (every row owned) passes 003 untouched.
#[tokio::test]
#[ignore = "needs the test Postgres"]
async fn migration_003_leaves_an_adopted_install_alone() {
    let db = blank_through_002().await;
    let user: i32 = sqlx::query_scalar(
        "INSERT INTO interlude_users (navidrome_username) VALUES ('pat') RETURNING id",
    )
    .fetch_one(&db.pool)
    .await
    .unwrap();
    sqlx::query("UPDATE podcast_mixes SET user_id = $1")
        .bind(user)
        .execute(&db.pool)
        .await
        .unwrap();
    let second: i32 = sqlx::query_scalar(
        "INSERT INTO podcast_mixes (name, user_id) VALUES ('Commute', $1) RETURNING id",
    )
    .bind(user)
    .fetch_one(&db.pool)
    .await
    .unwrap();
    let pick: i32 = sqlx::query_scalar(
        "INSERT INTO podcast_subscriptions (name, album_id, user_id) VALUES ('A', 'a', $1) RETURNING id",
    )
    .bind(user)
    .fetch_one(&db.pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO podcast_mix_subscriptions (mix_id, subscription_id) VALUES ($1, $2)")
        .bind(second)
        .bind(pick)
        .execute(&db.pool)
        .await
        .unwrap();

    run_003(&db.pool).await.unwrap();

    assert_eq!(count_rows(&db.pool, "podcast_mixes").await, 2);
    assert_eq!(count_rows(&db.pool, "podcast_subscriptions").await, 1);
    assert_eq!(count_rows(&db.pool, "podcast_mix_subscriptions").await, 1);
    let owners: Vec<i32> = sqlx::query_scalar("SELECT user_id FROM podcast_mixes ORDER BY id")
        .fetch_all(&db.pool)
        .await
        .unwrap();
    assert_eq!(owners, [user, user]);
    assert_eq!(subscription_owner(&db.pool, pick).await, Some(user));
    let not_null: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM information_schema.columns
         WHERE column_name = 'user_id' AND is_nullable = 'NO'
           AND table_name IN ('podcast_mixes', 'podcast_subscriptions')",
    )
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert_eq!(not_null, 2);
    db.close().await;
}

/// #50: reprocess re-tags, publishes and selects episodes without a kept original.
mod reprocess {
    use crate::common::test_db::{test_config, TestDb};
    use crate::podcast_worker_processing::test_audio;
    use sqlx::PgPool;
    use std::os::unix::fs::MetadataExt;

    const T60: &str = "A title of exactly sixty characters, which ID3v1 cannot keep";

    fn inode(p: &std::path::Path) -> u64 {
        std::fs::metadata(p).unwrap().ino()
    }

    async fn feed(pool: &PgPool, url: &str) -> i32 {
        sqlx::query_scalar("INSERT INTO podcast_feeds (rss_url) VALUES ($1) RETURNING id")
            .bind(url)
            .fetch_one(pool)
            .await
            .unwrap()
    }

    async fn episode(
        pool: &PgPool,
        feed: i32,
        guid: &str,
        status: &str,
        original: Option<&str>,
        final_path: Option<&str>,
    ) -> i32 {
        sqlx::query_scalar(
            "INSERT INTO podcast_episodes
               (feed_id, guid, title, status, original_path, final_path,
                processing_settings_hash, transcript_status)
             VALUES ($1, $2, $3, $4, $5, $6, 'h', 'completed') RETURNING id",
        )
        .bind(feed)
        .bind(guid)
        .bind(T60)
        .bind(status)
        .bind(original)
        .bind(final_path)
        .fetch_one(pool)
        .await
        .unwrap()
    }

    /// An ID3v1-only library file with no kept original comes back with the full
    /// title; the audio-derived fields stay; a completed episode is left alone.
    #[tokio::test]
    #[ignore = "needs the test Postgres"]
    async fn reprocess_retags_an_episode_without_an_original() {
        let db = TestDb::migrated().await;
        let tmp = tempfile::tempdir().unwrap();
        let (a_dir, b_dir) = (tmp.path().join("a"), tmp.path().join("b"));
        std::fs::create_dir_all(&a_dir).unwrap();
        std::fs::create_dir_all(&b_dir).unwrap();
        let a_file = test_audio::id3v1_only_mp3(&a_dir);
        let b_file = test_audio::id3v1_only_mp3(&b_dir);
        let b_inode = inode(&b_file);
        let f = feed(&db.pool, "http://127.0.0.1:9/feed").await;
        let a = episode(&db.pool, f, "a", "reprocessing", None, a_file.to_str()).await;
        episode(&db.pool, f, "b", "completed", None, b_file.to_str()).await;

        let config = test_config(tmp.path());
        let n = crate::podcast_worker_reprocess::reprocess_episodes(&db.pool, &config)
            .await
            .unwrap();
        assert_eq!(n, 1, "a real reprocess is counted (#48 review)");

        assert_eq!(test_audio::title(&a_file).as_deref(), Some(T60));
        let (status, hash, transcript): (String, Option<String>, Option<String>) = sqlx::query_as(
            "SELECT status, processing_settings_hash, transcript_status
                 FROM podcast_episodes WHERE id = $1",
        )
        .bind(a)
        .fetch_one(&db.pool)
        .await
        .unwrap();
        assert_eq!(status, "completed");
        assert_eq!(hash.as_deref(), Some("h"));
        assert_eq!(transcript.as_deref(), Some("completed"));
        assert_eq!(
            inode(&b_file),
            b_inode,
            "a completed episode is not touched"
        );
        db.close().await;
    }

    /// With a kept original, the result is published over the library file, never
    /// copied onto it in place.
    #[tokio::test]
    #[ignore = "needs the test Postgres"]
    async fn reprocess_publishes_instead_of_overwriting() {
        let db = TestDb::migrated().await;
        let tmp = tempfile::tempdir().unwrap();
        let (o_dir, l_dir) = (tmp.path().join("orig"), tmp.path().join("lib"));
        std::fs::create_dir_all(&o_dir).unwrap();
        std::fs::create_dir_all(&l_dir).unwrap();
        let original = test_audio::id3v1_only_mp3(&o_dir);
        let library = test_audio::id3v1_only_mp3(&l_dir);
        let before = inode(&library);
        let f = feed(&db.pool, "http://127.0.0.1:9/feed").await;
        episode(
            &db.pool,
            f,
            "a",
            "reprocessing",
            original.to_str(),
            library.to_str(),
        )
        .await;

        let config = test_config(tmp.path());
        let n = crate::podcast_worker_reprocess::reprocess_episodes(&db.pool, &config)
            .await
            .unwrap();
        assert_eq!(n, 1, "a real reprocess is counted (#48 review)");

        assert_ne!(inode(&library), before);
        db.close().await;
    }

    /// The CLI queues completed episodes with and without an original, and leaves
    /// out other statuses and other feeds.
    #[tokio::test]
    #[ignore = "needs the test Postgres"]
    async fn reprocess_candidates_include_episodes_without_an_original() {
        let db = TestDb::migrated().await;
        let f1 = feed(&db.pool, "http://127.0.0.1:9/one").await;
        let f2 = feed(&db.pool, "http://127.0.0.1:9/two").await;
        let with = episode(
            &db.pool,
            f1,
            "with",
            "completed",
            Some("/o/w.mp3"),
            Some("/l/w.mp3"),
        )
        .await;
        let without = episode(&db.pool, f1, "without", "completed", None, Some("/l/n.mp3")).await;
        episode(&db.pool, f1, "failed", "failed", None, Some("/l/f.mp3")).await;
        episode(&db.pool, f2, "other", "completed", None, Some("/l/o.mp3")).await;

        let mut ids: Vec<i32> =
            crate::podcast_feed_cli::reprocess_candidates(&db.pool, Some(f1), None)
                .await
                .unwrap()
                .iter()
                .map(|e| e.id)
                .collect();
        ids.sort();
        let mut expected = vec![with, without];
        expected.sort();
        assert_eq!(ids, expected);

        let one: Vec<i32> =
            crate::podcast_feed_cli::reprocess_candidates(&db.pool, None, Some(without))
                .await
                .unwrap()
                .iter()
                .map(|e| e.id)
                .collect();
        assert_eq!(one, vec![without]);
        db.close().await;
    }

    /// A re-tag that fails (here the library file is gone) leaves the episode
    /// `completed`, never `failed` or stuck in `reprocessing`; a `failed` episode
    /// stays as it is.
    #[tokio::test]
    #[ignore = "needs the test Postgres"]
    async fn a_failed_retag_leaves_the_episode_completed() {
        let db = TestDb::migrated().await;
        let tmp = tempfile::tempdir().unwrap();
        let gone = tmp.path().join("gone.mp3");
        let f = feed(&db.pool, "http://127.0.0.1:9/feed").await;
        let a = episode(&db.pool, f, "a", "reprocessing", None, gone.to_str()).await;
        let b = episode(&db.pool, f, "b", "failed", None, gone.to_str()).await;

        let config = test_config(tmp.path());
        crate::podcast_worker_reprocess::reprocess_episodes(&db.pool, &config)
            .await
            .unwrap();

        for (id, want) in [(a, "completed"), (b, "failed")] {
            let status: String =
                sqlx::query_scalar("SELECT status FROM podcast_episodes WHERE id = $1")
                    .bind(id)
                    .fetch_one(&db.pool)
                    .await
                    .unwrap();
            assert_eq!(status, want);
        }
        db.close().await;
    }

    /// #48: a re-tag that fails is left as it was, not counted as reprocessed.
    #[tokio::test]
    #[ignore = "needs the test Postgres"]
    async fn a_failed_retag_is_not_counted() {
        let db = TestDb::migrated().await;
        let tmp = tempfile::tempdir().unwrap();
        let gone = tmp.path().join("gone.mp3");
        let f = feed(&db.pool, "http://127.0.0.1:9/feed").await;
        let a = episode(&db.pool, f, "a", "reprocessing", None, gone.to_str()).await;
        let config = test_config(tmp.path());
        let n = crate::podcast_worker_reprocess::reprocess_episodes(&db.pool, &config)
            .await
            .unwrap();
        assert_eq!(n, 0);
        let status: String =
            sqlx::query_scalar("SELECT status FROM podcast_episodes WHERE id = $1")
                .bind(a)
                .fetch_one(&db.pool)
                .await
                .unwrap();
        assert_eq!(status, "completed");
        db.close().await;
    }

    /// #48: a kept original whose file is missing is left as it was, not counted.
    #[tokio::test]
    #[ignore = "needs the test Postgres"]
    async fn a_missing_original_is_not_counted() {
        let db = TestDb::migrated().await;
        let tmp = tempfile::tempdir().unwrap();
        let gone = tmp.path().join("gone-original.mp3");
        let library = tmp.path().join("library.mp3");
        let f = feed(&db.pool, "http://127.0.0.1:9/feed").await;
        let a = episode(
            &db.pool,
            f,
            "a",
            "reprocessing",
            gone.to_str(),
            library.to_str(),
        )
        .await;
        let config = test_config(tmp.path());
        let n = crate::podcast_worker_reprocess::reprocess_episodes(&db.pool, &config)
            .await
            .unwrap();
        assert_eq!(n, 0);
        let (status, original): (String, Option<String>) =
            sqlx::query_as("SELECT status, original_path FROM podcast_episodes WHERE id = $1")
                .bind(a)
                .fetch_one(&db.pool)
                .await
                .unwrap();
        assert_eq!(status, "completed");
        assert_eq!(original, None);
        db.close().await;
    }

    /// #48: newest first, and an episode with no publish date last.
    #[tokio::test]
    #[ignore = "needs the test Postgres"]
    async fn reprocess_candidates_put_undated_episodes_last() {
        let db = TestDb::migrated().await;
        let f = feed(&db.pool, "http://127.0.0.1:9/feed").await;
        let mut ids = Vec::new();
        for (guid, published) in [
            ("old", Some("2026-01-01T00:00:00Z")),
            ("new", Some("2026-02-01T00:00:00Z")),
            ("undated", None),
        ] {
            let id: i32 = sqlx::query_scalar(
                "INSERT INTO podcast_episodes (feed_id, guid, status, published_at)
                 VALUES ($1, $2, 'completed', $3::timestamptz) RETURNING id",
            )
            .bind(f)
            .bind(guid)
            .bind(published)
            .fetch_one(&db.pool)
            .await
            .unwrap();
            ids.push(id);
        }
        let got: Vec<i32> = crate::podcast_feed_cli::reprocess_candidates(&db.pool, Some(f), None)
            .await
            .unwrap()
            .iter()
            .map(|e| e.id)
            .collect();
        assert_eq!(got, vec![ids[1], ids[0], ids[2]]);
        db.close().await;
    }
}
