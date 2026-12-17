use anyhow::Result;
use sqlx::PgPool;

use crate::podcast_config;

pub async fn handle(pool: &PgPool, user_id: i32, action: crate::PodcastMixAction) -> Result<()> {
    match action {
        crate::PodcastMixAction::List => {
            let mixes = podcast_config::list_mixes(pool, user_id).await?;
            println!(
                "{:<4} {:<24} {:<9} {:<8} {:<8} {:<8} {:<8} OUTPUT PLAYLIST",
                "ID", "NAME", "DEFAULT", "M:P", "LEAD-IN", "SUBS", "SHUFFLE"
            );
            println!("{}", "-".repeat(90));
            for m in &mixes {
                let sub_count: i64 = sqlx::query_scalar(
                    "SELECT COUNT(*) FROM podcast_mix_subscriptions WHERE mix_id = $1",
                )
                .bind(m.id)
                .fetch_one(pool)
                .await
                .unwrap_or(0);
                println!(
                    "{:<4} {:<24} {:<9} {:<8} {:<8} {:<8} {:<8} {}",
                    m.id,
                    m.name,
                    if m.is_default { "yes" } else { "-" },
                    format!("{}:{}", m.blend_ratio_music, m.blend_ratio_podcast),
                    m.blend_lead_in,
                    sub_count,
                    if m.shuffle_music { "shuffle" } else { "-" },
                    m.podcast_playlist_name,
                );
            }
        }

        crate::PodcastMixAction::Create {
            name,
            music_playlist_id,
            playlist_name,
            blend_ratio,
            lead_in,
        } => {
            let (rm, rp) = parse_blend_ratio(&blend_ratio)?;
            let mix = podcast_config::create_mix(
                pool,
                user_id,
                &name,
                &music_playlist_id,
                &playlist_name,
                rm,
                rp,
                lead_in,
            )
            .await?;
            println!("Created mix '{}' (id={})", mix.name, mix.id);
        }

        crate::PodcastMixAction::Delete { name } => {
            let mix = podcast_config::get_mix_by_name(pool, user_id, &name)
                .await?
                .ok_or_else(|| anyhow::anyhow!("mix not found: '{}'", name))?;
            use std::io::{self, BufRead};
            print!("Delete mix '{}' (id={})? [y/N] ", mix.name, mix.id);
            use std::io::Write;
            io::stdout().flush()?;
            let line = io::stdin()
                .lock()
                .lines()
                .next()
                .unwrap_or(Ok(String::new()))?;
            if line.trim().to_lowercase() != "y" {
                println!("Aborted.");
                return Ok(());
            }
            podcast_config::delete_mix(pool, user_id, mix.id).await?;
            println!("Deleted mix '{}'", name);
        }

        crate::PodcastMixAction::Set { name, key, value } => {
            let mix = podcast_config::get_mix_by_name(pool, user_id, &name)
                .await?
                .ok_or_else(|| anyhow::anyhow!("mix not found: '{}'", name))?;
            match key.as_str() {
                "playlist-name" => {
                    podcast_config::update_mix(
                        pool,
                        user_id,
                        mix.id,
                        None,
                        None,
                        Some(&value),
                        None,
                        None,
                        None,
                        None,
                        None,
                        None,
                    )
                    .await?;
                }
                "music-playlist-id" => {
                    podcast_config::update_mix(
                        pool,
                        user_id,
                        mix.id,
                        None,
                        Some(&value),
                        None,
                        None,
                        None,
                        None,
                        None,
                        None,
                        None,
                    )
                    .await?;
                }
                "blend-ratio" => {
                    let (m, p) = parse_blend_ratio(&value)?;
                    podcast_config::update_mix(
                        pool,
                        user_id,
                        mix.id,
                        None,
                        None,
                        None,
                        Some(m),
                        Some(p),
                        None,
                        None,
                        None,
                        None,
                    )
                    .await?;
                }
                "discovery-blend-ratio" => {
                    let (m, p) = parse_blend_ratio(&value)?;
                    podcast_config::update_mix(
                        pool,
                        user_id,
                        mix.id,
                        None,
                        None,
                        None,
                        None,
                        None,
                        None,
                        Some(m),
                        Some(p),
                        None,
                    )
                    .await?;
                }
                "lead-in" => {
                    let n: i32 = value
                        .parse()
                        .map_err(|_| anyhow::anyhow!("lead-in must be an integer"))?;
                    podcast_config::update_mix(
                        pool,
                        user_id,
                        mix.id,
                        None,
                        None,
                        None,
                        None,
                        None,
                        Some(n),
                        None,
                        None,
                        None,
                    )
                    .await?;
                }
                "shuffle-music" => {
                    let enabled = match value.to_lowercase().as_str() {
                        "on" | "true" | "1" => true,
                        "off" | "false" | "0" => false,
                        _ => return Err(anyhow::anyhow!("shuffle-music value must be on or off")),
                    };
                    podcast_config::update_mix(
                        pool,
                        user_id,
                        mix.id,
                        None,
                        None,
                        None,
                        None,
                        None,
                        None,
                        None,
                        None,
                        Some(enabled),
                    )
                    .await?;
                }
                _ => {
                    return Err(anyhow::anyhow!(
                        "unknown key '{}'. Valid keys: playlist-name, music-playlist-id, blend-ratio, discovery-blend-ratio, lead-in, shuffle-music",
                        key
                    ));
                }
            }
            println!("Updated mix '{}'", name);
        }

        crate::PodcastMixAction::SetDefault { name } => {
            let mix = podcast_config::get_mix_by_name(pool, user_id, &name)
                .await?
                .ok_or_else(|| anyhow::anyhow!("mix not found: '{}'", name))?;
            podcast_config::set_default_mix(pool, user_id, mix.id).await?;
            println!("'{}' is now the default mix", name);
        }

        crate::PodcastMixAction::AddPodcast {
            mix,
            subscription_id,
            section,
        } => {
            let m = podcast_config::get_mix_by_name(pool, user_id, &mix)
                .await?
                .ok_or_else(|| anyhow::anyhow!("mix not found: '{}'", mix))?;
            podcast_config::add_subscription_to_mix(pool, user_id, m.id, subscription_id, &section)
                .await?;
            println!(
                "Added subscription {} to mix '{}' (section={})",
                subscription_id, mix, section
            );
        }

        crate::PodcastMixAction::RemovePodcast {
            mix,
            subscription_id,
        } => {
            let m = podcast_config::get_mix_by_name(pool, user_id, &mix)
                .await?
                .ok_or_else(|| anyhow::anyhow!("mix not found: '{}'", mix))?;
            podcast_config::remove_subscription_from_mix(pool, user_id, m.id, subscription_id)
                .await?;
            println!(
                "Removed subscription {} from mix '{}'",
                subscription_id, mix
            );
        }

        crate::PodcastMixAction::EnablePodcast {
            mix,
            subscription_id,
        } => {
            let m = podcast_config::get_mix_by_name(pool, user_id, &mix)
                .await?
                .ok_or_else(|| anyhow::anyhow!("mix not found: '{}'", mix))?;
            podcast_config::update_mix_subscription(
                pool,
                user_id,
                m.id,
                subscription_id,
                Some(true),
                None,
                None,
            )
            .await?;
            println!("Enabled subscription {} in mix '{}'", subscription_id, mix);
        }

        crate::PodcastMixAction::DisablePodcast {
            mix,
            subscription_id,
        } => {
            let m = podcast_config::get_mix_by_name(pool, user_id, &mix)
                .await?
                .ok_or_else(|| anyhow::anyhow!("mix not found: '{}'", mix))?;
            podcast_config::update_mix_subscription(
                pool,
                user_id,
                m.id,
                subscription_id,
                Some(false),
                None,
                None,
            )
            .await?;
            println!("Disabled subscription {} in mix '{}'", subscription_id, mix);
        }

        crate::PodcastMixAction::Reorder { mix, order } => {
            let m = podcast_config::get_mix_by_name(pool, user_id, &mix)
                .await?
                .ok_or_else(|| anyhow::anyhow!("mix not found: '{}'", mix))?;
            let ids: Vec<i32> = order
                .split(',')
                .map(|s| {
                    s.trim()
                        .parse::<i32>()
                        .map_err(|_| anyhow::anyhow!("invalid subscription ID: '{}'", s))
                })
                .collect::<Result<Vec<_>>>()?;
            podcast_config::reorder_mix_subscriptions(pool, user_id, m.id, &ids).await?;
            println!("Reordered subscriptions in mix '{}'", mix);
        }
    }
    Ok(())
}

fn parse_blend_ratio(s: &str) -> Result<(i32, i32)> {
    let parts: Vec<&str> = s.split(':').collect();
    if parts.len() != 2 {
        return Err(anyhow::anyhow!("blend-ratio must be M:P (e.g., 1:3)"));
    }
    let m: i32 = parts[0]
        .trim()
        .parse()
        .map_err(|_| anyhow::anyhow!("invalid music ratio: '{}'", parts[0]))?;
    let p: i32 = parts[1]
        .trim()
        .parse()
        .map_err(|_| anyhow::anyhow!("invalid podcast ratio: '{}'", parts[1]))?;
    anyhow::ensure!(m >= 1, "music ratio must be at least 1, got {}", m);
    anyhow::ensure!(p >= 1, "podcast ratio must be at least 1, got {}", p);
    Ok((m, p))
}
