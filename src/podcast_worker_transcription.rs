#![allow(dead_code)] // Worker-only module — used by interlude-worker binary only, not interlude binary
use anyhow::Result;
use sqlx::PgPool;
use std::path::Path;
use tokio::io::AsyncWriteExt;
use tracing::{info, warn};

use crate::common::config::Config;
use crate::podcast_download_models::PodcastEpisode;

/// Transcribe completed episodes that have transcription enabled, writing .lrc sidecar files.
/// Returns the number of episodes successfully transcribed. The caller is responsible
/// for triggering a Navidrome scan if the count is nonzero.
pub async fn transcribe_episodes(pool: &PgPool, config: &Config) -> Result<usize> {
    // Find completed episodes on transcription-enabled feeds with no transcript yet
    let episodes: Vec<PodcastEpisode> = sqlx::query_as(
        r#"
        SELECT pe.*
        FROM podcast_episodes pe
        JOIN podcast_feeds pf ON pe.feed_id = pf.id
        WHERE pe.status = 'completed'
          AND pf.transcription_enabled = true
          AND (pe.transcript_status IS NULL OR pe.transcript_status = 'failed')
          AND pe.final_path IS NOT NULL
        ORDER BY pe.published_at DESC
        "#,
    )
    .fetch_all(pool)
    .await?;

    if episodes.is_empty() {
        return Ok(0);
    }

    info!("transcribing {} episodes", episodes.len());
    let mut transcribed_count = 0usize;

    for episode in &episodes {
        let final_path = match &episode.final_path {
            Some(p) => p,
            None => continue,
        };

        let title = episode.title.as_deref().unwrap_or("untitled");

        match call_transcribe(config, final_path).await {
            Ok(lrc) => {
                let lrc_path = lrc_path_for(final_path);
                match tokio::fs::write(&lrc_path, &lrc).await {
                    Ok(_) => {
                        info!("wrote transcript: {}", lrc_path.display());
                        sqlx::query(
                            "UPDATE podcast_episodes SET transcript_status = 'completed', transcript_error = NULL WHERE id = $1"
                        )
                        .bind(episode.id)
                        .execute(pool)
                        .await?;
                        transcribed_count += 1;
                    }
                    Err(e) => {
                        warn!("failed to write .lrc for '{}': {}", title, e);
                        sqlx::query(
                            "UPDATE podcast_episodes SET transcript_status = 'failed', transcript_error = $1 WHERE id = $2"
                        )
                        .bind(format!("lrc write failed: {}", e))
                        .bind(episode.id)
                        .execute(pool)
                        .await?;
                    }
                }
            }
            Err(e) => {
                warn!("transcription failed for '{}': {:#}", title, e);
                sqlx::query(
                    "UPDATE podcast_episodes SET transcript_status = 'failed', transcript_error = $1 WHERE id = $2"
                )
                .bind(e.to_string())
                .bind(episode.id)
                .execute(pool)
                .await?;
            }
        }
    }

    Ok(transcribed_count)
}

/// Derive the .lrc sidecar path from an audio file path.
/// "/podcasts/Pub/Feed/20250101 - Title.mp3" -> "/podcasts/Pub/Feed/20250101 - Title.lrc"
fn lrc_path_for(audio_path: &str) -> std::path::PathBuf {
    Path::new(audio_path).with_extension("lrc")
}

