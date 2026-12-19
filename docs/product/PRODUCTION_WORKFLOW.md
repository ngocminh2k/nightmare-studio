# Nightmare Studio — Production Workflow Specification

**Status:** Draft for Product Owner review · Updated 2026-12-19 (Mode B v2 chuẩn hoá từ Mode C + 8 vai trò + ACP Workspace)
**Traceability:** `PRODUCT_REQUIREMENTS.md` (R-xx), `PRODUCT_DECISIONS.md` (D-xx), [`MODE_B_ACP_ARCHITECTURE.md`](MODE_B_ACP_ARCHITECTURE.md), [`MODE_C_ARCHITECTURE.md`](MODE_C_ARCHITECTURE.md)

---

## 1. Nguyên tắc

1. **Không có approval gate.** Agent tự quyết định và tự tiến (D-24). "Duyệt" chỉ tồn tại ở dạng hậu kiểm.
2. **Mọi quyết định đều có bằng chứng.** Không có thay đổi nào không kèm `rationale` + `evidence` (R-PIPE-03).
3. **Mode cố định cả vòng đời tập.** Chọn một lần lúc bắt đầu (D-32).
4. **Starting-frame-first.** Mọi scene có 1 ảnh nền tảng trước khi có video (D-20, R-SF-01…03).
5. **Resume được.** Crash giữa chừng không mất việc (R-PIPE-04).
6. **Fail loud.** Không fallback im lặng — đặc biệt audio (R-OPS-01).

## 2. Luồng tổng thể

```
                    ┌──────────────────────────────────────┐
   [Tạo tập mới] ──▶│  Orchestrator: chọn chủ đề           │
   (D-26)           │  · metrics kênh mình (chỉ Orchestrator)│
                    │  · phân tích kênh đối thủ + learnings │
                    │  → ghi agent_decisions                │
                    │  → tạo agent_tasks cho vai trò sau    │
                    └───────────────┬──────────────────────┘
                                    ▼
    ┌──────────────────────────────────────────────────────────────────┐
    │  ① research     : lấy/viết source (Reddit, Firecrawl, ý tưởng)   │
    │  ② beats        : NARRATOR nén nguồn → beats + tension curve     │
    │  ③ scripted     : NARRATOR viết lời (đọc DIGEST nhân vật)        │
    │  ④ storyboard   : DIRECTOR chia scene 3–5s (+ subject & env)     │
    │  ⑤ episode_cast : DIRECTOR trích cast cố định/khách/entity+alias │
    │  ⑥ acting       : ACTING DIRECTOR gắn rig_mode + action assets   │
    │  ⑦ art_set      : Code plan (cụm nền + variants + library reuse) │
    │                   → ARTIST sinh PNG RGBA (Nano Banana 3) & nộp   │
    │  ⑧ templates    : ARTIST tự code action_*.html mới (nếu thiếu)   │
    │  ⑨ scene_specs  : Code build_scene_specs_auto (D-153, 0 khoá ma) │
    │                   → ARTIST/ACTING override scene đặc biệt        │
    │  ⑩ video        : Studio render clip (Mode A Flow / Mode B HF)   │
    │  ⑪ audio+mix+   : Studio TTS mrkane + warm DSP + resegment       │
    │     assemble      + BGM/SFX ducking + EDL → master 16:9 + 9:16   │
    │  ⑫ quality      : Studio blind gate + QC chấm vision (rubric)    │
    │  ⑬ packaging    : CHANNEL MANAGER phản biện Thumb A/B + Title/SEO│
    │  ⑭ schedule+pub : PUBLISHER .srt + đóng gói + lên lịch + upload  │
    │  ⑮ canon+digest : NARRATOR ghi canon + DIGEST nhân vật (4 trường)│
    │  ⑯ watchdog     : CHANNEL MANAGER 12h/24h/48h checkpoint + swap  │
    │  ⑰ metrics+learn: ORCHESTRATOR học chiến lược (chu kỳ riêng)     │
    └──────────────────────────────────────────────────────────────────┘
```

Mỗi bước trên là một **Job** hoặc **Agent Task** có checkpoint. Job lưu `status`, `progress`, `error`, `attempt`.

