#![allow(dead_code)] // Worker-only module — used by interlude-worker binary only, not interlude binary
use anyhow::{Context, Result};
use lofty::config::WriteOptions;
use lofty::picture::{MimeType, Picture, PictureType};
use lofty::prelude::*;
use lofty::probe::Probe;
use lofty::tag::ItemKey;
use sqlx::PgPool;
use tracing::{info, warn};

use crate::common::config::Config;
use crate::podcast_download_models::PodcastEpisode;
use sha2::Digest as _;

/// Process all staged episodes: embed artwork, then mark as 'processed'.
pub async fn process_staged_episodes(pool: &PgPool, config: &Config) -> Result<()> {
    let staged: Vec<PodcastEpisode> =
        sqlx::query_as("SELECT * FROM podcast_episodes WHERE status = 'staged' ORDER BY id")
            .fetch_all(pool)
            .await
            .context("failed to query staged episodes")?;

    if staged.is_empty() {
        info!("no staged episodes to process");
        return Ok(());
    }

    info!("processing artwork for {} staged episodes", staged.len());

    for episode in staged {
        let processing_ok = match process_single_episode(pool, &episode, config).await {
            Ok(_) => true,
            Err(e) => {
                warn!(
                    "artwork processing failed for episode {} (id={}), marking processed anyway: {:#}",
                    episode.title.as_deref().unwrap_or("untitled"),
                    episode.id,
                    e
                );
                false
            }
        };

        // Store processing hash if processing succeeded (best-effort)
        if processing_ok {
            if let Ok(feed_audio) = fetch_feed_for_audio(pool, episode.feed_id).await {
                let hash = compute_processing_hash(
                    feed_audio.playback_speed,
                    feed_audio.silence_removal_enabled,
                    feed_audio.sponsorblock_enabled,
                    &feed_audio.sponsorblock_categories,
                );
                if let Err(e) = sqlx::query(
                    "UPDATE podcast_episodes SET processing_settings_hash = $1, updated_at = NOW() WHERE id = $2",
                )
                .bind(&hash)
                .bind(episode.id)
                .execute(pool)
                .await
                {
                    warn!(episode_id = episode.id, error = %e, "Failed to store processing hash");
                }
            }
        }

        // Always advance to 'processed' so the move step can proceed
        sqlx::query(
            "UPDATE podcast_episodes SET status = 'processed', updated_at = NOW() WHERE id = $1",
        )
        .bind(episode.id)
        .execute(pool)
        .await
        .context("failed to mark episode as processed")?;
    }

    Ok(())
}

/// Attempt to embed metadata (title, artist, album, artwork) into a single episode's audio file.
/// On any failure, logs a warning and returns Err — caller handles gracefully.
pub async fn process_single_episode(
    pool: &PgPool,
    episode: &PodcastEpisode,
    config: &Config,
) -> Result<()> {
    let staging_path = match &episode.staging_path {
        Some(p) => p.clone(),
        None => {
            warn!(
                "episode {} has no staging_path, skipping metadata",
                episode.id
            );
            return Ok(());
        }
    };

    // Preserve original before any FFmpeg processing (opt-in via PODCAST_ORIGINALS_DIR).
    // Non-blocking: failure is logged as a warning; episode proceeds without original_path.
    if let Some(originals_dir) = &config.podcast_config.originals_dir {
        if episode.original_path.is_none() {
            let feed_dir = originals_dir.join(episode.feed_id.to_string());
            let ext = std::path::Path::new(&staging_path)
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("mp3");
            let orig_path = feed_dir.join(format!("{}.{}", episode.id, ext));
            match tokio::fs::create_dir_all(&feed_dir).await {
                Ok(_) => {
                    match tokio::fs::copy(&staging_path, &orig_path).await {
                        Ok(_) => {
                            if let Err(e) = sqlx::query(
                                "UPDATE podcast_episodes SET original_path = $1, updated_at = NOW() WHERE id = $2",
                            )
                            .bind(orig_path.to_string_lossy().as_ref())
                            .bind(episode.id)
                            .execute(pool)
                            .await
                            {
                                warn!(episode_id = episode.id, error = %e, "Failed to store original_path in DB");
                            } else {
                                tracing::info!(
                                    episode_id = episode.id,
                                    path = %orig_path.display(),
                                    "Preserved original"
                                );
                            }
                        }
                        Err(e) => warn!(
                            episode_id = episode.id,
                            error = %e,
                            "Failed to copy original — reprocessing unavailable for this episode"
                        ),
                    }
                }
                Err(e) => warn!(
                    episode_id = episode.id,
                    error = %e,
                    "Failed to create originals dir — reprocessing unavailable for this episode"
                ),
            }
        }
    }

    // Step 1: Audio processing (must run before tag writing — re-encoding overwrites tags)
    let feed_audio = fetch_feed_for_audio(pool, episode.feed_id).await?;
    if feed_audio.playback_speed.is_some() || feed_audio.silence_removal_enabled {
        match crate::podcast_worker_audio::process_audio(
            &staging_path,
            feed_audio.playback_speed,
            feed_audio.silence_removal_enabled,
        )
        .await
        {
            Ok(()) => {
                tracing::info!(
                    episode_id = episode.id,
                    speed = ?feed_audio.playback_speed,
                    silence_removal = feed_audio.silence_removal_enabled,
                    "Audio processing complete"
                );
            }
            Err(e) => {
                // Non-blocking: log warning but continue with original file
                tracing::warn!(
                    episode_id = episode.id,
                    error = %e,
                    "Audio processing failed, continuing with original file"
                );
            }
        }
    }

    // Step 1b: SponsorBlock segment removal (runs after speed/silence, before tags)
    if feed_audio.sponsorblock_enabled {
        match apply_sponsorblock_cuts_for_episode(pool, &staging_path, episode.id).await {
            Ok(()) => {}
            Err(e) => {
                tracing::warn!(
                    episode_id = episode.id,
                    error = %e,
                    "SponsorBlock cuts failed, continuing with original file"
                );
            }
        }
    }

    // Step 2+3: Artwork and metadata tags
    embed_metadata(pool, config, episode, &staging_path).await?;

    Ok(())
}

