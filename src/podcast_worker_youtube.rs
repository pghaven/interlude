#![allow(dead_code)] // Worker-only module — used by interlude-worker binary only, not interlude binary
//! YouTube channel RSS matching for SponsorBlock video ID resolution.
//! Fetches youtube.com/feeds/videos.xml for a channel and matches episodes
//! by title similarity to fill in missing youtube_video_id values.

use anyhow::{Context, Result};
use sqlx::PgPool;
use tracing::{debug, info, warn};

/// Normalize a title for comparison: lowercase, strip punctuation, collapse whitespace.
pub fn normalize_title(title: &str) -> String {
    title
        .to_lowercase()
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c.is_whitespace() {
                c
            } else {
                ' '
            }
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Calculate word overlap ratio (Jaccard similarity) between two normalized titles.
/// Returns a value in [0.0, 1.0].
pub fn title_similarity(a: &str, b: &str) -> f32 {
    let words_a: std::collections::HashSet<&str> = a.split_whitespace().collect();
    let words_b: std::collections::HashSet<&str> = b.split_whitespace().collect();
    if words_a.is_empty() || words_b.is_empty() {
        return 0.0;
    }
    let intersection = words_a.intersection(&words_b).count();
    let union = words_a.union(&words_b).count();
    intersection as f32 / union as f32
}

/// Parse a YouTube channel URL into a YouTube RSS feed URL.
/// Supports: /@ChannelName, /channel/UCxxx, /c/Name, /user/Name
pub fn channel_url_to_feed_url(channel_url: &str) -> Option<String> {
    // @Handle format: youtube.com/@ChannelName
    if let Some(pos) = channel_url.find("/@") {
        let handle = &channel_url[pos + 1..]; // includes the @
        let handle = handle.split('/').next()?;
        return Some(format!(
            "https://www.youtube.com/feeds/videos.xml?channel_id={}",
            handle
        ));
    }
    // /channel/UCxxx format
    if let Some(pos) = channel_url.find("/channel/") {
        let id = &channel_url[pos + 9..];
        let id = id.split('/').next()?;
        if !id.is_empty() {
            return Some(format!(
                "https://www.youtube.com/feeds/videos.xml?channel_id={}",
                id
            ));
        }
    }
    // /c/Name format
    if let Some(pos) = channel_url.find("/c/") {
        let name = &channel_url[pos + 3..];
        let name = name.split('/').next()?;
        if !name.is_empty() {
            return Some(format!(
                "https://www.youtube.com/feeds/videos.xml?user={}",
                name
            ));
        }
    }
    // /user/Name format
    if let Some(pos) = channel_url.find("/user/") {
        let name = &channel_url[pos + 6..];
        let name = name.split('/').next()?;
        if !name.is_empty() {
            return Some(format!(
                "https://www.youtube.com/feeds/videos.xml?user={}",
                name
            ));
        }
    }
    None
}

/// A YouTube video entry parsed from the channel Atom RSS feed.
#[derive(Debug)]
struct YoutubeEntry {
    video_id: String,
    title: String,
}

/// Parse YouTube channel Atom XML into a list of video entries.
/// YouTube's Atom feed uses <yt:videoId> and <title> elements inside <entry> blocks.
fn parse_channel_feed(xml: &str) -> Vec<YoutubeEntry> {
    let mut entries = Vec::new();
    let mut remaining = xml;
    while let Some(entry_start) = remaining.find("<entry>") {
        remaining = &remaining[entry_start + 7..];
        let entry_end = remaining.find("</entry>").unwrap_or(remaining.len());
        let entry = &remaining[..entry_end];

        let video_id = extract_xml_tag(entry, "yt:videoId");
        let title = extract_xml_tag(entry, "title");

        if let (Some(vid), Some(t)) = (video_id, title) {
            entries.push(YoutubeEntry {
                video_id: vid,
                title: t,
            });
        }
        remaining = &remaining[entry_end..];
    }
    entries
}

/// Extract the text content of the first occurrence of <tag>content</tag>.
fn extract_xml_tag(text: &str, tag: &str) -> Option<String> {
    let open = format!("<{}>", tag);
    let close = format!("</{}>", tag);
    let start = text.find(&open)? + open.len();
    let end = text[start..].find(&close)?;
    Some(text[start..start + end].trim().to_string())
}

/// For all pending episodes in feeds with a youtube_channel_url set,
/// try to resolve the youtube_video_id via channel RSS title matching.
pub async fn match_pending_episodes(pool: &PgPool) -> Result<()> {
    #[derive(sqlx::FromRow)]
    struct FeedRow {
        id: i32,
        youtube_channel_url: Option<String>,
        title: Option<String>,
    }

    let feeds: Vec<FeedRow> = sqlx::query_as(
        r#"SELECT id, youtube_channel_url, title
           FROM podcast_feeds
           WHERE sponsorblock_enabled = true
             AND youtube_channel_url IS NOT NULL
             AND remove_requested_at IS NULL
             AND id IN (
               SELECT DISTINCT feed_id FROM podcast_episodes
               WHERE sponsorblock_status = 'pending' AND youtube_video_id IS NULL
             )"#,
    )
    .fetch_all(pool)
    .await
    .context("Failed to query feeds needing YouTube matching")?;

    if feeds.is_empty() {
        return Ok(());
    }

    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .user_agent("interlude/0.1")
        .build()
        .context("Failed to build HTTP client")?;

    for feed in feeds {
        let channel_url = match &feed.youtube_channel_url {
            Some(u) => u.clone(),
            None => continue,
        };
        let feed_url = match channel_url_to_feed_url(&channel_url) {
            Some(u) => u,
            None => {
                warn!(
                    feed_id = feed.id,
                    "Cannot parse YouTube channel URL: {}", channel_url
                );
                continue;
            }
        };

        debug!(
            feed_id = feed.id,
            "Fetching YouTube channel RSS: {}", feed_url
        );

        let xml = match client.get(&feed_url).send().await {
            Ok(r) if r.status().is_success() => match r.text().await {
                Ok(t) => t,
                Err(e) => {
                    warn!(
                        feed_id = feed.id,
                        "Failed to read YouTube RSS body: {:#}", e
                    );
                    continue;
                }
            },
            Ok(r) => {
                warn!(feed_id = feed.id, "YouTube RSS returned {}", r.status());
                set_feed_no_youtube_id(pool, feed.id).await?;
                continue;
            }
            Err(e) => {
                warn!(feed_id = feed.id, "Failed to fetch YouTube RSS: {:#}", e);
                continue; // leave pending — retry next cycle
            }
        };

        let yt_entries = parse_channel_feed(&xml);
        if yt_entries.is_empty() {
            warn!(feed_id = feed.id, "No entries found in YouTube channel RSS");
            set_feed_no_youtube_id(pool, feed.id).await?;
            continue;
        }

        // Fetch pending episodes for this feed that still need a video ID
        #[derive(sqlx::FromRow)]
        struct EpRow {
            id: i32,
            title: Option<String>,
        }

        let episodes: Vec<EpRow> = sqlx::query_as(
            r#"SELECT id, title FROM podcast_episodes
               WHERE feed_id = $1
                 AND sponsorblock_status = 'pending'
                 AND youtube_video_id IS NULL"#,
        )
        .bind(feed.id)
        .fetch_all(pool)
        .await
        .context("Failed to query pending episodes for YouTube matching")?;

        for ep in episodes {
            let ep_title_norm = match &ep.title {
                Some(t) => normalize_title(t),
                None => {
                    set_episode_no_youtube_id(pool, ep.id).await?;
                    continue;
                }
            };

            // Find best matching YouTube entry by Jaccard word overlap
            let best = yt_entries
                .iter()
                .map(|e| {
                    (
                        e,
                        title_similarity(&ep_title_norm, &normalize_title(&e.title)),
                    )
                })
                .max_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal));

            match best {
                Some((entry, score)) if score >= 0.8 => {
                    info!(
                        feed_id = feed.id,
                        episode_id = ep.id,
                        video_id = %entry.video_id,
                        score,
                        "Matched episode to YouTube video"
                    );
                    sqlx::query("UPDATE podcast_episodes SET youtube_video_id = $1 WHERE id = $2")
                        .bind(&entry.video_id)
                        .bind(ep.id)
                        .execute(pool)
                        .await
                        .context("Failed to update youtube_video_id")?;
                }
                Some((_, score)) => {
                    debug!(
                        episode_id = ep.id,
                        score, "No YouTube match above 0.8 threshold"
                    );
                    set_episode_no_youtube_id(pool, ep.id).await?;
                }
                None => {
                    set_episode_no_youtube_id(pool, ep.id).await?;
                }
            }
        }

        info!(
            "YouTube matching complete for feed '{}' (id={})",
            feed.title.as_deref().unwrap_or("Unknown"),
            feed.id
        );
    }

    Ok(())
}