**Vòng 8+ (D-87…D-92, D-124, D-125, Mode B v2 chuẩn hoá từ Mode C) — ai làm bước nào:**

| Bước | Vai trò | Ghi chú |
|---|---|---|
| research (chọn chủ đề) · learn | **Orchestrator** | Chỉ vai trò này đọc metrics / đổi chiến lược |
| research (nguồn) · beats · scripted · canon+digest | **Narrator** | Đọc **digest** (`current`), nộp beats → `script_draft` rồi lời → `script_final` |
| storyboard · episode_cast | **Director** | Bắt buộc `subject` + `environment` (D-152); trích dàn cast + `role="entity"` + `aliases` |
| acting (`acting_directions`) | **Acting Director** | Đọc `list_mode_b_templates`, chốt `rig_mode`, `camera_motion`, `tension_level`, `required_action_asset`, `novel_action_template` (D-124, D-128) |
| art_set · novel action templates · spec overrides | **Artist** (+ Code deterministic) | Mode B: Code chạy `get_art_set_plan` + `build_scene_specs_auto` (D-153); Artist sinh PNG RGBA (Nano Banana 3), nộp `assets`, code `action_*.html` · Mode A: Studio tự gọi Flow |
| video · audio · mix · assemble | **Studio** (cơ học) | HyperFrames / Flow + VoiceStudio `mrkane` warm DSP + EDL + master 16:9 & 9:16 |
| quality | **QC** (vision sáng tạo) + Studio (cơ học) | QC là người quyết cuối; trượt → định tuyến đúng vai trò có lỗi |
| packaging review · watchdog 12h/24h/48h | **Channel Manager** | Phản biện Thumb A/B (`Left-Text -> Right-Subject`), Title/SEO (D-125); theo dõi CTR/retention sau đăng |
| package metadata · schedule · publish | **Publisher** | Sinh `.srt`, đóng gói, lên lịch (chỉ sau khi QC & Channel Manager pass) |

**QC trượt → `Orchestrator` tự gọi lại đúng subagent có lỗi** (`narrator` / `director` / `acting-director` / `artist`) rồi cho `qc` chấm lại — PO không phải nhắn tay từng vai trò (D-90, D-124, cập nhật 2026-12-19). Chi tiết kiến trúc 1-Orchestrator + native `agy` subagents + ACP Workspace: [`MODE_B_ACP_ARCHITECTURE.md`](MODE_B_ACP_ARCHITECTURE.md).

## 3. Chi tiết từng bước

### 3.1 `research` — chọn chủ đề và lấy source

**Đầu vào:** project_id. **Đầu ra:** `episodes.source_url`, `source_text`, `content_angle`.

Agent thực hiện:
1. Đọc `projects.content_strategy` + `canon_entries` + metrics tập gần nhất.
2. Đọc `competitor_metrics` — tìm chủ đề có **nhu cầu cao nhưng kênh đối thủ làm chưa tốt**.
3. Ghi `agent_decisions` (type=`topic_selection`, evidence = số liệu nội bộ + đối thủ, rationale).
4. Lấy source:
   - Ưu tiên: Reddit (Firecrawl → scraper) — `app/discovery.py`, `app/firecrawl_discovery.py`.
   - Nếu agent tự đề xuất chủ đề chứ không có URL: LLM viết truyện gốc theo canon + bible.

**Không cần user input.** Nếu không tìm được story phù hợp → ghi log, thử hướng khác, tối đa N lần; hết lần thì `failed` + báo.

### 3.2 `scripted` — viết lời (vai trò **NARRATOR**)

**Đầu vào:** source + `projects.lore` + `narrative_identity` + **digest nhân vật** (`character_digest_entries` `status='current'`) + protagonist spec.
**Đầu ra:** `episodes.script_final`.

Quy tắc bắt buộc (D-09, D-11):
- Ngôi thứ nhất, Victor Kane (protagonist của Project) kể.
- Giọng văn theo `narrative_identity` của kênh.
- Văn phong kinh dị 2.5D comic.

