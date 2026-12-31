# MODE_BC_PARITY_AND_CONCURRENCY_SPEC — Mode B/C UI Parity, Inline Audio, Pre-20/12 Cleanup & Independent Concurrency

Status: **Approved (2027-01-01)**  
Scope: `studio-server`, `studio-pipeline`, `studio-web`, and `data/studio.db` maintenance.  
Related specs: [`STORYBOARD_VIEW_SPEC.md`](STORYBOARD_VIEW_SPEC.md), [`MODE_A_FLOW_QUOTA_SPEC.md`](MODE_A_FLOW_QUOTA_SPEC.md), [`UI_REDESIGN_2026.md`](UI_REDESIGN_2026.md), [`UI_POLISH_SPEC_2026.md`](UI_POLISH_SPEC_2026.md).

---

## 1. Unified Episode Presentation (Mode A / Mode B / Mode C) + Immediate Audio Playback

### 1.1 Goal
Every episode on `/episodes/:id`, regardless of `production_mode` (`flow` = Mode A, `code` = Mode B, `gemini` = Mode C), renders the same 6 tabs with live media:
`Tổng quan` · `Storyboard` · `Ảnh` · `Video` · `Giọng đọc` · `QC`.

No mode-specific dead-end empty states ("chỉ hỗ trợ Mode A", "Mode B chưa trả danh sách ảnh/clip", etc.) remain.

### 1.2 Backend Contract: `GET /api/episodes/{episode_id}/storyboard-view`
Preserves all existing fields and adds additive Mode B/C + audio fields:

- Top-level additions:
  - `production_mode`: normalized mode (`"flow" | "code" | "gemini"`)
  - `missing_audio_count`: `u64`
  - `master_audio_url`: `/api/media/episode/{id}/{filename}` or `null`
  - `master_video_url`: `/api/media/episode/{id}/{filename}` or `null`
  - `art_assets`: `Array<{ kind, label, filename, image_url }>` (unique images under `outputs/{id}/assets/`)
- Per-scene additions:
  - `audio_url`: `/api/media/episode/{id}/{rel}` or `null`
  - `audio_missing`: `bool`
  - `character_image_url`: `/api/media/episode/{id}/{rel}` or `null` (distinct transparent character layer from `scene_specs.spec.assets`)
  - `template`: `string`
  - `environment`: `string`
  - `subject`: `string`

Resolution order per scene (files must exist on disk):
- **Scene number**: `scene.number` → `scene.scene_number` → `index + 1` (1-based).
- **Image**: `scene.starting_frame_path` → `starting_frames.path` → `scene.asset_path` (image ext) → `scene_specs.spec.assets` (`background`, then `character`, then first string value) → `scene.background` → `starting_frames/scene-{NNN}.{png|jpg|jpeg|webp}`.
- **Character overlay**: `scene_specs.spec.assets` keys `character`, `character_open`, `character_secondary` (must differ from `image_path`).
- **Video**: `scene.video_path` → `clips_voiced/scene-{NNN}.mp4` → `clips/scene-{NNN}.mp4` → `videos/scene-{NNN}.{mp4|mov|webm}`.
- **Audio**: `scene.audio_path` → `audio/scene-{NNN}.{mp3|wav|m4a|ogg}` → `audio_story/scene-{NNN}.{mp3|wav|m4a|ogg}` → `audio_mixed/scene-{NNN}-mix.m4a` or `audio_mixed/scene-{NNN}.{mp3|wav|m4a}`.
- **Duration**: `audio_duration_seconds` → `target_duration_seconds` → `target_duration` → `spec.duration_seconds` → `null`.
- **Master audio**: first non-empty file among `full_voiceover.mp3`, `celo-turbo-full-story.mp3`, `master_synchronized_voiceover.wav`, `master_story_voiceover.wav`.

### 1.3 Backend Contract: `GET /api/episodes/{episode_id}/review` (`media` block)
- Adds `master_audio_url` (same resolver as above).
- `read_alignment_stats` adds `audio_manifest.json` fallback (`clips.len()`, `total_duration_seconds`) after `story_alignment.json` and `timeline.json`.

