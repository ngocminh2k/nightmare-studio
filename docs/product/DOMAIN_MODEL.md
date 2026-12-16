# Nightmare Studio — Domain Model

**Status:** Draft for Product Owner review · 2026-12-13
**Nguồn:** `PRODUCT_DECISIONS.md` (D-01…D-38) + hiện trạng đã verify trong `data/studio.db`.

> Đặc tả này **mô tả** domain model mới. Chưa có migration nào được viết. Schema hiện tại được giữ nguyên cho tới khi PO duyệt.

---

## 1. Quan hệ tổng thể

```
Project (1 channel)
├── ChannelBible          lore, narrative identity, art direction, style tokens
├── Protagonist           đúng 1 (characters.is_protagonist)
├── Characters            thư viện dùng chung
├── Environments          thư viện dùng chung
├── Props                 thư viện dùng chung
├── Voices                voice profile (1:1 với character, có thể nhiều voice/char)
├── MusicTracks           thư viện nhạc nền
├── SfxLibrary            thư viện sound effects
├── StoryArcs             gom nhiều Episode (optional)
├── CanonEntries          timeline / knowledge / relationships / unresolved
├── CompetitorChannels    kênh đối thủ + metrics
├── Schedules             lịch đăng do Agent lập
└── Episodes (N)
    ├── Scenes (N)           narration, shot, prompts, durations
    │   ├── StartingFrame (1)  ảnh nền tảng của scene
    │   ├── Audio (1)          narration clip
    │   ├── MusicCue / SfxCue
    │   └── VideoClip (1)      render từ mode A hoặc B
    ├── AgentDecisions (N)     agent đã quyết định gì, vì sao
    ├── AgentActions (N)       audit hành động
    ├── Jobs (N) → JobEvents
    ├── Reviews (N)            log quyết định, actor = agent|user
    └── Publications (N)       YouTube upload + metrics theo thời gian
```

## 2. Entity định nghĩa

### 2.1 Project — 1 YouTube channel (D-04)
| Field | Ghi chú |
|---|---|
| `id`, `name` | |
| `description` | |
| `lore` | **Tách khỏi `brand_bible`** — lore là thế giới truyện |
| `narrative_identity` | cách kể chuyện riêng của kênh |
| `continuity_rules` | luật continuity (D-05) |
| `art_direction` | JSON: style tokens, palette, lighting, grain (D-11) |
| `content_strategy` | JSON: cadence, target length, format policy (agent cập nhật) |
| `visual_style_id` | trỏ tới style preset dùng chung |
| `brand_bible` | **giữ lại** làm field tự do (migration không cần xoá dữ liệu) |

> `content_strategy` là nơi Agent (D-35) được phép ghi. `lore`, `protagonist`, `art_direction` là nơi Agent **không** được ghi (R-ANL-05).

### 2.2 Character (D-18, D-33, **D-80**)
| Field | Ghi chú |
|---|---|
| `id`, `project_id` | thuộc Project, không bao giờ dùng chung giữa Project |
| `name`, `role` | `protagonist` \| `antagonist` \| `supporting` \| `minor` |
| `appearance` | mô tả ngoại hình (dùng cho image prompt) |
| `personality` | mô tả tính cách (dùng cho script prompt) |
| `backstory` | |
| `voice_profile_id` | trỏ tới Voice |
| `reference_images` | JSON list path — dùng cho character reference |
| `is_protagonist` | **ràng buộc: đúng 1 per Project** |
| `is_primary_antagonist` | **đúng 1 per Project** (D-80) — phản diện chính |
| `image_asset_id` | trỏ tới ảnh RGBA PNG của nhân vật trong bộ Mode B (D-80, D-83) |

**Ràng buộc**: `UNIQUE(project_id) WHERE is_protagonist = 1` và `UNIQUE(project_id) WHERE is_primary_antagonist = 1`.

**Quy mô (D-80):** Mode B dùng **12 nhân vật có hồ sơ** mỗi Project: 1 protagonist + 1 phản diện chính + 10 nhân vật phụ. Mỗi nhân vật có **quan hệ với nhau** — không phải bộ ảnh trang trí. Bộ nền: số chưa chốt (D-81), tái dùng theo Project (D-79).


