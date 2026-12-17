#![allow(dead_code)] // Worker-only module — used by interlude-worker binary only, not interlude binary
use anyhow::{Context, Result};
use lofty::config::WriteOptions;
use lofty::prelude::*;
use lofty::probe::Probe;
use lofty::tag::{ItemKey, ItemValue};
use sqlx::PgPool;
use tracing::{debug, info, warn};

/// TRCK frame ID constant
const TRCK: &str = "TRCK";

/// Renumber completed episodes for every feed (newest = track 1).
/// Returns the number of feeds whose files had track numbers changed.
/// The caller is responsible for triggering a Navidrome scan if the count is nonzero.
pub async fn renumber_all_feeds(pool: &PgPool) -> Result<usize> {
    let feed_ids: Vec<i32> = sqlx::query_scalar("SELECT id FROM podcast_feeds ORDER BY id")
        .fetch_all(pool)
        .await
        .context("failed to query feed IDs")?;

    if feed_ids.is_empty() {
        return Ok(0);
    }

    let mut changed_feeds = 0usize;
    let mut tried = std::collections::HashSet::new();
    let mut a_feed_failed = false;

    for feed_id in feed_ids {
        match renumber_feed(pool, feed_id, &mut tried).await {
            Ok(changed) => {
                if changed {
                    changed_feeds += 1;
                }
            }
            Err(e) => {
                a_feed_failed = true;
                warn!("failed to renumber feed {}: {:#}", feed_id, e);
            }
        }
    }

    end_pass(&mut failures(), &tried, a_feed_failed);

    if changed_feeds > 0 {
        info!("track numbers updated on {} feed(s)", changed_feeds);
    }

    Ok(changed_feeds)
}

/// Renumber completed episodes for a single feed. Returns true if any file changed.
async fn renumber_feed(
    pool: &PgPool,
    feed_id: i32,
    tried: &mut std::collections::HashSet<String>,
) -> Result<bool> {
    #[derive(sqlx::FromRow)]
    struct EpisodeRef {
        id: i32,
        final_path: Option<String>,
    }

    let episodes: Vec<EpisodeRef> = sqlx::query_as(
        "SELECT id, final_path FROM podcast_episodes
         WHERE feed_id = $1 AND status = 'completed'
         ORDER BY published_at DESC NULLS LAST, id DESC",
    )
    .bind(feed_id)
    .fetch_all(pool)
    .await
    .context("failed to query completed episodes for feed")?;

    if episodes.is_empty() {
        return Ok(false);
    }

    let total = episodes.len();
    let mut any_changed = false;

    for (i, episode) in episodes.iter().enumerate() {
        let target = format_track_number(i + 1, total);

        let path = match &episode.final_path {
            Some(p) => p.clone(),
            None => continue,
        };
        tried.insert(path.clone());

        match update_track_number(&path, &target) {
            Ok(changed) => {
                failures().forget(&path);
                if changed {
                    any_changed = true;
                    info!(
                        "updated track number for episode {} (id={}) to {}",
                        path, episode.id, target
                    );
                }
            }
            // The file is left as it is; warn once per kind of failure (#42).
            Err(e) if failures().should_warn(&path, &e.to_string()) => {
                warn!(
                    "failed to update track number for episode {} at {}: {:#} (the same failure again is logged at debug)",
                    episode.id, path, e
                );
            }
            Err(e) => {
                debug!(
                    "failed to update track number for episode {} at {}: {:#}",
                    episode.id, path, e
                );
            }
        }
    }

    Ok(any_changed)
}

/// Write the TrackNumber tag to an audio file.
/// Returns true if the file was modified (value differed), false if already correct.
///
/// MP3 files use a format-specific path via `MpegFile` / `Id3v2Tag` to remove ALL
/// TRCK frames by frame ID.  Without this, lofty's `companion_tag` mechanism
/// re-writes frames whose value it cannot parse as a valid M/N pair, causing
/// the accumulated garbage strings like "173/67/171/67/…" to persist forever.
///
/// lofty's tag-save path truncates the target file to zero length and rewrites it
/// in one `write_all` call (see `lofty::id3::v2::write::write_id3v2`). That has been
/// observed to leave files zero-filled — correct length, all-zero content — when the
/// target is on an NFS-mounted podcast media directory. So a library file is never written in place:
/// the number is written on a local temp copy, read back, and the copy published
/// with `publish_file_atomically` (#50; this used to depend on a mount folder's name in
/// the path, which stopped matching when the media moved). A file whose number is
/// already right is only read.
fn update_track_number(file_path: &str, target: &str) -> Result<bool> {
    update_track_number_with(file_path, target, update_track_number_in_place)
}

