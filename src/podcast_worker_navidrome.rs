#![allow(dead_code)] // Worker-only module — used by interlude-worker binary only, not interlude binary
use crate::common::config::Config;
use crate::podcast_download_models::PodcastEpisode;
use anyhow::{Context, Result};
use sqlx::PgPool;
use std::fs;
use std::path::{Path, PathBuf};
use tracing::{error, info, warn};

/// Move staged podcast episodes to Navidrome media directory.
/// Returns the number of episodes successfully moved.
pub async fn move_to_navidrome(pool: &PgPool, config: &Config) -> Result<usize> {
    // Query episodes where status='processed'
    let staged_episodes = sqlx::query_as::<_, PodcastEpisode>(
        "SELECT * FROM podcast_episodes WHERE status = 'processed' ORDER BY id",
    )
    .fetch_all(pool)
    .await
    .context("failed to query processed episodes")?;

    if staged_episodes.is_empty() {
        info!("no processed episodes to move");
        return Ok(0);
    }

    info!("found {} processed episodes to move", staged_episodes.len());

    let mut moved_count = 0;

    for episode in staged_episodes {
        match move_single_episode(pool, config, &episode).await {
            Ok(_) => {
                moved_count += 1;
                info!(
                    "moved episode {} to Navidrome (id={})",
                    episode.title.as_deref().unwrap_or("untitled"),
                    episode.id
                );
            }
            Err(e) => {
                let max_attempts = config.podcast_config.max_retry_attempts as i32;
                let action = move_failure_action(&e, episode.retry_count, max_attempts);
                match &action {
                    MoveFailureAction::Retry { attempt } => {
                        // Leave it 'processed' so the next cycle retries. The
                        // staged file is intact: move_single_episode only removes
                        // it after a successful publish (#71).
                        warn!(
                            "move of episode {} (id={}) timed out, will retry \
                             (attempt {}/{}): {:#}",
                            episode.title.as_deref().unwrap_or("untitled"),
                            episode.id,
                            attempt,
                            max_attempts,
                            e
                        );
                    }
                    MoveFailureAction::Fail => {
                        error!(
                            "failed to move episode {} (id={}): {:#}",
                            episode.title.as_deref().unwrap_or("untitled"),
                            episode.id,
                            e
                        );
                    }
                }
                let _ = record_move_failure(pool, episode.id, &action, &e).await;
            }
        }
    }

    info!("moved {} episodes to Navidrome", moved_count);

    Ok(moved_count)
}

/// What to do with an episode whose move just failed.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum MoveFailureAction {
    /// Leave it `processed` for the next cycle; `attempt` is the new retry count.
    Retry { attempt: i32 },
    /// Mark it `failed`.
    Fail,
}

/// Store a failed move on the episode.
pub(crate) async fn record_move_failure(
    pool: &PgPool,
    episode_id: i32,
    action: &MoveFailureAction,
    e: &anyhow::Error,
) -> sqlx::Result<()> {
    match action {
        MoveFailureAction::Retry { attempt } => {
            sqlx::query(
                "UPDATE podcast_episodes
                 SET error_message = $1, retry_count = $2
                 WHERE id = $3",
            )
            .bind(format!("Move timed out (attempt {}): {:#}", attempt, e))
            .bind(attempt)
            .bind(episode_id)
            .execute(pool)
            .await?;
        }
        MoveFailureAction::Fail => {
            sqlx::query(
                "UPDATE podcast_episodes
                 SET status = 'failed', error_message = $1, retry_count = retry_count + 1
                 WHERE id = $2",
            )
            .bind(format!("Move failed: {:#}", e))
            .bind(episode_id)
            .execute(pool)
            .await?;
        }
    }
    Ok(())
}

/// Store that the episode now lives at `final_path`.
pub(crate) async fn mark_episode_completed(
    pool: &PgPool,
    episode_id: i32,
    final_path: &Path,
) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE podcast_episodes
         SET status = 'completed',
             final_path = $1,
             downloaded_at = NOW(),
             error_message = NULL,
             retry_count = 0
         WHERE id = $2",
    )
    .bind(final_path.to_string_lossy().to_string())
    .bind(episode_id)
    .execute(pool)
    .await?;
    Ok(())
}