async fn set_feed_no_youtube_id(pool: &PgPool, feed_id: i32) -> Result<()> {
    sqlx::query(
        r#"UPDATE podcast_episodes
           SET sponsorblock_status = 'no_youtube_id'
           WHERE feed_id = $1
             AND sponsorblock_status = 'pending'
             AND youtube_video_id IS NULL"#,
    )
    .bind(feed_id)
    .execute(pool)
    .await
    .context("Failed to set no_youtube_id for feed")?;
    Ok(())
}

async fn set_episode_no_youtube_id(pool: &PgPool, episode_id: i32) -> Result<()> {
    sqlx::query("UPDATE podcast_episodes SET sponsorblock_status = 'no_youtube_id' WHERE id = $1")
        .bind(episode_id)
        .execute(pool)
        .await
        .context("Failed to set no_youtube_id for episode")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_normalize_title_lowercase_and_strip_punct() {
        assert_eq!(normalize_title("Hello, World!"), "hello world");
    }

    #[test]
    fn test_normalize_title_collapse_whitespace() {
        assert_eq!(normalize_title("  Multiple   Spaces  "), "multiple spaces");
    }

    #[test]
    fn test_title_similarity_identical() {
        let a = normalize_title("The Daily Podcast Episode 42");
        let b = normalize_title("The Daily Podcast Episode 42");
        assert!((title_similarity(&a, &b) - 1.0).abs() < 0.01);
    }

    #[test]
    fn test_title_similarity_different() {
        let a = normalize_title("Completely Different Title");
        let b = normalize_title("Nothing In Common Here");
        assert!(title_similarity(&a, &b) < 0.3);
    }

    #[test]
    fn test_title_similarity_partial_overlap() {
        let a = normalize_title("The Daily Show: Episode 42");
        let b = normalize_title("The Daily Show Ep 42 Full Version");
        let sim = title_similarity(&a, &b);
        assert!(sim >= 0.4, "Expected >= 0.4, got {}", sim);
    }

    #[test]
    fn test_channel_url_to_feed_url_handle() {
        assert_eq!(
            channel_url_to_feed_url("https://youtube.com/@TechPodcast"),
            Some("https://www.youtube.com/feeds/videos.xml?channel_id=@TechPodcast".to_string())
        );
    }

    #[test]
    fn test_channel_url_to_feed_url_channel_id() {
        assert_eq!(
            channel_url_to_feed_url("https://youtube.com/channel/UCabc123"),
            Some("https://www.youtube.com/feeds/videos.xml?channel_id=UCabc123".to_string())
        );
    }

    #[test]
    fn test_channel_url_to_feed_url_invalid() {
        assert_eq!(channel_url_to_feed_url("https://example.com"), None);
    }
}