/// The track number a file holds now: the raw TRCK text for MP3 (no M/N parsing,
/// so a frame lofty cannot split still compares as written), otherwise the main
/// tag's TrackNumber and TrackTotal as "M/N" (or "M" without a total). `None` when
/// the file has no such tag or value.
fn current_track_number(file_path: &str, ext: &str) -> Result<Option<String>> {
    if ext == "mp3" {
        use lofty::id3::v2::{Frame, FrameId};
        use lofty::mpeg::MpegFile;
        use std::borrow::Cow;
        let file = std::fs::File::open(file_path).context("failed to open MP3 file")?;
        let mpeg_file = MpegFile::read_from(
            &mut std::io::BufReader::new(file),
            lofty::config::ParseOptions::new(),
        )
        .context("failed to parse MP3 file")?;
        let trck_id = FrameId::Valid(Cow::Borrowed(TRCK));
        return Ok(mpeg_file.id3v2().and_then(|tag| match tag.get(&trck_id) {
            Some(Frame::Text(t)) => Some(t.value.to_string()),
            _ => None,
        }));
    }
    let tagged_file = Probe::open(file_path)
        .context("failed to open audio file")?
        .read()
        .context("failed to read audio tags")?;
    // Other formats (M4A, FLAC, Opus) keep the number and the total as two values
    // (#50 review), so "M/N" is composed from both.
    Ok(tagged_file.primary_tag().and_then(|tag| {
        let text = |key| match tag.get(&key).map(|item| item.value()) {
            Some(ItemValue::Text(s)) => Some(s.clone()),
            _ => None,
        };
        let number = text(ItemKey::TrackNumber)?;
        Some(match text(ItemKey::TrackTotal) {
            Some(total) => format!("{number}/{total}"),
            None => number,
        })
    }))
}

/// `update_track_number` with the tag writer passed in (`write(path, ext, target)`),
/// so a test can give one whose number does not stick.
fn update_track_number_with(
    file_path: &str,
    target: &str,
    write: impl FnOnce(&str, &str, &str) -> Result<()>,
) -> Result<bool> {
    let ext = std::path::Path::new(file_path)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_lowercase())
        .unwrap_or_default();

    if current_track_number(file_path, &ext)
        .context("failed to read the current track number")?
        .as_deref()
        == Some(target)
    {
        return Ok(false);
    }

    let tmp = tempfile::Builder::new()
        .suffix(&format!(
            ".{}",
            if ext.is_empty() { "mp3" } else { ext.as_str() }
        ))
        .tempfile()
        .context("failed to create temp file for track-number update")?;
    let tmp_path = tmp.path().to_string_lossy().into_owned();

    copy_file_verified(file_path, &tmp_path).context("failed to copy audio to local temp file")?;
    write(&tmp_path, &ext, target).context("failed to write the track number")?;

    // A tag that cannot hold the number would otherwise be rewritten every cycle and
    // reported as a change (#50); as an error it is warned about once.
    let written =
        current_track_number(&tmp_path, &ext).context("failed to read the written track number")?;
    if written.as_deref() != Some(target) {
        // Fixed outermost text: FailureLog keys its warn-once on it (#42).
        return Err(anyhow::anyhow!("wrote {target}, read {written:?}"))
            .context("track number did not read back");
    }

    publish_file_atomically(&tmp_path, file_path)
        .context("failed to copy updated tag back to the library file")?;
    Ok(true)
}

fn update_track_number_in_place(file_path: &str, ext: &str, target: &str) -> Result<()> {
    if ext == "mp3" {
        update_track_number_mp3(file_path, target)
    } else {
        update_track_number_generic(file_path, target)
    }
}

/// Copy `src` to `dst` using plain read/write syscalls (`fs::copy`/`fcopyfile` has been
/// observed to be blocked for NFS destinations from launchd processes on macOS), then
/// re-read `dst` and verify its content hash matches `src`. Returns an
/// error instead of silently leaving a corrupted destination file.
///
/// This opens `dst` with create/truncate, so it is only safe when `dst` is a file
/// we own and can afford to destroy, such as a freshly created temp file. Never
/// use it to write back over a NAS original: use `publish_file_atomically`, which
/// stages and renames. See issue #46.
pub(crate) fn copy_file_verified(src: &str, dst: &str) -> Result<()> {
    let mut dst_f = std::fs::File::create(dst)
        .with_context(|| format!("failed to create destination file {}", dst))?;
    stream_into(src, &mut dst_f)?;
    drop(dst_f);

    let src_hash = hash_file(src)?;
    let dst_hash = hash_file(dst)?;
    anyhow::ensure!(
        src_hash == dst_hash,
        "content verification failed copying {} -> {}: destination does not match source \
         (possible silent write failure)",
        src,
        dst
    );

    Ok(())
}

/// Stream `src` into an already-open destination file, then flush and fsync.
///
/// The fsync matters: the NAS mount is asynchronous, so without it the commit can
/// be deferred past `close`, and a timeout would surface after the caller had
/// already published the file. Syncing here keeps every write failure on the safe
/// side of the rename in `publish_file_atomically`.
fn stream_into(src: &str, dst_f: &mut std::fs::File) -> Result<()> {
    use std::io::Write;

    let mut src_f =
        std::fs::File::open(src).with_context(|| format!("failed to open source file {}", src))?;
    std::io::copy(&mut src_f, dst_f).with_context(|| format!("failed to copy from {}", src))?;
    dst_f.flush().context("failed to flush destination file")?;
    dst_f
        .sync_all()
        .context("failed to fsync destination file")?;
    Ok(())
}