**📌 Đọc digest, KHÔNG đọc toàn bộ canon (D-83, D-85, R-DOM-05).** Mỗi mục digest ghi **gặp gì / vì sao gặp / kết quả ra sao / ở đâu**. Chỉ đọc `canon_entries` khi cần **tra lại chi tiết** tại một chỗ (dùng `get_digest_entry_history` theo `episode_id`/`scene_numbers`). Lý do: canon là append-only — đọc hết sẽ vỡ context và tập sau sẽ "quên" tập trước.

**Không có bước review.** Narrator tự đánh giá chất lượng lời (hook, ending, pacing) qua quality gate logic và **tự viết lại** nếu dưới ngưỡng, tối đa N lần → ghi log mỗi lần.

### 3.3 `storyboard` & `episode_cast` — chia scene & trích dàn nhân vật (vai trò **DIRECTOR**)

**Đầu ra:** N scene (`episodes.storyboard_json`) + danh sách cast thật sự lên hình (`characters` / episode cast). Số lượng scene **không fixed** (D-12), quyết định bởi độ dài narration.

Quy tắc chia (chuẩn hoá chung Mode B v2 & Mode C — D-152, D-154):
- Cắt tại ranh giới câu/mệnh đề; nếu tập dài, chia theo lô ~20 scene để tránh hụt mô tả hình.
- Target duration 3–5s; duration thực đo theo TTS sau bước audio.
- Gán `shot_type` (hybrid POV theo D-10), `transition`, `story_beat`, `mood`, `visual_description`.
- **Bắt buộc gán `subject` và `environment` cho từng scene (D-152)** để bước gom cụm nền và ánh xạ nhân vật không bị trống nhân vật.
- **Trích `episode_cast` (`save_episode_cast`)**: tái dùng đúng tên & `profile` nhân vật cố định từ Project roster (vd Victor Kane), tạo hồ sơ ngoại hình tiếng Anh cho nhân vật khách và **thực thể kinh dị (`role="entity"`)**, kèm đầy đủ **`aliases`** (Anh/Việt) khớp các nhãn `subject` trong storyboard.

**Ước lượng trước:** Director tính sẵn số scene + tổng thời lượng → ghi vào `agent_decisions`.

### 3.3b `acting` — chỉ đạo diễn xuất & gắn rig (vai trò **ACTING DIRECTOR**, D-124/D-128)

**Đầu vào:** storyboard + episode cast + `list_mode_b_templates`. **Đầu ra:** `acting_directions` (qua `save_acting_direction`).
- Gán 1 trong 4 `rig_mode` (`none`, `subtle_human`, `purposeful_prop_action`, `uncanny_horror_rig`) theo đúng policy ở `config/prompt/acting_direction.yaml`.
- Gán `camera_motion`, `tension_level`, `active_joints`, `motions`, `motivation`, `required_action_asset` (khi nhân vật cầm/tác động đạo cụ) và `novel_action_template` (`action_<slug>.html` nếu thư viện chưa có).

### 3.4 `art_set` / `frames` — nguyên liệu Mode B & starting frame (R-SF-02, D-57, D-62, D-79)

Sau D-62 và chuẩn hoá Mode C → Mode B v2, bước sinh ảnh tách rõ theo mode:
- **Mode A (`flow`):** Studio tự gọi Google Flow (`POST /api/flow/generate-image`, model `BELUGA`) kèm character reference.
- **Mode B (`code` — chuẩn hoá Art Set nguyên liệu):**
  1. **Studio chạy `get_art_set_plan`** (tái dùng `cluster_backgrounds` + `character_states_from_acting` + kiểm tra `asset_library`): gom bối cảnh thành N cụm nền, gom biến thể hành động của từng nhân vật theo `required_action_asset`, đánh dấu ảnh **đã có sẵn để tái dùng** (0 tốn quota).
  2. **Artist** rà soát kế hoạch, tinh chỉnh prompt theo art direction, **tự sinh ảnh mới bằng Nano Banana 3 trong Antigravity** (nhân vật/biến thể/thực thể = **PNG RGBA nền trong suốt thật**; nền = 16:9 kín 4 cạnh).
  3. **Artist** nộp ảnh bằng bytes (base64) qua **`upsert_project_asset`** (ghi bảng `assets` + `characters.image_asset_id` + cập nhật thư viện Project; giữ `upsert_starting_frame` cho scene đặc thù cần khung hình riêng).
  4. **Novel Action Templates (D-128):** nếu `acting_directions` đặt hàng `action_<slug>.html` mới → Artist viết template HyperFrames đủ 4 điều kiện D-95, nộp qua `register_action_template`, render 1 clip smoke test và **soi bằng vision** trước khi render toàn tập.