### 2.3 Voice
| Field | Ghi chú |
|---|---|
| `id`, `project_id` | |
| `voice_id` | id của TTS provider (`mrkane`, ...) |
| `speed`, `pitch`, `num_step`, `guidance_scale` | preset (Rule 4 AGENTS.md) |
| `language` | `en` |
| `warm_dsp` | bool — có bật warm chain không |

> Preset `mrkane` phải giữ nguyên: num_step=32, guidance=2.0, en, speed=0.88.

### 2.4 Environment, Prop (D-18)
| Field | Ghi chú |
|---|---|
| `id`, `project_id`, `name` | |
| `description` | mô tả dùng cho image prompt |
| `reference_images` | JSON list path |

### 2.5 StoryArc (D-07, optional)
| Field | Ghi chú |
|---|---|
| `id`, `project_id`, `title`, `summary` | |
| `status` | `planning` \| `active` \| `concluded` |

Episode thuộc arc hoặc không (`story_arc_id` nullable). **Không phải tầng bắt buộc** (D-06).

### 2.6 Episode
| Field | Ghi chú | So với hiện tại |
|---|---|---|
| `id`, `project_id`, `title` | | có |
| `source_url`, `source_text` | | có |
| `status` | | có — nhưng bỏ các `awaiting_*` bắt buộc (R-PIPE-02) |
| `script_draft`, `script_final` | | có |
| `storyboard_json` | | **giảm dần** → `scenes` table (R-DOM-05) |
| `production_mode` | `flow` \| `code` — **cố định cả vòng đời tập** (D-32, R-MODA-03) | **mới** |
| `story_arc_id` | nullable | **mới** |
| `content_angle` | chủ đề mà Agent chọn + bằng chứng | **mới** |
| `scheduled_publish_at` | | **mới** |
| `published_at` | | **mới** |
| `youtube_video_id` | | **mới** |
| `cost_total` | | có — giữ, sẽ dùng thật |
| `blocked_reason` | ví dụ `no_flow_credits` (D-32) | **mới** |

### 2.7 Scene (R-DOM-05)
| Field | Ghi chú |
|---|---|
| `id`, `episode_id`, `number` | |
| `narration` | |
| `character_id` | nullable — dùng để chọn voice (R-AUD-02) |
| `shot_type`, `transition` | |
| `target_duration_seconds` | 3–5s theo D-12 |
| `image_prompt`, `motion_prompt` | |
| `beat`, `mood` | dùng cho chọn music/SFX |
| `actual_duration_seconds` | |
| `audio_path`, `video_path`, `thumbnail_path` | đường dẫn cục bộ |

> `asset_path` (ảnh upload) **bị thay** bằng quan hệ `starting_frames` (R-SF-03).

### 2.8 StartingFrame (D-20, R-SF-01, cập nhật D-56)
| Field | Ghi chú |
|---|---|
| `id`, `episode_id`, `scene_number` | **1:1 với scene** |
| `path`, `prompt` | |
| `provider`, `model` | `provider='antigravity'`, `model='nano-banana-3'` (D-56) |
| `mode` | `flow` \| `code` |
| `submitted_by` | `agent` — **ảnh luôn do agent nộp** (D-57); `studio` chỉ dành cho ảnh upload tay |
| `submitted_at` | mốc thời gian agent nộp |
| `status` | `pending` \| `generated` \| `regenerated` \| `failed` \| `approved` — **không còn chặn pipeline** (D-24). Scene chưa có ảnh = `pending` (không phải `failed`) (D-60) |
| `regeneration_count` | có |
| `metadata_json` | hash/kích thước để chống nộp trùng (R-SF-06) |

**Bỏ `approved_at` semantics** — status `approved` chỉ còn là thông tin hậu kiểm, không chặn gì.

> **Sau D-57 bảng này không còn phân biệt nguồn ảnh theo mode** — cùng một schema cho cả hai mode.