/// Decide between retrying and failing. Only NFS timeouts are retried, and only
/// up to `max_attempts`, so a mount that stays down can't retry forever. The cap
/// matches the download phase's `new_retry_count >= max_retries`.
fn move_failure_action(
    e: &anyhow::Error,
    retry_count: i32,
    max_attempts: i32,
) -> MoveFailureAction {
    let attempt = retry_count + 1;
    if is_transient_timeout(e) && attempt < max_attempts {
        MoveFailureAction::Retry { attempt }
    } else {
        MoveFailureAction::Fail
    }
}

/// Whether any error in the chain is an I/O timeout. std maps raw `ETIMEDOUT`
/// (60 on macOS, how an NFS mount reports one) to `ErrorKind::TimedOut`.
/// A timeout says nothing about whether the server finished the operation, so
/// the move is safe to retry from the intact staging file.
fn is_transient_timeout(e: &anyhow::Error) -> bool {
    e.chain()
        .filter_map(|c| c.downcast_ref::<std::io::Error>())
        .any(|io| io.kind() == std::io::ErrorKind::TimedOut)
}

/// Move a single episode from staging to final location
async fn move_single_episode(
    pool: &PgPool,
    config: &Config,
    episode: &PodcastEpisode,
) -> Result<()> {
    // Get staging path
    let staging_path = episode
        .staging_path
        .as_ref()
        .context("episode missing staging_path")?;

    // Get feed details
    #[derive(sqlx::FromRow)]
    struct FeedDetails {
        title: Option<String>,
        publisher: Option<String>,
    }

    let feed = sqlx::query_as::<_, FeedDetails>(
        "SELECT title, publisher FROM podcast_feeds WHERE id = $1",
    )
    .bind(episode.feed_id)
    .fetch_one(pool)
    .await
    .context("failed to fetch feed details")?;

    // Sanitize publisher and feed title for directory names
    let publisher = directory_component(
        feed.publisher
            .as_deref()
            .or(feed.title.as_deref())
            .unwrap_or("Unknown Publisher"),
    );
    let feed_title = directory_component(feed.title.as_deref().unwrap_or("Unknown Podcast"));

    // Create directory structure: {media_dir}/{publisher}/{feed_title}/
    let episode_dir = config
        .podcast_config
        .media_dir
        .join(&publisher)
        .join(&feed_title);

    fs::create_dir_all(&episode_dir).context("failed to create episode directory")?;

    let filename = build_episode_filename(
        episode.title.as_deref(),
        episode.published_at,
        staging_path,
        episode.id,
    );

    let final_path = episode_dir.join(&filename);

    // Publish staging file to its final location without ever opening the
    // destination for writing. A prior create/truncate copy here left a
    // truncated MP3 published and indexed by Navidrome when the NFS write
    // timed out mid-copy (issue #62) — the same defect class #47 fixed for
    // the renumber path via publish_file_atomically, reused here.
    crate::podcast_worker_renumbering::publish_file_atomically(
        staging_path,
        &final_path.to_string_lossy(),
    )
    .context("failed to publish episode to final location")?;

    tokio::fs::remove_file(staging_path)
        .await
        .context("failed to remove staging file")?;

    mark_episode_completed(pool, episode.id, &final_path)
        .await
        .context("failed to update episode status")?;

    Ok(())
}

/// Longest file or folder name, in bytes, on the filesystems the media folder
/// lives on (APFS, and the NAS behind the NFS mount). A longer name fails the
/// publish with a non-timeout error, which fails the episode at once (#230).
const NAME_MAX_BYTES: usize = 255;

/// Build the final filename for an episode: `YYYYMMDD - Sanitized Title.ext`
/// Date source: published_at, falling back to current time if NULL.
/// Extension source: staging path, falling back to ".mp3".
///
/// A title too long for `NAME_MAX_BYTES` is cut at a character boundary and
/// gets ` [<episode_id>]` before the extension. Without the id, two long titles
/// sharing a beginning and a date would get one name, and the atomic publish
/// renames over an existing file, replacing the first episode's audio. Names
/// that fit are unchanged, so no file already on disk is renamed.
fn build_episode_filename(
    title: Option<&str>,
    published_at: Option<chrono::DateTime<chrono::Utc>>,
    staging_path: &str,
    episode_id: i32,
) -> String {
    let date = published_at
        .unwrap_or_else(chrono::Utc::now)
        .format("%Y%m%d")
        .to_string();

    let name = sanitize_path_component(title.unwrap_or("Untitled"));

    let ext = PathBuf::from(staging_path)
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_else(|| ".mp3".to_string());

    let prefix = format!("{} - ", date);
    let budget = NAME_MAX_BYTES.saturating_sub(prefix.len() + ext.len());
    if name.len() <= budget {
        return format!("{}{}{}", prefix, name, ext);
    }

    let suffix = format!(" [{}]", episode_id);
    let cut = truncate_to_bytes(&name, budget.saturating_sub(suffix.len())).trim_end();
    format!("{}{}{}{}", prefix, cut, suffix, ext)
}