### 1.4 Frontend Presentation (`crates/studio-web`)
- **`Tổng quan`**: 7-step progress spine (Audio step shows `{aud_done}/{total} giọng`), compact **"Nghe giọng đọc toàn tập"** `<audio controls>` card when `master_audio_url` is available, plus 4-scene storyboard preview for all 3 modes.
- **`Storyboard`**: per-scene cards for all 3 modes showing image (+ optional transparent character overlay), `environment`/`subject` metadata, inline `<audio controls preload="none">`, and chips for image/video/audio. Filters: `Tất cả`, `Thiếu ảnh`, `Thiếu video`, `Thiếu giọng` (plus `Cần người giúp` on Mode A only).
- **`Ảnh`**: per-scene grid for all 3 modes + **"Tài sản mỹ thuật & Ảnh bìa"** card displaying thumbnails, QC frames, backgrounds, transparent characters, and props.
- **`Video`**: **"Video tổng (Master)"** player at top + **"Clip từng scene"** grid below for all 3 modes.
- **`Giọng đọc`**: accepts `?tab=gioongdoc`, `?tab=giongdoc`, or `?tab=voice`. Shows **"Giọng đọc toàn tập"** `<audio controls preload="metadata">` + coverage stats + optional acting direction summary, followed by **"Giọng đọc từng scene"** list with filters (`Tất cả`, `Có giọng`, `Thiếu giọng`), full untruncated narration, and inline `<audio controls preload="none">`.

### 1.5 Acceptance Criteria
- Mode C episode `e505c019-8d8b-4723-aeba-0788bbc72b93`: `production_mode == "gemini"`, `total_scenes == 194`, `missing_image_count == 0`, `missing_video_count == 0`, `missing_audio_count == 0`, non-null `master_audio_url` & `master_video_url`, `art_assets.len() > 0`.
- Mode B episode `d9baaf30-af09-4a82-8c5f-803db899d5bc`: `production_mode == "code"`, `total_scenes == 136`, `missing_image_count == 0`, `missing_video_count == 0`, `missing_audio_count == 0`.
- Audio endpoints return HTTP 200 with audio `Content-Type` and support Range requests.

---

## 2. Pre-2026-12-20 Episode Cleanup & Stale-Published Reconciliation

### 2.1 Safety Backup
Before any mutation, stop running `nightmare-studio` processes and create an online SQLite backup (`sqlite3.backup()`) at `data/studio.db.bak-pre-dec20-cleanup-<YYYYMMDD-HHMMSS>`.

### 2.2 Reconcile Already-Published Pre-20/12 Mode C Episodes (DO NOT DELETE)
These 6 episodes have verified `youtube_publication.json` (`youtube_video_id`), `episode_packages.publish_status='scheduled'`, master MP4, and YouTube watchdog checkpoints, so they are **retained** and reconciled to `status='published'`, `blocked_reason=''`, with any `running`/`queued` jobs marked `failed`:
- `b91f67e7-1c94-4a85-b234-1a7e3a3cc6bc`
- `38953a21-baa1-45cb-a2e9-6d5bc0e99e73`
- `87f18686-bd73-4e3a-b580-8474480753a1`
- `4770051b-451f-4cf2-a001-f87a23026cfb`
- `d01b1639-5a27-4e2e-b8e7-557d344a6b63`
- `947e4076-0f0d-4097-8a8f-63e1862ecff4`

### 2.3 Delete Unfinished Pre-20/12 Episodes
Delete these 6 episodes (none have master video or YouTube publication) along with dependent rows and `data/outputs/<id>` directories:
- `4cf20a30-e822-4415-b5f4-d1948edcab59` (`flow`, `audio_ready`, created `2026-11-11`)
- `67889d89-c8f2-4248-b06b-f8b4eb974475` (`code`, `discovered`, created `2026-12-14`)
- `de76c161-10f1-4a89-9b5d-76abe2819877` (`code`, `discovered`, created `2026-12-14`)
- `ec20c37d-8d05-44ab-a3a2-a64b8851e5d2` (`code`, `discovered`, created `2026-12-15`)
- `a1525437-7124-4f3f-939b-304f1c9cc173` (`gemini`, `awaiting_asset_review`, created `2026-12-17`)
- `ad9365eb-270f-4a78-b82b-c9294bd1a889` (`gemini`, `awaiting_asset_review`, created `2026-12-17`)

