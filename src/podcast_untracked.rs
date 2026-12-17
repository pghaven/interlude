//! Read-only report of files under `PODCAST_MEDIA_DIR` that no
//! `podcast_episodes.final_path` references (#72 item 2). It never deletes:
//! what to remove is a separate decision made after reading the report.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use sqlx::PgPool;

use crate::podcast_worker_housekeeping::{is_safe_sweep_root, walk_files};

const TAGUPDATE_PREFIX: &str = ".tagupdate-";
const NFS_PREFIX: &str = ".nfs";
const AUDIO_EXTENSIONS: &[&str] = &["mp3", "m4a", "mp4", "aac", "ogg", "opus", "flac", "wav"];

/// Untracked files in one folder.
#[derive(Debug, Default, PartialEq)]
pub struct FolderReport {
    pub dir: PathBuf,
    /// Whether any row's `final_path` lives in this folder. A folder with
    /// none is most likely a feed that is no longer subscribed.
    pub has_tracked: bool,
    pub audio: Vec<PathBuf>,
    /// `.lrc` files whose audio no row references.
    pub orphan_lrc: Vec<PathBuf>,
    pub other: Vec<PathBuf>,
}

#[derive(Debug, Default, PartialEq)]
pub struct UntrackedReport {
    /// Only folders with at least one untracked file, sorted by path.
    pub folders: Vec<FolderReport>,
    /// Rows whose `final_path` is not under the media folder. Non-zero means
    /// the stored paths and the folder disagree, so the list can't be trusted.
    pub outside_media_dir: usize,
}

/// Every stored `final_path`, whatever the row's status: a row being
/// reprocessed or one that failed after publishing still owns its file.
pub async fn tracked_final_paths(pool: &PgPool) -> Result<Vec<String>> {
    let paths =
        sqlx::query_scalar("SELECT final_path FROM podcast_episodes WHERE final_path IS NOT NULL")
            .fetch_all(pool)
            .await?;
    Ok(paths)
}

/// Walk `media_dir`, compare it with the database and print the report.
/// Reads only; deletes nothing.
pub async fn run(pool: &PgPool, media_dir: &Path) -> Result<()> {
    anyhow::ensure!(
        is_safe_sweep_root(media_dir),
        "refusing to scan {}: too close to the filesystem root (misconfigured PODCAST_MEDIA_DIR?)",
        media_dir.display()
    );
    anyhow::ensure!(
        media_dir.is_dir(),
        "{} is not a folder: is the NAS mounted?",
        media_dir.display()
    );

    let dir = media_dir.to_path_buf();
    let (files, errored_dirs) = tokio::task::spawn_blocking(move || {
        let mut files = Vec::new();
        let mut errored_dirs = HashSet::new();
        walk_files(
            &dir,
            &mut errored_dirs,
            &|e| e.metadata(),
            &mut |path, _| files.push(path.to_path_buf()),
        );
        (files, errored_dirs)
    })
    .await
    .context("media folder walk panicked")?;

    let tracked = tracked_final_paths(pool).await?;
    let report = build_report(media_dir, &files, &tracked)?;
    let mut errored: Vec<PathBuf> = errored_dirs.into_iter().collect();
    errored.sort();
    print!("{}", render(&report, files.len(), tracked.len(), &errored));
    Ok(())
}

/// The printed report: folders first, then the counts and any warnings.
pub fn render(
    report: &UntrackedReport,
    files_seen: usize,
    rows: usize,
    errored_dirs: &[PathBuf],
) -> String {
    let mut out = String::new();
    let (mut audio, mut lrc, mut other) = (0, 0, 0);
    for folder in &report.folders {
        let note = if folder.has_tracked {
            ""
        } else {
            "  (no tracked episode here)"
        };
        out.push_str(&format!("{}{}\n", folder.dir.display(), note));
        for (label, list) in [
            ("audio", &folder.audio),
            ("orphan lrc", &folder.orphan_lrc),
            ("other", &folder.other),
        ] {
            for path in list {
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                out.push_str(&format!("  {label}: {name}\n"));
            }
        }
        out.push('\n');
        audio += folder.audio.len();
        lrc += folder.orphan_lrc.len();
        other += folder.other.len();
    }
    out.push_str(&format!(
        "{files_seen} files seen, {rows} rows with a final_path.\n\
         Untracked: {audio} audio, {lrc} orphan lrc, {other} other, in {} folders.\n",
        report.folders.len()
    ));
    if report.outside_media_dir > 0 {
        out.push_str(&format!(
            "WARNING: {} rows have a final_path outside the media folder, so their files \
             show as untracked above. Do not trust this list until that is explained.\n",
            report.outside_media_dir
        ));
    }
    for dir in errored_dirs {
        out.push_str(&format!(
            "WARNING: {} could not be read in full; its listing may be incomplete.\n",
            dir.display()
        ));
    }
    out
}