/// A sanitized folder name, cut to `NAME_MAX_BYTES` at a character boundary.
fn directory_component(s: &str) -> String {
    let name = sanitize_path_component(s);
    truncate_to_bytes(&name, NAME_MAX_BYTES).to_string()
}

/// The longest prefix of `s` that is at most `max` bytes and ends on a
/// character boundary. Titles keep non-ASCII letters, so bytes, not chars.
fn truncate_to_bytes(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// Sanitize a path component by replacing invalid characters
fn sanitize_path_component(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_alphanumeric() || c == ' ' || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The shape of a real move failure: an io::Error from the NFS mount,
    /// wrapped in the context layers publish and move_single_episode add.
    fn wrapped(io: std::io::Error) -> anyhow::Error {
        anyhow::Error::new(io)
            .context("failed to rename staged copy over /music/Podcasts/x.mp3")
            .context("failed to publish episode to final location")
    }

    fn timeout() -> std::io::Error {
        std::io::Error::new(std::io::ErrorKind::TimedOut, "timed out")
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn nfs_timeout_deep_in_the_chain_is_transient() {
        // macOS reports an NFS mount's timeouts as raw OS error 60.
        let e = wrapped(std::io::Error::from_raw_os_error(60));
        assert!(is_transient_timeout(&e));
    }

    #[test]
    fn timed_out_error_kind_is_transient() {
        let e = wrapped(timeout());
        assert!(is_transient_timeout(&e));
    }

    #[test]
    fn other_io_errors_are_not_transient() {
        let e = wrapped(std::io::Error::from(std::io::ErrorKind::PermissionDenied));
        assert!(!is_transient_timeout(&e));
    }

    #[test]
    fn first_move_timeout_is_retried() {
        let e = wrapped(timeout());
        assert_eq!(
            move_failure_action(&e, 0, 4),
            MoveFailureAction::Retry { attempt: 1 }
        );
    }

    #[test]
    fn move_timeout_on_the_last_allowed_attempt_fails() {
        // With max 4, attempts 1-3 retry and the 4th timeout gives up, the same
        // cap the download phase applies (`new_retry_count >= max_retries`).
        let e = wrapped(timeout());
        assert_eq!(
            move_failure_action(&e, 2, 4),
            MoveFailureAction::Retry { attempt: 3 }
        );
        assert_eq!(move_failure_action(&e, 3, 4), MoveFailureAction::Fail);
    }

    #[test]
    fn non_timeout_move_failure_fails_immediately() {
        let e = wrapped(std::io::Error::from(std::io::ErrorKind::PermissionDenied));
        assert_eq!(move_failure_action(&e, 0, 4), MoveFailureAction::Fail);
    }

    #[test]
    fn test_sanitize_path_component() {
        assert_eq!(sanitize_path_component("Valid Name"), "Valid Name");
        assert_eq!(sanitize_path_component("Name-With_Dash"), "Name-With_Dash");
        assert_eq!(
            sanitize_path_component("Name/With\\Slashes"),
            "Name_With_Slashes"
        );
        assert_eq!(
            sanitize_path_component("Name:With*Special?Chars"),
            "Name_With_Special_Chars"
        );
        assert_eq!(sanitize_path_component("Name<>|\"Chars"), "Name____Chars");
        assert_eq!(sanitize_path_component("My Podcast!"), "My Podcast_");
        assert_eq!(sanitize_path_component("Test123"), "Test123");
    }

    #[test]
    fn test_build_episode_filename_with_date() {
        use chrono::TimeZone;
        let dt = chrono::Utc.with_ymd_and_hms(2024, 1, 15, 0, 0, 0).unwrap();
        assert_eq!(
            build_episode_filename(Some("My Episode"), Some(dt), "/tmp/abc123.mp3", 7),
            "20240115 - My Episode.mp3"
        );
    }

    #[test]
    fn test_build_episode_filename_no_title() {
        use chrono::TimeZone;
        let dt = chrono::Utc.with_ymd_and_hms(2024, 1, 15, 0, 0, 0).unwrap();
        assert_eq!(
            build_episode_filename(None, Some(dt), "/tmp/file.mp3", 7),
            "20240115 - Untitled.mp3"
        );
    }

    #[test]
    fn test_build_episode_filename_special_chars_in_title() {
        use chrono::TimeZone;
        let dt = chrono::Utc.with_ymd_and_hms(2024, 3, 1, 0, 0, 0).unwrap();
        assert_eq!(
            build_episode_filename(Some("Hello: World!"), Some(dt), "/tmp/file.m4a", 7),
            "20240301 - Hello_ World_.m4a"
        );
    }

    #[test]
    fn test_build_episode_filename_no_extension() {
        use chrono::TimeZone;
        let dt = chrono::Utc.with_ymd_and_hms(2024, 1, 15, 0, 0, 0).unwrap();
        assert_eq!(
            build_episode_filename(Some("Episode"), Some(dt), "/tmp/noext", 7),
            "20240115 - Episode.mp3"
        );
    }

    fn jan_15() -> chrono::DateTime<chrono::Utc> {
        use chrono::TimeZone;
        chrono::Utc.with_ymd_and_hms(2024, 1, 15, 0, 0, 0).unwrap()
    }

    #[test]
    fn long_ascii_title_gives_a_filename_within_the_limit() {
        let title = "a".repeat(600);
        let name = build_episode_filename(Some(&title), Some(jan_15()), "/tmp/x.mp3", 42);
        assert!(name.len() <= NAME_MAX_BYTES, "{} bytes", name.len());
        assert!(name.starts_with("20240115 - aaa"));
        assert!(name.ends_with(" [42].mp3"), "{name}");
    }

    #[test]
    fn long_multibyte_title_is_cut_by_bytes_at_a_character_boundary() {
        // 2-byte and 4-byte letters both survive the sanitizer, so 300 of them
        // are 600+ bytes in far fewer than 255 characters.
        // The leading "x" makes the 236-byte cut land inside an "é".
        let title = format!("x{}{}", "é".repeat(150), "𝒜".repeat(150));
        let name = build_episode_filename(Some(&title), Some(jan_15()), "/tmp/x.m4a", 9);
        assert!(name.len() <= NAME_MAX_BYTES, "{} bytes", name.len());
        assert!(name.ends_with(" [9].m4a"), "{name}");
        // A String is always valid UTF-8; the real check is that nothing was
        // replaced or lost mid-character.
        assert!(!name.contains('\u{FFFD}'));
    }

    #[test]
    fn two_long_titles_with_the_same_start_and_date_get_different_names() {
        // publish_file_atomically renames over an existing file, so a clash
        // would silently replace the first episode's audio.
        let common = "Same long beginning ".repeat(20);
        let a = build_episode_filename(
            Some(&format!("{common} part one")),
            Some(jan_15()),
            "/tmp/x.mp3",
            100,
        );
        let b = build_episode_filename(
            Some(&format!("{common} part two")),
            Some(jan_15()),
            "/tmp/x.mp3",
            101,
        );
        assert_ne!(a, b);
    }

    #[test]
    fn title_exactly_at_the_budget_is_not_shortened() {
        // 255 - "20240115 - ".len() - ".mp3".len() = 240 bytes of title fits as is.
        let title = "b".repeat(240);
        let name = build_episode_filename(Some(&title), Some(jan_15()), "/tmp/x.mp3", 5);
        assert_eq!(name, format!("20240115 - {title}.mp3"));
        assert_eq!(name.len(), NAME_MAX_BYTES);
    }

    #[test]
    fn long_folder_name_is_capped_within_the_limit() {
        // The leading "x" makes the 255-byte cut land inside a 3-byte letter.
        let feed = format!("x{}", "日本語のポッドキャスト".repeat(30));
        let dir = directory_component(&feed);
        assert!(dir.len() <= NAME_MAX_BYTES, "{} bytes", dir.len());
        assert!(feed.starts_with(&dir));
    }

    #[test]
    fn short_folder_name_is_unchanged() {
        assert_eq!(directory_component("PBS News"), "PBS News");
        assert_eq!(directory_component("My Podcast!"), "My Podcast_");
    }
}