### 2.9 Audio, MusicCue, SfxCue, VideoClip
- `Audio`: `scene_id`, `path`, `duration_seconds`, `voice_id`, `kind` (`narration`\|`dialogue`)
- `MusicCue`: `episode_id`, `scene_id` nullable, `track_id`, `start`, `duration`, `gain_db`
- `SfxCue`: `scene_id`, `sfx_id`, `offset`, `gain_db`
- `VideoClip`: `scene_id`, `path`, `mode`, `duration_seconds`, `render_status`

### 2.10 AgentDecision (D-24, D-35, R-PIPE-03)
| Field | Ghi chú |
|---|---|
| `id`, `project_id`, `episode_id` nullable | |
| `actor` | `agent` \| `user` |
| `decision_type` | `topic_selection` \| `strategy_change` \| `format_toggle` \| `regenerate` \| `publish_schedule` \| `budget` \| … |
| `rationale` | **bắt buộc** |
| `evidence_json` | số liệu tham chiếu |
| `evidence_strength` | `weak` \| `moderate` \| `strong` — gate R-ANL-04 |
| `applied` | bool — có thực sự áp dụng không |

### 2.11 AgentAction (R-AGT-04) — audit
`id`, `decision_id`, `action_type`, `target`, `payload_json`, `cost`, `started_at`, `finished_at`, `result`.

### 2.12 Feedback (I-03)
`id`, `project_id`, `episode_id` nullable, `text`, `created_at`, `agent_response_decision_id` nullable.

### 2.13 CompetitorChannel + CompetitorMetrics (D-27, R-ANL-02)
- `CompetitorChannel`: `id`, `project_id`, `channel_id`, `title`, `channel_url`, `topic`, `discovered_at`, `active`
- `CompetitorMetrics`: `id`, `competitor_channel_id`, `video_id`, `title`, `views`, `published_at`, `fetched_at`

### 2.14 VideoMetric (R-ANL-01)
`id`, `publication_id`, `fetched_at`, `impressions`, `ctr`, `average_view_duration_seconds`, `retention_curve_json`, `watch_time_minutes`, `subs_gained`, `likes`, `comments`.

### 2.15 Publication + Schedule (D-15, D-36)
- `Publication`: `id`, `episode_id`, `platform` (`youtube`), `video_id`, `url`, `title`, `description`, `tags_json`, `thumbnail_path`, `privacy`, `playlist_id`, `scheduled_at`, `published_at`, `format` (16:9 / 9:16)
- `Schedule`: `id`, `project_id`, `planned_for`, `episode_id` nullable, `angle`, `rationale`, `status` (`planned`\|`in_progress`\|`published`\|`skipped`)

### 2.16 CanonEntry (D-34, R-DOM-03)
| Field | Ghi chú |
|---|---|
| `id`, `project_id`, `episode_id` nullable | |
| `kind` | `timeline` \| `character_knowledge` \| `relationship` \| `unresolved_mystery` \| `object` \| `injury` |
| `subject_character_id` | nullable |
| `content` | |
| `visibility` | `canon` \| `draft` — **canon mới chỉ được ghi khi tập hoàn tất** |
| `effective_from_episode` | |

**Quy tắc**: sau khi Episode đạt `published`, Agent sinh canon entries từ nội dung tập đó.
⚠️ **Tập sau KHÔNG đọc toàn bộ canon để đưa vào prompt** — canon là append-only, đọc hết sẽ vỡ context sau vài tập (nguyên nhân "tập B quên tập A").
Tập sau đọc **`character_digest_entries` `status='current'`** (§2.23) để biết nhân vật đã trải qua gì; chỉ đọc `canon_entries` khi cần tra lại chi tiết tại một chỗ cụ thể.

### 2.17 Job / JobEvent — giữ nguyên, mở rộng
- `jobs`: thêm `stage`, `attempt`, `parent_job_id`, `idempotency_key`, `agent_decision_id` nullable.
- Giữ `queued|running|completed|failed`.
- Thêm trạng thái `blocked` (D-32) và `skipped`.

### 2.18 ProjectStrategy — lớp config trung gian (D-48, R-AGT-05)

**Đây là nơi duy nhất Agent được ghi chiến lược.** Tương ứng `config/strategy.yaml` (mặc định) + bảng này (ghi đè theo Project).

