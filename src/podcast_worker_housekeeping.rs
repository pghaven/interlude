#![allow(dead_code)] // Worker-only module — used by interlude-worker binary only, not interlude binary
use anyhow::{Context, Result};
use chrono::{DateTime, Duration, Utc};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use tracing::{info, warn};

const TAGUPDATE_PREFIX: &str = ".tagupdate-";
const NFS_PREFIX: &str = ".nfs";

/// Minimum number of real path components a sweep root must have. Guards
/// against a misconfigured `PODCAST_MEDIA_DIR` pointing at the filesystem
/// root or a top-level share (e.g. `/`, `/music`, `/Volumes`) — either of
/// which would let this sweep delete matching files anywhere under it,
/// including the music library. The default (`/music/Podcasts`, see
/// `crate::common::config`) has depth 2, so this is the loosest bound
/// that still permits it.
const MIN_SWEEP_DEPTH: usize = 2;

/// Upper bound on files removed in a single sweep. These deletions are
/// irreversible and unattended (no dry-run), so a cap keeps a bug or an
/// unexpected mass mtime change (e.g. a remount) from silently deleting an
/// unbounded number of files in one cycle — the same shape of runaway
/// automated deletion issue #48 already burned this codebase on once.
const MAX_DELETIONS_PER_CYCLE: usize = 100;

pub(crate) fn is_safe_sweep_root(dir: &Path) -> bool {
    dir.components()
        .filter(|c| matches!(c, std::path::Component::Normal(_)))
        .count()
        >= MIN_SWEEP_DEPTH
}

/// A leftover `.tagupdate-*` file means the create call inside
/// `publish_file_atomically` itself timed out (see issue #49's investigation
/// into tempfile 3.24.0's `create_named`), so there is no in-process handle
/// to clean it up. `stage_temp_file_in` now removes such a file at once (#72),
/// so this sweep only catches the ones whose removal also failed, or a worker
/// killed mid-publish. 15 minutes is 3x the worker's 5-minute cycle, generous
/// enough that this sweep can never race a `publish_file_atomically` call
/// still in flight.
const TAGUPDATE_MAX_AGE: Duration = Duration::minutes(15);

/// NFS silly-rename artifacts left behind when a file is unlinked while
/// another process (Navidrome) still has it open. Matches the issue's own
/// suggested threshold.
const NFS_MAX_AGE: Duration = Duration::hours(24);

/// Sweep `media_dir` recursively for leftover housekeeping debris: stale
/// `.tagupdate-*` temp files, stale `.nfs*` silly-rename artifacts, and
/// `.lrc` sidecars with no matching audio file. Returns the number of files
/// removed. See issue #49.
///
/// Not library-visible to Navidrome — none of these are audio files it
/// would index — so the caller should not feed this count into
/// `should_scan`, matching `cleanup_stale`'s classification.
pub async fn sweep_leftover_files(media_dir: &Path) -> Result<usize> {
    let media_dir = media_dir.to_path_buf();
    tokio::task::spawn_blocking(move || sweep_leftover_files_sync(&media_dir, Utc::now()))
        .await
        .context("housekeeping sweep task panicked")?
}

fn sweep_leftover_files_sync(media_dir: &Path, now: DateTime<Utc>) -> Result<usize> {
    sweep_leftover_files_sync_with(media_dir, now, &|entry| entry.metadata())
}

