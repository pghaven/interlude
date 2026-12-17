# Setting up Interlude

This guide takes you from nothing to a working Interlude with Docker. It was
tested with Navidrome 0.65.0 on Docker with Compose; Interlude needs Navidrome
0.59.0 or newer (multiple libraries, and scanning one library at a time).

## 1. Navidrome

Interlude writes podcast episodes into a folder that Navidrome scans as its own
library, then asks Navidrome to scan it.

1. **Create a folder for podcasts** that both Navidrome and Interlude can reach,
   for example `/srv/podcasts`, and mount it into Navidrome's container (for
   example at `/podcasts`).
2. **Add it as a library in Navidrome:** Settings > Libraries > Create, with the
   path as Navidrome sees it (`/podcasts` in the example). Tick **Default for New
   Users** so people added later can see it.
3. **Note the library's id:** open the library in Settings > Libraries; its id is
   the number at the end of the page address (`.../#/library/2` means id 2).
4. **Give existing users access:** in Settings > Users, give each person who
   should see podcasts access to the Podcasts library. Someone without it can
   still sign in to Interlude, and sees "Your Navidrome account can't see the
   Podcasts library" until an admin grants it and they sign in again.
5. **An admin account for Interlude.** Interlude uses one Navidrome admin login
   (`NAVIDROME_USERNAME`) to trigger library scans and to remove Navidrome's
   records of episodes it has deleted. It can be your own admin account or one
   made for Interlude.

## 2. Settings (`.env`)

Copy `.env.example` to `.env`. Every setting is described there; these are the
ones you set:

| Setting | What to put |
|---|---|
| `NAVIDROME_BASE_URL` | Navidrome's address as the containers reach it. Navidrome on the same machine: `http://host.docker.internal:4533` (on Linux, Navidrome must listen on more than `127.0.0.1` for the containers to reach it). Use `https://` if it has TLS (an `http://` address that redirects is rejected). |
| `NAVIDROME_USERNAME`, `NAVIDROME_PASSWORD` | The admin login from step 1.5. |
| `NAVIDROME_PODCAST_LIBRARY_ID` | The library id from step 1.3. Required: Interlude asks Navidrome to scan only this library after each change and never scans without it, and it uses it to tell people who cannot see the library. |
| `NAVIDROME_PODCAST_LIBRARY_PATH` | The library's path as Navidrome sees it (default `/podcasts`). |
| `NAVIDROME_PODCAST_PATH` | The same folder on this machine. The containers mount it at `/data/podcasts`. They run as uid 1000, so it must be writable by uid 1000. |
| `INTERLUDE_SECRET_KEY` | A fresh key: `openssl rand -base64 32`. See below. |

Optional groups in `.env.example`:

- **Downloads:** how often feeds are checked, how many episodes and how old, retries and timeouts. These are the install's defaults; an admin can change them per feed in the UI.
- **Purging missing records:** `NAVIDROME_PURGE_MISSING_PODCASTS` is `dry-run` by default (it only logs what it would remove). Set it to `live` once you trust it. `NAVIDROME_PURGE_MISSING_MAX` refuses to remove anything when more records than that look missing at once, as they do when a share is unmounted.
- **Web address:** `INTERLUDE_PORT` (default 3331) and `INTERLUDE_BIND` (default `127.0.0.1`, this machine only; `0.0.0.0` for your network, behind HTTPS).
- **API key:** `INTERLUDE_API_KEY` is only for scripts. A request with `Authorization: Bearer <key>` acts as the `NAVIDROME_USERNAME` account. Leave it unset if you do not need it; set but empty is refused.
- **Images:** `INTERLUDE_IMAGE` and `INTERLUDE_TRANSCRIBER_IMAGE` name the images compose uses (this release's published ones by default).
- **Navidrome connection:** `NAVIDROME_INSECURE_TLS=true` accepts a certificate that does not match the address (a self-signed Navidrome); `NAVIDROME_SUBSONIC_VERSION` is the Subsonic API version Interlude announces (1.16.1 suits Navidrome); `HTTP_TIMEOUT_SECS` is how long a call to Navidrome may take.
- **Transcriber limits** (with the profile on): `WHISPER_MODEL`, `MODEL_IDLE_TIMEOUT_SECS` (when an idle model leaves memory), and `TRANSCRIBER_CPU_LIMIT`, `TRANSCRIBER_MEM_LIMIT` and `TRANSCRIBER_OMP_THREADS` in compose.
- Settings marked "native runs only" in `.env.example` do nothing under Docker.

If Navidrome's name only resolves on your machine or network (not through
public DNS), add it to `extra_hosts` for the `interlude` and `interlude-worker`
services in `docker-compose.yml`, as `"navidrome.example:host-gateway"`.