| Field | Ghi chú |
|---|---|
| `id`, `project_id` | unique per project |
| `target_duration_seconds` | mặc định **900** (15 phút) — D-43 |
| `target_scene_seconds_min` / `_max` | 3 / 5 — D-12 |
| `quality_threshold` | mặc định **8.0** — D-46, R-BUD-04 |
| `publish_cadence_days` | chưa chốt giá trị — đọc từ config |
| `formats_enabled_json` | `["16:9","9:16"]`; **16:9 luôn bật** — D-47, I-10 |
| `pacing_params_json` | |
| `prompt_templates_json` | hook / ending / narrator |
| `budget_caps_json` | cap credit Flow/tập (~900), cap re-render (30%), cap quota ảnh, cap publish/tuần — D-43…D-45 |
| `updated_at`, `updated_by` (`agent`\|`user`), `agent_decision_id` nullable | Mọi lần ghi phải có decision |

**Quy tắc**: code chỉ **đọc** bảng này, không hardcopy giá trị. `.env` chỉ chứa hạ tầng (model id, port, key) — không chứa chiến lược.

### 2.19 QualityReport — QC per-scene (D-46, R-BUD-03, I-08)

| Field | Ghi chú |
|---|---|
| `id`, `episode_id` | |
| `overall_score` | blind 5 dimension, hiện là `app/quality_gate.py` |
| `threshold` | snapshot ngưỡng đã dùng (để audit sau này) |
| `scene_scores_json` | **danh sách `{scene_number, score, dimension_scores}`** — cơ sở để chọn scene re-render |
| `method` | `heuristic` \| `llm` \| `hybrid` — OQ-10 |
| `created_at` | |

Bắt buộc có `scene_scores_json` — không có thì không re-render có chọn lọc được.

### 2.20 BudgetLedger — theo dõi chi phí (R-BUD-01…05)

| Field | Ghi chú |
|---|---|
| `id`, `episode_id`, `mode` (`flow`\|`code`) | **Hai mode tách bảng ghi riêng, không gộp đơn vị** (I-06) |
| `flow_credits_spent` | Mode A: 1 credit/giây (D-44) |
| `flow_credits_estimated` | |
| `image_quota_spent` | Mode B: số ảnh Antigravity đã tiêu |
| `rerender_seconds` | Tổng giây re-render do QC — cap 30% (D-45) |
| `llm_tokens_spent`, `tts_seconds` | |
| `updated_at` | |

### 2.21 CompetitorChannel — bổ sung trường nguồn (D-42)
- `CompetitorChannel`: thêm `source` (`firecrawl` \| `youtube_api`), `source_ref` (url/query đã dùng).
- `CompetitorMetrics`: thêm `source`, `confidence`.
- **Dữ liệu Firecrawl không được sinh `evidence_strength='strong'`** — độ tin cậy thấp hơn API.

### 2.22 AgentTask — hàng đợi việc cho agent (D-55, R-AGT-08)
Bảng nhỏ: studio ghi "việc cần agent làm", agent đọc khi mở session. Đây là **cầu nối** giữa studio (luôn chạy) và agent (chỉ chạy khi có session).

| Field | Ghi chú |
|---|---|
| `id`, `project_id`, `episode_id` nullable | |
| `task_type` | `review_metrics` \| `strategy_review` \| `regenerate_frames` \| `regenerate_scenes` \| `fix_qc` \| `research_topic` \| … |
| `payload_json` | dữ liệu cần cho task (episode id, scene numbers, metrics…) |
| `status` | `pending` \| `in_progress` \| `done` \| `skipped` |
| `priority` | số nguyên, cao trước |
| `created_at`, `claimed_at`, `completed_at` | |

> **Đã chốt (D-59):** studio ghi task, agent đọc qua MCP `list_pending_tasks`. Routine chạy bằng **`/schedule` cron trong phiên LOCAL Antigravity** (chạm được MCP studio local). ⇒ Vòng học tự động **chạy khi còn phiên local mở**; hết phiên ⇒ task nằm trong hàng đợi chờ phiên sau (I-19).
> **`/automation` (cloud Remote Agents) không dùng** cho tác vụ cần studio local — không có đường cloud→local tới `127.0.0.1`.