/// `sweep_leftover_files_sync` with an injectable per-entry stat, so tests
/// can make one specific entry's metadata read fail (an NFS stat timeout)
/// while its siblings succeed normally -- not reproducible with a real
/// filesystem, since directory-wide permission tricks fail every entry at
/// once. Mirrors the injectable-operation pattern already used for
/// `publish_file_atomically_with` (#62) and `cleanup_episode_files` (#61).
fn sweep_leftover_files_sync_with(
    media_dir: &Path,
    now: DateTime<Utc>,
    stat: &dyn Fn(&std::fs::DirEntry) -> std::io::Result<std::fs::Metadata>,
) -> Result<usize> {
    anyhow::ensure!(
        is_safe_sweep_root(media_dir),
        "refusing to sweep {}: too close to the filesystem root (misconfigured PODCAST_MEDIA_DIR?)",
        media_dir.display()
    );

    if !media_dir.exists() {
        return Ok(0);
    }

    let mut removed = 0usize;
    let mut cap_hit = false;
    let mut lrc_files: Vec<PathBuf> = Vec::new();
    let mut stems: HashSet<PathBuf> = HashSet::new();
    let mut errored_dirs: HashSet<PathBuf> = HashSet::new();

    walk_files(media_dir, &mut errored_dirs, stat, &mut |path, metadata| {
        let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");

        if file_name.starts_with(TAGUPDATE_PREFIX) {
            if is_older_than(metadata, now, TAGUPDATE_MAX_AGE) {
                remove_and_count(path, &mut removed, &mut cap_hit);
            }
        } else if file_name.starts_with(NFS_PREFIX) {
            if is_older_than(metadata, now, NFS_MAX_AGE) {
                // A `.nfs*` file is a silly-rename artifact for a file
                // that was unlinked while still open. Deleting it while
                // a process still holds it open risks I/O errors for
                // that process -- confirm no one has it open first. If
                // the check itself can't be answered, don't guess:
                // leave it for a later cycle, same "unknown -> don't
                // delete" principle as #61's final-file re-stat.
                if is_safe_to_remove_nfs_file(path) {
                    remove_and_count(path, &mut removed, &mut cap_hit);
                } else {
                    warn!(
                        "leaving .nfs* file alone (still open or undetermined): {}",
                        path.display()
                    );
                }
            }
        } else if path.extension().is_some_and(|e| e == "lrc") {
            lrc_files.push(path.to_path_buf());
        } else {
            // Any non-.lrc file counts as a match, whatever its
            // extension (.mp3, .m4a, artwork, ...) -- an .lrc is only
            // orphaned if literally nothing else shares its stem.
            stems.insert(path.with_extension(""));
        }
    });

    for lrc in lrc_files {
        // A walk error anywhere in this .lrc's directory means the file
        // listing this cycle saw is incomplete -- the audio file that
        // would justify keeping it could be exactly the entry that failed
        // to stat. Don't delete on an incomplete picture; try again next
        // cycle once the transient error (usually an NFS timeout) clears.
        if let Some(parent) = lrc.parent() {
            if errored_dirs.contains(parent) {
                info!(
                    "leaving possibly-orphaned lrc alone (a walk error occurred in its \
                     directory this cycle): {}",
                    lrc.display()
                );
                continue;
            }
        }

        if !stems.contains(&lrc.with_extension("")) {
            if removed >= MAX_DELETIONS_PER_CYCLE {
                warn_cap_hit_once(&mut cap_hit);
                continue;
            }
            match std::fs::remove_file(&lrc) {
                Ok(()) => {
                    info!("removed orphaned lrc sidecar: {}", lrc.display());
                    removed += 1;
                }
                Err(e) => warn!("failed to remove orphaned lrc {}: {}", lrc.display(), e),
            }
        }
    }

    if removed > 0 {
        info!("housekeeping sweep removed {} leftover file(s)", removed);
    }

    Ok(removed)
}

fn remove_and_count(path: &Path, removed: &mut usize, cap_hit: &mut bool) {
    if *removed >= MAX_DELETIONS_PER_CYCLE {
        warn_cap_hit_once(cap_hit);
        return;
    }
    match std::fs::remove_file(path) {
        Ok(()) => {
            info!("removed leftover file: {}", path.display());
            *removed += 1;
        }
        Err(e) => warn!("failed to remove leftover file {}: {}", path.display(), e),
    }
}

fn warn_cap_hit_once(cap_hit: &mut bool) {
    if !*cap_hit {
        warn!(
            "housekeeping sweep hit its per-cycle cap of {} deletions; \
             remaining leftover files will be handled on a later cycle",
            MAX_DELETIONS_PER_CYCLE
        );
        *cap_hit = true;
    }
}

/// True if no process currently has `path` open, checked via `lsof`. If the
/// check itself can't be performed (spawn failure, etc.), returns `false`
/// rather than guessing -- an unanswerable "is it open" is treated the same
/// as "yes, leave it alone".
fn is_safe_to_remove_nfs_file(path: &Path) -> bool {
    match std::process::Command::new("lsof")
        .arg(path)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
    {
        // lsof exits 0 when it finds at least one process with the file
        // open, and non-zero (typically 1) when it finds none.
        Ok(status) => !status.success(),
        Err(e) => {
            warn!(
                "could not check whether {} is open via lsof: {}",
                path.display(),
                e
            );
            false
        }
    }
}

