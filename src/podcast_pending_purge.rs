//! Bookkeeping for Navidrome "missing" records that Interlude itself caused.
//!
//! Every path that deletes an episode file records its Navidrome-relative path
//! here. The worker's purge phase only deletes records on this list.

use std::collections::HashSet;
use std::path::Path;

use crate::common::config::Config;
use crate::common::navidrome::{NavidromeClient, PurgeMode, PurgeOutcome};
use anyhow::{Context, Result};
use sqlx::{PgExecutor, PgPool};
use tracing::warn;

/// How long an unmatched path is kept before it is dropped.
const EXPIRY_DAYS: i32 = 7;

/// Map a host file path to the path Navidrome reports for it: relative to the
/// podcast library root, `/`-separated. `None` if the file is not under
/// `media_dir`, in which case Navidrome's record cannot be matched reliably.
pub fn navidrome_relative_path(media_dir: &Path, final_path: &str) -> Option<String> {
    let rel = Path::new(final_path).strip_prefix(media_dir).ok()?;
    let rel = rel.to_str()?;
    if rel.is_empty() {
        None
    } else {
        Some(rel.replace('\\', "/"))
    }
}

/// Remember that `final_path` was deleted so its Navidrome record may be
/// purged. A path outside `media_dir` is logged and skipped, not an error.
pub async fn record<'e, E: PgExecutor<'e>>(
    executor: E,
    media_dir: &Path,
    final_path: &str,
) -> Result<()> {
    let Some(rel) = navidrome_relative_path(media_dir, final_path) else {
        warn!(
            final_path,
            media_dir = %media_dir.display(),
            "deleted file is not under the podcast media dir; its Navidrome record will not be purged"
        );
        return Ok(());
    };
    sqlx::query(
        "INSERT INTO podcast_pending_purges (navidrome_path) VALUES ($1) \
         ON CONFLICT (navidrome_path) DO UPDATE SET created_at = now()",
    )
    .bind(&rel)
    .execute(executor)
    .await
    .with_context(|| format!("failed to record pending purge for {rel}"))?;
    Ok(())
}

pub async fn load(pool: &PgPool) -> Result<HashSet<String>> {
    let rows: Vec<String> = sqlx::query_scalar("SELECT navidrome_path FROM podcast_pending_purges")
        .fetch_all(pool)
        .await
        .context("failed to load pending purges")?;
    Ok(rows.into_iter().collect())
}

pub async fn forget(pool: &PgPool, paths: &[String]) -> Result<()> {
    if paths.is_empty() {
        return Ok(());
    }
    sqlx::query("DELETE FROM podcast_pending_purges WHERE navidrome_path = ANY($1)")
        .bind(paths)
        .execute(pool)
        .await
        .context("failed to clear purged paths")?;
    Ok(())
}

/// Drop entries whose Navidrome record never showed up as missing.
pub async fn expire(pool: &PgPool) -> Result<u64> {
    let done = sqlx::query(
        "DELETE FROM podcast_pending_purges WHERE created_at < now() - make_interval(days => $1)",
    )
    .bind(EXPIRY_DAYS)
    .execute(pool)
    .await
    .context("failed to expire pending purges")?;
    Ok(done.rows_affected())
}

/// Navidrome-relative paths of the files that live episode rows point at.
pub fn live_paths<'a>(
    media_dir: &Path,
    final_paths: impl IntoIterator<Item = &'a str>,
) -> HashSet<String> {
    final_paths
        .into_iter()
        .filter_map(|p| navidrome_relative_path(media_dir, p))
        .collect()
}

/// Split `pending` into paths that are safe to purge and stale ones: a stale
/// path is one a live episode row owns again (the feed re-published the
/// episode to the same file name), so its Navidrome record is not an orphan.
pub fn split_stale(
    pending: HashSet<String>,
    live: &HashSet<String>,
) -> (HashSet<String>, Vec<String>) {
    let (stale, eligible): (HashSet<String>, HashSet<String>) =
        pending.into_iter().partition(|p| live.contains(p));
    let mut stale: Vec<String> = stale.into_iter().collect();
    stale.sort();
    (eligible, stale)
}