/// Copy an episode's audio to a local temp file, keeping its extension.
///
/// macOS 26.5.1+: launchd processes running non-linker-signed binaries (e.g. Python)
/// cannot open NFS files with O_RDONLY; the open() blocks instead of failing. The Rust
/// worker (linker-signed) can read NFS, so it stages every episode locally and hands the
/// Python transcriber only the local path. This used to be done only for paths containing
/// a mount folder's name, which silently stopped matching when the media moved to a different
/// mount, so it is now unconditional: the copy is a few MB, the hang it prevents is an hour.
/// The file is deleted when the returned handle is dropped.
async fn stage_local_copy(audio_path: &str) -> Result<tempfile::NamedTempFile> {
    let ext = Path::new(audio_path)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("mp3");
    let nt = tempfile::Builder::new()
        .suffix(&format!(".{}", ext))
        .tempfile()
        .map_err(|e| anyhow::anyhow!("failed to create temp file: {}", e))?;
    // Use File::open + io::copy (plain read syscalls) instead of fs::copy (fcopyfile).
    // macOS 26.5.1 blocks fcopyfile on NFS from launchd, but plain open()+read() works.
    let mut src = tokio::fs::File::open(audio_path)
        .await
        .map_err(|e| anyhow::anyhow!("failed to open episode audio: {}", e))?;
    let mut dst = tokio::fs::File::create(nt.path())
        .await
        .map_err(|e| anyhow::anyhow!("failed to create temp file for copy: {}", e))?;
    tokio::io::copy(&mut src, &mut dst)
        .await
        .map_err(|e| anyhow::anyhow!("failed to copy episode audio to temp: {}", e))?;
    dst.flush().await?;
    Ok(nt)
}

/// Call the transcriber /v1/transcribe endpoint and return the LRC string.
async fn call_transcribe(config: &Config, audio_path: &str) -> Result<String> {
    let staged = stage_local_copy(audio_path).await?; // deleted on drop at function exit
    let path_to_use = staged.path().to_string_lossy();

    let url = format!(
        "{}/v1/transcribe",
        config.transcriber_base_url.as_str().trim_end_matches('/')
    );

    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(3600)) // transcription can take minutes
        .build()?;

    let body = serde_json::json!({ "audio_path": path_to_use });

    let resp = client
        .post(&url)
        .json(&body)
        .send()
        .await
        .map_err(|e| anyhow::anyhow!("failed to call transcriber /v1/transcribe: {}", e))?;

    if !resp.status().is_success() {
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        return Err(anyhow::anyhow!("transcriber returned {}: {}", status, text));
    }

    let json: serde_json::Value = resp
        .json()
        .await
        .map_err(|e| anyhow::anyhow!("failed to parse transcriber response: {}", e))?;

    json.get("lrc")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .ok_or_else(|| anyhow::anyhow!("transcriber response missing 'lrc' field"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_lrc_path_mp3() {
        let result = lrc_path_for("/podcasts/Pub/Feed/20250101 - Title.mp3");
        assert_eq!(
            result,
            std::path::PathBuf::from("/podcasts/Pub/Feed/20250101 - Title.lrc")
        );
    }

    #[test]
    fn test_lrc_path_m4a() {
        let result = lrc_path_for("/podcasts/Pub/Feed/20250101 - Title.m4a");
        assert_eq!(
            result,
            std::path::PathBuf::from("/podcasts/Pub/Feed/20250101 - Title.lrc")
        );
    }

    #[test]
    fn test_lrc_path_no_extension() {
        let result = lrc_path_for("/podcasts/episode");
        assert_eq!(result, std::path::PathBuf::from("/podcasts/episode.lrc"));
    }

    // Regression: the copy used to happen only for paths under one mount folder's name,
    // so after the media moved to a different mount the transcriber was handed an
    // NFS path it could not open and hung. Every path must be staged, whatever its name.
    #[tokio::test]
    async fn test_stage_local_copy_copies_any_path() {
        let dir = tempfile::tempdir().unwrap();
        let src_dir = dir.path().join("nas/media/Podcasts/Feed");
        std::fs::create_dir_all(&src_dir).unwrap();
        let src = src_dir.join("20261028 - Episode.m4a");
        std::fs::write(&src, b"audio bytes").unwrap();

        let staged = stage_local_copy(src.to_str().unwrap()).await.unwrap();

        assert_ne!(staged.path(), src.as_path());
        assert_eq!(
            staged.path().extension().and_then(|e| e.to_str()),
            Some("m4a")
        );
        assert_eq!(std::fs::read(staged.path()).unwrap(), b"audio bytes");
    }

    #[tokio::test]
    async fn test_stage_local_copy_missing_source() {
        let err = stage_local_copy("/nonexistent/episode.mp3")
            .await
            .unwrap_err();
        assert!(err.to_string().contains("failed to open episode audio"));
    }
}