### 2.23 CharacterDigestEntry — trí nhớ nhân vật (D-83…D-86, R-DOM-04)

**Vấn đề gốc (đã xác minh):** `canon_entries` là append-only. Sau vài tập, đọc toàn bộ canon để viết tập mới sẽ làm vỡ context ⇒ chuyện "tập A nhân vật đã gặp chuyện X, tập B lại không nhớ". Không sửa được bằng prompt — phải sửa **cấu trúc dữ liệu**.

**Cơ chế 2 tầng:**

| Tầng | Bảng | Vai trò | Khi nào đọc |
|---|---|---|---|
| Nhật ký | `canon_entries` (§2.16) | Append-only, **audit trail** — mọi chuyện đã xảy ra | Khi cần tra lại chi tiết tại đúng chỗ |
| **Trí nhớ** | **`character_digest_entries`** | **Replace-per-episode** — trạng thái hiện tại của nhân vật | **Mặc định khi viết tập mới** |

⇒ Agent viết tập B dựa trên digest đã cập nhật sau tập A ⇒ **không thể "quên"**, vì trạng thái đó nằm trong digest chứ không nằm trong lịch sử.

| Field | Ghi chú |
|---|---|
| `id`, `project_id`, `character_id` | nhân vật sở hữu entry |
| **`event`** | **đã gặp chuyện gì** — 1–2 câu, ngắn gọn (D-84a) |
| **`cause`** | **vì sao gặp** — động cơ / hoàn cảnh (D-84b) |
| **`outcome`** | **kết quả ra sao** — còn nguyên / đã đổi / đã chết / chưa giải (D-84c) |
| **`where`** | **ở đâu** — `episode_id` + `scene_numbers` + con trỏ về canon entry (D-84d) |
| `status` | `current` (đọc mặc định) \| `superseded` (giữ để tra lại) — D-85 |
| `source_episode_ids_json`, `source_scene_numbers_json` | truy về canon entry — **bắt buộc** (D-86) |
| `updated_at` | |

**Quy tắc:**
1. Mỗi tập `published`: agent ghi canon entries **và** viết digest entries.
2. Khi một mục trạng thái thay đổi (ví dụ "bị thương" → "đã khỏi"), entry cũ chuyển `superseded`, entry mới là `current`. ⇒ Đọc mặc định chỉ `current` (nhỏ, gọn, 12 nhân vật × vài chục mục) — **không vỡ context**.
3. Khi cần viết hồi tố / callback / giải thích quá khứ: đọc `superseded` theo `episode_id`/`scene_numbers` ⇒ **tìm lại đúng chỗ đó** (PO: *"để sau tìm lại đúng chỗ đó"*).
4. **Digest là hình chiếu của canon, không phải nguồn độc lập.** Mỗi digest entry phải truy được về ≥1 canon entry ⇒ **không có "trí nhớ ma"** (I-14).
5. Ghi digest **chỉ sau** khi Episode `published` (đồng bộ với I-4).

## 3. State machine mới (R-PIPE-02)

```
discovered → researching → scripted → storyboarded → frames_ready
           → video_ready → audio_ready → assembled → quality_checked
           → packaged → scheduled → published
```
Mọi transition là **tự tiến**. Không còn `awaiting_script_review`, `awaiting_asset_review`, `awaiting_final_review`.
Thêm: `blocked` (nhánh cạnh).

**Giá trị `blocked_reason` (đã chốt):**

| Giá trị | Nghĩa |
|---|---|
| `no_flow_credits` | Hết Google Flow credit (D-32) |
| `qc_rerender_budget_exceeded` | Re-render do QC vượt 30% thời lượng tập (D-45) — **⚠ không còn dùng từ vòng 6: 30% là baseline, vượt chỉ log + tiếp tục (D-66). Giữ lại để tương thích dữ liệu cũ** |
| `image_quota_exceeded` | Hết quota ảnh **Antigravity** — **chỉ Mode B** (D-62; I-17 đã hủy). **Tạm thời, resume được** — quota hồi thì làm tiếp, không fail vĩnh viễn (D-60). Mode A dùng `no_flow_credits`. Số ảnh Mode B nay rất ít (bộ nhân vật + bộ nền tái dùng theo Project — D-68/D-79) |
| `budget_cap_exceeded` | Vượt cap credit Flow |
| `publish_cap_exceeded` | Vượt cap publish/tuần |
| `provider_unavailable` | Provider lỗi kéo dài, không retry được |

