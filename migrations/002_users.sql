-- Multi-user (#20), stage 1: users, sessions, per-user hides and owners.

CREATE TABLE interlude_users (
    id                 SERIAL PRIMARY KEY,
    navidrome_username TEXT NOT NULL UNIQUE,
    is_admin           BOOLEAN NOT NULL DEFAULT false,
    created_at         TIMESTAMPTZ NOT NULL DEFAULT now(),
    last_login_at      TIMESTAMPTZ
);

CREATE TABLE interlude_sessions (
    id_hash                 TEXT PRIMARY KEY,
    user_id                 INTEGER NOT NULL REFERENCES interlude_users(id) ON DELETE CASCADE,
    subsonic_credential_enc BYTEA NOT NULL,
    can_see_podcasts        BOOLEAN NOT NULL DEFAULT true,
    created_at              TIMESTAMPTZ NOT NULL DEFAULT now(),
    expires_at              TIMESTAMPTZ NOT NULL
);

CREATE TABLE podcast_episode_hides (
    user_id           INTEGER NOT NULL REFERENCES interlude_users(id) ON DELETE CASCADE,
    navidrome_song_id TEXT NOT NULL,
    created_at        TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (user_id, navidrome_song_id)
);

ALTER TABLE podcast_mixes         ADD COLUMN user_id INTEGER REFERENCES interlude_users(id) ON DELETE CASCADE;
ALTER TABLE podcast_subscriptions ADD COLUMN user_id INTEGER REFERENCES interlude_users(id) ON DELETE CASCADE;

-- NULLS NOT DISTINCT: until stage 4, existing code inserts rows with user_id NULL,
-- and these keep today's global uniqueness for unowned rows.
ALTER TABLE podcast_mixes DROP CONSTRAINT podcast_mixes_name_key;
CREATE UNIQUE INDEX podcast_mixes_user_name ON podcast_mixes (user_id, name) NULLS NOT DISTINCT;

DROP INDEX podcast_mixes_one_default;
CREATE UNIQUE INDEX podcast_mixes_one_default_per_user ON podcast_mixes (user_id) NULLS NOT DISTINCT WHERE is_default;

ALTER TABLE podcast_subscriptions DROP CONSTRAINT podcast_subscriptions_album_id_key;
CREATE UNIQUE INDEX podcast_subscriptions_user_album ON podcast_subscriptions (user_id, album_id) NULLS NOT DISTINCT;