> **Cấm (D-53):** Studio Core không bao giờ shell out `agy -p`. Khi dùng ACP UI (`/studio`), Antigravity Agent là chủ thể tương tác với người dùng và giao tiếp vào Studio qua MCP `:8200`. **Cấm (D-52):** Mode B không có provider ảnh tự động riêng ngoài Agent.

### 3.5 `scene_specs` & `video` — dựng spec & render clip

**Mode A (`flow`):**
- `GoogleFlowKitMediaProvider.generate_video(starting_frame_path, motion_prompt, out)`.
- Motion prompt: FlowKit multi-shot temporal breakdown (`0-3s: ... 3-6s: ...`) theo beat — đã có logic trong `app/media.py`.
- Duration clamp 10s (R-OPS-03), chọn từ {4,6,8,10} theo target duration.
- Concurrency = 1 (R-OPS-02). Account rotation khi bị traffic block (R-MODA-02).
- Lỗi quota/hết credit → **dừng tập** (D-32), không retry vô hạn.

**Mode B (`code` — Hybrid Deterministic + Agent Override):**
- **Bước `scene_specs`:** Studio chạy **`build_scene_specs_auto`** (tái dùng `build_scene_assets` + `build_scene_spec_direct`, D-153): ánh xạ 100% khoá asset có thật (0 khoá ma), ưu tiên biến thể hành động, dịch đầy đủ `acting_directions` sang biến CSS/data cho `comic_scene_v2.html` (chống giật nền liên tiếp). Sau đó **Artist / Acting Director** chỉ dùng `upsert_spec` để **override các scene đặc biệt** (`action_*.html`, cú hù climax).
- **Bước `render_clips`:** Fill template đã qua `assert_valid_template` (4 điều kiện D-95) → render bằng HyperFrames CLI → `clips/scene-NNN.mp4` (cap ≤10s, `ffprobe` verified).
- **Bắt buộc nối tiếp sang `audio` → `mix` → `assemble`** (khắc phục lỗ hổng Mode B cũ nhảy tắt sang `awaiting_final_review`).
- **Không** dùng cách làm ảnh procedural của claude-animation-skills (R-MODB-09, D-40).

**Đầu ra mỗi scene:** `video_clips` row + file `clips/scene-NNN.mp4`.

### 3.6 `audio` — giọng đọc
- TTS theo `character_id` → voice profile (R-AUD-02).
- Preset `mrkane` giữ nguyên (R-AUD-01).
- Fail loud nếu TTS lỗi (R-OPS-01).
- Scene có dialogue → dùng voice của character đó; narration → voice của protagonist.

### 3.7 `mix` — nhạc + SFX
- Agent chọn music track theo mood chung của tập, SFX theo beat từng scene.
- Mix: narration (ưu tiên) + music (duck −8…−12 dB dưới narration) + SFX.
- Loudness chuẩn: mean −21.8 dB, peak −3.0 dB (khớp master hiện tại).
- `atempo` giữ trong [1.0, 1.35]; nếu cần giãn → chạy lại `resegment-narration.py`.

### 3.8 `assemble` — dựng video
- Master 16:9 dài — **bản chính, luôn bật** (I-10). Target ~15 phút (D-43).
- Format phụ: **9:16 short — hậu kỳ cắt từ clip 16:9 có sẵn** (D-47, R-OUT-02). Không gọi provider video lần 2 → không tốn thêm credit.
- FFmpeg concat dùng absolute POSIX path (R-OPS-04).
- Xuất: `final_master.mp4`, `final_short.mp4`, `clips/`, `stems/`.

### 3.9 `package` — thumbnail, title, description, subtitle
- **Thumbnail (D-28):** Agent chọn starting frame mạnh nhất → render overlay title + chữ. Lưu `thumbnail_path`.
- **Title:** hook + keyword. **Description:** hook + lore + credits. **Tags:** từ chủ đề + đối thủ.
- **Subtitle:** `.srt` từ narration + timing (R-OUT-06).