/// Publish `src`'s contents at `dst` without ever opening `dst` for writing.
///
/// Writes a temp file in `dst`'s own directory, fsyncs it, verifies its hash
/// against `src`, then renames it over `dst`. A failure at any point leaves `dst`
/// byte-for-byte unchanged and removes the temp file, so the next cycle retries.
///
/// This replaces a create/truncate copy-back that destroyed the original when NFS
/// timed out mid-write, zeroing 95 episodes between 2026-08-07 and 2026-09-26.
/// See issue #46. Also used by `podcast_worker_navidrome::move_single_episode` for
/// the initial staging-to-final publish, replacing the same destructive
/// create/truncate pattern there — see issue #62.
pub(crate) fn publish_file_atomically(src: &str, dst: &str) -> Result<()> {
    publish_file_atomically_with(src, dst, stream_into, persist_staged)
}

/// The production rename step: move the staged copy over `dst`.
fn persist_staged(tmp: tempfile::NamedTempFile, dst: &std::path::Path) -> std::io::Result<()> {
    tmp.persist(dst).map(|_| ()).map_err(|e| e.error)
}

/// Create the `.tagupdate-*` staging file in `dir`, opening each candidate name
/// with `open`.
///
/// Over NFS an exclusive create can land on the server while the client sees a
/// timeout. `tempfile_in` then has no `NamedTempFile` to clean up and keeps the
/// name only inside its error text, so the file stayed until the housekeeping
/// sweep found it (#49, #72 item 4). `make_in` hands each candidate path to us,
/// so a failed open removes that path at once. `AlreadyExists` is the one error
/// that means the file is someone else's: tempfile tries another name, and the
/// existing file is left alone. The removal is best effort; if the NAS is still
/// timing out, the sweep remains the fallback.
fn stage_temp_file_in<O>(
    dir: &std::path::Path,
    mut open: O,
) -> std::io::Result<tempfile::NamedTempFile>
where
    O: FnMut(&std::path::Path) -> std::io::Result<std::fs::File>,
{
    tempfile::Builder::new()
        .prefix(".tagupdate-")
        .make_in(dir, |path| {
            open(path).inspect_err(|e| {
                if e.kind() == std::io::ErrorKind::AlreadyExists {
                    return;
                }
                match std::fs::remove_file(path) {
                    Ok(()) => info!(
                        "removed the staging file {} after its create failed ({})",
                        path.display(),
                        e
                    ),
                    Err(rm) if rm.kind() == std::io::ErrorKind::NotFound => {}
                    Err(rm) => warn!(
                        "could not remove the staging file {} after its create failed ({}): {}; \
                         the housekeeping sweep will",
                        path.display(),
                        e,
                        rm
                    ),
                }
            })
        })
}

/// Open a staging file exactly as `tempfile_in` does: a new file, read and write,
/// owner-only.
fn open_staged_exclusive(path: &std::path::Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

/// Default mode for a newly published file, when there is no pre-existing
/// destination whose mode can be carried over. Matches the mode `File::create`
/// has always produced here under this host's umask; there is no code anywhere
/// in this project that sets a custom umask.
const DEFAULT_PUBLISHED_MODE: u32 = 0o644;

/// `publish_file_atomically` with injectable write and rename steps, so tests can
/// make the write fail after the destination file is open, or make the rename
/// report a timeout whether or not it actually landed.
fn publish_file_atomically_with<F, R>(src: &str, dst: &str, stream: F, rename: R) -> Result<()>
where
    F: FnOnce(&str, &mut std::fs::File) -> Result<()>,
    R: FnOnce(tempfile::NamedTempFile, &std::path::Path) -> std::io::Result<()>,
{
    let dst_path = std::path::Path::new(dst);
    let dir = dst_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| anyhow::anyhow!("destination has no parent directory: {}", dst))?;

    // The staged copy must live in `dst`'s own directory. A cross-device rename
    // degrades to copy-and-delete, which would reintroduce the destructive write.
    let mut tmp = stage_temp_file_in(dir, open_staged_exclusive)
        .with_context(|| format!("failed to stage a temp file in {}", dir.display()))?;

    // tempfile stages at 0600. Carry the original's mode onto the staged copy
    // before it takes the original's place, or the rename leaves the episode
    // unreadable to every other user, including Navidrome. When `dst` doesn't
    // exist yet (a first-time publish, e.g. move_to_navidrome), there is no
    // mode to carry, so fall back to a sane world-readable default instead of
    // silently leaving the staged copy at tempfile's owner-only 0600.
    match std::fs::metadata(dst_path) {
        Ok(meta) => {
            std::fs::set_permissions(tmp.path(), meta.permissions())
                .with_context(|| format!("failed to carry {}'s mode onto the staged copy", dst))?;
        }
        Err(_) => {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(
                tmp.path(),
                std::fs::Permissions::from_mode(DEFAULT_PUBLISHED_MODE),
            )
            .with_context(|| {
                format!("failed to set default mode on the staged copy for {}", dst)
            })?;
        }
    }

    stream(src, tmp.as_file_mut())?;

    let src_hash = hash_file(src)?;
    let staged_hash = hash_file(&tmp.path().to_string_lossy())?;
    anyhow::ensure!(
        src_hash == staged_hash,
        "content verification failed staging {} for {}: staged copy does not match source \
         (possible silent write failure)",
        src,
        dst
    );

    let staged_len = tmp
        .as_file()
        .metadata()
        .with_context(|| format!("failed to stat the staged copy for {}", dst))?
        .len();

    if let Err(e) = rename(tmp, dst_path) {
        // Over NFS a rename can land on the server while the client sees a
        // timeout (#70). Re-check before calling it a failure,
        // as cleanup_episode_files does for deletes (#61). Compare the hash, not
        // just the size: the renumber path renames over a file of similar size.
        if destination_matches(dst_path, staged_len, &src_hash) {
            info!(
                "'{}' confirmed published after rename error ({}): treating as published",
                dst, e
            );
            return Ok(());
        }
        return Err(anyhow::Error::new(e))
            .with_context(|| format!("failed to rename staged copy over {}", dst));
    }
    Ok(())
}