/// Compare the files found under `media_dir` with the stored final paths.
/// Refuses an empty listing: an unmounted NAS leaves an empty mount point,
/// which would otherwise produce a confidently empty report.
pub fn build_report(
    media_dir: &Path,
    files: &[PathBuf],
    tracked: &[String],
) -> Result<UntrackedReport> {
    anyhow::ensure!(
        !files.is_empty(),
        "found no files under {}: is the NAS mounted?",
        media_dir.display()
    );

    let tracked_paths: HashSet<&Path> = tracked.iter().map(Path::new).collect();
    let tracked_stems: HashSet<PathBuf> =
        tracked_paths.iter().map(|t| t.with_extension("")).collect();
    let tracked_dirs: HashSet<&Path> = tracked_paths.iter().filter_map(|t| t.parent()).collect();
    let outside_media_dir = tracked_paths
        .iter()
        .filter(|t| !t.starts_with(media_dir))
        .count();

    let mut folders: BTreeMap<PathBuf, FolderReport> = BTreeMap::new();
    for file in files {
        let name = file.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if name.starts_with(TAGUPDATE_PREFIX)
            || name.starts_with(NFS_PREFIX)
            || tracked_paths.contains(file.as_path())
        {
            continue;
        }
        let ext = file
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase)
            .unwrap_or_default();
        if ext == "lrc" && tracked_stems.contains(&file.with_extension("")) {
            continue;
        }

        let dir = file.parent().unwrap_or(media_dir).to_path_buf();
        let folder = folders.entry(dir.clone()).or_insert_with(|| FolderReport {
            has_tracked: tracked_dirs.contains(dir.as_path()),
            dir,
            ..Default::default()
        });
        let list = if ext == "lrc" {
            &mut folder.orphan_lrc
        } else if AUDIO_EXTENSIONS.contains(&ext.as_str()) {
            &mut folder.audio
        } else {
            &mut folder.other
        };
        list.push(file.clone());
    }

    let mut folders: Vec<FolderReport> = folders.into_values().collect();
    for folder in &mut folders {
        folder.audio.sort();
        folder.orphan_lrc.sort();
        folder.other.sort();
    }
    Ok(UntrackedReport {
        folders,
        outside_media_dir,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const MEDIA: &str = "/nas/Podcasts";

    fn p(rel: &str) -> PathBuf {
        Path::new(MEDIA).join(rel)
    }

    fn s(rel: &str) -> String {
        p(rel).to_str().unwrap().to_string()
    }

    fn report(files: &[&str], tracked: &[&str]) -> UntrackedReport {
        let files: Vec<PathBuf> = files.iter().map(|f| p(f)).collect();
        let tracked: Vec<String> = tracked.iter().map(|t| s(t)).collect();
        build_report(Path::new(MEDIA), &files, &tracked).unwrap()
    }

    #[test]
    fn a_tracked_file_is_not_listed() {
        let r = report(&["Pub/Show/a.mp3", "Pub/Show/b.mp3"], &["Pub/Show/a.mp3"]);

        assert_eq!(
            r.folders,
            vec![FolderReport {
                dir: p("Pub/Show"),
                has_tracked: true,
                audio: vec![p("Pub/Show/b.mp3")],
                ..Default::default()
            }]
        );
    }

    #[test]
    fn a_folder_with_only_tracked_files_is_left_out() {
        let r = report(&["Pub/Show/a.mp3", "Pub/Show/a.lrc"], &["Pub/Show/a.mp3"]);

        assert_eq!(r.folders, vec![]);
    }

    #[test]
    fn an_lrc_without_a_tracked_audio_is_an_orphan() {
        let r = report(
            &["Pub/Show/a.mp3", "Pub/Show/a.lrc", "Pub/Show/gone.lrc"],
            &["Pub/Show/a.mp3"],
        );

        assert_eq!(r.folders.len(), 1);
        assert_eq!(r.folders[0].orphan_lrc, vec![p("Pub/Show/gone.lrc")]);
        assert_eq!(r.folders[0].audio, Vec::<PathBuf>::new());
    }

    #[test]
    fn non_audio_files_are_listed_apart() {
        let r = report(&["Pub/Show/cover.jpg", "Pub/Show/b.M4A"], &[]);

        assert_eq!(r.folders[0].audio, vec![p("Pub/Show/b.M4A")]);
        assert_eq!(r.folders[0].other, vec![p("Pub/Show/cover.jpg")]);
    }

    #[test]
    fn a_folder_with_no_tracked_episode_says_so() {
        let r = report(
            &["Old/Gone/x.mp3", "Pub/Show/a.mp3", "Pub/Show/b.mp3"],
            &["Pub/Show/a.mp3"],
        );

        let flags: Vec<(PathBuf, bool)> = r
            .folders
            .iter()
            .map(|f| (f.dir.clone(), f.has_tracked))
            .collect();
        assert_eq!(flags, vec![(p("Old/Gone"), false), (p("Pub/Show"), true)]);
    }

    #[test]
    fn housekeeping_debris_is_skipped() {
        let r = report(
            &[
                "Pub/Show/.tagupdate-abc",
                "Pub/Show/.nfs0001",
                "Pub/Show/a.mp3",
            ],
            &["Pub/Show/a.mp3"],
        );

        assert_eq!(r.folders, vec![]);
    }

    #[test]
    fn rows_outside_the_media_folder_are_counted() {
        let files = vec![p("Pub/Show/a.mp3")];
        let tracked = vec![
            s("Pub/Show/a.mp3"),
            "/mnt/media/Podcasts/Pub/Show/b.mp3".to_string(),
            // A sibling folder sharing the prefix as text is still outside.
            "/nas/Podcasts-old/Pub/Show/c.mp3".to_string(),
        ];

        let r = build_report(Path::new(MEDIA), &files, &tracked).unwrap();

        assert_eq!(r.outside_media_dir, 2);
    }

    #[test]
    fn the_printout_lists_files_and_totals() {
        let r = report(
            &["Old/Gone/x.mp3", "Pub/Show/a.mp3", "Pub/Show/b.lrc"],
            &["Pub/Show/a.mp3"],
        );

        let out = render(&r, 3, 1, &[]);

        assert_eq!(
            out,
            "/nas/Podcasts/Old/Gone  (no tracked episode here)\n  audio: x.mp3\n\n\
             /nas/Podcasts/Pub/Show\n  orphan lrc: b.lrc\n\n\
             3 files seen, 1 rows with a final_path.\n\
             Untracked: 1 audio, 1 orphan lrc, 0 other, in 2 folders.\n"
        );
    }

    #[test]
    fn the_printout_warns_when_the_list_cannot_be_trusted() {
        let r = UntrackedReport {
            folders: vec![],
            outside_media_dir: 4,
        };

        let out = render(&r, 1, 5, &[p("Pub/Flaky")]);

        assert!(
            out.contains("WARNING: 4 rows have a final_path outside"),
            "{out}"
        );
        assert!(
            out.contains("WARNING: /nas/Podcasts/Pub/Flaky could not be read in full"),
            "{out}"
        );
    }

    #[test]
    fn an_empty_listing_is_refused() {
        let err = build_report(Path::new(MEDIA), &[], &[s("Pub/Show/a.mp3")]).unwrap_err();

        assert!(err.to_string().contains("found no files"), "{err}");
    }
}