### The secret key

`INTERLUDE_SECRET_KEY` seals each person's Navidrome session token. Generate it
once with `openssl rand -base64 32` and keep it:

- Changing it signs everyone out (their next request asks them to sign in again).
- Keep it out of the repository, screenshots and logs; `.env` is ignored by git.
- Compose refuses to start without it and says so.

## 3. Start it

```bash
docker compose up -d
docker compose ps
```

`docker compose up -d` pulls this release's published images. `migrate` runs once
and exits 0; `postgres`, `interlude` and `interlude-worker` keep running. To build
the images from your checkout instead (for example after changing the code), run
`docker compose up -d --build`; the first build compiles Interlude, a few minutes
on a fast machine.

Open `http://localhost:3331` and sign in with a Navidrome username and password.
On `localhost`, use Chrome or Firefox: the session cookie is `Secure`, which they
accept on `localhost` and some other browsers do not.

- Each person's first sign-in creates their account in Interlude and a mix
  called "Daily Drive".
- **Navidrome admins** choose a feed's settings (speed, silence removal,
  transcription, retention and so on), change or remove feeds, and delete
  episodes, since those change the library for everyone. Everyone else can add
  feeds (with the install's defaults), build mixes and pick podcasts. Admin
  rights are checked with Navidrome at each such action.
- A session lasts 30 days. If Navidrome refuses someone's login (a changed
  password, or an account removed or disabled), Interlude signs them out on every
  device.
- Until the first episode arrives, the worker logs "skipping stale episode
  cleanup: /data/podcasts is empty"; that is expected on a new install.

Add a feed in **Podcast Downloads** (search, or paste a feed URL). The worker
checks every 5 minutes: episodes appear in the library folder, and in Navidrome
after the scan Interlude asks for. Then, in **Podcast Mixer**, add the podcast to a
mix, pick a music playlist, and press **Update Playlist**: the mix appears as a
playlist in Navidrome.

Interlude only fetches feeds and episodes from public addresses; a feed on your
own network is refused.

## 4. A reverse proxy (for other devices)

To use Interlude from phones and other computers, put it behind an HTTPS reverse
proxy (the one in front of Navidrome will do):

- **Serve HTTPS.** The session cookie is `Secure`, so browsers send it only over
  HTTPS.
- **Pass the `Host` header through unchanged.** Once someone is signed in, every
  change from a browser that does not send `Sec-Fetch-Site` is checked by
  comparing `Origin` with `Host`; a proxy that rewrites `Host` makes every such
  request look cross-site, and it is refused.
- Point the proxy at port 3331. Set `INTERLUDE_BIND=0.0.0.0` if the proxy runs on
  another machine or in a container of its own: either way it cannot reach a port
  bound to `127.0.0.1`.

## 5. Transcription (optional)

Episodes can be transcribed with Whisper into `.lrc` files next to the audio. The
transcriber is a separate service, off by default because its image is about
3 GB and it uses up to 1.6 GB of memory while transcribing.

1. Add `COMPOSE_PROFILES=transcription` to `.env` and run `docker compose up -d`.
   With it in `.env`, every later `docker compose` command (upgrades, `down`)
   includes the transcriber; starting it once with `--profile transcription`
   instead would leave it out of those.
2. Then, as an admin, switch transcription on for a feed.

If transcription is on for a feed while the transcriber is not running, nothing
else is affected: episodes still download and reach Navidrome, and each one logs a
warning every 5 minutes until the transcriber is up.

The image uses Whisper's `small` model. For another model, set `WHISPER_MODEL`
(`tiny`, `small`, `medium`) in `.env` and build the transcriber yourself:
`docker compose --profile transcription build transcriber`.

## 6. Upgrading

Interlude follows `vMAJOR.MINOR.PATCH` releases; see `CHANGELOG.md`.

```bash
git pull
docker compose pull
docker compose up -d
```

`git pull` brings the compose file naming the new release's images; `pull` fetches
them. If you use transcription, keep `COMPOSE_PROFILES=transcription` in `.env` so
the transcriber is updated too. Migrations run automatically at start (the `migrate`
service). A migration
cannot be undone automatically, so back up the database first:
`docker compose exec -T postgres pg_dump -U postgres interlude > interlude.sql`.

Every public release starts from 0.1.0, so no install needs anything more than the
steps above.
