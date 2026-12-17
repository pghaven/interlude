# Interlude

[![CI](https://github.com/pghaven/interlude/actions/workflows/ci.yml/badge.svg)](https://github.com/pghaven/interlude/actions/workflows/ci.yml)

Interlude is a podcast manager for [Navidrome](https://www.navidrome.org/). It
subscribes to podcast feeds, downloads and tidies the episodes, and puts them in
a Navidrome library. It then blends podcast episodes with your music into
Navidrome playlists, so a drive or a run gets the latest episodes of your shows
with songs in between, in any Subsonic app.

![The mixer: a mix's playlist and its settings](docs/images/mixer.png)

![Downloads: subscribed feeds and their episodes](docs/images/downloads.png)

- **Downloads.** Episodes are fetched on a schedule and can be sped up, have
  silence removed, have SponsorBlock segments cut, and be transcribed with
  Whisper. Artwork, titles and track numbers are written into the files.
- **Mixes.** Each named mix interleaves podcast episodes with tracks from a
  music playlist at a set ratio, with headline and discovery sections. Discovery
  podcasts rotate by when you last played them in Navidrome.
- **Everyone signs in with their Navidrome account** and gets their own mixes,
  picks and hidden episodes.

## What it needs

- **Navidrome 0.59.0 or newer** (multiple libraries and scans of one library), with an admin account for
  Interlude. Interlude uses it to scan the podcast library after a change and to
  clear Navidrome's records of episodes it has removed.
- **A Podcasts library in Navidrome**, on a folder Interlude can write to. Every
  person who should see podcasts needs access to that library in Navidrome.
- **Docker with Compose 2.20 or newer.** Postgres comes with it.
- To use it from other devices: an HTTPS reverse proxy (the session cookie is
  `Secure`).

## What it does not do

- It is not a player: you listen in Navidrome or any Subsonic app.
- It does not manage music; it only reads your Navidrome playlists.
- It does not work without Navidrome.
- It does not run on its own outside Docker unless you build and run it
  yourself (see Development).

> Interlude is built for my own use and shared as is. Issues are welcome, but
> there is no promise of support.

## Quick start

```bash
git clone https://github.com/pghaven/interlude && cd interlude
cp .env.example .env
#   set NAVIDROME_BASE_URL, NAVIDROME_USERNAME, NAVIDROME_PASSWORD (an admin),
#   NAVIDROME_PODCAST_LIBRARY_ID, NAVIDROME_PODCAST_PATH (the library's folder),
#   and INTERLUDE_SECRET_KEY (openssl rand -base64 32)
docker compose up -d
```

Then open `http://localhost:3331` and sign in with your Navidrome username and
password. For a trial on `localhost`, use Chrome or Firefox: they accept the
`Secure` session cookie there, and some other browsers do not. For real use, put
Interlude behind HTTPS.

Transcription is optional and off by default: it needs a 3 GB image. To use it, add
`COMPOSE_PROFILES=transcription` to `.env` and run `docker compose up -d` again,
before switching it on for a feed.

[`docs/setup.md`](docs/setup.md) covers the Navidrome side, the reverse proxy,
every setting, transcription and upgrades. [`CHANGELOG.md`](CHANGELOG.md) lists
the changes in each release.

## How it's built

- **One Rust crate, two programs, one database.** `interlude serve`
  ([`src/web/`](src/web/mod.rs), axum) is the web UI and API;
  `interlude-worker` ([`src/bin/interlude_worker.rs`](src/bin/interlude_worker.rs))
  runs the download pipeline every 5 minutes as a sequence of phases, each of
  which logs its failure and lets the cycle go on
  ([`src/worker_phases.rs`](src/worker_phases.rs)). They never call each other:
  PostgreSQL is the only coordination. Whisper runs as a small Python service
  ([`transcriber/`](transcriber/transcription_service.py)).
- **Sign-in through Navidrome.** The password is checked by Navidrome and never
  stored; Interlude keeps a Subsonic token sealed with a server key, and talks to
  Navidrome as each person, so their own playlists and plays are used
  ([`src/web/session.rs`](src/web/session.rs)). Admin actions are checked with
  Navidrome live, so a role taken away there counts at once.
- **Careful with the library.** A file in the library is never rewritten in
  place: changes are made on a local copy, checked, and swapped in
  ([`src/podcast_worker_renumbering.rs`](src/podcast_worker_renumbering.rs)), a
  lesson from a network share that once left files zero-filled. Removing
  Navidrome's records of deleted episodes is refused when too many look missing
  at once, as they do when a share is unmounted.
- **Feeds are untrusted.** Anyone signed in can add a feed, so every fetch of a
  feed-supplied URL refuses private and local addresses, through DNS and every
  redirect ([`src/common/safe_fetch.rs`](src/common/safe_fetch.rs)).
- **Tested against a real database.** Besides the unit tests, CI runs database
  tests against a throwaway PostgreSQL 16
  ([`src/db_tests.rs`](src/db_tests.rs)), checks that the migrations build
  exactly the expected schema
  ([`migrations/baseline-schema.txt`](migrations/baseline-schema.txt)), and
  every new test is first seen failing.
- **A strict browser policy.** Every page carries a Content-Security-Policy with
  no inline script, and tests keep it that way.

## Development

```bash
cargo build
cargo test            # database tests are ignored without the test Postgres
cargo run --bin interlude -- serve --port 3001
cargo run --bin interlude-worker
```

Settings come from the environment or `.env` (see `.env.example`). Running
natively needs PostgreSQL 16 and `ffmpeg` on the `PATH`.
