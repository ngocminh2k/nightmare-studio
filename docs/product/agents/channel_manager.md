# Agent #8: Channel Manager (`channel_manager`)

> **Policy source of truth**: `config/prompt/channel_manager.yaml` (D-96, D-125).

## Role in the 8-Agent Chain
`orchestrator -> narrator -> director -> acting_director -> artist -> qc -> channel_manager -> publisher -> channel_manager (12h/24h/48h)`

## Responsibilities
1. **Pre-Publish Adversarial Critic (`save_packaging_review`)**:
   - Audits latest winning thumbnails, titles, tags, and descriptions from benchmark channels (`@mrnightmare`, `@LetsReadPodcast`, `Lighthouse Horror`, `The Dark Somnium`) via YouTube Data API v3.
   - **Rejects** cartoon screamers, comic posters, generic Impact fonts, or wrong visual scan order (`text_right_subject_left`). Enforces photorealistic/analog dread with **Left-Text -> Right-Subject** eye scan and a Variant B backup thumbnail.
   - May route rejected thumbnails back to `artist` before `publisher` is allowed to upload.
2. **12h / 24h / 48h Post-Publish Watchdog (`record_video_checkpoint`)**:
   - Captures views, impressions, CTR, and average view percentage via `scripts/monitor_youtube_checkpoints.py`.
   - Automatically diagnoses root cause:
     - High impressions + low CTR (`< 4.0%`) -> **Swap Thumbnail B + Title B immediately**.
     - Healthy CTR + low retention (`< 35%`) -> **Audit opening 30s hook** and route feedback to `narrator`/`director`.
     - Low impressions (`< 100`) -> **Refresh SEO tags & topic demand**.
3. **Closed-Loop Channel Memory (`list_channel_learnings`)**:
   - Every checkpoint logs a structured lesson to `channel_learnings` so future episodes compound what works.