`failed` vẫn recoverable → resume stage gần nhất.

## 4. Bảng mới cần tạo

`characters` · `voices` · `environments` · `props` · `story_arcs` · `canon_entries` ·
`scenes` · `starting_frames` (đã có, sửa) · `audios` · `music_cues` · `sfx_cues` ·
`video_clips` · `music_tracks` · `sfx_library` · `agent_decisions` · `agent_actions` ·
`feedback` · `competitor_channels` · `competitor_metrics` · `video_metrics` ·
`publications` · `schedules` · `project_strategy` · `quality_reports` · `budget_ledger` ·
`agent_tasks` (mới, D-55/R-AGT-08) ·
`character_digest_entries` (mới, D-83/R-DOM-04) ·
`channel_bibles` (hoặc cột trên `projects`).

## 5. Migration

- Bảng mới → `CREATE TABLE IF NOT EXISTS` trong `StudioRepository._init_schema` (pattern hiện có).
- `episodes.production_mode` → default `'flow'`, backfill từ episode đã có.
- `episodes.storyboard_json` → **giữ nguyên**, đọc song song 1 thời gian để không mất dữ liệu.
- `projects.brand_bible` → tách `lore`/`narrative_identity`/`art_direction`, giữ `brand_bible` nguyên vẹn.
- `starting_frames` → thêm cột `mode`, bỏ ràng buộc approve; thêm `submitted_by`, `submitted_at` (D-56).
- **Không xoá** bất kỳ bảng/dữ liệu nào. Không xoá file untracked. Không sửa Git history.

## 6. Ràng buộc toàn vẹn

| # | Ràng buộc |
|---|---|
| I-1 | Đúng 1 protagonist per Project |
| I-2 | Mọi entity thuộc Project không được tham chiếu chéo Project |
| I-3 | `production_mode` của Episode không đổi sau khi đặt |
| I-4 | Canon `visibility='canon'` chỉ ghi sau khi Episode `published` |
| I-5 | Agent không được ghi vào `lore`, `narrative_identity`, `art_direction`, `characters.is_protagonist` |
| I-6 | Mỗi Scene có đúng 1 StartingFrame trước khi sang `video_ready` |
| I-7 | `StoryArc` optional — Episode không bắt buộc có arc |
| I-8 | Agent chỉ ghi chiến lược qua `project_strategy`; `.env` không chứa giá trị chiến lược |
| I-9 | `BudgetLedger.rerender_seconds` được đếm và ghi log; **30% là baseline để so sánh, KHÔNG phải ràng buộc chặn** (D-66) |
| I-10 | `formats_enabled_json` luôn chứa `16:9` |
| I-11 | `QualityReport` phải có `scene_scores_json` không rỗng |
| I-12 | `starting_frames.submitted_by='agent'` → `provider='antigravity'`; studio không sinh ảnh (D-56, D-57) |
| I-13 | Mỗi `AgentTask` có `status` hợp lệ và `created_at` (R-AGT-08) |
| I-14 | Mỗi `CharacterDigestEntry` phải truy được về ≥1 `canon_entry` (`source_episode_ids` + `source_scene_numbers` không rỗng) — không có "trí nhớ ma" (D-86) |
| I-15 | `CharacterDigestEntry` chỉ ghi sau khi Episode `published` (đồng bộ I-4) |
| I-16 | Đúng 1 `is_primary_antagonist = 1` per Project (D-80) |
| I-17 | Mỗi digest entry có đủ 4 trường `event` / `cause` / `outcome` / `where` — thiếu 1 ⇒ entry không hợp lệ (D-84) |
| I-18 | Đọc digest mặc định **chỉ** `status='current'`; `superseded` chỉ đọc khi tra lại theo `episode_id`/`scene_numbers` (D-85) |