/// Whether `dst` already holds exactly the staged content. Any error during the
/// check counts as "no", so the caller keeps the original rename error.
fn destination_matches(dst: &std::path::Path, staged_len: u64, staged_hash: &[u8; 32]) -> bool {
    match std::fs::metadata(dst) {
        Ok(meta) if meta.len() == staged_len => {
            hash_file(&dst.to_string_lossy()).is_ok_and(|h| &h == staged_hash)
        }
        _ => false,
    }
}

fn hash_file(path: &str) -> Result<[u8; 32]> {
    use sha2::{Digest, Sha256};

    let mut file = std::fs::File::open(path)
        .with_context(|| format!("failed to open {} for hashing", path))?;
    let mut hasher = Sha256::new();
    std::io::copy(&mut file, &mut hasher).with_context(|| format!("failed to hash {}", path))?;
    Ok(hasher.finalize().into())
}

/// MP3-specific path: operate on `Id3v2Tag` directly to bypass the companion_tag issue.
fn update_track_number_mp3(file_path: &str, target: &str) -> Result<()> {
    use lofty::id3::v2::{Frame, FrameId, Id3v2Tag, TextInformationFrame};
    use lofty::mpeg::MpegFile;
    use std::borrow::Cow;
    use std::fs::File;
    use std::io::BufReader;

    let file = File::open(file_path).context("failed to open MP3 file")?;
    let mut mpeg_file = MpegFile::read_from(
        &mut BufReader::new(file),
        lofty::config::ParseOptions::new(),
    )
    .context("failed to parse MP3 file")?;

    // An MP3 whose only tag is ID3v1 gets an ID3v2 tag: ID3v1 holds the track as one
    // byte, so "5/10" would be lost and the file rewritten every cycle (#50).
    if mpeg_file.id3v2().is_none() {
        mpeg_file.set_id3v2(Id3v2Tag::default());
    }
    let Some(tag) = mpeg_file.id3v2_mut() else {
        anyhow::bail!("MP3 file has no ID3v2 tag after inserting one");
    };

    // Remove ALL TRCK frames by frame ID — this is the key fix.
    // `Id3v2Tag::retain` iterates the raw frame list, so companion_tag frames
    // that escaped the generic Tag layer are also removed here.
    tag.retain(|f| f.id().as_str() != TRCK);

    // Insert exactly one clean TRCK frame
    tag.insert(Frame::Text(TextInformationFrame::new(
        FrameId::Valid(Cow::Borrowed(TRCK)),
        lofty::TextEncoding::UTF8,
        target.to_string(),
    )));

    mpeg_file
        .save_to_path(file_path, WriteOptions::default())
        .context("failed to save track number to MP3 file")?;

    Ok(())
}

/// Generic (non-MP3) path — used for M4A, FLAC, Opus, etc. Writes into the file
/// type's main tag, created when missing (#50), the number and the total as two
/// values: M4A's `trkn` holds numbers, so "5/10" as one text value would be lost.
fn update_track_number_generic(file_path: &str, target: &str) -> Result<()> {
    let mut tagged_file = Probe::open(file_path)
        .context("failed to open audio file")?
        .read()
        .context("failed to read audio tags")?;

    let tag = crate::podcast_worker_processing::primary_tag_created_if_missing(&mut tagged_file);
    let (number, total) = match target.split_once('/') {
        Some((number, total)) => (number, Some(total)),
        None => (target, None),
    };
    tag.remove_key(&ItemKey::TrackNumber);
    tag.remove_key(&ItemKey::TrackTotal);
    tag.insert_text(ItemKey::TrackNumber, number.to_string());
    if let Some(total) = total {
        tag.insert_text(ItemKey::TrackTotal, total.to_string());
    }

    tagged_file
        .save_to_path(file_path, WriteOptions::default())
        .context("failed to save track number to audio file")?;

    Ok(())
}

/// Format a track number as "M/N" (e.g. "1/10").
pub(crate) fn format_track_number(position: usize, total: usize) -> String {
    format!("{}/{}", position, total)
}

/// The last failure of each file renumbering could not update (#42). Renumbering
/// retries every cycle; this keeps a file that keeps failing the same way at one
/// warning, warns again when its failure changes, and forgets files a pass no longer
/// tries (removed by retention).
#[derive(Default)]
struct FailureLog(std::collections::HashMap<String, String>);

impl FailureLog {
    /// Record `path`'s failure; true when it is new or differs from the last one.
    fn should_warn(&mut self, path: &str, message: &str) -> bool {
        self.0
            .insert(path.to_string(), message.to_string())
            .as_deref()
            != Some(message)
    }

    /// `path` was updated or read cleanly: a later failure warns again.
    fn forget(&mut self, path: &str) {
        self.0.remove(path);
    }

    /// Keep only the files this pass tried.
    fn keep_only(&mut self, tried: &std::collections::HashSet<String>) {
        self.0.retain(|path, _| tried.contains(path));
    }
}

