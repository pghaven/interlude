use anyhow::Context;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;

#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct PodcastSubscription {
    pub id: i32,
    pub name: String,
    pub album_id: String,
    pub mode: String,
    pub sort_order: i32,
    pub enabled: bool,
    pub section: String,
    pub last_episode_played_at: Option<chrono::DateTime<chrono::Utc>>,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub updated_at: chrono::DateTime<chrono::Utc>,
}

/// The mix or the podcast pick is missing, or belongs to someone else.
#[derive(Debug, thiserror::Error)]
#[error("mix or podcast not found")]
pub struct MixOrPodcastNotFound;

/// The person already has a mix with this name.
#[derive(Debug, thiserror::Error)]
#[error("You already have a mix called {name}")]
pub struct MixNameTaken {
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MixerConfig {
    pub music_playlist_id: String,
    pub podcast_playlist_name: String,
    pub blend_ratio_music: u32,
    pub blend_ratio_podcast: u32,
    pub blend_lead_in: u32,
}

/// Validate blend-ratio and lead-in values before they are persisted to `podcast_mixes`.
/// Rejects zero/negative ratios (which would make `blend_tracks` loop forever) and
/// negative lead-in counts.
pub(crate) fn validate_mix_values(
    blend_ratio_music: i32,
    blend_ratio_podcast: i32,
    blend_lead_in: i32,
    discovery_blend_ratio_music: i32,
    discovery_blend_ratio_podcast: i32,
) -> anyhow::Result<()> {
    anyhow::ensure!(blend_ratio_music >= 1, "blend_ratio_music must be positive");
    anyhow::ensure!(
        blend_ratio_podcast >= 1,
        "blend_ratio_podcast must be positive"
    );
    anyhow::ensure!(blend_lead_in >= 0, "blend_lead_in must be non-negative");
    anyhow::ensure!(
        discovery_blend_ratio_music >= 1,
        "discovery_blend_ratio_music must be positive"
    );
    anyhow::ensure!(
        discovery_blend_ratio_podcast >= 1,
        "discovery_blend_ratio_podcast must be positive"
    );
    Ok(())
}

pub async fn list_subscriptions(
    pool: &PgPool,
    user_id: i32,
) -> anyhow::Result<Vec<PodcastSubscription>> {
    let rows = sqlx::query_as::<_, PodcastSubscription>(
        "SELECT id, name, album_id, mode, sort_order, enabled,
                'headline' AS section,
                NULL::timestamptz AS last_episode_played_at,
                created_at, updated_at
         FROM podcast_subscriptions WHERE user_id = $1 ORDER BY sort_order, id",
    )
    .bind(user_id)
    .fetch_all(pool)
    .await
    .context("failed to list podcast subscriptions")?;
    Ok(rows)
}

pub async fn add_subscription(
    pool: &PgPool,
    user_id: i32,
    name: &str,
    album_id: &str,
    mode: &str,
) -> anyhow::Result<PodcastSubscription> {
    let max_order: Option<i32> =
        sqlx::query_scalar("SELECT MAX(sort_order) FROM podcast_subscriptions WHERE user_id = $1")
            .bind(user_id)
            .fetch_one(pool)
            .await
            .context("failed to get max sort_order")?;

    let next_order = max_order.unwrap_or(-1) + 1;

    let row = sqlx::query_as::<_, PodcastSubscription>(
        "INSERT INTO podcast_subscriptions (name, album_id, mode, sort_order, user_id)
         VALUES ($1, $2, $3, $4, $5)
         RETURNING id, name, album_id, mode, sort_order, enabled,
                 'headline' AS section,
                 NULL::timestamptz AS last_episode_played_at,
                 created_at, updated_at",
    )
    .bind(name)
    .bind(album_id)
    .bind(mode)
    .bind(next_order)
    .bind(user_id)
    .fetch_one(pool)
    .await
    .context("failed to add podcast subscription")?;

    Ok(row)
}

pub async fn remove_subscription(
    pool: &PgPool,
    user_id: i32,
    album_id: &str,
) -> anyhow::Result<bool> {
    let result =
        sqlx::query("DELETE FROM podcast_subscriptions WHERE album_id = $1 AND user_id = $2")
            .bind(album_id)
            .bind(user_id)
            .execute(pool)
            .await
            .context("failed to remove podcast subscription")?;
    Ok(result.rows_affected() > 0)
}

pub async fn update_mode(
    pool: &PgPool,
    user_id: i32,
    album_id: &str,
    mode: &str,
) -> anyhow::Result<bool> {
    let result = sqlx::query(
        "UPDATE podcast_subscriptions SET mode = $1, updated_at = now()
         WHERE album_id = $2 AND user_id = $3",
    )
    .bind(mode)
    .bind(album_id)
    .bind(user_id)
    .execute(pool)
    .await
    .context("failed to update podcast mode")?;
    Ok(result.rows_affected() > 0)
}

pub async fn update_sort_order(
    pool: &PgPool,
    user_id: i32,
    album_id: &str,
    sort_order: i32,
) -> anyhow::Result<bool> {
    let result = sqlx::query(
        "UPDATE podcast_subscriptions SET sort_order = $1, updated_at = now()
         WHERE album_id = $2 AND user_id = $3",
    )
    .bind(sort_order)
    .bind(album_id)
    .bind(user_id)
    .execute(pool)
    .await
    .context("failed to update podcast sort_order")?;
    Ok(result.rows_affected() > 0)
}

pub async fn set_enabled(
    pool: &PgPool,
    user_id: i32,
    album_id: &str,
    enabled: bool,
) -> anyhow::Result<bool> {
    let result = sqlx::query(
        "UPDATE podcast_subscriptions SET enabled = $1, updated_at = now()
         WHERE album_id = $2 AND user_id = $3",
    )
    .bind(enabled)
    .bind(album_id)
    .bind(user_id)
    .execute(pool)
    .await
    .context("failed to update podcast enabled status")?;
    Ok(result.rows_affected() > 0)
}

pub async fn reorder_subscriptions(
    pool: &PgPool,
    user_id: i32,
    id_order: &[(i32, i32)],
) -> anyhow::Result<()> {
    for (id, order) in id_order {
        sqlx::query(
            "UPDATE podcast_subscriptions SET sort_order = $1, updated_at = now()
             WHERE id = $2 AND user_id = $3",
        )
        .bind(order)
        .bind(id)
        .bind(user_id)
        .execute(pool)
        .await
        .context("failed to reorder podcast subscription")?;
    }
    Ok(())
}

pub async fn get_mixer_config(pool: &PgPool, user_id: i32) -> anyhow::Result<MixerConfig> {
    Ok(mixer_config_of(&get_default_mix(pool, user_id).await?))
}

/// The mixer settings of `mix`.
pub fn mixer_config_of(mix: &PodcastMix) -> MixerConfig {
    MixerConfig {
        music_playlist_id: mix.music_playlist_id.clone(),
        podcast_playlist_name: mix.podcast_playlist_name.clone(),
        blend_ratio_music: mix.blend_ratio_music as u32,
        blend_ratio_podcast: mix.blend_ratio_podcast as u32,
        blend_lead_in: mix.blend_lead_in as u32,
    }
}

pub async fn set_mixer_config(
    pool: &PgPool,
    user_id: i32,
    key: &str,
    value: &str,
) -> anyhow::Result<()> {
    let mix = get_default_mix(pool, user_id).await?;
    let id = mix.id;
    match key {
        "music_playlist_id" => {
            sqlx::query(
                "UPDATE podcast_mixes SET music_playlist_id = $1, updated_at = now() WHERE id = $2",
            )
            .bind(value)
            .bind(id)
            .execute(pool)
            .await
            .context("failed to set music_playlist_id")?;
        }
        "podcast_playlist_name" => {
            validate_mix_name("podcast_playlist_name", value)?;
            let value = value.trim();
            sqlx::query(
                "UPDATE podcast_mixes SET podcast_playlist_name = $1, updated_at = now() WHERE id = $2",
            )
            .bind(value)
            .bind(id)
            .execute(pool)
            .await
            .context("failed to set podcast_playlist_name")?;
        }
        "blend_ratio_music" => {
            let n: i32 = value
                .parse()
                .context("blend_ratio_music must be an integer")?;
            validate_mix_values(
                n,
                mix.blend_ratio_podcast,
                mix.blend_lead_in,
                mix.discovery_blend_ratio_music,
                mix.discovery_blend_ratio_podcast,
            )?;
            sqlx::query(
                "UPDATE podcast_mixes SET blend_ratio_music = $1, updated_at = now() WHERE id = $2",
            )
            .bind(n)
            .bind(id)
            .execute(pool)
            .await
            .context("failed to set blend_ratio_music")?;
        }
        "blend_ratio_podcast" => {
            let n: i32 = value
                .parse()
                .context("blend_ratio_podcast must be an integer")?;
            validate_mix_values(
                mix.blend_ratio_music,
                n,
                mix.blend_lead_in,
                mix.discovery_blend_ratio_music,
                mix.discovery_blend_ratio_podcast,
            )?;
            sqlx::query(
                "UPDATE podcast_mixes SET blend_ratio_podcast = $1, updated_at = now() WHERE id = $2",
            )
            .bind(n)
            .bind(id)
            .execute(pool)
            .await
            .context("failed to set blend_ratio_podcast")?;
        }
        "blend_lead_in" => {
            let n: i32 = value.parse().context("blend_lead_in must be an integer")?;
            validate_mix_values(
                mix.blend_ratio_music,
                mix.blend_ratio_podcast,
                n,
                mix.discovery_blend_ratio_music,
                mix.discovery_blend_ratio_podcast,
            )?;
            sqlx::query(
                "UPDATE podcast_mixes SET blend_lead_in = $1, updated_at = now() WHERE id = $2",
            )
            .bind(n)
            .bind(id)
            .execute(pool)
            .await
            .context("failed to set blend_lead_in")?;
        }
        _ => return Err(anyhow::anyhow!("unknown mixer config key: {}", key)),
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Podcast Mixes
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct PodcastMix {
    pub id: i32,
    pub name: String,
    pub music_playlist_id: String,
    pub podcast_playlist_name: String,
    pub blend_ratio_music: i32,
    pub blend_ratio_podcast: i32,
    pub blend_lead_in: i32,
    pub discovery_blend_ratio_music: i32,
    pub discovery_blend_ratio_podcast: i32,
    pub is_default: bool,
    pub shuffle_music: bool,
    /// Owner. The column is NOT NULL since migration 003.
    pub user_id: i32,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub updated_at: chrono::DateTime<chrono::Utc>,
    /// When a run last wrote this mix's playlist (migration 004); `None` until then.
    pub last_run_at: Option<chrono::DateTime<chrono::Utc>>,
}

pub async fn list_mixes(pool: &PgPool, user_id: i32) -> anyhow::Result<Vec<PodcastMix>> {
    sqlx::query_as::<_, PodcastMix>(
        "SELECT * FROM podcast_mixes WHERE user_id = $1 ORDER BY is_default DESC, id ASC",
    )
    .bind(user_id)
    .fetch_all(pool)
    .await
    .context("failed to list podcast mixes")
}

pub async fn get_mix_by_id(
    pool: &PgPool,
    user_id: i32,
    id: i32,
) -> anyhow::Result<Option<PodcastMix>> {
    sqlx::query_as::<_, PodcastMix>("SELECT * FROM podcast_mixes WHERE id = $1 AND user_id = $2")
        .bind(id)
        .bind(user_id)
        .fetch_optional(pool)
        .await
        .context("failed to get mix by id")
}

pub async fn get_mix_by_name(
    pool: &PgPool,
    user_id: i32,
    name: &str,
) -> anyhow::Result<Option<PodcastMix>> {
    sqlx::query_as::<_, PodcastMix>("SELECT * FROM podcast_mixes WHERE name = $1 AND user_id = $2")
        .bind(name)
        .bind(user_id)
        .fetch_optional(pool)
        .await
        .context("failed to get mix by name")
}

pub async fn get_default_mix(pool: &PgPool, user_id: i32) -> anyhow::Result<PodcastMix> {
    find_default_mix(pool, user_id)
        .await?
        .ok_or_else(|| anyhow::anyhow!("no default podcast mix configured"))
}

/// The user's default mix, or `None` when they have none; a database error is an error.
pub async fn find_default_mix(pool: &PgPool, user_id: i32) -> anyhow::Result<Option<PodcastMix>> {
    sqlx::query_as::<_, PodcastMix>(
        "SELECT * FROM podcast_mixes WHERE is_default = true AND user_id = $1",
    )
    .bind(user_id)
    .fetch_optional(pool)
    .await
    .context("failed to get default mix")
}

/// The user's default mix, created ("Daily Drive") when they have none.
pub async fn ensure_default_mix(pool: &PgPool, user_id: i32) -> anyhow::Result<PodcastMix> {
    if let Some(mix) = find_default_mix(pool, user_id).await? {
        return Ok(mix);
    }
    // ON CONFLICT DO NOTHING covers both unique indexes: a concurrent first sign-in
    // that made the default, and a "Daily Drive" this person already has as a
    // non-default mix.
    let created = sqlx::query_as::<_, PodcastMix>(
        r#"INSERT INTO podcast_mixes (user_id, name, podcast_playlist_name, is_default)
           VALUES ($1, 'Daily Drive', 'Podcasts - Daily Drive', true)
           ON CONFLICT DO NOTHING
           RETURNING *"#,
    )
    .bind(user_id)
    .fetch_optional(pool)
    .await
    .context("failed to create the default podcast mix")?;
    if let Some(mix) = created {
        return Ok(mix);
    }
    if let Some(mix) = find_default_mix(pool, user_id).await? {
        return Ok(mix);
    }
    // No default and the name is taken: promote that person's own "Daily Drive".
    sqlx::query_as::<_, PodcastMix>(
        "UPDATE podcast_mixes SET is_default = true, updated_at = now()
         WHERE user_id = $1 AND name = 'Daily Drive' RETURNING *",
    )
    .bind(user_id)
    .fetch_one(pool)
    .await
    .context("failed to make Daily Drive the default podcast mix")
}

/// Longest mix or playlist name, in characters (#34).
const MIX_NAME_MAX_CHARS: usize = 100;

/// A mix name or playlist name, trimmed, must hold 1-100 characters. `field` names it
/// in the message, which the handlers map to a validation error ("must be").
pub fn validate_mix_name(field: &str, value: &str) -> anyhow::Result<()> {
    let n = value.trim().chars().count();
    if n == 0 || n > MIX_NAME_MAX_CHARS {
        anyhow::bail!("{field}: must be 1-{MIX_NAME_MAX_CHARS} characters");
    }
    Ok(())
}

/// Record that a run just wrote this mix's playlist. Touches only `last_run_at`, so
/// `updated_at` keeps meaning "settings changed".
pub async fn record_mix_run(pool: &PgPool, mix_id: i32) -> anyhow::Result<()> {
    sqlx::query("UPDATE podcast_mixes SET last_run_at = now() WHERE id = $1")
        .bind(mix_id)
        .execute(pool)
        .await?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub async fn create_mix(
    pool: &PgPool,
    user_id: i32,
    name: &str,
    music_playlist_id: &str,
    podcast_playlist_name: &str,
    blend_ratio_music: i32,
    blend_ratio_podcast: i32,
    blend_lead_in: i32,
) -> anyhow::Result<PodcastMix> {
    validate_mix_name("name", name)?;
    validate_mix_name("podcast_playlist_name", podcast_playlist_name)?;
    let (name, podcast_playlist_name) = (name.trim(), podcast_playlist_name.trim());
    // discovery_blend_ratio_* are not settable here; DB defaults (1, 3) are always valid.
    validate_mix_values(blend_ratio_music, blend_ratio_podcast, blend_lead_in, 1, 3)?;
    sqlx::query_as::<_, PodcastMix>(
        r#"INSERT INTO podcast_mixes
           (name, music_playlist_id, podcast_playlist_name, blend_ratio_music, blend_ratio_podcast, blend_lead_in, user_id)
           VALUES ($1, $2, $3, $4, $5, $6, $7)
           RETURNING *"#,
    )
    .bind(name)
    .bind(music_playlist_id)
    .bind(podcast_playlist_name)
    .bind(blend_ratio_music)
    .bind(blend_ratio_podcast)
    .bind(blend_lead_in)
    .bind(user_id)
    .fetch_one(pool)
    .await
    .map_err(|e| {
        if is_name_taken(&e) {
            anyhow::Error::new(MixNameTaken {
                name: name.to_string(),
            })
        } else {
            anyhow::Error::new(e).context("failed to create podcast mix")
        }
    })
}

/// True when `e` is the per-person unique name index refusing a row.
fn is_name_taken(e: &sqlx::Error) -> bool {
    e.as_database_error()
        .is_some_and(|d| d.constraint() == Some("podcast_mixes_user_name"))
}

#[allow(clippy::too_many_arguments)]
pub async fn update_mix(
    pool: &PgPool,
    user_id: i32,
    id: i32,
    name: Option<&str>,
    music_playlist_id: Option<&str>,
    podcast_playlist_name: Option<&str>,
    blend_ratio_music: Option<i32>,
    blend_ratio_podcast: Option<i32>,
    blend_lead_in: Option<i32>,
    discovery_blend_ratio_music: Option<i32>,
    discovery_blend_ratio_podcast: Option<i32>,
    shuffle_music: Option<bool>,
) -> anyhow::Result<PodcastMix> {
    let current = get_mix_by_id(pool, user_id, id)
        .await?
        .ok_or_else(|| anyhow::anyhow!("mix not found: {}", id))?;
    if let Some(n) = name {
        validate_mix_name("name", n)?;
    }
    if let Some(n) = podcast_playlist_name {
        validate_mix_name("podcast_playlist_name", n)?;
    }
    let new_name = name.map(str::trim).unwrap_or(&current.name);
    let podcast_playlist_name = podcast_playlist_name.map(str::trim);
    validate_mix_values(
        blend_ratio_music.unwrap_or(current.blend_ratio_music),
        blend_ratio_podcast.unwrap_or(current.blend_ratio_podcast),
        blend_lead_in.unwrap_or(current.blend_lead_in),
        discovery_blend_ratio_music.unwrap_or(current.discovery_blend_ratio_music),
        discovery_blend_ratio_podcast.unwrap_or(current.discovery_blend_ratio_podcast),
    )?;
    sqlx::query_as::<_, PodcastMix>(
        r#"UPDATE podcast_mixes SET
           name                          = $11,
           music_playlist_id              = $1,
           podcast_playlist_name         = $2,
           blend_ratio_music             = $3,
           blend_ratio_podcast           = $4,
           blend_lead_in                 = $5,
           discovery_blend_ratio_music   = $6,
           discovery_blend_ratio_podcast = $7,
           shuffle_music                 = $8,
           updated_at                    = now()
           WHERE id = $9 AND user_id = $10
           RETURNING *"#,
    )
    .bind(music_playlist_id.unwrap_or(&current.music_playlist_id))
    .bind(podcast_playlist_name.unwrap_or(&current.podcast_playlist_name))
    .bind(blend_ratio_music.unwrap_or(current.blend_ratio_music))
    .bind(blend_ratio_podcast.unwrap_or(current.blend_ratio_podcast))
    .bind(blend_lead_in.unwrap_or(current.blend_lead_in))
    .bind(discovery_blend_ratio_music.unwrap_or(current.discovery_blend_ratio_music))
    .bind(discovery_blend_ratio_podcast.unwrap_or(current.discovery_blend_ratio_podcast))
    .bind(shuffle_music.unwrap_or(current.shuffle_music))
    .bind(id)
    .bind(user_id)
    .bind(new_name)
    .fetch_one(pool)
    .await
    .map_err(|e| {
        if is_name_taken(&e) {
            anyhow::Error::new(MixNameTaken {
                name: new_name.to_string(),
            })
        } else {
            anyhow::Error::new(e).context("failed to update podcast mix")
        }
    })
}

pub async fn set_default_mix(pool: &PgPool, user_id: i32, id: i32) -> anyhow::Result<()> {
    let mut tx = pool.begin().await.context("failed to begin transaction")?;
    sqlx::query(
        "UPDATE podcast_mixes SET is_default = false, updated_at = now()
         WHERE is_default = true AND user_id = $1",
    )
    .bind(user_id)
    .execute(&mut *tx)
    .await
    .context("failed to clear existing default mix")?;
    let rows = sqlx::query(
        "UPDATE podcast_mixes SET is_default = true, updated_at = now()
         WHERE id = $1 AND user_id = $2",
    )
    .bind(id)
    .bind(user_id)
    .execute(&mut *tx)
    .await
    .context("failed to set default mix")?
    .rows_affected();
    if rows == 0 {
        return Err(anyhow::anyhow!("mix not found: {}", id));
    }
    tx.commit().await.context("failed to commit transaction")?;
    Ok(())
}

pub async fn delete_mix(pool: &PgPool, user_id: i32, id: i32) -> anyhow::Result<()> {
    let mix = get_mix_by_id(pool, user_id, id)
        .await?
        .ok_or_else(|| anyhow::anyhow!("mix not found: {}", id))?;
    if mix.is_default {
        return Err(anyhow::anyhow!("cannot delete the default mix"));
    }
    sqlx::query("DELETE FROM podcast_mixes WHERE id = $1 AND user_id = $2")
        .bind(id)
        .bind(user_id)
        .execute(pool)
        .await
        .context("failed to delete podcast mix")?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Per-mix subscription membership
// ---------------------------------------------------------------------------

/// List subscriptions belonging to a mix, using the mix's sort_order and enabled values.
pub async fn list_mix_subscriptions(
    pool: &PgPool,
    user_id: i32,
    mix_id: i32,
) -> anyhow::Result<Vec<PodcastSubscription>> {
    sqlx::query_as::<_, PodcastSubscription>(
        r#"SELECT ps.id, ps.name, ps.album_id, ps.mode,
                  pms.sort_order, pms.enabled,
                  pms.section,
                  pms.last_episode_played_at,
                  ps.created_at, ps.updated_at
           FROM podcast_mix_subscriptions pms
           JOIN podcast_subscriptions ps ON ps.id = pms.subscription_id
           WHERE pms.mix_id = $1 AND pms.enabled = true AND ps.enabled = true
             AND pms.mix_id IN (SELECT id FROM podcast_mixes WHERE user_id = $2)
             AND ps.user_id = $2
           ORDER BY pms.sort_order, ps.id"#,
    )
    .bind(mix_id)
    .bind(user_id)
    .fetch_all(pool)
    .await
    .context("failed to list mix subscriptions")
}

pub async fn add_subscription_to_mix(
    pool: &PgPool,
    user_id: i32,
    mix_id: i32,
    subscription_id: i32,
    section: &str,
) -> anyhow::Result<()> {
    // Both the mix and the pick must be this person's; one of them being someone
    // else's reads as not found, exactly like a missing one.
    let both_theirs: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM podcast_mixes WHERE id = $1 AND user_id = $3)
            AND EXISTS (SELECT 1 FROM podcast_subscriptions WHERE id = $2 AND user_id = $3)",
    )
    .bind(mix_id)
    .bind(subscription_id)
    .bind(user_id)
    .fetch_one(pool)
    .await
    .context("failed to check mix and subscription owner")?;
    if !both_theirs {
        return Err(MixOrPodcastNotFound.into());
    }
    let max_sort: i32 = sqlx::query_scalar(
        "SELECT COALESCE(MAX(sort_order), -1) FROM podcast_mix_subscriptions WHERE mix_id = $1",
    )
    .bind(mix_id)
    .fetch_one(pool)
    .await
    .context("failed to get max sort_order for mix")?;
    sqlx::query(
        "INSERT INTO podcast_mix_subscriptions
             (mix_id, subscription_id, sort_order, section)
         VALUES ($1, $2, $3, $4)
         ON CONFLICT (mix_id, subscription_id) DO NOTHING",
    )
    .bind(mix_id)
    .bind(subscription_id)
    .bind(max_sort + 1)
    .bind(section)
    .execute(pool)
    .await
    .context("failed to add subscription to mix")?;
    Ok(())
}

pub async fn remove_subscription_from_mix(
    pool: &PgPool,
    user_id: i32,
    mix_id: i32,
    subscription_id: i32,
) -> anyhow::Result<()> {
    sqlx::query(
        "DELETE FROM podcast_mix_subscriptions
         WHERE mix_id = $1 AND subscription_id = $2
           AND mix_id IN (SELECT id FROM podcast_mixes WHERE user_id = $3)",
    )
    .bind(mix_id)
    .bind(subscription_id)
    .bind(user_id)
    .execute(pool)
    .await
    .context("failed to remove subscription from mix")?;
    Ok(())
}

pub async fn update_mix_subscription(
    pool: &PgPool,
    user_id: i32,
    mix_id: i32,
    subscription_id: i32,
    enabled: Option<bool>,
    sort_order: Option<i32>,
    section: Option<String>,
) -> anyhow::Result<()> {
    if let Some(e) = enabled {
        sqlx::query(
            "UPDATE podcast_mix_subscriptions SET enabled = $1
             WHERE mix_id = $2 AND subscription_id = $3
               AND mix_id IN (SELECT id FROM podcast_mixes WHERE user_id = $4)",
        )
        .bind(e)
        .bind(mix_id)
        .bind(subscription_id)
        .bind(user_id)
        .execute(pool)
        .await
        .context("failed to update mix subscription enabled")?;
    }
    if let Some(s) = sort_order {
        sqlx::query(
            "UPDATE podcast_mix_subscriptions SET sort_order = $1
             WHERE mix_id = $2 AND subscription_id = $3
               AND mix_id IN (SELECT id FROM podcast_mixes WHERE user_id = $4)",
        )
        .bind(s)
        .bind(mix_id)
        .bind(subscription_id)
        .bind(user_id)
        .execute(pool)
        .await
        .context("failed to update mix subscription sort_order")?;
    }
    if let Some(s) = section {
        sqlx::query(
            "UPDATE podcast_mix_subscriptions SET section = $1
             WHERE mix_id = $2 AND subscription_id = $3
               AND mix_id IN (SELECT id FROM podcast_mixes WHERE user_id = $4)",
        )
        .bind(s)
        .bind(mix_id)
        .bind(subscription_id)
        .bind(user_id)
        .execute(pool)
        .await
        .context("failed to update mix subscription section")?;
    }
    Ok(())
}

pub async fn reorder_mix_subscriptions(
    pool: &PgPool,
    user_id: i32,
    mix_id: i32,
    id_order: &[i32],
) -> anyhow::Result<()> {
    for (pos, &sub_id) in id_order.iter().enumerate() {
        sqlx::query(
            "UPDATE podcast_mix_subscriptions SET sort_order = $1
             WHERE mix_id = $2 AND subscription_id = $3
               AND mix_id IN (SELECT id FROM podcast_mixes WHERE user_id = $4)",
        )
        .bind(pos as i32)
        .bind(mix_id)
        .bind(sub_id)
        .bind(user_id)
        .execute(pool)
        .await
        .context("failed to reorder mix subscription")?;
    }
    Ok(())
}

/// Store each Discovery subscription's latest play (keyed by subscription id) on its mix
/// rows, only where it is newer than what is stored, so a time never moves backwards.
pub async fn record_discovery_plays(
    pool: &PgPool,
    latest: &std::collections::HashMap<i32, chrono::DateTime<chrono::Utc>>,
) -> anyhow::Result<()> {
    for (sub_id, played_at) in latest {
        if let Err(e) = sqlx::query(
            r#"UPDATE podcast_mix_subscriptions
               SET last_episode_played_at = $2
               WHERE subscription_id = $1
                 AND (last_episode_played_at IS NULL OR last_episode_played_at < $2)"#,
        )
        .bind(sub_id)
        .bind(played_at)
        .execute(pool)
        .await
        {
            tracing::warn!(
                "Failed to store the latest play for subscription {}: {}",
                sub_id,
                e
            );
        }
    }
    Ok(())
}

/// Stamp `last_episode_played_at = now()` on every mix row of the subscriptions whose
/// Navidrome album is in `album_ids`. Returns the number of rows updated.
pub async fn update_last_played_for_albums(
    pool: &PgPool,
    user_id: i32,
    album_ids: &[String],
) -> anyhow::Result<u64> {
    if album_ids.is_empty() {
        return Ok(0);
    }
    let res = sqlx::query(
        r#"UPDATE podcast_mix_subscriptions
           SET last_episode_played_at = now()
           WHERE mix_id IN (SELECT id FROM podcast_mixes WHERE user_id = $2)
             AND subscription_id IN (
               SELECT id FROM podcast_subscriptions WHERE album_id = ANY($1) AND user_id = $2
           )"#,
    )
    .bind(album_ids)
    .bind(user_id)
    .execute(pool)
    .await
    .context("failed to update last_episode_played_at")?;
    Ok(res.rows_affected())
}

#[cfg(test)]
mod tests {
    #[test]
    fn mix_name_limit_counts_characters() {
        assert!(super::validate_mix_name("name", &"\u{e9}".repeat(100)).is_ok());
        assert!(super::validate_mix_name("name", " Commute ").is_ok());
        let err = super::validate_mix_name("name", &"a".repeat(101)).unwrap_err();
        assert_eq!(err.to_string(), "name: must be 1-100 characters");
        assert!(super::validate_mix_name("podcast_playlist_name", "   ").is_err());
    }

    use super::*;

    #[test]
    fn test_mixer_config_defaults() {
        let config = MixerConfig {
            music_playlist_id: String::new(),
            podcast_playlist_name: "Podcasts - Daily Drive".to_string(),
            blend_ratio_music: 1,
            blend_ratio_podcast: 3,
            blend_lead_in: 4,
        };
        assert_eq!(config.blend_ratio_music, 1);
        assert_eq!(config.blend_ratio_podcast, 3);
        assert_eq!(config.blend_lead_in, 4);
        assert_eq!(config.podcast_playlist_name, "Podcasts - Daily Drive");
    }

    #[test]
    fn test_mixer_config_serialization() {
        let config = MixerConfig {
            music_playlist_id: "pl-123".to_string(),
            podcast_playlist_name: "My Podcast Mix".to_string(),
            blend_ratio_music: 2,
            blend_ratio_podcast: 3,
            blend_lead_in: 6,
        };
        let json = serde_json::to_string(&config).expect("should serialize");
        let parsed: MixerConfig = serde_json::from_str(&json).expect("should deserialize");
        assert_eq!(parsed.music_playlist_id, "pl-123");
        assert_eq!(parsed.blend_ratio_music, 2);
    }

    #[test]
    fn validate_mix_values_rejects_zero_and_negative() {
        assert!(validate_mix_values(0, 3, 0, 1, 1).is_err());
        assert!(validate_mix_values(1, -1, 0, 1, 1).is_err());
        assert!(validate_mix_values(1, 3, -1, 1, 1).is_err());
        assert!(validate_mix_values(1, 3, 0, 0, 1).is_err());
        assert!(validate_mix_values(1, 3, 0, 1, 0).is_err());
    }

    #[test]
    fn validate_mix_values_accepts_smallest_valid_values() {
        assert!(validate_mix_values(1, 1, 0, 1, 1).is_ok());
    }
}