### 3.10 `quality` — quality gate + re-render có chọn lọc
- Blind 5 chiều (`app/quality_gate.py`), ngưỡng 8.0 (R-BUD-04 — giá trị ở config, không hardcode).
- **QC tự động phải trả về cả danh sách scene trượt**, không chỉ điểm tổng (R-BUD-03, I-08). Đây là điều kiện tiên quyết để re-render có chọn lọc.
- Nếu < 8.0 → Agent quyết định: regenerate scene trượt (theo điểm thấp nhất trước) / sửa lời / hạ tạp (không publish). Ghi log lý do.
- **Re-render 30% là BASELINE, KHÔNG phải ngưỡng chặn** (D-66, R-BUD-02) — tính theo **giây**, không theo số clip. Vượt 30% → **ghi log + tiếp tục**. Agent đánh dấu scene trượt, studio đếm (D-67).
- **Hạn mức credit: ~900/tập** cho 15 phút (1 credit/s, D-44).
- Quality gate **không chặn** — nhưng Agent không được publish dưới ngưỡng mà không log (R-OUT-08).

### 3.11 `schedule` + `publish`
- Agent xếp lịch theo `content_strategy` + lịch hiện có + khoảng cách giữa các video (D-36).
- `Schedule` row + `Publication` row (planned).
- Đến giờ → upload YouTube (OAuth 1 lần) với đủ metadata (R-OUT-04, R-OUT-05).
- Ghi `youtube_video_id`, `published_at`, `url`.

### 3.12 `canon` — ghi canon + **digest nhân vật** (vai trò **NARRATOR**)
- Sau khi `published`: Narrator đọc lại script + scenes → sinh `canon_entries`:
  - `timeline`: sự kiện xảy ra, thứ tự.
  - `character_knowledge`: protagonist/biên tập biết gì sau tập này.
  - `relationship`: quan hệ giữa các character.
  - `unresolved_mystery`: bí ẩn chưa giải (rất quan trọng cho D-07).
- **VÀ sinh `character_digest_entries`** — trí nhớ của từng nhân vật (D-83…D-86). Mỗi mục ghi **4 trường bắt buộc**:

| Trường | Nghĩa |
|---|---|
| `event` | đã gặp chuyện gì — ngắn gọn 1–2 câu |
| `cause` | vì sao gặp — động cơ / hoàn cảnh |
| `outcome` | kết quả ra sao — còn nguyên / đã đổi / đã chết / chưa giải |
| `where` | ở đâu — `episode_id` + `scene_numbers` + con trỏ canon entry |

  - Mục cũ bị thay → `superseded`; mục mới → `current`. Đọc mặc định chỉ `current`; `superseded` giữ để tra lại đúng chỗ.
  - Mỗi mục phải truy được về ≥1 canon entry ⇒ **không có "trí nhớ ma"** (I-14).
- **Tập sau đọc digest, KHÔNG đọc toàn bộ canon** (R-DOM-05). Canon chỉ được đọc khi cần tra lại chi tiết tại một chỗ.

### 3.13 `metrics` + `learn` (vai trò **ORCHESTRATOR**, chu kỳ riêng)
- Sau N ngày (N do Orchestrator quyết định, mặc định 7 ngày + 28 ngày): lấy metrics YouTube.
- Lưu `video_metrics`.
- Orchestrator so sánh với tập trước + đối thủ → `agent_decisions` type=`strategy_change`.
- **Ràng buộc bằng chứng (R-ANL-04):** `evidence_strength` phải ≥ `moderate` mới được đổi chiến lược lớn. 1 video không đủ.
- Orchestrator được đổi: chủ đề, cadence, hook, độ dài, pacing, bật/tắt format (R-ANL-03, D-37).
- Orchestrator **không** được đổi: lore, protagonist, art direction (R-ANL-05).
- **Chỉ Orchestrator** được đọc metrics và đổi chiến lược (D-88, R-AGT-14). Vòng học này chạy **ở chu kỳ riêng**, không nằm trong chuỗi sản xuất (D-90).

## 4. Xử lý lỗi