/// Embed artwork and metadata tags into an audio file at `staging_path`.
/// Called by both fresh processing and reprocessing paths.
/// Non-blocking on failure — caller logs and continues.
pub async fn embed_metadata(
    pool: &PgPool,
    config: &Config,
    episode: &PodcastEpisode,
    staging_path: &str,
) -> Result<()> {
    let feed_info = fetch_feed_info(pool, episode.feed_id).await?;
    let artwork = resolve_artwork(pool, config, episode).await?;
    embed_tags(
        staging_path,
        episode.title.as_deref(),
        feed_info.publisher.as_deref(),
        feed_info.title.as_deref(),
        artwork.as_ref().map(|(b, ct)| (b.as_ref(), ct.as_str())),
    )?;
    info!(
        "embedded metadata into episode {} (id={})",
        episode.title.as_deref().unwrap_or("untitled"),
        episode.id
    );
    Ok(())
}

#[derive(sqlx::FromRow)]
struct FeedAudioSettings {
    playback_speed: Option<f32>,
    silence_removal_enabled: bool,
    sponsorblock_enabled: bool,
    sponsorblock_categories: Vec<String>,
}

async fn fetch_feed_for_audio(pool: &PgPool, feed_id: i32) -> Result<FeedAudioSettings> {
    sqlx::query_as(
        "SELECT playback_speed, silence_removal_enabled, sponsorblock_enabled, sponsorblock_categories FROM podcast_feeds WHERE id = $1",
    )
    .bind(feed_id)
    .fetch_one(pool)
    .await
    .context("Failed to fetch feed audio settings")
}

/// Apply SponsorBlock cuts for a single episode using its cached segments from the DB.
/// Non-blocking: returns Ok(()) if no segments or if sponsorblock_status is not 'found'.
pub async fn apply_sponsorblock_cuts_for_episode(
    pool: &PgPool,
    staging_path: &str,
    episode_id: i32,
) -> anyhow::Result<()> {
    #[derive(sqlx::FromRow)]
    struct SbRow {
        sponsorblock_segments: Option<serde_json::Value>,
    }

    let row: SbRow =
        sqlx::query_as("SELECT sponsorblock_segments FROM podcast_episodes WHERE id = $1")
            .bind(episode_id)
            .fetch_one(pool)
            .await
            .context("Failed to fetch SponsorBlock segments")?;

    let segments_json = match row.sponsorblock_segments {
        Some(v) => v,
        None => return Ok(()),
    };

    let segs: Vec<crate::podcast_worker_sponsorblock::Segment> =
        serde_json::from_value(segments_json)
            .context("Failed to parse SponsorBlock segments JSON")?;

    if segs.is_empty() {
        return Ok(());
    }

    let cuts: Vec<(f64, f64)> = segs.iter().map(|s| (s.start(), s.end())).collect();

    tracing::info!(
        episode_id,
        cuts = cuts.len(),
        "Applying {} SponsorBlock cut(s)",
        cuts.len()
    );

    crate::podcast_worker_audio::apply_sponsorblock_cuts(staging_path, &cuts).await
}