fn is_older_than(metadata: &std::fs::Metadata, now: DateTime<Utc>, max_age: Duration) -> bool {
    match metadata.modified() {
        Ok(modified) => {
            let modified: DateTime<Utc> = modified.into();
            now.signed_duration_since(modified) > max_age
        }
        Err(_) => false, // can't determine age -- leave it alone
    }
}

/// Recursively visit every regular file under `dir`, calling `visit` with
/// its path and metadata. Directories are descended into; anything that is
/// neither a file nor a directory (sockets, etc.) is skipped.
///
/// A single unreadable entry or subtree (an NFS stat timeout, a permission
/// error) is logged and skipped rather than aborting the whole walk -- one
/// flaky path must not defer housekeeping for every other file this cycle,
/// matching the rest of this worker's "one bad item doesn't stop the batch"
/// convention (see #61, #57's check_feeds).
///
/// Every directory where a listing or stat error occurred is recorded in
/// `errored_dirs`, so the caller can treat that directory's file listing as
/// incomplete rather than as ground truth (see the .lrc orphan check in
/// `sweep_leftover_files_sync_with`, which must not conclude a file is
/// missing when it might just be the entry that failed to stat).
pub(crate) fn walk_files(
    dir: &Path,
    errored_dirs: &mut HashSet<PathBuf>,
    stat: &dyn Fn(&std::fs::DirEntry) -> std::io::Result<std::fs::Metadata>,
    visit: &mut dyn FnMut(&Path, &std::fs::Metadata),
) {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) => {
            // Nothing under dir was enumerated at all, so nothing from it
            // is in play for the caller's orphan check either -- no need
            // to mark it errored.
            warn!(
                "failed to read directory {}: {} -- skipping",
                dir.display(),
                e
            );
            return;
        }
    };

    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(e) => {
                warn!(
                    "failed to read a directory entry under {}: {} -- skipping",
                    dir.display(),
                    e
                );
                errored_dirs.insert(dir.to_path_buf());
                continue;
            }
        };
        let path = entry.path();
        let metadata = match stat(&entry) {
            Ok(metadata) => metadata,
            Err(e) => {
                warn!("failed to stat {}: {} -- skipping", path.display(), e);
                errored_dirs.insert(dir.to_path_buf());
                continue;
            }
        };

        if metadata.is_dir() {
            walk_files(&path, errored_dirs, stat, visit);
        } else if metadata.is_file() {
            visit(&path, &metadata);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::time::Duration as StdDuration;

    fn media_dir_with(files: &[(&str, &[u8])]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for (rel_path, contents) in files {
            let full = dir.path().join(rel_path);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(&full, contents).unwrap();
        }
        dir
    }

    #[test]
    fn stale_tagupdate_file_is_removed() {
        let dir = media_dir_with(&[("Publisher/Feed/.tagupdate-abc123", b"")]);
        let future = Utc::now() + Duration::minutes(30);

        let removed = sweep_leftover_files_sync(dir.path(), future).unwrap();

        assert_eq!(removed, 1);
        assert!(!dir.path().join("Publisher/Feed/.tagupdate-abc123").exists());
    }

    #[test]
    fn fresh_tagupdate_file_is_kept() {
        let dir = media_dir_with(&[("Publisher/Feed/.tagupdate-abc123", b"")]);

        let removed = sweep_leftover_files_sync(dir.path(), Utc::now()).unwrap();

        assert_eq!(removed, 0);
        assert!(dir.path().join("Publisher/Feed/.tagupdate-abc123").exists());
    }

    #[test]
    fn stale_nfs_file_older_than_a_day_is_removed() {
        let dir = media_dir_with(&[("Publisher/Feed/.nfs0000000123456789", b"")]);
        let future = Utc::now() + Duration::hours(25);

        let removed = sweep_leftover_files_sync(dir.path(), future).unwrap();

        assert_eq!(removed, 1);
        assert!(!dir
            .path()
            .join("Publisher/Feed/.nfs0000000123456789")
            .exists());
    }

    #[test]
    fn nfs_file_within_a_day_is_kept() {
        let dir = media_dir_with(&[("Publisher/Feed/.nfs0000000123456789", b"")]);
        // Well within a day, and well past the 15-minute .tagupdate- threshold
        // (which doesn't apply to this prefix anyway) -- confirms the two
        // prefixes use distinct thresholds.
        let future = Utc::now() + Duration::hours(2);

        let removed = sweep_leftover_files_sync(dir.path(), future).unwrap();

        assert_eq!(removed, 0);
        assert!(dir
            .path()
            .join("Publisher/Feed/.nfs0000000123456789")
            .exists());
    }

    #[test]
    fn orphaned_lrc_with_no_matching_audio_is_removed() {
        let dir = media_dir_with(&[("Publisher/Feed/20260918 - Some Episode.lrc", b"lyrics")]);

        let removed = sweep_leftover_files_sync(dir.path(), Utc::now()).unwrap();

        assert_eq!(removed, 1);
        assert!(!dir
            .path()
            .join("Publisher/Feed/20260918 - Some Episode.lrc")
            .exists());
    }

    #[test]
    fn lrc_with_matching_audio_sibling_is_kept() {
        let dir = media_dir_with(&[
            ("Publisher/Feed/20260918 - Some Episode.lrc", b"lyrics"),
            ("Publisher/Feed/20260918 - Some Episode.mp3", b"audio"),
        ]);

        let removed = sweep_leftover_files_sync(dir.path(), Utc::now()).unwrap();

        assert_eq!(removed, 0);
        assert!(dir
            .path()
            .join("Publisher/Feed/20260918 - Some Episode.lrc")
            .exists());
    }

    #[test]
    fn sweep_recurses_through_nested_publisher_feed_directories() {
        let dir = media_dir_with(&[("A/B/.tagupdate-one", b""), ("C/D/E/.tagupdate-two", b"")]);
        let future = Utc::now() + Duration::minutes(30);

        let removed = sweep_leftover_files_sync(dir.path(), future).unwrap();

        assert_eq!(removed, 2);
    }

    #[test]
    fn missing_media_dir_returns_zero_without_error() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("does-not-exist");

        let removed = sweep_leftover_files_sync(&missing, Utc::now()).unwrap();

        assert_eq!(removed, 0);
    }

    #[test]
    fn real_audio_files_are_never_touched() {
        let dir = media_dir_with(&[
            ("Publisher/Feed/20260918 - Some Episode.mp3", b"audio"),
            ("Publisher/Feed/20260919 - Another Episode.m4a", b"audio"),
        ]);
        // Age both far beyond every threshold in this module -- only the
        // three narrow patterns are eligible for removal, never plain audio.
        let future = Utc::now() + Duration::days(365);

        let removed = sweep_leftover_files_sync(dir.path(), future).unwrap();

        assert_eq!(removed, 0);
        assert!(dir
            .path()
            .join("Publisher/Feed/20260918 - Some Episode.mp3")
            .exists());
        assert!(dir
            .path()
            .join("Publisher/Feed/20260919 - Another Episode.m4a")
            .exists());
    }

    #[tokio::test]
    async fn async_wrapper_sweeps_a_real_directory() {
        let dir = media_dir_with(&[("Publisher/Feed/.tagupdate-abc123", b"")]);
        // Backdate the file so the real current-time sweep sees it as stale,
        // since the async wrapper always uses Utc::now() internally.
        let path = dir.path().join("Publisher/Feed/.tagupdate-abc123");
        let old = std::time::SystemTime::now() - StdDuration::from_secs(60 * 30);
        filetime_set(&path, old);

        let removed = sweep_leftover_files(dir.path()).await.unwrap();

        assert_eq!(removed, 1);
        assert!(!path.exists());
    }

    /// Set a file's mtime without pulling in a new dependency: reopen it and
    /// use `File::set_times`, available on this platform's std since 1.75.
    fn filetime_set(path: &Path, time: std::time::SystemTime) {
        let file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
        let times = std::fs::FileTimes::new().set_modified(time);
        file.set_times(times).unwrap();
    }

    // --- Q1: directory-safety guard -----------------------------------

    #[test]
    fn is_safe_sweep_root_rejects_the_filesystem_root() {
        assert!(!is_safe_sweep_root(Path::new("/")));
    }

    #[test]
    fn is_safe_sweep_root_rejects_a_single_component_path() {
        // e.g. "/tmp", "/music", "/Volumes" -- exactly the shape of a
        // misconfigured PODCAST_MEDIA_DIR pointing at a top-level share
        // instead of a podcast-specific subdirectory.
        assert!(!is_safe_sweep_root(Path::new("/tmp")));
    }

    #[test]
    fn is_safe_sweep_root_accepts_the_configured_default_shape() {
        // Matches crate::common::config's PODCAST_MEDIA_DIR default,
        // "/music/Podcasts" -- two components.
        assert!(is_safe_sweep_root(Path::new("/music/Podcasts")));
    }

    #[test]
    fn sweep_refuses_to_run_against_a_shallow_root() {
        // Never actually touches "/tmp" -- ensure! fires before any
        // existence check or read_dir call happens.
        let result = sweep_leftover_files_sync(Path::new("/tmp"), Utc::now());
        assert!(
            result.is_err(),
            "sweep must refuse a dangerously shallow media_dir"
        );
    }

    // --- Q2: one bad entry must not abort the whole walk ----------------

    #[test]
    fn unreadable_subdirectory_does_not_block_cleanup_of_siblings() {
        let dir = media_dir_with(&[("A/.tagupdate-blocked", b""), ("B/.tagupdate-clean", b"")]);
        let blocked_dir = dir.path().join("A");

        // Remove read+execute permission so read_dir on "A" fails with
        // EACCES, simulating an NFS entry this process can't stat.
        std::fs::set_permissions(&blocked_dir, std::fs::Permissions::from_mode(0o000)).unwrap();

        let future = Utc::now() + Duration::minutes(30);
        let result = sweep_leftover_files_sync(dir.path(), future);

        // Restore permissions unconditionally so the tempdir can clean
        // itself up, regardless of what the assertions below find.
        std::fs::set_permissions(&blocked_dir, std::fs::Permissions::from_mode(0o755)).unwrap();

        let removed = result.unwrap();
        assert_eq!(
            removed, 1,
            "the unreadable subtree must be skipped, not abort the whole sweep"
        );
        assert!(!dir.path().join("B/.tagupdate-clean").exists());
    }

    /// A directory-wide error (chmod-based) makes *every* entry in that
    /// directory fail to stat, including the .lrc itself -- so the .lrc
    /// never even becomes a deletion candidate, which would make the
    /// "survives" assertion vacuously true without exercising the new
    /// errored_dirs conservatism at all. This test isolates the real case:
    /// only the audio sibling's stat fails; the .lrc's own metadata read
    /// succeeds normally, and it must still survive because its directory
    /// is marked errored.
    #[test]
    fn lrc_survives_when_only_its_audio_sibling_errors_during_walk() {
        let dir = media_dir_with(&[
            ("Publisher/Feed/20260918 - Some Episode.mp3", b"audio"),
            ("Publisher/Feed/20260918 - Some Episode.lrc", b"lyrics"),
        ]);

        // Simulate an NFS stat timeout on the audio file specifically. The
        // .lrc's own metadata() call is untouched and succeeds.
        let stat = |entry: &std::fs::DirEntry| -> std::io::Result<std::fs::Metadata> {
            if entry.file_name().to_string_lossy().ends_with(".mp3") {
                Err(std::io::Error::from_raw_os_error(60))
            } else {
                entry.metadata()
            }
        };

        let removed = sweep_leftover_files_sync_with(dir.path(), Utc::now(), &stat).unwrap();

        assert_eq!(
            removed, 0,
            "the lrc must not be deleted when its directory had a walk error, \
             even though its own metadata read succeeded"
        );
        assert!(dir
            .path()
            .join("Publisher/Feed/20260918 - Some Episode.lrc")
            .exists());
        assert!(dir
            .path()
            .join("Publisher/Feed/20260918 - Some Episode.mp3")
            .exists());
    }

    /// Confirms the errored-directory conservatism is scoped per-directory:
    /// a walk error in one feed's directory must not suppress orphan
    /// cleanup in a sibling feed's directory that walked cleanly.
    #[test]
    fn walk_error_in_one_directory_does_not_suppress_cleanup_in_another() {
        let dir = media_dir_with(&[
            ("Broken/20260918 - Episode.mp3", b"audio"),
            ("Broken/20260918 - Episode.lrc", b"lyrics"),
            ("Clean/20260919 - Orphan.lrc", b"lyrics"),
        ]);

        let stat = |entry: &std::fs::DirEntry| -> std::io::Result<std::fs::Metadata> {
            if entry.path().to_string_lossy().contains("Broken")
                && entry.file_name().to_string_lossy().ends_with(".mp3")
            {
                Err(std::io::Error::from_raw_os_error(60))
            } else {
                entry.metadata()
            }
        };

        let removed = sweep_leftover_files_sync_with(dir.path(), Utc::now(), &stat).unwrap();

        assert_eq!(
            removed, 1,
            "only the genuinely orphaned lrc in Clean/ is removed"
        );
        assert!(dir.path().join("Broken/20260918 - Episode.lrc").exists());
        assert!(!dir.path().join("Clean/20260919 - Orphan.lrc").exists());
    }

    // --- Q2 follow-up: any extension counts as matching audio ------------

    #[test]
    fn lrc_with_matching_m4a_sibling_is_kept() {
        let dir = media_dir_with(&[
            ("Publisher/Feed/20260918 - Some Episode.lrc", b"lyrics"),
            ("Publisher/Feed/20260918 - Some Episode.m4a", b"audio"),
        ]);

        let removed = sweep_leftover_files_sync(dir.path(), Utc::now()).unwrap();

        assert_eq!(removed, 0);
        assert!(dir
            .path()
            .join("Publisher/Feed/20260918 - Some Episode.lrc")
            .exists());
    }

    // --- Q3: never delete a still-open .nfs* file -----------------------

    #[test]
    fn nfs_file_still_open_is_not_removed_even_past_the_age_threshold() {
        let dir = media_dir_with(&[("Publisher/Feed/.nfs0000000123456789", b"data")]);
        let path = dir.path().join("Publisher/Feed/.nfs0000000123456789");
        let old = std::time::SystemTime::now() - StdDuration::from_secs(60 * 60 * 25);
        filetime_set(&path, old);

        // Hold the file open for the duration of the sweep, simulating
        // Navidrome (or any other process) still reading it.
        let _held_open = std::fs::File::open(&path).unwrap();

        let removed = sweep_leftover_files_sync(dir.path(), Utc::now()).unwrap();

        assert_eq!(removed, 0, "a still-open .nfs* file must not be deleted");
        assert!(path.exists());
    }

    #[test]
    fn nfs_file_no_longer_open_is_removed_past_the_age_threshold() {
        let dir = media_dir_with(&[("Publisher/Feed/.nfs0000000123456789", b"data")]);
        let path = dir.path().join("Publisher/Feed/.nfs0000000123456789");
        let old = std::time::SystemTime::now() - StdDuration::from_secs(60 * 60 * 25);
        filetime_set(&path, old);

        let removed = sweep_leftover_files_sync(dir.path(), Utc::now()).unwrap();

        assert_eq!(removed, 1);
        assert!(!path.exists());
    }

    // --- Q4: per-cycle deletion cap --------------------------------------

    #[test]
    fn sweep_stops_deleting_once_it_hits_the_per_cycle_cap() {
        let files: Vec<(String, &[u8])> = (0..MAX_DELETIONS_PER_CYCLE + 10)
            .map(|i| (format!("Publisher/Feed/.tagupdate-{i}"), b"" as &[u8]))
            .collect();
        let file_refs: Vec<(&str, &[u8])> = files.iter().map(|(p, c)| (p.as_str(), *c)).collect();
        let dir = media_dir_with(&file_refs);
        let future = Utc::now() + Duration::minutes(30);

        let removed = sweep_leftover_files_sync(dir.path(), future).unwrap();

        assert_eq!(
            removed, MAX_DELETIONS_PER_CYCLE,
            "sweep must stop at the cap, leaving the rest for a later cycle"
        );
    }
}
