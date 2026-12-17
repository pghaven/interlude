# Changelog

Releases follow `vMAJOR.MINOR.PATCH`. Images are published for x86 and ARM with
each release.

## 0.1.0 (2026-12-16)

The first public release.

- **Podcast downloads:** subscribe to feeds by search or URL; episodes are
  downloaded on a schedule, optionally sped up, trimmed of silence and of
  SponsorBlock segments, tagged with title, artwork and track numbers, and placed
  in a Navidrome library, which Interlude asks Navidrome to scan.
- **Mixes:** named mixes blend podcast episodes with a music playlist at a set
  ratio, with headline and discovery sections, written to Navidrome as playlists.
- **Sign-in with Navidrome accounts:** per-person mixes, picks and hidden
  episodes; library-wide changes for Navidrome admins only.
- **Optional transcription** with Whisper (`transcription` compose profile).
- **Docker Compose** setup with PostgreSQL 16; see `docs/setup.md`.