/// Fetch title and publisher for a feed (used for album/artist tags).
async fn fetch_feed_info(pool: &PgPool, feed_id: i32) -> Result<FeedInfo> {
    sqlx::query_as("SELECT title, publisher FROM podcast_feeds WHERE id = $1")
        .bind(feed_id)
        .fetch_one(pool)
        .await
        .context("failed to fetch feed info")
}

#[derive(sqlx::FromRow)]
struct FeedInfo {
    title: Option<String>,
    publisher: Option<String>,
}

/// Resolve artwork bytes using the fallback chain:
/// 1. Episode's own artwork_url
/// 2. Cached artwork_data in podcast_feeds
/// 3. Feed's artwork_url (download + cache)
/// 4. None (no artwork available)
async fn resolve_artwork(
    pool: &PgPool,
    config: &Config,
    episode: &PodcastEpisode,
) -> Result<Option<(bytes::Bytes, String)>> {
    // 1. Episode-level artwork URL
    if let Some(url) = &episode.artwork_url {
        match download_bytes(config, url).await {
            Ok((bytes, ct)) => return Ok(Some((bytes, ct))),
            Err(e) => {
                warn!("failed to download episode artwork from {}: {:#}", url, e);
                // Fall through to feed-level
            }
        }
    }

    // Fetch feed artwork info
    #[derive(sqlx::FromRow)]
    struct FeedArtwork {
        artwork_url: Option<String>,
        artwork_data: Option<Vec<u8>>,
        artwork_content_type: Option<String>,
    }

    let feed: FeedArtwork = sqlx::query_as(
        "SELECT artwork_url, artwork_data, artwork_content_type FROM podcast_feeds WHERE id = $1",
    )
    .bind(episode.feed_id)
    .fetch_one(pool)
    .await
    .context("failed to fetch feed artwork")?;

    // 2. Cached feed artwork
    if let (Some(data), Some(ct)) = (feed.artwork_data, &feed.artwork_content_type) {
        return Ok(Some((bytes::Bytes::from(data), ct.clone())));
    }

    // 3. Feed artwork URL — download and cache
    if let Some(url) = &feed.artwork_url {
        match download_bytes(config, url).await {
            Ok((bytes, ct)) => {
                // Cache in database
                let _ = sqlx::query(
                    "UPDATE podcast_feeds SET artwork_data = $1, artwork_content_type = $2 WHERE id = $3",
                )
                .bind(bytes.as_ref())
                .bind(&ct)
                .bind(episode.feed_id)
                .execute(pool)
                .await;

                return Ok(Some((bytes, ct)));
            }
            Err(e) => {
                warn!("failed to download feed artwork from {}: {:#}", url, e);
            }
        }
    }

    // 4. No artwork available
    Ok(None)
}

/// Download a URL, returning (bytes, content_type).
/// Content-type defaults to "image/jpeg" if not provided by the server.
async fn download_bytes(config: &Config, url: &str) -> Result<(bytes::Bytes, String)> {
    // Never from the home network (#33); a refusal falls back like any failure.
    // A slow or huge artwork file must not stall processing (#42).
    let client = crate::common::safe_fetch::SafeClient::new(config, |b| {
        b.timeout(std::time::Duration::from_secs(
            config.podcast_config.feed_fetch_timeout_seconds,
        ))
    })?;
    let resp = client
        .get(url)?
        .send()
        .await
        .context("artwork HTTP request failed")?
        // An error page is not artwork; the next source is tried (#42).
        .error_for_status()
        .context("artwork server answered an error")?;

    let content_type = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("image/jpeg")
        .split(';') // strip charset or other params
        .next()
        .unwrap_or("image/jpeg")
        .trim()
        .to_string();

    let bytes = read_capped(resp, ARTWORK_MAX_BYTES).await?;
    Ok((bytes, content_type))
}