static FAILURES: std::sync::LazyLock<std::sync::Mutex<FailureLog>> =
    std::sync::LazyLock::new(Default::default);

/// The end of a `renumber_all_feeds` pass: forget the files it did not try, unless
/// a feed failed, whose files were then not tried either (#48).
fn end_pass(log: &mut FailureLog, tried: &std::collections::HashSet<String>, a_feed_failed: bool) {
    if !a_feed_failed {
        log.keep_only(tried);
    }
}

fn failures() -> std::sync::MutexGuard<'static, FailureLog> {
    FAILURES.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #42: a file's failure warns once, again when the failure changes (a parse
    /// error, then a write refused after a lost Full Disk Access grant), and again
    /// after a success in between.
    #[test]
    fn warns_again_when_the_failure_changes() {
        let mut log = FailureLog::default();
        let a = "/t/a";
        assert!(log.should_warn(a, "parse"));
        assert!(!log.should_warn(a, "parse"));
        assert!(log.should_warn(a, "write refused"));
        assert!(!log.should_warn(a, "write refused"));
        log.forget(a);
        assert!(log.should_warn(a, "write refused"));
    }

    /// #42: files a pass no longer tries (retention removed them) leave the log.
    #[test]
    fn untried_paths_are_forgotten() {
        let mut log = FailureLog::default();
        let (a, b) = ("/t/a", "/t/b");
        assert!(log.should_warn(a, "parse"));
        assert!(log.should_warn(b, "parse"));
        log.keep_only(&std::collections::HashSet::from([a.to_string()]));
        assert!(!log.should_warn(a, "parse"));
        assert!(log.should_warn(b, "parse"));
    }

    #[test]
    fn test_format_track_number() {
        assert_eq!(format_track_number(1, 10), "1/10");
        assert_eq!(format_track_number(3, 5), "3/5");
        assert_eq!(format_track_number(1, 1), "1/1");
        assert_eq!(format_track_number(10, 10), "10/10");
    }

    #[test]
    fn copy_file_verified_round_trips_content_correctly() {
        let src = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(src.path(), b"hello world, this is test content").unwrap();

        let dst_dir = tempfile::tempdir().unwrap();
        let dst_path = dst_dir.path().join("dst.bin");
        let dst_path_str = dst_path.to_string_lossy().into_owned();

        copy_file_verified(&src.path().to_string_lossy(), &dst_path_str).unwrap();

        let content = std::fs::read(&dst_path).unwrap();
        assert_eq!(content, b"hello world, this is test content");
    }

    #[test]
    fn copy_file_verified_errors_on_missing_source() {
        let dst_dir = tempfile::tempdir().unwrap();
        let dst_path = dst_dir.path().join("dst.bin");

        let result = copy_file_verified(
            "/nonexistent/path/should/not/exist.mp3",
            &dst_path.to_string_lossy(),
        );
        assert!(result.is_err());
    }

    /// A directory opens fine but fails to read (EISDIR), so this makes the copy
    /// fail *after* the destination has been opened. That is the shape of the
    /// production failure: NFS times out once the destination is already open.
    fn unreadable_but_openable_source(dir: &std::path::Path) -> String {
        dir.to_string_lossy().into_owned()
    }

    #[test]
    fn copy_back_failure_leaves_original_intact() {
        let nas = tempfile::tempdir().unwrap();
        let original = nas.path().join("episode.mp3");
        std::fs::write(&original, b"the original episode bytes").unwrap();

        let src = unreadable_but_openable_source(nas.path());
        let result = publish_file_atomically(&src, &original.to_string_lossy());

        assert!(result.is_err(), "expected the copy to fail");
        assert_eq!(
            std::fs::read(&original).unwrap(),
            b"the original episode bytes",
            "the original was modified by a failed copy-back"
        );
    }

    #[test]
    fn copy_back_failure_leaves_no_temp_file_behind() {
        let nas = tempfile::tempdir().unwrap();
        let original = nas.path().join("episode.mp3");
        std::fs::write(&original, b"the original episode bytes").unwrap();

        let src = unreadable_but_openable_source(nas.path());
        let _ = publish_file_atomically(&src, &original.to_string_lossy());

        let left: Vec<String> = std::fs::read_dir(nas.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            left,
            vec!["episode.mp3".to_string()],
            "temp file left behind"
        );
    }

    #[test]
    fn copy_back_failure_after_partial_write_leaves_original_intact() {
        use std::io::Write;

        let nas = tempfile::tempdir().unwrap();
        let original = nas.path().join("episode.mp3");
        std::fs::write(&original, b"the original episode bytes").unwrap();

        // Write some bytes, then fail, which is what an NFS timeout mid-write does.
        let result = publish_file_atomically_with(
            "unused-source",
            &original.to_string_lossy(),
            |_src, dst_f| {
                dst_f.write_all(b"partial")?;
                anyhow::bail!("simulated NFS timeout (os error 60)")
            },
            persist_staged,
        );

        assert!(
            result.is_err(),
            "expected the injected failure to propagate"
        );
        assert_eq!(
            std::fs::read(&original).unwrap(),
            b"the original episode bytes",
            "a partial write reached the original"
        );
    }

    /// A rename that lands on the server but reports ETIMEDOUT to the client,
    /// which is what happened to an episode on an NFS mount (#70).
    fn rename_then_report_timeout(
        tmp: tempfile::NamedTempFile,
        dst: &std::path::Path,
    ) -> std::io::Result<()> {
        std::fs::rename(tmp.path(), dst).unwrap();
        Err(std::io::Error::from_raw_os_error(60))
    }

    /// A rename that times out without landing: the staged copy is dropped
    /// (and deleted) and `dst` is untouched.
    fn report_timeout_without_renaming(
        _tmp: tempfile::NamedTempFile,
        _dst: &std::path::Path,
    ) -> std::io::Result<()> {
        Err(std::io::Error::from_raw_os_error(60))
    }

    #[test]
    fn rename_timeout_that_landed_is_treated_as_published() {
        let nas = tempfile::tempdir().unwrap();
        let dst = nas.path().join("episode.mp3");
        let src = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(src.path(), b"new episode bytes").unwrap();

        let result = publish_file_atomically_with(
            &src.path().to_string_lossy(),
            &dst.to_string_lossy(),
            stream_into,
            rename_then_report_timeout,
        );

        assert!(
            result.is_ok(),
            "a rename that landed was reported as a failure: {:?}",
            result
        );
        assert_eq!(std::fs::read(&dst).unwrap(), b"new episode bytes");
    }

    #[test]
    fn rename_timeout_that_did_not_land_still_fails() {
        // The renumber path renames over an existing file, so the destination
        // being present proves nothing on its own.
        let nas = tempfile::tempdir().unwrap();
        let dst = nas.path().join("episode.mp3");
        std::fs::write(&dst, b"old episode bytes").unwrap();
        let src = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(src.path(), b"retagged episode bytes").unwrap();

        let result = publish_file_atomically_with(
            &src.path().to_string_lossy(),
            &dst.to_string_lossy(),
            stream_into,
            report_timeout_without_renaming,
        );

        assert!(
            result.is_err(),
            "a rename that never landed was reported as success"
        );
        assert_eq!(std::fs::read(&dst).unwrap(), b"old episode bytes");
    }

    #[test]
    fn rename_timeout_over_same_size_old_file_still_fails() {
        // Same length, different bytes: a size-only re-check would mistake the
        // old file for the new one.
        let nas = tempfile::tempdir().unwrap();
        let dst = nas.path().join("episode.mp3");
        std::fs::write(&dst, b"AAAAAAAAAAAAAAAA").unwrap();
        let src = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(src.path(), b"BBBBBBBBBBBBBBBB").unwrap();

        let result = publish_file_atomically_with(
            &src.path().to_string_lossy(),
            &dst.to_string_lossy(),
            stream_into,
            report_timeout_without_renaming,
        );

        assert!(
            result.is_err(),
            "a same-size old file was taken as the published copy"
        );
    }

    #[test]
    fn rename_failure_keeps_the_io_error_in_the_chain() {
        // move_to_navidrome classifies timeouts by walking the error chain (#71),
        // so the io::Error must survive, not just its text.
        let nas = tempfile::tempdir().unwrap();
        let dst = nas.path().join("episode.mp3");
        let src = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(src.path(), b"new episode bytes").unwrap();

        let err = publish_file_atomically_with(
            &src.path().to_string_lossy(),
            &dst.to_string_lossy(),
            stream_into,
            report_timeout_without_renaming,
        )
        .unwrap_err();

        let raw = err
            .chain()
            .find_map(|c| c.downcast_ref::<std::io::Error>())
            .and_then(|io| io.raw_os_error());
        assert_eq!(raw, Some(60), "io::Error lost from the chain: {:#}", err);
    }

    fn dir_entries(dir: &std::path::Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn a_create_that_lands_but_times_out_leaves_no_temp_file() {
        // #72 item 4: over NFS the server can create the file while the client
        // sees ETIMEDOUT, so no NamedTempFile exists to clean it up.
        let nas = tempfile::tempdir().unwrap();
        let err = stage_temp_file_in(nas.path(), |path| {
            std::fs::write(path, b"").unwrap();
            Err(std::io::Error::from(std::io::ErrorKind::TimedOut))
        })
        .unwrap_err();

        assert_eq!(err.kind(), std::io::ErrorKind::TimedOut);
        assert!(
            dir_entries(nas.path()).is_empty(),
            "temp file left behind: {:?}",
            dir_entries(nas.path())
        );
    }

    #[test]
    fn a_name_that_already_exists_is_left_alone_and_another_is_tried() {
        let nas = tempfile::tempdir().unwrap();
        let mut taken: Option<std::path::PathBuf> = None;
        let staged = stage_temp_file_in(nas.path(), |path| {
            if taken.is_none() {
                // Someone else's file at the first name tempfile picks.
                std::fs::write(path, b"not ours").unwrap();
                taken = Some(path.to_path_buf());
                return Err(std::io::Error::from(std::io::ErrorKind::AlreadyExists));
            }
            open_staged_exclusive(path)
        })
        .unwrap();

        let taken = taken.unwrap();
        assert_eq!(std::fs::read(&taken).unwrap(), b"not ours");
        assert_ne!(staged.path(), taken.as_path());
        assert!(staged.path().exists());
    }

    #[test]
    fn a_staged_temp_file_is_private_and_named_for_the_sweep() {
        use std::os::unix::fs::PermissionsExt;

        let nas = tempfile::tempdir().unwrap();
        let staged = stage_temp_file_in(nas.path(), open_staged_exclusive).unwrap();

        assert_eq!(staged.path().parent().unwrap(), nas.path());
        let name = staged
            .path()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        assert!(name.starts_with(".tagupdate-"), "unexpected name {name}");
        let mode = std::fs::metadata(staged.path())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[test]
    fn publish_replaces_content_and_changes_inode() {
        use std::os::unix::fs::MetadataExt;

        let nas = tempfile::tempdir().unwrap();
        let original = nas.path().join("episode.mp3");
        std::fs::write(&original, b"old episode bytes").unwrap();
        let old_inode = std::fs::metadata(&original).unwrap().ino();

        let src = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(src.path(), b"retagged episode bytes").unwrap();

        publish_file_atomically(&src.path().to_string_lossy(), &original.to_string_lossy())
            .unwrap();

        assert_eq!(std::fs::read(&original).unwrap(), b"retagged episode bytes");
        assert_ne!(
            std::fs::metadata(&original).unwrap().ino(),
            old_inode,
            "published in place instead of renaming a new file over the original"
        );
    }

    #[test]
    fn publish_preserves_the_original_file_mode() {
        use std::os::unix::fs::PermissionsExt;

        let nas = tempfile::tempdir().unwrap();
        let original = nas.path().join("episode.mp3");
        std::fs::write(&original, b"old episode bytes").unwrap();
        std::fs::set_permissions(&original, std::fs::Permissions::from_mode(0o644)).unwrap();

        let src = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(src.path(), b"retagged episode bytes").unwrap();

        publish_file_atomically(&src.path().to_string_lossy(), &original.to_string_lossy())
            .unwrap();

        // tempfile stages at 0600. Renaming that over the episode would leave it
        // unreadable to every other user, including Navidrome.
        let mode = std::fs::metadata(&original).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o644, "published file lost the original's mode");
    }

    #[test]
    fn publish_sets_readable_permissions_when_destination_is_new() {
        use std::os::unix::fs::PermissionsExt;

        // move_to_navidrome's first-time publish (issue #62): unlike the
        // renumber path's overwrite, `dst` does not exist yet, so there is no
        // prior mode to carry over. The staged file must not simply keep
        // tempfile's 0600 default, or every newly published episode would be
        // unreadable to every other user, including Navidrome.
        let nas = tempfile::tempdir().unwrap();
        let dst = nas.path().join("episode.mp3");
        assert!(!dst.exists());

        let src = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(src.path(), b"new episode bytes").unwrap();

        publish_file_atomically(&src.path().to_string_lossy(), &dst.to_string_lossy()).unwrap();

        let mode = std::fs::metadata(&dst).unwrap().permissions().mode() & 0o777;
        assert_eq!(
            mode, 0o644,
            "newly published file should default to a world-readable mode"
        );
    }

    #[test]
    fn hash_file_detects_content_differences() {
        let a = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(a.path(), b"content A").unwrap();
        let b = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(b.path(), b"content B").unwrap();

        let hash_a = hash_file(&a.path().to_string_lossy()).unwrap();
        let hash_b = hash_file(&b.path().to_string_lossy()).unwrap();
        assert_ne!(hash_a, hash_b);
    }

    #[test]
    fn hash_file_same_content_same_hash() {
        let a = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(a.path(), b"identical content").unwrap();
        let b = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(b.path(), b"identical content").unwrap();

        let hash_a = hash_file(&a.path().to_string_lossy()).unwrap();
        let hash_b = hash_file(&b.path().to_string_lossy()).unwrap();
        assert_eq!(hash_a, hash_b);
    }

    use crate::podcast_worker_processing::test_audio;
    use std::os::unix::fs::MetadataExt;

    fn inode(p: &std::path::Path) -> u64 {
        std::fs::metadata(p).unwrap().ino()
    }

    /// #50: an ID3v1-only MP3 gets an ID3v2 tag holding the number, so the next
    /// pass finds it right instead of rewriting the file every cycle.
    #[test]
    fn renumbering_an_id3v1_only_mp3_sticks() {
        let dir = tempfile::tempdir().unwrap();
        let p = test_audio::id3v1_only_mp3(dir.path());
        let path = p.to_str().unwrap();
        assert!(update_track_number(path, "5/10").unwrap());
        assert!(!update_track_number(path, "5/10").unwrap());
        assert_eq!(
            current_track_number(path, "mp3").unwrap().as_deref(),
            Some("5/10")
        );
        assert!(test_audio::tag_types(&p).contains(&lofty::tag::TagType::Id3v2));
    }

    fn log_with(paths: &[&str]) -> FailureLog {
        let mut log = FailureLog::default();
        for p in paths {
            log.should_warn(p, "parse");
        }
        log
    }

    /// #48: a pass in which a feed's episode query failed forgets nothing, since the
    /// failed feed's files were not tried.
    #[test]
    fn a_failed_pass_forgets_nothing() {
        let mut log = log_with(&["a", "b"]);
        end_pass(&mut log, &["a".to_string()].into(), true);
        assert!(!log.should_warn("b", "parse"));
    }

    #[test]
    fn a_good_pass_after_a_failed_one_forgets() {
        let mut log = log_with(&["a", "b"]);
        end_pass(&mut log, &["a".to_string()].into(), false);
        assert!(log.should_warn("b", "parse"));
    }

    /// Every `?` in `src` that is not the end of a `.context("<fixed text>")?`, plus
    /// any `with_context` (#48).
    fn unfixed_outer_messages(src: &str) -> Vec<String> {
        let mut found = Vec::new();
        if src.contains("with_context") {
            found.push("with_context".to_string());
        }
        for (i, _) in src.match_indices(")?") {
            let before = &src[..i + 1];
            let fixed = before.rfind(".context(\"").is_some_and(|c| {
                let arg = &before[c + ".context(".len()..];
                arg.len() >= 3
                    && arg.starts_with('"')
                    && arg.ends_with("\")")
                    && !arg[1..arg.len() - 2].contains(['"', '{'])
            });
            if !fixed {
                let line_start = before.rfind('\n').map_or(0, |n| n + 1);
                found.push(src[line_start..i + 2].trim().to_string());
            }
        }
        found
    }

    /// #48: warn-once keys on the outermost message, so every error leaving
    /// `update_track_number_with` carries fixed text of its own.
    #[test]
    fn update_track_number_with_keeps_its_outer_messages_fixed() {
        assert_eq!(unfixed_outer_messages("foo()?;").len(), 1);
        assert_eq!(
            unfixed_outer_messages(".with_context(|| format!(\"{x}\"))?;").len(),
            2
        );
        assert!(unfixed_outer_messages("foo().context(\"fixed\")?;").is_empty());
        let src = include_str!("podcast_worker_renumbering.rs");
        let start = src.find("\nfn update_track_number_with(").unwrap();
        let body = &src[start..start + src[start..].find("\n}\n").unwrap()];
        let found = unfixed_outer_messages(body);
        assert!(found.is_empty(), "{found:#?}");
    }

    /// #50 review: formats that store the track number and total as numbers (M4A,
    /// FLAC) keep "5/10", and a correct one is only read.
    #[test]
    fn a_non_mp3_number_sticks_and_is_not_rewritten() {
        for make in [test_audio::silent_m4a, test_audio::silent_flac] {
            let dir = tempfile::tempdir().unwrap();
            let p = make(dir.path());
            let path = p.to_str().unwrap();
            let ext = p.extension().unwrap().to_str().unwrap().to_string();
            assert!(update_track_number(path, "5/10").unwrap(), "{ext}");
            assert_eq!(
                current_track_number(path, &ext).unwrap().as_deref(),
                Some("5/10"),
                "{ext}"
            );
            let ino = inode(&p);
            assert!(!update_track_number(path, "5/10").unwrap(), "{ext}");
            assert_eq!(inode(&p), ino, "{ext}");
        }
    }

    /// #50: a write that does not read back is an error, and the file is untouched.
    #[test]
    fn a_track_number_that_does_not_read_back_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let p = test_audio::id3v1_only_mp3(dir.path());
        let (ino, len) = (inode(&p), std::fs::metadata(&p).unwrap().len());
        let err =
            update_track_number_with(p.to_str().unwrap(), "5/10", |_, _, _| Ok(())).unwrap_err();
        assert!(format!("{err:#}").contains("did not read back"), "{err:#}");
        assert_eq!(inode(&p), ino);
        assert_eq!(std::fs::metadata(&p).unwrap().len(), len);
    }

    /// #50: a change is made on a local copy and published, never in place, whatever
    /// the path looks like (the old rule went by a mount folder's name in the path).
    #[test]
    fn a_changed_number_is_published_as_a_new_file() {
        let dir = tempfile::tempdir().unwrap();
        let p = test_audio::id3v1_only_mp3(dir.path());
        let before = inode(&p);
        assert!(update_track_number(p.to_str().unwrap(), "2/3").unwrap());
        assert_ne!(inode(&p), before);
    }

    /// #50: a file whose number is right is only read.
    #[test]
    fn a_correct_number_is_not_rewritten() {
        let dir = tempfile::tempdir().unwrap();
        let p = test_audio::id3v1_only_mp3(dir.path());
        let path = p.to_str().unwrap();
        update_track_number(path, "1/2").unwrap();
        let (ino, mtime) = (
            inode(&p),
            std::fs::metadata(&p).unwrap().modified().unwrap(),
        );
        assert!(!update_track_number(path, "1/2").unwrap());
        assert_eq!(inode(&p), ino);
        assert_eq!(std::fs::metadata(&p).unwrap().modified().unwrap(), mtime);
    }

    /// #50: an MP3 that already has ID3v2 (and ID3v1) keeps one tag of each.
    #[test]
    fn an_mp3_with_id3v2_keeps_one_tag_of_each() {
        let dir = tempfile::tempdir().unwrap();
        let p = test_audio::id3v1_only_mp3(dir.path());
        let path = p.to_str().unwrap();
        crate::podcast_worker_processing::embed_tags(path, Some("Title"), None, None, None)
            .unwrap();
        update_track_number(path, "1/2").unwrap();
        let mut types = test_audio::tag_types(&p);
        types.sort_by_key(|t| format!("{t:?}"));
        assert_eq!(
            types,
            vec![lofty::tag::TagType::Id3v1, lofty::tag::TagType::Id3v2]
        );
        assert_eq!(
            current_track_number(path, "mp3").unwrap().as_deref(),
            Some("1/2")
        );
    }
}