### 2.4 Acceptance Criteria
- Total episodes remaining: `26`.
- Unfinished episodes created before `2026-12-20` (not in `awaiting_final_review`, `final_approved`, `published`, `completed`, `scheduled`): `0`.
- All 6 reconciled episodes have `status='published'`, `blocked_reason=''`, and `0` active jobs.
- Zero **new** foreign-key violations (`fk_after - fk_before == ∅`); pre-existing channel-wide `channel_learnings` (`episode_id = ''`) and legacy `58cdd83e` orphan rows are left untouched.

---

## 3. Mode A ↔ Mode C (and Mode B) Independent Concurrency

### 3.1 Per-Mode Pipeline Lanes
Replace the single global `pipeline_guard` / `pipeline_owner` in `AppState` with per-mode lanes (`flow`, `code`, `gemini`):
- `mode_pipeline_guards: Arc<HashMap<String, Arc<Mutex<()>>>>`
- `mode_pipeline_owners: Arc<std::sync::Mutex<HashMap<String, String>>>`
- `normalize_pipeline_mode(mode)` maps `"code"` → `"code"`, `"gemini"` → `"gemini"`, empty or other → `"flow"`.
- Same-mode concurrency stays **1** (`pipeline_busy` gate / `409 Conflict`).
- Cross-mode concurrency is **fully independent**: Mode A (`flow`) never waits on Mode C (`gemini`) or Mode B (`code`) across:
  - `POST /api/episodes/{id}/resume`
  - `POST /api/episodes/mode-c` (`spawn_mode_c_pipeline`)
  - `POST /api/schedule/run` and cron `production_scheduler_tick`
  - `quota_worker_tick` (only checks running jobs on `flow` episodes and acquires the `"flow"` lane)
  - `recovery_worker_tick` and `spawn_recovery_worker` (evaluates and runs each free mode concurrently; detached spawns prevent a slow Mode C run from blocking Mode A ticks)
  - `process_one_queued_batch_step` (checks running jobs and locks only the batch's mode lane)
  - `build_automation_block` (reads `pipeline_owner_for_mode(mode_key)`)

### 3.2 Published Episode Guard
- `AppState::episode_has_publication(episode_id)` checks both `youtube_publication.json` (`youtube_video_id` non-empty) and `episode_packages` (`publish_status` in `scheduled`/`published` or `publication.youtube_video_id` non-empty).
- `classify_snapshot` treats any episode with `has_publication == true` as `EpisodeActivityClass::Terminal`, preventing `quota_worker`, `recovery_worker`, `batch_worker`, or the scheduler from re-running already-published episodes even if their status is stale.

### 3.3 Narrow Local GPU TTS Guard
Inside `JobRunner::run_audio` (`crates/studio-pipeline/src/jobs.rs`), a process-wide `tokio::sync::Mutex<()>` serializes requests **only** when `provider.name().eq_ignore_ascii_case("voice_studio")` (protecting the 4 GB local GPU without serializing cloud CeloAI TTS or any non-TTS stage).

### 3.4 Acceptance Criteria
- Scheduler runs Mode A (`flow`) and Mode C (`gemini`) in parallel when triggered in the same tick.
- `POST /api/episodes/{flow_ep}/resume` returns `202` while Mode C holds the `"gemini"` lane; a second Mode C resume returns `409`.
- `quota_worker_tick` and `recovery_worker_tick` both advance Mode A while Mode C has a running job and holds the `"gemini"` lane.
- `recovery_worker_tick` skips episodes whose `youtube_publication.json` indicates they are already published even if DB status is stale (`assets_ready`).