/// The file type's main tag (ID3v2 for MP3), inserted empty when the file has none.
/// Never another tag: an MP3 whose only tag is ID3v1 would get its title cut to 30
/// characters, its track number dropped and no cover (#50). An existing ID3v1 tag is
/// left as it is; readers prefer ID3v2.
pub(crate) fn primary_tag_created_if_missing(
    tagged_file: &mut lofty::file::TaggedFile,
) -> &mut lofty::tag::Tag {
    let tag_type = tagged_file.primary_tag_type();
    if tagged_file.primary_tag().is_none() {
        tagged_file.insert_tag(lofty::tag::Tag::new(tag_type));
    }
    tagged_file
        .primary_tag_mut()
        .expect("the primary tag was just inserted")
}

/// Embed metadata tags (title, artist, album, artwork) into an audio file using lofty.
/// Supports MP3 (ID3v2), M4A (mp4 atoms), OGG (Vorbis comments). They go into the
/// file type's main tag, created when missing (#50). Only fields with Some(_) values
/// are written; other existing tags are preserved, and a new cover replaces the old.
pub(crate) fn embed_tags(
    file_path: &str,
    title: Option<&str>,
    artist: Option<&str>,
    album: Option<&str>,
    artwork: Option<(&[u8], &str)>,
) -> Result<()> {
    let mut tagged_file = Probe::open(file_path)
        .context("failed to open audio file")?
        .read()
        .context("failed to read audio tags")?;

    let tag = primary_tag_created_if_missing(&mut tagged_file);

    if let Some(t) = title {
        tag.insert_text(ItemKey::TrackTitle, t.to_string());
    }
    if let Some(a) = artist {
        tag.insert_text(ItemKey::TrackArtist, a.to_string());
        tag.insert_text(ItemKey::AlbumArtist, a.to_string());
    }
    if let Some(a) = album {
        tag.insert_text(ItemKey::AlbumTitle, a.to_string());
    }
    if let Some((artwork_bytes, content_type)) = artwork {
        let picture = Picture::new_unchecked(
            PictureType::CoverFront,
            Some(artwork_mime(artwork_bytes, content_type)),
            None,
            artwork_bytes.to_vec(),
        );
        tag.remove_picture_type(PictureType::CoverFront);
        if tag.tag_type() == lofty::tag::TagType::Mp4Ilst {
            // M4A reads every cover back as `Other` (#50 review).
            tag.remove_picture_type(PictureType::Other);
        }
        tag.push_picture(picture);
    }

    tagged_file
        .save_to_path(file_path, WriteOptions::default())
        .context("failed to save tags to audio file")?;

    Ok(())
}

/// The largest artwork accepted (#42). Cover art is usually under 2 MiB; a
/// 3000x3000 PNG still fits.
const ARTWORK_MAX_BYTES: usize = 10 * 1024 * 1024;

/// The artwork's type from its own first bytes (#42): some servers label JPEG as
/// PNG. The `Content-Type` mapping only when the bytes are neither.
fn artwork_mime(bytes: &[u8], content_type: &str) -> MimeType {
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        MimeType::Jpeg
    } else if bytes.starts_with(&[0x89, b'P', b'N', b'G']) {
        MimeType::Png
    } else {
        detect_mime_type(content_type)
    }
}