/// Worker phase: purge Navidrome "missing" records for files Interlude deleted.
///
/// Only paths recorded by `record` are eligible, so a mass "missing" event
/// that Interlude did not cause (an unmounted NAS) purges nothing.
pub async fn run_purge_phase(pool: &PgPool, config: &Config) -> Result<()> {
    let pc = &config.podcast_config;
    if pc.missing_purge_mode == PurgeMode::Off {
        return Ok(());
    }
    let expired = expire(pool).await?;
    if expired > 0 {
        tracing::info!(
            expired,
            "dropped pending purges that never appeared as missing"
        );
    }
    let pending = load(pool).await?;
    if pending.is_empty() {
        return Ok(());
    }
    // A feed can re-publish an episode to the same file name after it was
    // deleted. Such a path is live again, so if Navidrome flags it missing
    // (a NAS outage) its record is not an orphan and must not be purged.
    let final_paths: Vec<String> =
        sqlx::query_scalar("SELECT final_path FROM podcast_episodes WHERE final_path IS NOT NULL")
            .fetch_all(pool)
            .await
            .context("failed to load live episode paths")?;
    let live = live_paths(&pc.media_dir, final_paths.iter().map(String::as_str));
    let (pending, stale) = split_stale(pending, &live);
    if !stale.is_empty() {
        tracing::info!(
            "dropping {} pending purge(s) whose file belongs to a live episode again: {:?}",
            stale.len(),
            stale
        );
        forget(pool, &stale).await?;
    }
    if pending.is_empty() {
        return Ok(());
    }
    let client = NavidromeClient::new(config)?;
    match client
        .purge_missing_files(
            &pc.navidrome_library_path,
            pc.missing_purge_mode,
            pc.missing_purge_max,
            Some(&pending),
        )
        .await?
    {
        PurgeOutcome::Disabled | PurgeOutcome::NothingMissing => {}
        PurgeOutcome::WouldPurge(paths) => tracing::info!(
            "dry-run: would purge {} missing records: {:?}",
            paths.len(),
            paths
        ),
        PurgeOutcome::Refused { candidates, max } => tracing::warn!(
            "refusing to purge {} missing records (cap {}); raise NAVIDROME_PURGE_MISSING_MAX if this is expected",
            candidates,
            max
        ),
        PurgeOutcome::Purged(paths) => {
            tracing::info!("purged {} missing records", paths.len());
            forget(pool, &paths).await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_host_path_to_navidrome_relative_path() {
        let got = navidrome_relative_path(
            Path::new("/podcasts"),
            "/podcasts/NPR/NPR News Now/20261010 - 10pm ET.mp3",
        );
        assert_eq!(
            got.as_deref(),
            Some("NPR/NPR News Now/20261010 - 10pm ET.mp3")
        );
    }

    #[test]
    fn tolerates_trailing_slash_on_media_dir() {
        let got = navidrome_relative_path(Path::new("/podcasts/"), "/podcasts/NPR/a.mp3");
        assert_eq!(got.as_deref(), Some("NPR/a.mp3"));
    }

    #[test]
    fn path_outside_media_dir_is_not_mapped() {
        assert_eq!(
            navidrome_relative_path(Path::new("/podcasts"), "/music/a.mp3"),
            None
        );
    }

    #[test]
    fn sibling_directory_sharing_a_prefix_is_not_mapped() {
        assert_eq!(
            navidrome_relative_path(Path::new("/podcasts"), "/podcasts-old/NPR/a.mp3"),
            None
        );
    }

    #[test]
    fn media_dir_itself_is_not_mapped() {
        assert_eq!(
            navidrome_relative_path(Path::new("/podcasts"), "/podcasts"),
            None
        );
    }

    #[test]
    fn live_paths_maps_episode_files_and_skips_ones_outside_media_dir() {
        let live = live_paths(
            Path::new("/podcasts"),
            [
                "/podcasts/NPR/a.mp3",
                "/podcasts/NPR/b.mp3",
                "/elsewhere/c.mp3",
            ],
        );
        assert_eq!(
            live,
            HashSet::from(["NPR/a.mp3".to_string(), "NPR/b.mp3".to_string()])
        );
    }

    #[test]
    fn split_stale_separates_paths_a_live_episode_owns() {
        let pending = HashSet::from(["NPR/old.mp3".to_string(), "NPR/republished.mp3".to_string()]);
        let live = HashSet::from(["NPR/republished.mp3".to_string()]);
        let (eligible, stale) = split_stale(pending, &live);
        assert_eq!(eligible, HashSet::from(["NPR/old.mp3".to_string()]));
        assert_eq!(stale, vec!["NPR/republished.mp3".to_string()]);
    }

    #[test]
    fn split_stale_with_no_live_episodes_leaves_everything_eligible() {
        let pending = HashSet::from(["NPR/a.mp3".to_string()]);
        let (eligible, stale) = split_stale(pending.clone(), &HashSet::new());
        assert_eq!(eligible, pending);
        assert!(stale.is_empty());
    }
}