| Tình huống | Hành vi |
|---|---|
| Flow traffic block | Đánh dấu account bị chặn, xoay account (pacing ≥1800s), giữ `NIGHTMARE_FLOWKIT_ACCOUNT_BLOCK_SECONDS` |
| **Hết Flow credit** | **Dừng cả tập.** `episodes.blocked_reason='no_flow_credits'`, `status='blocked'`, báo user (UI + runbook). Không tự đổi mode, không tự restart (D-32, R-MODA-04) |
| FlowKit 503 | Retry có backoff (đã có commit `a8c60df`) |
| **Vượt re-render 30%** | **Ghi log + tiếp tục** — KHÔNG dừng tập (D-66). Log tổng giây + danh sách scene trượt + lý do. Chỉ `blocked` khi **hết credit Flow** |
| **Hết quota ảnh — TÁCH THEO MODE** (D-62) | **Mode B**: dừng tập, `blocked_reason='image_quota_exceeded'`, báo user, **chờ quota hồi rồi làm tiếp** — `blocked` là trạng thái tạm thời, resume được; scene chưa có ảnh = `pending`, không `failed` (D-39, D-60, I-06). **Mode A**: hết credit ⇒ `no_flow_credits`; hết quota ảnh Flow ⇒ **rotate sang account khác** trước, không chờ nếu còn account |
| TTS timeout (GPU 1050 Ti, >26 từ/scene) | Timeout 600s, cooldown 5s, fail loud, **không** retry liên tục |
| TTS fail | Job fail, master **không** được tạo với silence/pink noise (R-OPS-01) |
| Render fail (1 scene) | Retry 3 lần (đã có trong `_run_video`), fail cả job nếu vẫn lỗi |
| Crash/restart giữa chừng | Resume từ checkpoint, không render lại clip đã có (R-PIPE-04) |
| HyperFrames render fail | Retry, cuối cùng fallback sang FFmpeg concat (nếu clip đã có) |
| YouTube API lỗi | Retry, tạm dừng publish tới khi hết rate limit, báo user |

## 5. Chốt chặn vận hành (không phải approval)

| Chốt chặn | Hành vi | Mặc định |
|---|---|---|
| Kill switch (R-CONTROL-05) | Dừng mọi pipeline | Bật sẵn |
| Cap credit Flow / tập | Dừng tập khi vượt | **~900 credit** (tập 15 phút × 1 credit/s) |
| Cap re-render QC | Dừng tập khi vượt | **30% thời lượng tập** |
| Cap quota ảnh | Mode A: cap quota ảnh **Flow** + cap credit video · Mode B: cap quota ảnh **Antigravity** | **Tách theo mode** (D-62, I-17 đã hủy) — theo tài khoản tương ứng |
| **Cap re-render 30%** | **KHÔNG chặn** — 30% là baseline để so sánh. Vượt → ghi log + tiếp tục | **D-66, D-67** — agent đánh dấu scene trượt, studio đếm. Mục đích: thu thập dữ liệu lỗi để cải thiện prompt |
| Cap publish / tuần | Dừng lịch | Đọc từ config (chưa chốt giá trị) |
| Cap ngân sách AI / tập | Dừng tập | Đọc từ config (chưa chốt giá trị) |
| Rate-limit YouTube | Dừng publish tạm | Theo API quota |
| Publish dưới quality 8.0 | Agent tự xử lý, log bắt buộc | Bật (ngưỡng ở config) |

## 6. Yêu cầu vận hành cho background worker

| # | Yêu cầu |
|---|---|
| W-1 | Service nền, tự khởi động lại sau reboot (R-PIPE-06) |
| W-2 | Job queue persist trong DB (`jobs` đã có) — không in-memory |
| W-3 | Lock per Project để 2 tập cùng Project không chạy chồng |
| W-4 | Poll interval 5–10s cho Monitor UI (R-UI-03) |
| W-5 | Scheduler đánh thức tập đến lịch (R-PIPE-07) |
| W-6 | Heartbeat + phát hiện job chết → `failed` + retry |
| W-7 | **MCP server chạy headless** — Agent (Antigravity) gọi được khi user đóng terminal (D-49, I-09) |
| W-8 | **Hai budget tracker tách biệt** theo mode: credit/giây (Mode A) và quota ảnh (Mode B) (I-06, R-BUD-05) |