/// The body of `resp`, refused once it would pass `cap` bytes: at once from a
/// declared `Content-Length`, else while it streams in (#42).
async fn read_capped(mut resp: reqwest::Response, cap: usize) -> Result<bytes::Bytes> {
    if let Some(len) = resp.content_length() {
        if len > cap as u64 {
            anyhow::bail!("artwork is {len} bytes, over the {cap}-byte limit");
        }
    }
    let mut body = bytes::BytesMut::new();
    while let Some(chunk) = resp.chunk().await.context("failed to read artwork bytes")? {
        if body.len() + chunk.len() > cap {
            anyhow::bail!("artwork is over the {cap}-byte limit");
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body.freeze())
}

/// Map a MIME type string to lofty's MimeType enum.
/// Defaults to Jpeg for unknown types.
pub(crate) fn detect_mime_type(content_type: &str) -> MimeType {
    if content_type.contains("png") {
        MimeType::Png
    } else {
        MimeType::Jpeg
    }
}

/// Compute a stable 16-char hex hash of the audio-affecting feed settings.
/// Used to detect when an episode needs reprocessing after settings change.
/// Accepts primitive args (not &PodcastFeed) for testability.
pub fn compute_processing_hash(
    playback_speed: Option<f32>,
    silence_removal_enabled: bool,
    sponsorblock_enabled: bool,
    sponsorblock_categories: &[String],
) -> String {
    let speed_str = match playback_speed {
        Some(s) => format!("{:.6}", s),
        None => "none".to_string(),
    };
    // Sort categories for order-independent hashing
    let mut cats: Vec<&str> = sponsorblock_categories.iter().map(|s| s.as_str()).collect();
    cats.sort_unstable();

    let input = format!(
        "{}|{}|{}|{}",
        speed_str,
        silence_removal_enabled,
        sponsorblock_enabled,
        cats.join(","),
    );
    let digest = sha2::Sha256::digest(input.as_bytes());
    hex::encode(digest)[..16].to_string()
}

/// A tiny MP3 whose only tag is ID3v1, built in code so no podcast audio is committed
/// (#50: libsyn serves such files, and the tag writers used to write into the ID3v1 tag).
#[cfg(test)]
pub(crate) mod test_audio {
    use lofty::file::TaggedFileExt;
    use lofty::prelude::*;
    use std::path::{Path, PathBuf};

    /// 200 silent MPEG-1 Layer III frames (128 kbps, 44.1 kHz, 417 bytes each) and a
    /// 128-byte ID3v1 block (title "Short v1 title", year 2026, track 1).
    pub(crate) fn id3v1_only_mp3(dir: &Path) -> PathBuf {
        let mut bytes = Vec::with_capacity(200 * 417 + 128);
        for _ in 0..200 {
            let mut frame = vec![0u8; 417];
            frame[..4].copy_from_slice(&[0xFF, 0xFB, 0x90, 0x00]);
            bytes.extend_from_slice(&frame);
        }
        let mut v1 = [0u8; 128];
        v1[..3].copy_from_slice(b"TAG");
        let title = b"Short v1 title";
        v1[3..3 + title.len()].copy_from_slice(title);
        v1[93..97].copy_from_slice(b"2026");
        v1[126] = 1; // ID3v1.1: zero byte at 125, track at 126
        v1[127] = 255; // no genre
        bytes.extend_from_slice(&v1);
        let path = dir.join("e.mp3");
        std::fs::write(&path, bytes).unwrap();
        path
    }

    /// 0.1 s of silence as AAC in M4A, and as FLAC, with no tags (made with ffmpeg;
    /// lofty stores their track number and total as numbers, not "M/N" text).
    pub(crate) fn silent_m4a(dir: &Path) -> PathBuf {
        let path = dir.join("e.m4a");
        std::fs::write(&path, include_bytes!("testdata/silent.m4a")).unwrap();
        path
    }

    pub(crate) fn silent_flac(dir: &Path) -> PathBuf {
        let path = dir.join("e.flac");
        std::fs::write(&path, include_bytes!("testdata/silent.flac")).unwrap();
        path
    }

    /// Every picture in the primary tag, whatever its type (M4A reads covers back as
    /// `Other`).
    pub(crate) fn pictures(path: &Path) -> usize {
        read(path).primary_tag().map_or(0, |t| t.pictures().len())
    }

    fn read(path: &Path) -> lofty::file::TaggedFile {
        lofty::probe::Probe::open(path).unwrap().read().unwrap()
    }

    pub(crate) fn tag_types(path: &Path) -> Vec<lofty::tag::TagType> {
        read(path).tags().iter().map(|t| t.tag_type()).collect()
    }

    pub(crate) fn title(path: &Path) -> Option<String> {
        read(path)
            .primary_tag()
            .and_then(|t| t.title().map(|s| s.into_owned()))
    }

    /// Front covers in the file's primary tag.
    pub(crate) fn front_covers(path: &Path) -> usize {
        read(path).primary_tag().map_or(0, |t| {
            t.pictures()
                .iter()
                .filter(|p| p.pic_type() == lofty::picture::PictureType::CoverFront)
                .count()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #42: the image's own bytes decide its type; the header only when they match
    /// neither JPEG nor PNG (99% Invisible's artwork server sends JPEG as PNG).
    #[test]
    fn artwork_mime_prefers_the_bytes() {
        assert_eq!(
            artwork_mime(&[0xFF, 0xD8, 0xFF, 0xDB], "image/png"),
            MimeType::Jpeg
        );
        assert_eq!(
            artwork_mime(&[0x89, b'P', b'N', b'G'], "image/jpeg"),
            MimeType::Png
        );
        assert_eq!(artwork_mime(b"RIFF", "image/png"), MimeType::Png);
        assert_eq!(artwork_mime(b"", ""), MimeType::Jpeg);
    }

    /// A response whose body streams with no declared length.
    fn streamed(body: &'static [u8]) -> reqwest::Response {
        let stream = futures_util::stream::iter(
            body.chunks(4)
                .map(|c| Ok::<_, std::io::Error>(bytes::Bytes::from_static(c))),
        );
        let resp = reqwest::Response::from(
            axum::http::Response::builder()
                .body(reqwest::Body::wrap_stream(stream))
                .unwrap(),
        );
        assert_eq!(resp.content_length(), None);
        resp
    }

    #[tokio::test]
    async fn read_capped_refuses_a_body_over_the_cap_without_a_length() {
        assert!(read_capped(streamed(b"01234567890"), 10).await.is_err());
        let all = read_capped(streamed(b"01234567890"), 11).await.unwrap();
        assert_eq!(&all[..], b"01234567890");
    }

    #[tokio::test]
    async fn read_capped_refuses_a_declared_length_over_the_cap() {
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::any())
            .respond_with(
                wiremock::ResponseTemplate::new(200).set_body_bytes(b"01234567890".to_vec()),
            )
            .mount(&server)
            .await;
        let resp = reqwest::get(server.uri()).await.unwrap();
        assert_eq!(resp.content_length(), Some(11));
        let err = read_capped(resp, 10).await.unwrap_err();
        assert!(format!("{err:#}").contains("11 bytes"), "{err:#}");
    }

    /// #42: a slow artwork server cannot stall processing past the feed timeout.
    #[tokio::test]
    async fn artwork_download_times_out() {
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::any())
            .respond_with(
                wiremock::ResponseTemplate::new(200)
                    .set_body_bytes(vec![0xFF, 0xD8, 0xFF])
                    .set_delay(std::time::Duration::from_secs(3)),
            )
            .mount(&server)
            .await;
        let mut config = crate::common::test_db::test_config(&std::env::temp_dir());
        config.podcast_config.feed_fetch_timeout_seconds = 1;
        let started = std::time::Instant::now();
        assert!(download_bytes(&config, &server.uri()).await.is_err());
        assert!(started.elapsed() < std::time::Duration::from_millis(2500));
    }

    /// #42: an error page is never embedded as artwork; the next source is tried.
    #[tokio::test]
    async fn artwork_download_refuses_an_error_status() {
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::any())
            .respond_with(
                wiremock::ResponseTemplate::new(404).set_body_bytes(vec![0xFF, 0xD8, 0xFF]),
            )
            .mount(&server)
            .await;
        let config = crate::common::test_db::test_config(&std::env::temp_dir());
        assert!(download_bytes(&config, &server.uri()).await.is_err());
    }

    /// #42: only the final status counts, so artwork behind a redirect still embeds.
    #[tokio::test]
    async fn artwork_download_follows_a_redirect_to_success() {
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::path("/a"))
            .respond_with(wiremock::ResponseTemplate::new(302).insert_header("location", "/b"))
            .mount(&server)
            .await;
        wiremock::Mock::given(wiremock::matchers::path("/b"))
            .respond_with(
                wiremock::ResponseTemplate::new(200).set_body_bytes(vec![0xFF, 0xD8, 0xFF]),
            )
            .mount(&server)
            .await;
        let config = crate::common::test_db::test_config(&std::env::temp_dir());
        let (bytes, _) = download_bytes(&config, &format!("{}/a", server.uri()))
            .await
            .unwrap();
        assert_eq!(&bytes[..], &[0xFF, 0xD8, 0xFF]);
    }

    #[test]
    fn test_detect_mime_type_jpeg() {
        assert_eq!(detect_mime_type("image/jpeg"), MimeType::Jpeg);
        assert_eq!(detect_mime_type("image/jpg"), MimeType::Jpeg);
    }

    #[test]
    fn test_detect_mime_type_png() {
        assert_eq!(detect_mime_type("image/png"), MimeType::Png);
    }

    #[test]
    fn test_detect_mime_type_unknown_defaults_to_jpeg() {
        assert_eq!(detect_mime_type("image/webp"), MimeType::Jpeg);
        assert_eq!(detect_mime_type(""), MimeType::Jpeg);
    }

    // --- compute_processing_hash tests ---

    #[test]
    fn hash_is_deterministic() {
        let h1 = compute_processing_hash(Some(1.25), true, false, &[]);
        let h2 = compute_processing_hash(Some(1.25), true, false, &[]);
        assert_eq!(h1, h2);
    }

    #[test]
    fn hash_is_16_chars() {
        let h = compute_processing_hash(None, false, false, &[]);
        assert_eq!(h.len(), 16, "hash should be 16 hex chars");
    }

    #[test]
    fn hash_none_speed_differs_from_some() {
        let h_none = compute_processing_hash(None, false, false, &[]);
        let h_some = compute_processing_hash(Some(1.0), false, false, &[]);
        assert_ne!(h_none, h_some);
    }

    #[test]
    fn hash_speed_change_changes_hash() {
        let h1 = compute_processing_hash(Some(1.0), false, false, &[]);
        let h2 = compute_processing_hash(Some(1.5), false, false, &[]);
        assert_ne!(h1, h2);
    }

    #[test]
    fn hash_categories_order_independent() {
        let h1 = compute_processing_hash(
            None,
            false,
            true,
            &["sponsor".to_string(), "intro".to_string()],
        );
        let h2 = compute_processing_hash(
            None,
            false,
            true,
            &["intro".to_string(), "sponsor".to_string()],
        );
        assert_eq!(h1, h2);
    }

    #[test]
    fn hash_categories_change_changes_hash() {
        let h1 = compute_processing_hash(None, false, true, &["sponsor".to_string()]);
        let h2 = compute_processing_hash(
            None,
            false,
            true,
            &["sponsor".to_string(), "intro".to_string()],
        );
        assert_ne!(h1, h2);
    }

    const JPEG: &[u8] = &[0xFF, 0xD8, 0xFF, 0xE0, 0, 16, b'J', b'F', b'I', b'F', 0];

    /// #50: guards the fixture itself.
    #[test]
    fn the_fixture_is_id3v1_only() {
        let dir = tempfile::tempdir().unwrap();
        let p = test_audio::id3v1_only_mp3(dir.path());
        assert_eq!(test_audio::tag_types(&p), vec![lofty::tag::TagType::Id3v1]);
    }

    /// #50: an ID3v1-only MP3 gets an ID3v2 tag, so the title is not cut to 30
    /// characters and the cover is kept.
    #[test]
    fn embedding_keeps_a_long_title_on_an_id3v1_only_mp3() {
        let dir = tempfile::tempdir().unwrap();
        let p = test_audio::id3v1_only_mp3(dir.path());
        let t60 = "A title of exactly sixty characters, which ID3v1 cannot keep";
        assert_eq!(t60.len(), 60);
        embed_tags(
            p.to_str().unwrap(),
            Some(t60),
            Some("Daniel Faggella"),
            Some("The AI in Business Podcast"),
            Some((JPEG, "image/jpeg")),
        )
        .unwrap();
        assert_eq!(test_audio::title(&p).as_deref(), Some(t60));
        assert!(test_audio::tag_types(&p).contains(&lofty::tag::TagType::Id3v2));
        assert_eq!(test_audio::front_covers(&p), 1);
    }

    /// #50: re-embedding (reprocess) replaces the cover instead of adding a second.
    #[test]
    fn embedding_twice_leaves_one_cover() {
        let dir = tempfile::tempdir().unwrap();
        let p = test_audio::id3v1_only_mp3(dir.path());
        let path = p.to_str().unwrap();
        for _ in 0..2 {
            embed_tags(path, Some("T"), None, None, Some((JPEG, "image/jpeg"))).unwrap();
        }
        assert_eq!(test_audio::front_covers(&p), 1);
    }

    /// #50 review: M4A reads every cover back as `Other`, so replacing only
    /// `CoverFront` left a second cover after a re-embed.
    #[test]
    fn embedding_twice_leaves_one_cover_on_an_m4a() {
        let dir = tempfile::tempdir().unwrap();
        let p = test_audio::silent_m4a(dir.path());
        let path = p.to_str().unwrap();
        for _ in 0..2 {
            embed_tags(path, Some("T"), None, None, Some((JPEG, "image/jpeg"))).unwrap();
        }
        assert_eq!(test_audio::pictures(&p), 1);
    }
}
