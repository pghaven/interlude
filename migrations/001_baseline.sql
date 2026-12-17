-- Interlude's baseline (paul/resonance#33): the 22 podcast migrations of Resonance's
-- history (009 to 023, 025, 026, 027, 032, 033, 034, 041), concatenated in order.
-- They touch only podcast_ tables, so together they build the podcast schema
-- production reached through them; baseline-schema.txt is that schema.

-- from 009_podcast_mixer.sql
-- Podcast subscription configuration
CREATE TABLE podcast_subscriptions (
    id              SERIAL PRIMARY KEY,
    name            TEXT NOT NULL,
    album_id        TEXT NOT NULL UNIQUE,
    mode            TEXT NOT NULL DEFAULT 'latest'
                    CHECK (mode IN ('latest', 'all')),
    sort_order      INTEGER NOT NULL DEFAULT 0,
    enabled         BOOLEAN NOT NULL DEFAULT true,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at      TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- Podcast mixer key-value configuration
CREATE TABLE podcast_mixer_config (
    key             TEXT PRIMARY KEY,
    value           TEXT NOT NULL
);

-- Seed default configuration values
INSERT INTO podcast_mixer_config (key, value) VALUES
    ('music_playlist_id', ''),
    ('podcast_playlist_name', 'Podcasts - Daily Drive'),
    ('blend_ratio_music', '1'),
    ('blend_ratio_podcast', '3'),
    ('blend_lead_in', '4');

-- from 010_podcast_mode_all_unplayed.sql
-- Replace the mode CHECK constraint to support 'all_unplayed' instead of 'all'
ALTER TABLE podcast_subscriptions DROP CONSTRAINT IF EXISTS podcast_subscriptions_mode_check;
ALTER TABLE podcast_subscriptions ADD CONSTRAINT podcast_subscriptions_mode_check
    CHECK (mode IN ('latest', 'all_unplayed'));

-- Migrate any existing 'all' rows to 'all_unplayed'
UPDATE podcast_subscriptions SET mode = 'all_unplayed' WHERE mode = 'all';

-- from 011_podcast_downloads.sql
-- Podcast feed subscriptions for download manager
CREATE TABLE podcast_feeds (
    id                      SERIAL PRIMARY KEY,
    rss_url                 TEXT NOT NULL UNIQUE,
    title                   TEXT,
    publisher               TEXT,
    description             TEXT,
    artwork_url             TEXT,
    check_interval_minutes  INTEGER NOT NULL DEFAULT 30,
    last_checked_at         TIMESTAMPTZ,
    last_error              TEXT,
    retry_count             INTEGER NOT NULL DEFAULT 0,
    created_at              TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at              TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- Podcast episodes for download tracking
CREATE TABLE podcast_episodes (
    id                      SERIAL PRIMARY KEY,
    feed_id                 INTEGER NOT NULL REFERENCES podcast_feeds(id) ON DELETE CASCADE,
    guid                    TEXT NOT NULL,
    title                   TEXT,
    description             TEXT,
    audio_url               TEXT,
    published_at            TIMESTAMPTZ,
    downloaded_at           TIMESTAMPTZ,
    duration_seconds        INTEGER,
    file_size_bytes         BIGINT,
    status                  TEXT NOT NULL
                            CHECK (status IN ('pending', 'downloading', 'staged', 'completed', 'failed')),
    staging_path            TEXT,
    final_path              TEXT,
    navidrome_track_id      TEXT,
    retry_count             INTEGER NOT NULL DEFAULT 0,
    error_message           TEXT,
    created_at              TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE(feed_id, guid)
);

-- Index for feed checking scheduler
CREATE INDEX idx_podcast_feeds_last_checked ON podcast_feeds(last_checked_at);

-- Index for episode status queries (cleanup, retry logic)
CREATE INDEX idx_podcast_episodes_status ON podcast_episodes(status);

-- Index for chronological queries and retention cleanup
CREATE INDEX idx_podcast_episodes_published_at ON podcast_episodes(published_at);

-- Index for feed-based queries
CREATE INDEX idx_podcast_episodes_feed_id ON podcast_episodes(feed_id);

-- from 012_podcast_artwork.sql
-- Add artwork cache columns to podcast_feeds
ALTER TABLE podcast_feeds
    ADD COLUMN artwork_data BYTEA,
    ADD COLUMN artwork_content_type VARCHAR(50);

-- Add per-episode artwork URL (from RSS <itunes:image> or <media:thumbnail>)
ALTER TABLE podcast_episodes
    ADD COLUMN artwork_url TEXT;

-- Add 'processed' to the status enum (between staged and completed)
ALTER TABLE podcast_episodes
    DROP CONSTRAINT podcast_episodes_status_check;

ALTER TABLE podcast_episodes
    ADD CONSTRAINT podcast_episodes_status_check
    CHECK (status IN ('pending', 'downloading', 'staged', 'processed', 'completed', 'failed'));

-- from 013_per_feed_settings.sql
-- migrations/013_per_feed_settings.sql

-- Per-feed retention overrides (NULL = use global config)
ALTER TABLE podcast_feeds
    ADD COLUMN max_episodes_override INTEGER,
    ADD COLUMN max_age_days_override  INTEGER;

-- Per-feed audio processing
-- REAL maps to f32 in Rust/sqlx (2 decimal places is sufficient for speed)
ALTER TABLE podcast_feeds
    ADD COLUMN playback_speed          REAL,
    ADD COLUMN silence_removal_enabled BOOLEAN NOT NULL DEFAULT false;

-- from 014_download_progress.sql
-- migrations/014_download_progress.sql
ALTER TABLE podcast_episodes
    ADD COLUMN download_progress_bytes BIGINT;

-- from 015_podcast_transcription.sql
-- migrations/014_podcast_transcription.sql

-- Per-feed transcription setting
ALTER TABLE podcast_feeds
    ADD COLUMN transcription_enabled BOOLEAN NOT NULL DEFAULT false;

-- Per-episode transcript tracking
ALTER TABLE podcast_episodes
    ADD COLUMN transcript_status  VARCHAR(20),  -- NULL / 'completed' / 'failed'
    ADD COLUMN transcript_error   TEXT;

-- from 016_multiple_podcast_mixes.sql
-- Add updated_at to podcast_episodes (was missing from original schema)
ALTER TABLE podcast_episodes
    ADD COLUMN IF NOT EXISTS updated_at TIMESTAMPTZ NOT NULL DEFAULT now();

-- Create podcast_mixes table: each mix has its own blend settings and output playlist
CREATE TABLE podcast_mixes (
    id                    SERIAL PRIMARY KEY,
    name                  TEXT NOT NULL UNIQUE,
    music_playlist_id     TEXT NOT NULL DEFAULT '',
    podcast_playlist_name TEXT NOT NULL DEFAULT 'Podcasts - Daily Drive',
    blend_ratio_music     INTEGER NOT NULL DEFAULT 1,
    blend_ratio_podcast   INTEGER NOT NULL DEFAULT 3,
    blend_lead_in         INTEGER NOT NULL DEFAULT 4,
    is_default            BOOLEAN NOT NULL DEFAULT false,
    created_at            TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at            TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- Enforce only one default mix at a time
CREATE UNIQUE INDEX podcast_mixes_one_default
    ON podcast_mixes (is_default)
    WHERE is_default = true;

-- Per-mix subscription membership: which podcasts belong to which mix,
-- with per-mix sort order and enabled state
CREATE TABLE podcast_mix_subscriptions (
    mix_id          INTEGER NOT NULL REFERENCES podcast_mixes(id) ON DELETE CASCADE,
    subscription_id INTEGER NOT NULL REFERENCES podcast_subscriptions(id) ON DELETE CASCADE,
    sort_order      INTEGER NOT NULL DEFAULT 0,
    enabled         BOOLEAN NOT NULL DEFAULT true,
    PRIMARY KEY (mix_id, subscription_id)
);

-- Seed the default mix from existing podcast_mixer_config values
INSERT INTO podcast_mixes (
    name,
    music_playlist_id,
    podcast_playlist_name,
    blend_ratio_music,
    blend_ratio_podcast,
    blend_lead_in,
    is_default
)
SELECT
    'Daily Drive',
    COALESCE((SELECT value FROM podcast_mixer_config WHERE key = 'music_playlist_id'), ''),
    COALESCE((SELECT value FROM podcast_mixer_config WHERE key = 'podcast_playlist_name'), 'Podcasts - Daily Drive'),
    COALESCE((SELECT value::integer FROM podcast_mixer_config WHERE key = 'blend_ratio_music'), 1),
    COALESCE((SELECT value::integer FROM podcast_mixer_config WHERE key = 'blend_ratio_podcast'), 3),
    COALESCE((SELECT value::integer FROM podcast_mixer_config WHERE key = 'blend_lead_in'), 4),
    true;

-- Link all existing subscriptions to the default mix, preserving their sort_order and enabled state
INSERT INTO podcast_mix_subscriptions (mix_id, subscription_id, sort_order, enabled)
SELECT
    (SELECT id FROM podcast_mixes WHERE is_default = true),
    id,
    sort_order,
    enabled
FROM podcast_subscriptions;

-- from 017_podcast_mix_sections.sql
-- Add section membership flags to podcast_mix_subscriptions.
-- section1_enabled: participates in the normal (sequential) playlist section (default: true, backward-compat)
-- section2_enabled: participates in the round-robin interleaved section (default: false, opt-in)
ALTER TABLE podcast_mix_subscriptions
    ADD COLUMN section1_enabled BOOLEAN NOT NULL DEFAULT TRUE,
    ADD COLUMN section2_enabled BOOLEAN NOT NULL DEFAULT FALSE;

-- from 018_headline_discovery_zones.sql
-- Replace section1_enabled/section2_enabled with a single section enum.
-- Default all existing rows to 'headline' (backward-compatible).
ALTER TABLE podcast_mix_subscriptions
    DROP COLUMN section1_enabled,
    DROP COLUMN section2_enabled,
    ADD COLUMN section TEXT NOT NULL DEFAULT 'headline'
        CHECK (section IN ('headline', 'discovery'));

-- from 019_discovery_rotation.sql
-- Track when the last episode was played per mix subscription.
-- NULL = never played = highest priority in Discovery round-robin.
ALTER TABLE podcast_mix_subscriptions
    ADD COLUMN last_episode_played_at TIMESTAMPTZ;

-- from 020_discovery_blend_ratio.sql
-- Add per-section Discovery blend ratio to podcast_mixes.
-- Defaults match the headline ratio defaults (1:3) for backward compatibility.
ALTER TABLE podcast_mixes
  ADD COLUMN discovery_blend_ratio_music   INTEGER NOT NULL DEFAULT 1,
  ADD COLUMN discovery_blend_ratio_podcast INTEGER NOT NULL DEFAULT 3;

-- from 021_sponsorblock.sql
-- migrations/021_sponsorblock.sql

-- SponsorBlock per-feed settings
ALTER TABLE podcast_feeds
    ADD COLUMN youtube_channel_url     TEXT,
    ADD COLUMN sponsorblock_enabled    BOOLEAN NOT NULL DEFAULT FALSE,
    ADD COLUMN sponsorblock_categories TEXT[]  NOT NULL DEFAULT '{"sponsor"}';

-- SponsorBlock per-episode state
ALTER TABLE podcast_episodes
    ADD COLUMN youtube_video_id       TEXT,
    ADD COLUMN sponsorblock_status    TEXT CHECK (sponsorblock_status IN (
                                        'pending', 'found', 'not_found', 'no_youtube_id'
                                      )),
    ADD COLUMN sponsorblock_segments  JSONB;

-- from 022_shuffle_music.sql
ALTER TABLE podcast_mixes
  ADD COLUMN shuffle_music BOOLEAN NOT NULL DEFAULT FALSE;

-- from 023_podcast_originals.sql
-- Add original_path: path to the preserved pre-processing file in PODCAST_ORIGINALS_DIR.
-- NULL if PODCAST_ORIGINALS_DIR is not configured or episode predates this feature.
ALTER TABLE podcast_episodes ADD COLUMN original_path TEXT;

-- Add processing_settings_hash: 16-char hex SHA-256 of audio settings at last processing time.
-- Covers: playback_speed, silence_removal_enabled, sponsorblock_enabled, sponsorblock_categories.
-- NULL until first processing completes.
ALTER TABLE podcast_episodes ADD COLUMN processing_settings_hash TEXT;

-- Add 'reprocessing' as a valid status value.
-- IF EXISTS is intentional — makes the migration safe to re-run.
ALTER TABLE podcast_episodes
    DROP CONSTRAINT IF EXISTS podcast_episodes_status_check;

ALTER TABLE podcast_episodes
    ADD CONSTRAINT podcast_episodes_status_check
    CHECK (status IN ('pending','downloading','staged','processed','completed','failed','reprocessing'));

-- from 025_drop_podcast_mixer_config.sql
-- T11: Remove legacy podcast_mixer_config KV table.
-- All config values were migrated into podcast_mixes (is_default=true) in migration 016.
-- get_mixer_config() and set_mixer_config() now delegate to the default podcast_mixes row.
DROP TABLE IF EXISTS podcast_mixer_config;

-- from 026_interlude_mix_constraints.sql
-- Guard against zero/negative blend ratios reaching blend_tracks(), which
-- can otherwise loop forever (see interlude/src/podcast.rs blend_tracks).
-- Added NOT VALID so any pre-existing invalid rows remain readable; the
-- application-level validator in podcast_config.rs rejects them at
-- execution time. Run `VALIDATE CONSTRAINT` in a later migration once any
-- legacy invalid rows (query below) are corrected.
--
--   SELECT id, name, blend_ratio_music, blend_ratio_podcast, blend_lead_in
--   FROM podcast_mixes
--   WHERE blend_ratio_music <= 0 OR blend_ratio_podcast <= 0 OR blend_lead_in < 0
--      OR discovery_blend_ratio_music <= 0 OR discovery_blend_ratio_podcast <= 0;

ALTER TABLE podcast_mixes
  ADD CONSTRAINT podcast_mixes_positive_ratios CHECK (
    blend_ratio_music > 0 AND
    blend_ratio_podcast > 0 AND
    discovery_blend_ratio_music > 0 AND
    discovery_blend_ratio_podcast > 0 AND
    blend_lead_in >= 0
  ) NOT VALID;

-- from 027_podcast_episode_tombstones.sql
-- Tombstones for episodes deleted because their file vanished from disk.
--
-- Issue #48: the only dedup in the ingestion path is
-- `ON CONFLICT (feed_id, guid) DO NOTHING`, so the episode row is the sole
-- record that an item has already been seen. When a row is hard-deleted the
-- next feed check re-inserts the item as new, re-downloads it, re-processes it
-- and re-writes it to the NAS.
--
-- The primary fix for that loop is the ingest-side age filter, which stops the
-- retention path at source. This table is the backstop for the other door:
-- remove_stale_completed_episodes(), which deletes the row when the final file
-- is missing from disk. That path has no age component, so nothing at ingest
-- can filter on it and the item would be re-downloaded indefinitely.
--
-- The truncating copy-back that used to zero NAS files (#46) was fixed in #47,
-- but a final file can still go missing for other reasons — an unavailable or
-- wrongly-mounted NAS, or manual removal — so this backstop still earns its
-- place.
--
-- Recovery: a tombstone permanently blocks re-ingestion of that (feed_id, guid).
-- To deliberately re-download a tombstoned episode, delete its row:
--   DELETE FROM podcast_episode_tombstones WHERE feed_id = $1 AND guid = $2;
--
-- Deliberately NOT written by the retention path: those tombstones would grow
-- without bound, and the age filter already removes that cause.
CREATE TABLE podcast_episode_tombstones (
    feed_id     INTEGER     NOT NULL REFERENCES podcast_feeds(id) ON DELETE CASCADE,
    guid        TEXT        NOT NULL,
    reason      TEXT        NOT NULL,
    title       TEXT,
    deleted_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (feed_id, guid)
);

-- Ingestion probes this per candidate item; the PK covers that lookup.
-- This index serves operational queries ("what got tombstoned lately, and why").
CREATE INDEX idx_podcast_episode_tombstones_deleted_at
    ON podcast_episode_tombstones(deleted_at DESC);

-- from 032_podcast_pending_purges.sql
-- Paths of podcast files Interlude has deleted that Navidrome may still list
-- as "missing". The worker's purge phase only deletes Navidrome records whose
-- path is in this table, so a mass "missing" event Interlude did not cause
-- (an unmounted NAS) can never purge anything.
--
-- navidrome_path is relative to the library root, the same form as the
-- `path` field of Navidrome's /api/missing records. Rows are removed once
-- purged, or after 7 days if the record never appeared.
CREATE TABLE podcast_pending_purges (
    navidrome_path TEXT        PRIMARY KEY,
    created_at     TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- from 033_podcast_episode_delete_requests.sql
-- A web "delete episode" click only records intent here; interlude-worker does
-- the file removal, pending-purge bookkeeping, row delete and scan. The web
-- process has no Full Disk Access, and an NFS unlink from it hangs forever
-- instead of failing (#128).
ALTER TABLE podcast_episodes ADD COLUMN delete_requested_at TIMESTAMPTZ;

CREATE INDEX idx_podcast_episodes_delete_requested
    ON podcast_episodes (delete_requested_at)
    WHERE delete_requested_at IS NOT NULL;

-- from 034_podcast_episode_delete_failures.sql
-- Failed attempts at a web-requested episode delete (#130). The worker counts
-- them and keeps the last error, so the UI can show "delete failed" with Retry
-- and Cancel instead of "deleting…" forever. It retries automatically up to
-- MAX_DELETE_ATTEMPTS (podcast_worker_cleanup.rs), then waits for the user.
ALTER TABLE podcast_episodes
    ADD COLUMN IF NOT EXISTS delete_attempts INTEGER NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS delete_error TEXT;

-- from 041_podcast_feed_removal.sql
-- #261: removing a feed is a request the worker carries out. While this is
-- set the feed is no longer checked, its episodes are deleted through the
-- normal delete-request path (files, .lrc, Navidrome purge), and the feed row
-- is deleted once no episodes are left.
ALTER TABLE podcast_feeds ADD COLUMN remove_requested_at TIMESTAMPTZ;
