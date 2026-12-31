# Nightmare Studio — Mode A Flow-first + Quota-aware Multi-day Spec

**Trạng thái đặc tả:** **REVISED 3 — PO chốt 2026-12-30 (lần 3)** · cập nhật 2026-12-30.
REVISED 3 bổ sung §11: trang `/mode-a` chỉ liệt kê tập Mode A + nút **"Mở xem & Hậu kiểm"** dẫn
sang `/review?episode=<id>`, và màn `/review` của tập Mode A hiển thị storyboard grid (như
`STORYBOARD_VIEW_SPEC` hiện tại) bên cạnh các khối review đang có. **Không còn "manual workspace"**:
Mode A chạy tự động; người chỉ hỗ trợ khi rảnh bằng cách upload media còn thiếu ngay trên storyboard.
Thay đổi so với bản 1 (ghi ở §9.2):
- Chuẩn hoá **luồng chuẩn Mode A** 10 bước (§0.5): chọn truyện → viết truyện (chọn LLM, gồm cả LLM
  Muse qua `http://127.0.0.1:18610/v1`) → viết prompt ảnh (nạp rule) → viết prompt video (nạp rule)
  → tạo ảnh → tạo video → tạo âm thanh → chọn BGM/SFX → ghép video theo lời kể → package SEO +
  thumbnail → đăng.
- **Video được phép fallback model** nếu PO đã cấu hình model fallback (không còn "cấm tuyệt đối");
  không cấu hình fallback thì hết quota Flow ⇒ chờ quota tự resume. Luôn cấm zoompan/Ken Burns/
  ảnh tĩnh/pink noise.
- **Hot swap model trên UI** (chọn model chính + fallback cho LLM/ảnh/video, có hiệu lực ngay cho
  request kế tiếp, không cần restart).
- **Kiểm tra model còn sống** qua gateway `http://127.0.0.1:18610/v1` (`GET /v1/models`,
  `GET /admin/flow/profiles` credits/reset) khi tạo ảnh/video thất bại; UI hiển thị model alive.
- Quota video Flow: **~50 credits free/tài khoản/ngày** — pipeline gọi tới khi hết, không có credits
  thì dừng và tự chạy tiếp khi credits về (quota worker).
**Trạng thái triển khai:** **tạm dừng code theo PO (2026-12-30)** — tài liệu này là hợp đồng hành
vi chuẩn để triển khai TDD sau; **chưa rollout DB/strategy/`.env`** và **chưa chạy cleanup
`666382b2`**. Một phần code WIP của bản 1 (quota-aware provider/pipeline/worker) đang nằm uncommitted
trong working tree — xem §2.5.
**Mục tiêu:** Mode A ưu tiên **Google Flow** cho cả ảnh và video; mỗi tài khoản ~50 credits free/ngày;
video Flow hết quota/throttle ⇒ dùng model fallback nếu đã cấu hình, nếu không thì **chờ quota và tự
chạy lại nhiều ngày**, không fallback sang ảnh/zoompan/manual oan; ảnh opaque được phép fallback
model ảnh đã cấu hình (`muse-image-2.0` mặc định) khi Flow hết quota; xử lý dứt điểm tập `666382b2`
còn 3 scene thiếu video.
**Traceability:** AGENTS §2 (flowkit/Flow), §3 (sản xuất tập mới), §4.1 (không fallback ngầm),
§4.7 (clip ≤10s), §6 (throttle Flow) · D-12 (số scene không cố định), D-43 (master ~15 phút),
D-101/D-102 (provider platform), D-135 (resumable block), D-156 (quyết định Mode A flow-first +
quota-aware) · `PLATFORM_ARCHITECTURE.md` §4 · `MODE_C_ARCHITECTURE.md` (pattern quota resumable của
Mode C) · gateway `muse-flow2api` `API.md` (`/v1/models`, `/admin/flow/profiles`, `/admin/flow/credits`).

---

## 0. Thuật ngữ & hợp đồng dữ liệu

### 0.1 Thuật ngữ

| Thuật ngữ | Định nghĩa |
|---|---|
| Mode A (`flow`) | Episode dùng Google Flow cho ảnh + video qua gateway `muse2api` |
| Mode B (`code`) / Mode C (`gemini`) | Luồng code-driven / Gemini trực tiếp; **ngoài phạm vi** spec này |
| Flow profile | Một tài khoản Google Flow mà gateway expose qua `GET /admin/flow/profiles`; gateway chỉ dùng profile `selected && !isDefault && !missing` |
| `credits` / `credits_limit` | Credits còn lại / trần credits kỳ hiện tại của profile (gateway trả; `null` nếu chưa check) |
| `credits_reset_at` | Unix epoch giây UTC lúc quota profile reset; `null` nếu gateway không biết |
| `retry_at` / `until` | Unix epoch giây UTC sớm nhất được phép thử lại; luôn `> now` khi đã xuất ra |
| `needed` | Credits tối thiểu cho 1 request video Flow: `duration_s × 1` (360p) hoặc `× 3` (720p, mặc định) |
| Quota / throttle | Lỗi hạn mức (`402`/body hết lượt) hoặc bị giới hạn tốc độ/anti-abuse (`429`) — khác lỗi hard |
| Lỗi hard | Lỗi còn lại sau bounded retry (unavailable, timeout, bad output, invalid input…) — đi đường manual task như cũ |
| Quota wait | Trạng thái episode có `blocked_reason = flow_quota_wait:<kind>:<until>`; chờ worker tự resume |
| In-flight (Mode A) | Episode Mode A (`flow`) non-terminal, không parked, **có job chạy/chờ hoặc đang giữ `pipeline_guard` hoặc `flow_quota_wait:*`** — chặn scheduler tạo tập mới cho mode `flow` (episode `stalled` không chặn) |
| Scheduler theo mode | Mỗi mode (`flow`/`code`/`gemini`) có lịch riêng trong `production_schedules` (xem §4.3.4); mode `flow` còn kế thừa `production_cron_local` khi khóa mới vắng mặt |
| Recovery worker | Worker nền (mặc định 300s/tick) tự `resume` episode **stalled** (vd `audio_ready` không job) qua `pipeline_guard`; không đụng episode `parked`/quota wait |
| Quota worker | Worker nền (mặc định 60s/tick) tự `resume` episode quota wait khi `until <= now` |
| Pipeline guard | `tokio::sync::Mutex<()>` dùng chung để chỉ 1 luồng pipeline chạy tại một thời điểm |
| Gateway `:18610` | `http://127.0.0.1:18610/v1` — `muse2api`/`muse-flow2api`: cùng phục vụ LLM (`/v1/chat/completions`, vd `muse-spark`), ảnh (`flow-image`, `muse-image`, `muse-image-2.0`), video (`flow-video`, `muse-video`, `muse-video-2.0`) |
| Model alive | Model có trong `GET {gateway}/v1/models`; riêng `flow-image`/`flow-video` còn phải có `profiles` không rỗng và không có `profiles_error` |
| Model fallback | Model dự phòng cấu hình sẵn (danh sách có thứ tự) cho từng loại LLM/ảnh/video; chỉ dùng khi model chính lỗi quota/throttle/unavailable |
| Hot swap | Đổi model chính/fallback trên UI (ghi `project_strategy`) có hiệu lực ngay cho request kế tiếp, không restart server |

### 0.2 Định dạng `flow_quota_wait` (nguồn sự thật trong DB)

```
flow_quota_wait:<kind>:<until_epoch_seconds>
                 │       └─ số nguyên dương, Unix epoch giây UTC (i64)
                 └─ "image" | "video" (chữ thường)
```

- `kind`: `image` cho ảnh starting frame (`run_assets` / `run_starting_frames` / bước chuẩn bị ảnh
  của `run_video`); `video` cho render video Flow.
- `until`: mốc sớm nhất được thử lại. Lấy từ `retry_at` provider; nếu không có thì `now + fallback
  wait` (§4.2.1). Margin reset đã được cộng sẵn khi tính `retry_at` ở provider.
- Parse: trim; đúng prefix `flow_quota_wait:`; tách đúng 3 phần; `kind ∈ {image,video}`; `until` là số
  nguyên `> 0`; mọi trường hợp khác trả `None` (không panic, UI hiển thị raw, worker coi như blocked
  thường).
- Không thêm bảng/cột mới; không lưu `retry_at` thành cột riêng. Job result có thể có thêm
  `retry_at` + `quota_kind` (additive, optional).
- Sentinel không chứa dấu cách, timezone hay hậu tố; UI tự format `until` theo giờ địa phương.

### 0.3 Vòng đời trạng thái quota wait

```
stage chạy (ảnh hoặc video)
  └─ provider trả quota/throttle
       ▼
Episode giữ nguyên status hiện tại, blocked_reason = flow_quota_wait:<kind>:<until>
  ├─ batch worker: bỏ qua (không resume, không set cooldown)
  ├─ scheduler mode flow: coi là in-flight → không tạo tập mới; recovery worker bỏ qua (không stalled)
  └─ quota worker (tick ≤60s): khi until <= now → production.resume(ep, true)
       ├─ bắt đầu stage: clear blocked_reason quota cũ
       ├─ còn quota → blocked_reason mới (until mới)
       ├─ lỗi hard → manual task (sau bounded retry) + manual_media_required
       └─ hết thiếu → VideoReady → quality gate → assemble → awaiting_final_review
                      → auto-publish nếu đủ điều kiện như hiện tại
```

Không đổi status episode khi vào/ra quota wait; `blocked_reason` là nguồn sự thật duy nhất.

### 0.4 Hợp đồng không đổi schema

- Không thêm bảng/cột SQLite; dùng cột `episodes.blocked_reason` sẵn có.
- `manual_tasks` chỉ dành cho lỗi hard; quota không tạo manual task.
- Job result: thêm optional `retry_at`, `quota_kind` khi blocked là quota wait; các field cũ giữ nguyên.

### 0.5 Luồng chuẩn Mode A (10 bước — nguồn sự thật)

Mọi thay đổi Mode A phải phục vụ luồng này, không thêm/nhảy bước. Mỗi bước có stage/job tương ứng
trong `crates/studio-pipeline/src/jobs.rs`; bước nào lỗi thì xử lý theo cột "Khi lỗi" (không làm
sai thứ tự bằng cách fallback sang bước sau).

| # | Bước | Đầu vào → Đầu ra | Stage/job hiện có (Rust) | Khi lỗi |
|---|---|---|---|---|
| 0 | Chọn truyện | Story library / URL thủ công → episode nguồn | story library (`app/story_library.py` + UI Mode A) | — |
| 1 | Viết truyện | `source_text` → `script_draft` | `run_rewrite` (`llm_provider` → `RouterLLMProvider`; chọn model LLM, gồm LLM Muse qua gateway `:18610/v1` như `muse-spark`) | LLM quota/unavailable → thử **fallback LLM model** (nếu cấu hình); không có → quota wait nếu là quota, hoặc báo lỗi |
| 2 | Viết prompt ảnh | storyboard scenes → `image_prompt` từng scene | `run_storyboard` + rule ảnh (`config/prompt/image_rules.yaml`, `nanobanana_prompt_rules`) | lỗi LLM như bước 1; không gọi ảnh khi prompt chưa đạt rule |
| 3 | Viết prompt video | storyboard scenes → `video_prompt` từng scene | stage storyboard (đang nằm trong storyboard/`video_prompt` field; rule `docs/veo-3.1-prompt-rules.md`, stage gate) | như bước 1 |
| 4 | Tạo ảnh | `image_prompt` → `starting_frames/scene-*.png` | `run_assets`/`run_starting_frames` → `ensure_starting_frames` (`flow-image` chính) | Flow quota/throttle → xoay profile; hết hết → **fallback model ảnh** (mặc định `muse-image-2.0`); fallback cũng quota → `flow_quota_wait:image:<until>`; lỗi hard sau retry → manual task |
| 5 | Tạo video | ảnh khung + `video_prompt` → `clips/scene-*.mp4` / `group-*.mp4` | `run_video` (`flow-video` chính, clamp ≤10s) | Flow quota/throttle → **fallback model video nếu đã cấu hình** (`mode_a_video_fallback_models`); không cấu hình → `flow_quota_wait:video:<until>` (không manual, không zoompan); lỗi hard → manual task |
| 6 | Tạo âm thanh | narration → TTS + `story_alignment.json` | `run_audio` (CeloAI `mrkane`, giữ preset AGENTS §4.4) | như hiện tại (không thuộc phạm vi spec này) |
| 7 | Chọn BGM/SFX + ghép video theo lời kể | audio + alignment + BGM/SFX → master có nhạc/hiệu ứng | `run_assemble` + `studio_media::audio_sync` (`mix_sfx_and_bgm_onto_track`/`sync_master_voiceover` với `bgm_track` + `sfx_cues`) | giữ hành vi fail-closed hiện có |
| 8 | Package SEO + thumbnail | episode hoàn chỉnh → `youtube_package.json`, `thumbnail_a.jpg` | `prepare_episode_youtube_package` (quality gate ≥8.0 trước review) | như hiện tại |
| 9 | Đăng | package → YouTube | `run_publish` / auto-publish sau `awaiting_final_review` | như hiện tại |

**Điểm lỗi được phép fallback/quota-wait (PO chốt):**

- **Bước 1–3 (LLM)**: model LLM chọn được trên UI/strategy, gồm LLM Muse từ `http://127.0.0.1:18610/v1`.
  Khi model lỗi → thử model LLM kế tiếp trong danh sách fallback cấu hình.
- **Bước 4 (ảnh)**: fallback model ảnh được phép (mặc định `flow-image` → `muse-image-2.0`).
- **Bước 5 (video)**: fallback model video **chỉ khi có setup** trong strategy/UI. Không có setup
  ⇒ chờ quota Flow, tự resume nhiều ngày. Mọi trường hợp đều **cấm** sinh clip từ ảnh tĩnh/zoompan/
  Ken Burns/pink noise.
- **Kiểm tra model**: khi tạo ảnh/video thất bại, hệ thống tra gateway `:18610` xem model nào còn
  sống (`GET /v1/models`; với `flow-*` xem thêm `profiles`/`profiles_error`; credits/reset từ
  `GET /admin/flow/profiles`; `POST /admin/flow/credits` chỉ khi người dùng bấm kiểm tra) rồi chọn
  model kế tiếp còn sống trong danh sách fallback. UI cài đặt hiển thị trạng thái sống/chết + credits
  của từng model.

---

## 1. Mục tiêu & phạm vi

### 1.1 Trong phạm vi

1. **Provider layer**: `ProviderError` mang `retry_at`; `flow-video` quota-aware theo credits /
   `credits_reset_at` của từng profile (mỗi profile ~50 credits free/ngày); `flow-image` hết
   quota/throttle ⇒ gắn `retry_at` và **được phép fallback model ảnh cấu hình** (mặc định
   `muse-image-2.0`) cho ảnh khi `mode_a_image_fallback_models` khác `null`/rỗng; **fallback tắt
   bằng cách để danh sách `null`/rỗng** (không có luật cấm riêng theo `transparent`/Mode B/C).
   **Video**: hết quota/throttle Flow ⇒ **được phép fallback model video nếu PO cấu hình**
   (`mode_a_video_fallback_models`); **không cấu hình ⇒ quota wait** (PO 2026-12-30 lần 2).
2. **Pipeline layer**: phân biệt quota/throttle với lỗi hard; quota/throttle của video khi không có
   fallback ⇒ không tạo `manual_tasks`, giữ artifact đã render, trả `blocked_reason` dạng
   `flow_quota_wait:<image|video>:<until_epoch>` (ảnh chỉ vào nhánh quota wait khi provider ảnh
   cuối cùng trong chuỗi fallback vẫn trả quota/throttle).
3. **Scheduler/server layer**: quota-resume worker tự resume episode Mode A khi đến hạn; daily
   scheduler không tạo tập mới khi còn episode Mode A đang dở; batch worker không spam episode
   đang chờ quota; kill switch + in-flight = 1.
4. **Flow-first config**: strategy + `.env` (local) chuyển sang `flow-image` / `flow-video`, giữ
   trần clip 10s; thêm cấu hình model chuẩn hoá (LLM/ảnh/video + fallback) đọc từ strategy.
5. **Dọn tập `666382b2-d95e-4ff6-9203-16bf25474900`** *(chỉ chạy khi PO duyệt riêng — chưa thực
   hiện)*: xoá 3 manual task (scene 97–99) + review `final` stale; đưa episode về `audio_ready` +
   `flow_quota_wait:video:<now>` để quota worker render nốt 3 clip bằng Flow từ ảnh đã có; giữ 231
   clip thật, 234 starting frames, lịch sử job.
6. **UI**: hiển thị `blocked_reason` quota-wait thân thiện (thời điểm tự chạy lại); nút Copy prompt
   giữ nguyên hoạt động.
7. **Model setup + hot swap trên UI**: màn hình Settings chọn được model LLM chính/fallback (gồm LLM
   Muse `:18610/v1`), model ảnh chính/fallback, model video chính/fallback; hiển thị model nào còn
   sống (health check qua gateway `:18610`) và credits Flow; lưu vào `project_strategy`; có hiệu lực
   cho request kế tiếp không cần restart.
8. **Model health check**: tra gateway `:18610` (`GET /v1/models`, `GET /admin/flow/profiles`,
   `POST /admin/flow/credits` khi người dùng chủ động kiểm tra) để biết model nào còn sống/credits;
   dùng khi tạo ảnh/video thất bại để chọn model kế tiếp trong chuỗi fallback.

### 1.2 Ngoài phạm vi

- **Mode B (`code`) và Mode C (`gemini`)**: không đổi hành vi (kể cả fallback ảnh cutout / Gemini
  quota block hiện có).
- Không sửa `F:/muse-flow2api` (gateway) và `flow_bridge.py`; chỉ dùng API hiện có.
- Không đổi TTS/audio, không đổi preset giọng `mrkane` (AGENTS §4.4).
- Không nâng clip Mode A quá 10s (AGENTS §4.7); không bỏ multishot.
- Không thêm DB table/column; `blocked_reason` là nguồn sự thật duy nhất cho trạng thái chờ quota.
- Không xoá 231 clip thật / 84 group clip / ảnh / audio của `666382b2`; không đụng `aa207463`
  (Mode A 6 scene manual do hard error) hay các tập khác.
- Không tự đổi resolution 720p → 360p (PO Q3: giữ `720p`; đổi qua env nếu cần — xem §9).

---

## 2. Hiện trạng (verified)

> **Ghi chú:** số dòng/vị trí dưới đây là baseline khảo sát ngày 2026-12-30 **trước khi sửa code**;
> khi triển khai lại, đối chiếu theo tên hàm/module thay vì chỉ số dòng.

### 2.1 Provider & gateway

| Điều | Vị trí | Vấn đề |
|---|---|---|
| `ProviderError` chỉ có `provider_id` + `message` | `crates/studio-providers/src/contracts.rs:41-72` | `QuotaExceeded` / `Throttled` không mang thời điểm hết hạn ⇒ pipeline không biết chờ đến bao giờ |
| `classify_http_status`: 429 → `Throttled`, 402/403 → `QuotaExceeded` | `crates/studio-providers/src/adapters/base.rs:255-278` | Không parse `retry_at` |
| `generate_video_with_images` cho `flow-video` không chọn profile / không đọc credits | `crates/studio-providers/src/media.rs:1698-1948` | Gửi `/v1/videos` trần; khi gateway hết credits trả 402 → bị coi là lỗi hard ở pipeline |
| Cache profile exhausted toàn cục `HashMap<key, Instant>` TTL 1800s | `media.rs:1951-2024` | Chỉ dùng cho image, không phân biệt kind, không dùng `credits_reset_at` thật |
| `fetch_flow_image_profiles` đọc `profiles` từ `/v1/models` | `media.rs:2026-2062` | Chỉ có tên profile, không có credits/reset/selected |
| Image Flow xoay profile khi quota, hết tất cả ⇒ fallback `muse-image-2.0` cho ảnh opaque | `media.rs:2209-2343` (nhánh fallback `2317-2341`) | Trái chính sách flow-first; tiêu credit Muse ngầm, không chờ quota Flow |
| Ảnh `transparent` từng cấm fallback | `media.rs:2307-2317` | Bỏ luật cấm theo background: fallback chỉ do danh sách model quyết định (`null`/rỗng ⇒ không fallback) |
| Gateway `GET /admin/flow/profiles` (Bearer `MUSE2API_KEY`) | `F:/muse-flow2api/app.py:5017-5019` → `_flow_profiles` `2925-2943` | Trả `profiles[]`: `id,name,isDefault,selected,missing,credits,credits_limit,credits_reset_at,credits_checked_at,credits_error` |
| `flow_bridge.py`: `video_credit_cost` = `duration × 1` (360p) hoặc `× 3` (720p) | `F:/muse-flow2api/tools/flow_bridge.py:545-549` | Cần tính đúng khi lọc profile đủ credits |
| Bridge chỉ dùng profile `selected && !missing`; cooldown theo kind (`image`/`video`/`all`), `PROFILE_COOLDOWN=120s` | `flow_bridge.py:700-738`, `1318-1325`, `1401-1421`, `1606-1609`, `1690` | Gateway tự failover trong 1 request; studio cần biết khi **tất cả** profile hết credits để trả `retry_at` |
| Gateway `_flow_generate` map lỗi bridge → 400/402/429/503/504, body có `profile` | `F:/muse-flow2api/app.py:3017-3077` | Có thể parse profile lỗi từ body để đánh dấu exhausted |

### 2.2 Pipeline

| Điều | Vị trí | Vấn đề |
|---|---|---|
| `ensure_starting_frames` gom mọi lỗi ảnh vào `unavailable` (message string) | `crates/studio-pipeline/src/jobs.rs:1602-1797` (lỗi `1768-1778`) | Không phân biệt quota/throttle với hard error ⇒ quota ảnh đi đường manual/block sai |
| `run_starting_frames` / `run_assets` coi mọi `unavailable` là `starting_frame_unavailable` | `jobs.rs:1799-1846`, `1916-1954` | Quota ảnh không resumable |
| `run_video` retry 3 lần mọi lỗi, rồi tạo manual task cho mọi scene fail | `jobs.rs:2791-2881` (one-shot), `2882-3068` (multishot), helper `4107-4139` | Quota/throttle bị biến thành manual task; retry vô ích; không lưu `retry_at` |
| `run_video` `ensure_starting_frames` lỗi ⇒ tạo manual cho từng scene thiếu ảnh | `jobs.rs:2640-2670` | Quota ảnh ⇒ manual task oan |
| `run_video` retry loop ngủ 3s/6s kể cả lỗi quota/throttle | `jobs.rs:2802-2824`, `2935-2976` | Tốn thời gian, spam |
| `run_video` dừng ở `blocked` ⇒ `production.resume_until` set `episode.blocked_reason` và giữ status | `crates/studio-pipeline/src/production.rs:252-265`, `584-622` | Đã có cơ chế resumable; thiếu `retry_at` + worker tự resume |
| `run_job` xoá `blocked_reason` trước khi chạy job | `production.rs:655-657` | Với `run_video_stage` (gọi runner trực tiếp) `blocked_reason` cũ còn trong lúc render |
| `PipelineError::Blocked` có `reason/message/unavailable_scenes` | `crates/studio-pipeline/src/error.rs:19-23`, `78-128` | Có thể dùng reason `flow_quota_wait:...` không cần đổi variant |
| `run()` ghi job result `{blocked_reason, unavailable_scenes}` | `jobs.rs:1052-1085` | Chưa có `retry_at` |
| `resolve_mode_a_media_provider` override model theo strategy nếu provider là `muse2api` | `jobs.rs:775-833` | Cần đổi cả strategy và `.env` cho nhất quán |
| `auto_produce_episode` hardcode `"flow"` | `crates/studio-server/src/routes_core.rs:656-689` | Không tôn trọng `default_production_mode` |

### 2.3 Scheduler / server / UI / DB

| Điều | Vị trí / trạng thái | Vấn đề |
|---|---|---|
| Daily scheduler chạy đúng phút cron, tạo tập mới bất kể episode cũ | `crates/studio-server/src/server.rs:251-334` | Chưa có quota worker; có thể tạo tập mới khi tập trước còn dở |
| Batch worker 15s; skip `manual_hold`; kiểm tra 1 job running toàn cục | `server.rs:36-174`, `336-357` (check running `86-105`, skip `124-130`) | Không skip `flow_quota_wait:` ⇒ gọi resume lặp lại khi chưa đến hạn |
| Chưa có cơ chế tự resume episode chờ quota | `server.rs:188-378` | Episode kẹt mãi ở `blocked_reason` |
| `AppState` có repository/production/media_settings/kill switch; chưa có lock điều phối worker | `crates/studio-server/src/state.rs:98-126` | Cần lock chung cho batch worker / quota worker / scheduler |
| Error mapping `Throttled`/`QuotaExceeded` → 502 | `crates/studio-server/src/error.rs:181-182` | Giữ nguyên (API error ngoài pipeline) |
| UI hiển thị raw `blocked_reason` | `crates/studio-web/src/views/mode_a.rs:185,203`, `control.rs:559`, `monitor.rs:344-345` | Cần format "Đang chờ quota … tự chạy lại lúc …" |
| Strategy hiện tại (`project_id=198fbd6d-2db6-49a7-8356-ed88e9f2c522`, row `b45c9480-9165-47e2-a9c1-840891cc811f`) | `project_strategy.strategy_json` | `default_production_mode="code"`, `mode_a_image_model="muse-image"`, `mode_a_video_model="muse-video-2.0"`, `mode_a_multishot_max_seconds=24`, `mode_a_video_duration=6`, `mode_a_shot_mode="multishot"` |
| `.env` hiện tại (local) | `NIGHTMARE_MUSE2API_IMAGE_MODEL=muse-image`, `NIGHTMARE_MUSE2API_VIDEO_MODEL=muse-video` (theo summary; xác nhận lại trước khi sửa), `NIGHTMARE_MEDIA_MODE=muse2api`, `NIGHTMARE_VIDEO_CONCURRENCY=1` | Chưa flow-first |
| Cron kênh | `config/prompt/channel_manager.yaml`: `production_cron_local: "0 9 * * *"`, `publish_hour_vn: 17` | Giữ nguyên; scheduler chạy bù khi rảnh |
| Tập `666382b2-d95e-4ff6-9203-16bf25474900` ("The Neighbor Who Only Comes Out At 3AM") | `data/studio.db` + `data/outputs/666382b2-.../` | 234 scene; 231 `video_path` thật (provider `muse2api`); scene 97–99 thiếu video, đã có `starting_frames/scene-097..099.png` + `asset_path`; 3 `manual_tasks` id `57363849-...` (97), `bde2199a-...` (98), `800d238f-...` (99) status `needs_manual_media`, reason `Mode A provider failed after 3 attempts: Failed to wake or check VM via proxy (Timeout)`, không có `manual_artifacts`; review `final` approved `00becbca-32f6-4c46-95a2-6ffe6b201e6a` (stale, note "Automatic daily publish workflow"); episode `status='awaiting_final_review'`, `blocked_reason=''`; job publish `18cae0ef-...` failed "3 scene(s) have no completed video clip (scenes: 97, 98, 99)"; `clips/` có 315 mp4 = 231 `scene-*.mp4` + 84 `group-*.mp4` |

**Kết luận hiện trạng:** hạ tầng resumable (`PipelineError::Blocked`, `resume_until`, kill switch,
1-job guard) đã có; cái thiếu là **phân loại quota/throttle + mang `retry_at` từ provider lên
episode + worker đánh thức đúng hạn + scheduler biết chờ**.

### 2.5 Bản đồ code hiện tại (tra bằng codebase-memory 2026-12-30)

Ghi lại đúng vị trí code liên quan tới luồng chuẩn §0.5 và phần còn thiếu cho bản REVISED 2.
Các file WIP quota (§4 cũ) **đã có trong working tree (uncommitted)** nhưng chưa có test quota mới
và chưa phải bản phát hành.

| Vùng | Vị trí (symbol) | Hiện có | Thiếu / phải đổi cho REVISED 2 |
|---|---|---|---|
| Luồng stage | `crates/studio-pipeline/src/jobs.rs` dispatch: `rewrite`, `storyboard`, `starting_frames`, `assets`, `audio`, `video`, `assemble`, `publish` | Đủ chuỗi stage, `resume_until` chạy lại theo status | Bước 2–3 (prompt ảnh/video + rule) đang nằm trong storyboard; không có bước prompt riêng kiểm chứng rule — ghi rõ trong spec là nằm ở `run_storyboard` + stage gate |
| LLM | `studio-providers/src/llm.rs`: `ProviderSettings` (`llm_model`, `llm_fallback_model` từ env `NIGHTMARE_LLM_*`), `RouterLLMProvider::models_to_try`, `configured_llm_provider` (hỗ trợ `muse2api` mode) | Chọn model LLM + 1 fallback qua env, built một lần lúc khởi động (`capabilities.rs:205`) | Đọc model LLM từ **strategy** (hot swap không restart); `models_to_try` mở rộng thành danh sách fallback nhiều model; health check model LLM |
| Ảnh | `studio-providers/src/media.rs`: `Muse2ApiMediaProvider`, `generate_image_with_options`; WIP `fetch_admin_flow_profiles`, `FlowProfile`, `flow_image_retry_at`, cache `flow_profile_key` | WIP: flow-image xoay profile, fallback `muse-image-2.0` cho opaque, `retry_at` | Fallback lấy từ **danh sách model ảnh fallback cấu hình** (mặc định muse-image-2.0) |
| Video | `media.rs`: `generate_video_with_images`, `flow_video_needed_credits`, `flow_profile_reset_until` | WIP: flow-video chọn profile đủ credits, xoay profile, hết eligible trả `QuotaExceeded` + `retry_at` | **Chưa có fallback model video**: hết Flow phải thử model trong `mode_a_video_fallback_models` (nếu cấu hình) trước khi trả quota wait; fallback cũng phải quota-aware/throttle-aware |
| Chọn model theo episode | `jobs.rs::resolve_mode_a_media_provider` (đọc `mode_a_image_model`/`mode_a_video_model`/duration từ `project_strategy`) | Media hot swap đã có hiệu lực đầu mỗi job | Bổ sung field fallback models + LLM model vào cùng cơ chế; có episode override riêng |
| Quota wait | `studio-pipeline/src/quota_wait.rs` (WIP, 116 dòng), `jobs.rs` gọi `provider_wait`/`build_blocked` tại `ensure_starting_frames`, `run_assets`, `run_video` | WIP đã tích hợp | Chỉ giữ cho video khi không có fallback; khi có fallback thì fallback chạy trước |
| Scheduler/server | `studio-server/src/quota_worker.rs` (WIP), `server.rs::spawn_quota_worker`, `state.rs::pipeline_guard` | WIP worker due + guard | Không đổi thêm ngoài health check endpoint |
| Settings/UI | `studio-server/src/routes_views.rs::update_settings_config` (nhận `mode_a_image_model`/`mode_a_video_model`), `studio-web/src/views/settings.rs` (`IMAGE_MODEL_OPTIONS`/`VIDEO_MODEL_OPTIONS` hardcode) | Hot swap media model (chọn 1 model) đã có | Thêm select model fallback cho ảnh/video, select model LLM chính/fallback, trạng thái alive + credits từ gateway; options nên lấy động từ health check |
| Gateway health | `GET {base}/v1/models` (trả `profiles`/`profiles_error` cho `flow-*`), `GET /admin/flow/profiles` (credits/reset), `POST /admin/flow/credits` | Chưa cú endpoint studio | Thêm endpoint studio `GET /api/providers/models` (hoặc tương đương) tổng hợp alive + credits để UI và pipeline dùng |
| BGM/SFX | `studio-media/src/audio_sync.rs::mix_sfx_and_bgm_onto_track`, `SyncOptions{bgm_track,sfx_cues}`; `studio-media/src/bgm.rs` | Có code mix | `jobs.rs` **chưa truyền** `bgm_track`/`sfx_cues` vào `sync_master_voiceover` (grep không thấy bgm/sfx trong jobs.rs) → bước 7 chuẩn Mode A còn thiếu wiring |
| Package/thumb | `jobs.rs::run_publish`, `production.rs` (`export_episode_package`, `prepare_episode_youtube_package`) | Đã có | Giữ nguyên |

---

## 3. Nguyên tắc bất biến

1. **Fallback model có kiểm soát (PO 2026-12-30 lần 2)**:
   - **Video**: Flow video hết quota/throttle ⇒ thử **danh sách model video fallback đã cấu hình**
     (`mode_a_video_fallback_models`, thứ tự ưu tiên). **Chưa cấu hình fallback ⇒ chờ quota và
     resume nhiều ngày**. Luôn **cấm** zoompan / Ken Burns / pink noise / ảnh tĩnh animation / manual
     task như đường lùi của video.
   - **Ảnh**: Flow image hết quota/throttle ⇒ thử **danh sách model ảnh fallback** (mặc định
     `muse-image-2.0`); fallback tắt bằng danh sách `null`/rỗng (không có luật cấm riêng cho
   `transparent`).
   - **LLM**: model LLM chính lỗi ⇒ thử danh sách model LLM fallback (gồm LLM Muse qua gateway
     `:18610/v1`).
   - Chỉ thử model **còn sống** theo health check gateway `:18610` (`/v1/models`, flow profiles).
2. **Quota/throttle video ≠ manual**: lỗi `QuotaExceeded` / `Throttled` của video không bao giờ
   gọi `create_mode_a_manual_fallback`. Manual task chỉ dành cho lỗi hard sau bounded retry
   (unavailable / timeout / bad output / invalid input …). Quota/throttle của video chỉ dẫn tới
   quota wait **sau khi đã thử hết model video fallback đã cấu hình** (hoặc chưa cấu hình fallback).
   Ảnh quota/throttle chỉ tạo `flow_quota_wait:image:...` khi model ảnh cuối cùng trong chuỗi fallback
   vẫn quota/throttle.
3. **Quota thắng manual trong `blocked_reason`**: nếu cùng một đợt vừa có scene lỗi quota vừa có
   scene lỗi hard, episode báo `flow_quota_wait:...` để tự resume; manual task của scene hard vẫn
   được tạo và sẽ được xử lý sau khi quota hết chặn (resume sẽ dừng ở
   `manual_media_required` nếu chỉ còn scene manual).
4. **Giữ artifact đã render**: ảnh/clip/group clip đã xong không bị xoá hay render lại. Resume chỉ
   render phần còn thiếu (`video_path` hợp lệ bị skip; starting frame đã có bị adopt).
5. **Một pipeline chạy tại một thời điểm**: quota worker, batch worker, daily scheduler dùng chung
   một lock; trước khi resume kiểm tra không có job `running` nào trong DB. Tôn trọng kill switch
   (`get_kill_switch().active`).
6. **Chờ có hạn**: mọi trạng thái chờ đều có `until` epoch giây hữu hạn (từ `retry_at` provider,
   từ `credits_reset_at` + margin, hoặc fallback env). Không có wait vô hạn.
7. **Một nguồn sự thật**: `episodes.blocked_reason` chứa chuỗi
   `flow_quota_wait:<image|video>:<until_epoch>`; worker và UI parse cùng format. Không thêm bảng.
8. **Model setup + hot swap trên UI**: model chính/fallback cho LLM, ảnh, video sống trong
   `project_strategy` (không hardcode trong code/env); UI Settings chọn được và có hiệu lực ngay cho
   request kế tiếp (không restart). Health check gateway chỉ đọc (trừ nút "Kiểm tra credits" gọi
   `POST /admin/flow/credits`).
9. **Dùng tối đa credits Flow free**: mỗi tài khoản ~50 credits free/ngày — pipeline gọi Flow tới khi
   hết credits; hết credits thì dừng (fallback nếu cấu hình, hoặc quota wait) và **tự chạy tiếp khi
   credits reset**, không bỏ phí credits, không tạo manual task.
10. **Mode B/C, trần clip 10s, preset TTS `mrkane`, không commit `.env`/`data/`/`*.db`/`outputs/`
    giữ nguyên.**

---

## 4. Thiết kế

### 4.1 Provider layer (`crates/studio-providers`)

#### 4.1.1 `ProviderError` mang `retry_at`

Sửa `contracts.rs`:

```rust
Throttled {
    provider_id: String,
    message: String,
    #[serde(default)] // nếu có serialize; enum hiện không derive Serialize
    retry_at: Option<i64>, // Unix epoch seconds (UTC)
},
QuotaExceeded {
    provider_id: String,
    message: String,
    retry_at: Option<i64>,
},
```

- Constructor hiện có `throttled(provider, msg)` / `quota_exceeded(provider, msg)` giữ nguyên chữ
  ký, set `retry_at: None` ⇒ không phá code/test hiện tại.
- Thêm constructor:
  - `quota_exceeded_until(provider_id, message, retry_at: i64)`
  - `throttled_until(provider_id, message, retry_at: i64)`
- Thêm method `pub fn retry_at(&self) -> Option<i64>` (chỉ `Throttled`/`QuotaExceeded` trả giá trị,
  còn lại `None`).
- Thêm `pub fn is_quota_or_throttle(&self) -> bool`:
  `matches!(self, Self::QuotaExceeded { .. } | Self::Throttled { .. })`.
- Các `match` hiện có dùng `{ .. }` (grep xác nhận không có khởi tạo struct trực tiếp ngoài
  `contracts.rs`) nên thêm field không phá vỡ; cập nhật các pattern exhaustive nếu có.

#### 4.1.2 Quota-aware cho `flow-video` (`media.rs::generate_video_with_images`)

Chỉ áp dụng khi `is_flow_bridge_model(&settings.muse2api_video_model)` (tiền tố `flow-`) — model
`muse-video*` giữ nguyên hành vi hiện tại.

**Hằng số/khái niệm:**

```rust
const FLOW_CREDIT_RATE_360P: u32 = 1; // credits/giây
const FLOW_CREDIT_RATE_720P: u32 = 3;
fn flow_video_needed_credits(duration_s: u32, resolution: &str) -> u32 {
    duration_s * if resolution == "360p" { 1 } else { 3 }
}
```

Công thức phải khớp `flow_bridge.py:545-549`. `resolution` lấy từ
`settings.muse2api_video_resolution` (đã normalize: chỉ `"360p"` → 1, còn lại → 720p/3).

**Đọc credits:**

- `GET {base}/admin/flow/profiles` với `Authorization: Bearer {MUSE2API_KEY}` (timeout 10s). Gọi ở
  đầu mỗi request video Flow (không cache lâu; tối đa ~10s trong cùng request) để credits/reset mới
  nhất.
- Parse `{ "profiles": [FlowProfile] }` — chấp nhận cả camelCase lẫn snake_case cho
  `isDefault/is_default`, `credits_limit/creditsLimit`, `credits_reset_at/creditsResetAt`; các field
  số chấp nhận number hoặc chuỗi số; entry thiếu `name` bị bỏ qua:

```rust
struct FlowProfile {
    id: Option<String>,
    name: String,
    is_default: bool,
    selected: bool,
    missing: bool,
    credits: Option<i64>,
    credits_limit: Option<i64>,
    credits_reset_at: Option<i64>,
}
```

- **Endpoint lỗi/timeout/non-200/JSON lỗi (gateway cũ):** log warn và **bỏ qua gating**
  (`admin_profiles = None`). Khi đó: nếu `NIGHTMARE_MUSE2API_PROFILE` ghim cụ thể (không rỗng, không
  `auto`) thì vẫn gửi profile đó; ngược lại gửi request không kèm `profile` để gateway tự chọn.
  Nếu gateway trả 402/429 thì vẫn phân loại quota/throttle như dưới.
- `valid` = profile có `name` không rỗng và `selected && !is_default && !missing`.
- Cache exhausted in-memory: key `base|video|profile` (profile lowercase), value `until_epoch` giây;
  entry có `until <= now` bị xoá khi đọc/ghi. Thay cache `Instant` TTL toàn cục của bản cũ.
- `credits = Some(c)` với `c < needed` ⇒ không chọn profile đó trong lượt này.
- `credits = None` (chưa check) ⇒ vẫn được chọn nhưng xếp **sau** các profile đã biết đủ credits.

**Chọn & xoay profile trong một lần gọi (thứ tự tất định):**

1. **Profile ghim (`NIGHTMARE_MUSE2API_PROFILE` khác rỗng và khác `auto`):** luôn gửi
   `"profile": <pinned>` (bỏ qua credit gating), không tự xoay sang profile khác. Nếu request lỗi
   quota ⇒ trả `ProviderError::quota_exceeded_until("muse2api", msg, retry_at)` với
   `retry_at = credits_reset_at(pinned) + margin` (nếu reset > now) hoặc `now + fallback wait`; nếu
   lỗi throttle 429 ⇒ `throttled_until` (bước 6). Ghim profile ⇒ **không** fallback model (như ảnh
   §4.1.3).
2. **Auto profile + có `admin_profiles`:**
   - **REVISED 3 (PO 2026-12-30):** bên provider không đủ credits để tạo clip (kể cả khi `valid`
     không rỗng và mọi profile có `credits_limit < needed`, hoặc mọi profile `credits < needed`) ⇒
     **luôn là `ProviderError::quota_exceeded_until("muse2api", msg, retry_at)`**, KHÔNG phải
     `invalid_input` và KHÔNG tạo manual task/manual hold. `retry_at` tính như dưới:
     `reset_candidates` = `credits_reset_at > now` của các profile `valid` có `credits_limit` là
     `None` hoặc `>= needed`; nếu không có thì lấy min `credits_reset_at > now` của mọi profile
     `valid`; nếu vẫn không có ⇒ `now + NIGHTMARE_FLOW_QUOTA_FALLBACK_WAIT_SECONDS`. Quota worker
     tự resume khi tới hạn. Fallback model chuỗi §4.1.5 vẫn được thử như bình thường nếu cấu hình.
   - `eligible` = các profile `valid` thỏa **cả**:
     - chưa được thử trong lần gọi này (`attempted`),
     - không bị exhausted cache tới hạn (`is_flow_profile_exhausted` với kind `video`),
     - `credits == None` hoặc `credits >= needed`.
   - Sắp xếp ổn định theo thứ tự gateway, đưa nhóm **đã biết đủ credits** (`credits >= needed`) lên
     trước nhóm `credits == None`. Chọn phần tử đầu tiên, gắn `"profile": name` vào payload
     `/v1/videos`, ghi `attempted` (lowercase).
   - Nếu `eligible` rỗng (đã dùng hết credits Flow): **thử chuỗi model video fallback** §4.1.5
     (nếu `mode_a_video_fallback_models` có giá trị). Nếu fallback thành công ⇒ trả clip, activity ghi
     rõ model fallback đã dùng. Nếu chưa cấu hình fallback hoặc tất cả fallback đều quota/throttle:
     tính `retry_at` của Flow rồi trả `ProviderError::quota_exceeded_until("muse2api", msg, retry_at)`:
     - `reset_candidates` = `credits_reset_at > now` của các profile `selected && !is_default &&
       !missing` có `credits_limit` không xác định (`None`) hoặc `>= needed`.
     - Có ⇒ `retry_at = min(reset_candidates) + NIGHTMARE_FLOW_QUOTA_MARGIN_SECONDS` (mặc định 60s).
     - Không có ⇒ `retry_at = now + NIGHTMARE_FLOW_QUOTA_FALLBACK_WAIT_SECONDS` (mặc định 1800s).
3. **Auto profile + `admin_profiles = None` (gateway cũ/endpoint lỗi):** gửi `profile: "auto"` (bỏ
   trống tương đương) để **gateway tự chọn & tự xoay profile** (`API.md`: `profile` `"auto"`/null ⇒
   tự chọn & đổi khi hết tín dụng; trừ khi env profile ghim cụ thể); nếu quota ⇒
   `quota_exceeded_until` với `now + fallback wait`; không thử profile khác trong cùng call.
4. **Gửi request & retry mạng:** `POST /v1/videos` như hiện tại; với Flow **không retry `429`** ở
   tầng HTTP (chỉ retry mạng/backoff cho `502/503/504`, tối đa 4 attempt). Vòng poll
   `/v1/videos/{id}` cũng phân loại `429` → throttle ngay, không retry mù.
5. **Khi create/poll trả quota error** (`is_flow_quota_error(status, body)` = `402` hoặc body chứa
   `Flow model limit reached` / `hết lượt tạo` / `not enough flow credits` / `no flow credits` /
   `insufficient flow credits`):
   - Trích tên profile từ JSON body (`profile` field) hoặc regex `profile X:`
     (`extract_flow_profile_from_error`, đã có).
   - Đánh dấu exhausted **kind `video`** cho profile bị nêu tên **và** profile đã gửi (`sent`) tới
     `until = credits_reset_at(profile) + margin` (nếu profile có reset > now) ngược lại
     `now + FLOW_PROFILE_COOLDOWN_SECS` (1800s); ghi vào `attempted`.
   - Ghi chú: `credits_reset_at` lấy từ snapshot `admin_profiles` của lần gọi.
   - `pinned` ⇒ trả `quota_exceeded_until` ngay với `retry_at` tính cho pinned (bước 1).
   - Auto + có `admin_profiles` ⇒ quay lại bước 2 để chọn profile kế tiếp trong cùng lần gọi (tối đa
     `valid.len()` lần; không sleep dài ngoài backoff mạng).
   - Không còn profile eligible ⇒ thử chuỗi model video fallback (§4.1.5) nếu đã cấu hình; nếu
     không có fallback hoặc fallback cũng quota/throttle ⇒ trả `quota_exceeded_until` như bước 2
     (`reset_candidates` của Flow, hoặc `now + fallback wait`).
   - Auto + `admin_profiles = None` ⇒ gửi request không `profile`; nếu quota và có fallback video
     đã cấu hình ⇒ thử fallback (§4.1.5), ngược lại trả `quota_exceeded_until` với
     `retry_at = now + fallback wait`.
6. **Khi status `429` (rate limit / anti-abuse, không phải hết credits):**
   - Không xoay profile, không retry 429 trong cùng call. Nếu `mode_a_video_fallback_models` có cấu
     hình ⇒ thử chuỗi video fallback (§4.1.5) một lần; fallback thành công ⇒ trả clip.
   - Nếu không có fallback hoặc fallback cũng throttle/quota ⇒ trả
     `ProviderError::throttled_until("muse2api", msg, retry_at)` với
     `retry_at = now + max(Retry-After, 30)` nếu header `Retry-After` là số giây hợp lệ, ngược lại
     `now + NIGHTMARE_FLOW_THROTTLE_WAIT_SECONDS` (mặc định 120s); pipeline chuyển sang trạng thái
     chờ.
7. **Phạm vi áp dụng:** `generate_video` / `generate_video_multishot` /
   `generate_video_with_images` đều đi qua `generate_flow_video`; `dur` sau clamp
   (`clamp_multishot_duration_for_model` / `clamp_muse2api_duration_for_model`, 3..=10s) là tham số
   tính credits. Không đổi `MAX_VIDEO_DURATION_S = 10`. Model `muse-video*` (non-flow) giữ nguyên
   hành vi cũ.

**Lưu ý tương tác retry của gateway:** `flow_bridge.py` đã tự failover giữa các profile selected
trong một request và có thể chỉ trả 402 khi tất cả fail; việc studio chủ động chọn profile đủ
credits giúp tránh gateway thử profile rỗng, giảm 402 và biết chính xác profile cần tránh. Nếu
gateway trả 402 không kèm `profile` (do failover nội bộ), studio tính `retry_at` từ toàn bộ
profiles như bước 2 và đánh dấu profile đã gửi (nếu có) là exhausted.

#### 4.1.3 Quota-aware cho `flow-image` (`media.rs::generate_image_with_options`)

- Chỉ áp dụng cho model Flow (`flow-image` / tiền tố `flow-`); `muse-image*` giữ hành vi cũ.
- Đọc `/admin/flow/profiles` (timeout 10s) để biết profile `selected && !is_default && !missing`,
  credits và `credits_reset_at`; fallback danh sách profile từ `/v1/models` nếu endpoint admin
  lỗi/không có.
- **Xoay profile (auto, `NIGHTMARE_MUSE2API_PROFILE` rỗng hoặc `auto`):** khi request Flow trả lỗi
  quota (`402`/body hết lượt) ⇒ đánh dấu profile vừa gửi (và profile bị nêu tên trong body nếu có)
  exhausted kind `image` tới `credits_reset_at + margin` hoặc `now + NIGHTMARE_FLOW_IMAGE_QUOTA_WAIT_SECONDS`
  (mặc định 1800s); thử lần lượt profile chưa exhausted/chưa thử trong danh sách với `"profile"`.
  Lỗi mạng/5xx giữ retry/backoff hiện có của `post_image_request`.
- **Fallback ảnh theo danh sách cấu hình** `mode_a_image_fallback_models` (REVISED 2; mặc định
  `["muse-image-2.0"]`; **`null`/`[]` ⇒ không fallback** — PO 2026-12-30): nếu sau khi xoay hết
  profile Flow vẫn còn quota ⇒ gọi lần lượt từng model trong danh sách (bỏ model trùng/chính),
  bỏ `profile` khỏi payload (giữ `background` nếu client yêu cầu), dừng ở model đầu tiên thành
  công, log warn rõ. Không có luật cấm riêng theo `background` (opaque hay transparent đều theo
  đúng danh sách; `null`/rỗng là cách duy nhất để tắt fallback).
  - Fallback thành công ⇒ trả ảnh bình thường (`used_flow_model=false`), ghi `model`/`fallback_from`.
  - Mỗi fallback lỗi `429` ⇒ thử model kế; hết danh sách ⇒ `Throttled` kèm `retry_at`
    (`Retry-After` ≥ 30s nếu có, ngược lại `now + NIGHTMARE_FLOW_THROTTLE_WAIT_SECONDS` 120s).
  - Fallback lỗi quota/402 ⇒ thử model kế; hết danh sách ⇒ `QuotaExceeded` kèm `retry_at`:
    `min(credits_reset_at > now của profile hợp lệ) + margin` nếu có, ngược lại
    `now + NIGHTMARE_FLOW_IMAGE_QUOTA_WAIT_SECONDS`.
  - Fallback lỗi hard ⇒ giữ nguyên phân loại lỗi (HTTP status/bad_output), không đổi sang quota,
    không thử model kế.
  - Danh sách `null`/rỗng ⇒ không fallback; hết profile Flow ⇒ `QuotaExceeded` kèm `retry_at` như
    trên.
  - Không thêm env `NIGHTMARE_FLOW_IMAGE_ALLOW_MUSE_FALLBACK` (đã bỏ sau Q1).
- **Profile ghim cụ thể:** không tự xoay profile khác; fallback vẫn theo danh sách cấu hình
  (nếu danh sách `null`/rỗng ⇒ không fallback). Quota ⇒ `QuotaExceeded` với `retry_at` như trên;
  throttle ⇒ `Throttled` với `retry_at`.
- Cache exhausted dùng key `base|image|profile`, value `until_epoch` giây (thay `Instant`); TTL =
  `credits_reset_at + margin` nếu có reset > now, ngược lại `NIGHTMARE_FLOW_IMAGE_QUOTA_WAIT_SECONDS`.

#### 4.1.4 Provider khác

- `muse-image*`, `muse-video*` (non-flow): giữ nguyên; lỗi 402/429 vẫn `QuotaExceeded`/`Throttled`
  với `retry_at: None` (pipeline dùng fallback wait — xem §4.2.1).
- `classify_http_status` giữ nguyên mapping; không cần sửa adapter base (media layer tự gắn
  `retry_at` cho Flow).

#### 4.1.5 Chuỗi fallback model + health check gateway `:18610`

**Nguồn cấu hình (hot swap — đọc từ `project_strategy` mỗi job, không cần restart):**

| Loại | Model chính (strategy key) | Fallback (strategy key, mảng có thứ tự) | Mặc định khi không có key |
|---|---|---|---|
| LLM (bước 1–3) | `mode_a_llm_model` | `mode_a_llm_fallback_models` | Chính: `NIGHTMARE_LLM_MODEL` (env); fallback: `[]` (hoặc `NIGHTMARE_LLM_FALLBACK_MODEL` cũ) |
| Ảnh (bước 4) | `mode_a_image_model` | `mode_a_image_fallback_models` | Chính: env/`flow-image`; fallback: `["muse-image-2.0"]` |
| Video (bước 5) | `mode_a_video_model` | `mode_a_video_fallback_models` | Chính: env/`flow-video`; fallback: `[]` (**không fallback ⇒ quota wait**) |

- Giá trị rỗng/không hợp lệ bị bỏ; khử trùng lặp; giữ thứ tự PO nhập; model chính không lặp lại
  trong fallback.
- LLM: `RouterLLMProvider` (hoặc wrapper mới) đọc danh sách `[primary, ...fallback]`; mỗi model
  gắn base URL của nhà cung cấp nó: 9Router (`NIGHTMARE_LLM_BASE_URL`, mặc định
  `http://localhost:20128/v1`) và gateway Muse (`{NIGHTMARE_MUSE2API_URL}/v1`, tức
  `http://127.0.0.1:18610/v1`, model `muse-spark`) dùng chung `/v1/chat/completions`. `models_to_try`
  trả `(base_url, model)`; `GET /api/providers/models` gộp model healthy từ cả hai nguồn.
- Ảnh/video: `Muse2ApiMediaProvider` nhận danh sách fallback từ settings (mở rộng
  `CanvasCDPSettings`); khi model chính hết quota/throttle/unavailable ⇒ lần lượt gọi model kế tiếp
  trong danh sách (cùng prompt/ảnh ref, model fallback không gửi `profile` Flow).
  - Phân loại lỗi để fallback: `QuotaExceeded`, `Throttled`, `Unavailable` ⇒ thử model kế tiếp.
  - `InvalidInput`, `BadOutput`, `Config` ⇒ **không** fallback, trả lỗi hard ngay.
  - Fallback cũng quota/throttle ⇒ tiếp tục model sau; hết danh sách ⇒ trả `QuotaExceeded`/
    `Throttled` cuối với `retry_at` ưu tiên từ Flow (reset của profile Flow) nếu model chính là Flow,
    ngược lại `retry_at = None` (pipeline dùng fallback wait).
  - Nếu model chính không **alive** theo health check (chưa cấu hình/không có trong `/v1/models`/
    flow profiles rỗng) ⇒ bỏ qua model đó, dùng model fallback alive đầu tiên; không gọi mù.
  - Video **không** fallback sang zoompan/Ken Burns/ảnh tĩnh/pink noise (giữ nguyên bất biến §3.3).
- **Health check** (read-only trừ nút kiểm tra credits):
  - `GET {base}/v1/models` (Bearer `MUSE2API_KEY`, timeout 10s) ⇒ danh sách model sống; field
    `profiles`/`profiles_error` cho `flow-image`/`flow-video`.
  - `GET {base}/admin/flow/profiles` ⇒ credits, `credits_limit`, `credits_reset_at` từng profile.
  - `alive(model)`: model có trong `/v1/models`; với `flow-*`: `profiles` không rỗng và không
    `profiles_error`; với `flow-video` cần thêm: có ít nhất 1 profile `valid` có `credits >= needed`
    hoặc `credits == None`.
  - Endpoint studio mới `GET /api/providers/models` trả `{ llm: [{id, alive, reason, roles}], image:
    [...], video: [...], flow_profiles: [{name, selected, credits, credits_limit, credits_reset_at}],
    checked_at }` để UI Settings đổ options + badge trạng thái.
  - `POST /api/providers/models/refresh-credits` (chỉ khi người dùng bấm) → gọi gateway
    `POST /admin/flow/credits`, cập nhật snapshot; pipeline không tự gọi endpoint này.
  - Cache snapshot health tối đa 60s để tránh gọi gateway mỗi scene; khi một scene fail, lần thử
    fallback buộc refresh snapshot.
- **Ghi vết**: activity/job result thêm `model` đã dùng và `fallback_from` (nếu có); UI storyboard/
  monitor hiển thị model đã tạo ảnh/clip đó.

### 4.2 Pipeline layer (`crates/studio-pipeline`)

#### 4.2.1 Module mới `quota_wait.rs`

```rust
pub const QUOTA_WAIT_PREFIX: &str = "flow_quota_wait:";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuotaKind { Image, Video }
impl QuotaKind {
    pub fn as_str(self) -> &'static str { match self { Self::Image => "image", Self::Video => "video" } }
    pub fn parse(raw: &str) -> Option<Self> { ... }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QuotaWait { pub kind: QuotaKind, pub until: i64 }

/// `flow_quota_wait:<kind>:<until_epoch_seconds>`
pub fn encode(kind: QuotaKind, until_epoch_secs: i64) -> String {
    format!("{QUOTA_WAIT_PREFIX}{}:{until_epoch_secs}", kind.as_str())
}
pub fn parse(reason: &str) -> Option<QuotaWait> { ... }
pub fn is_quota_wait(reason: &str) -> bool { parse(reason).is_some() }
```

- `parse`: trim; phải bắt đầu bằng prefix; split `:` đúng 3 phần; `kind` ∈ {`image`,`video`};
  `until` parse `i64` > 0; sai format ⇒ `None` (không panic).
- `until` dùng Unix epoch giây UTC (`chrono::Utc::now().timestamp()`).
- Helper `provider_wait(err: &ProviderError, kind: QuotaKind) -> Option<i64>`:
  - Nếu `err.is_quota_or_throttle()`:
    - `err.retry_at()` nếu `Some(t)` (đảm bảo `t > now`; nếu `t <= now` thì `t = now + 1`).
    - `None` ⇒ fallback theo loại: `Throttled` → `now + NIGHTMARE_FLOW_THROTTLE_WAIT_SECONDS`
      (120s); `QuotaExceeded` + `Image` → `now + NIGHTMARE_FLOW_IMAGE_QUOTA_WAIT_SECONDS` (1800s);
      `QuotaExceeded` + `Video` → `now + NIGHTMARE_FLOW_QUOTA_FALLBACK_WAIT_SECONDS` (1800s).
  - Ngược lại `None`.
  - Đọc env mỗi lần gọi hoặc cache bằng `OnceLock`; chấp nhận `std::env::var` trực tiếp (nhẹ,
    đổi env cần restart server).
- Helper `build_blocked(kind, until, scenes, message) -> PipelineError`:
  `PipelineError::blocked_scenes(encode(kind, until), message, scenes)`.
- Export module + `QuotaKind`/`QuotaWait`/`encode`/`parse`/`is_quota_wait`/`provider_wait`/
  `build_blocked` từ `lib.rs` để server và tests dùng.

#### 4.2.2 `ensure_starting_frames` (`jobs.rs:1602-1797`)

- Thêm map `let mut quota_wait: Map<String, Value> = Map::new();`.
- Trong vòng xử lý kết quả (`Err(err)` tại `1768-1778`):
  - Nếu `let Some(retry_at) = quota_wait::provider_wait(&err, QuotaKind::Image)`:
    - `quota_wait.insert(num.to_string(), json!({ "message": msg, "retry_at": retry_at }));`
    - Activity `"starting_frame_quota_wait"`: `"STARTING_FRAME_QUOTA_WAIT: scene {num} — {msg} (retry_at {retry_at})"`.
    - **Không** thêm vào `unavailable`.
  - Ngược lại: giữ nguyên `unavailable` + activity `STARTING_FRAME_UNAVAILABLE` như hiện tại.
- Trả về thêm `"quota_wait": quota_wait` trong JSON summary (các field cũ giữ nguyên).
- Helper nội bộ `summary_quota_wait(&summary) -> Option<(i64, Vec<u32>)>`: đọc `quota_wait` object,
  lấy các scene có `retry_at`; trả `(min_until, sorted scenes)` (min để thử lại sớm nhất; nếu nhiều
  scene chung một đợt quota, `until` bằng nhau; nếu một scene retry_at xa hơn, resume sớm rồi scene
  đó sẽ block lại với until mới).
- Mọi nơi gọi `generate_starting_frame_with_refs` giữ nguyên truyền `ProviderError` không map mất
  `retry_at` (hàm này đã `?` trực tiếp, không retry nội bộ).

#### 4.2.3 `run_starting_frames` (`jobs.rs:1799-1846`)

Thứ tự ưu tiên sau `ensure_starting_frames`:
1. `if let Some((until, scenes)) = summary_quota_wait(&summary)` ⇒ trả
   `PipelineError::blocked_scenes(encode(Image, until), "Google Flow image quota/throttle — {n} scene(s) waiting; retry after {until}", scenes)`.
2. Nếu không có quota ⇒ xử lý `unavailable` ⇒ `STARTING_FRAME_BLOCKED_REASON` như hiện tại.

`run_assets` (`jobs.rs:1916-1954`) — thứ tự bắt buộc sau khi `ensure_starting_frames` trả về:

1. **Đồng bộ ảnh đã tạo trước khi kiểm tra lỗi:** với mọi scene đã có `starting_frame_path`, cập
   nhật `asset_path` (copy từ `starting_frame_path`) và persist storyboard. Việc này chạy **kể cả
   khi `summary` có `quota_wait`** để resume sau không phải làm lại ảnh đã xong.
2. **Nếu `summary_quota_wait` Some** ⇒ trả ngay `PipelineError::blocked_scenes(encode(Image, until),
   msg, quota_scenes)` (reason `flow_quota_wait:image:<until>`, `unavailable_scenes = quota
   scenes`). Không trả `starting_frame_unavailable`, không tạo manual task.
3. **Nếu không quota** ⇒ giữ nguyên logic `unavailable` → `STARTING_FRAME_BLOCKED_REASON`.

#### 4.2.4 `run_video` — chuẩn bị ảnh (`jobs.rs:2640-2670`)

- Sau `ensure_starting_frames`:
  - Nếu `summary_quota_wait(&frames)` Some `(until, quota_scenes)`:
    - Chỉ tạo manual fallback cho các scene trong `frames.unavailable` (hard error) — **không** tạo
      cho quota scenes.
    - Trả `PipelineError::blocked_scenes(encode(Image, until), "Google Flow image quota/throttle while preparing starting frames", quota_scenes)`.
    - Quota thắng manual: `blocked_reason` của episode là `flow_quota_wait:image:<until>` dù có
      scene hard error kèm theo.
  - Nếu không quota ⇒ giữ nguyên hành vi hiện tại (tạo manual cho `unavailable` rồi
    `STARTING_FRAME_BLOCKED_REASON`).
- Lưu ý: 666382b2 có đủ 234 starting frames nên `ensure_starting_frames` không gọi provider ảnh;
  nhánh này chủ yếu cho tập mới.

#### 4.2.5 `run_video` — render video (one-shot & multishot)

**One-shot** (`jobs.rs:2791-2881`):

- Retry loop 3 lần (`2802-2824`): khi `Err(err)`:
  - Nếu `err.is_quota_or_throttle()` ⇒ `last_err = Some(err); break;` ngay (không `sleep`, không
    thử lần 2/3). Xoá file output dở dang như hiện tại.
  - Hard error ⇒ giữ retry 3 lần + sleep 3s/6s.
- Khi phân loại kết quả từng scene:
  - Thành công: ghi `video_path` như cũ.
  - `Err(err)` với `provider_wait(&err, QuotaKind::Video)` Some `retry_at`:
    - **Không** gọi `create_mode_a_manual_fallback`.
    - `quota_scenes.push(scene_number)`; `quota_until = min(quota_until, retry_at)`.
    - Activity `"video_quota_wait"`: `"VIDEO_QUOTA_WAIT: scene {num} — {err} (retry_at {retry_at})"`.
  - Hard error: giữ nguyên manual fallback + `manual_scenes` + `first_err`.
  - `(None, None)` (không có lỗi chi tiết): coi như hard `ProviderError::unavailable(...)` như cũ
    ⇒ manual.
- **Dừng sớm wave khi gặp quota/throttle**: sau mỗi wave, nếu `quota_scenes` không rỗng ⇒
  `break` vòng `for wave in pending.chunks(concurrency)` (các scene chưa render sẽ được resume
  sau; giữ mọi clip đã xong). Nhờ `NIGHTMARE_VIDEO_CONCURRENCY=1`, thực tế mỗi lần chỉ 1 request.
- Persist storyboard (`update_episode_storyboard`) sau khi có clip thành công (và trước khi return)
  như hiện tại (`2868-2870`).
- Sau khi dừng:
  1. Nếu `quota_scenes` không rỗng ⇒ trả
     `PipelineError::blocked_scenes(encode(Video, quota_until), format!("Google Flow video quota/throttle — {n} scene(s) waiting; retry after {until}"), quota_scenes)`
     (quota thắng manual).
  2. Nếu không quota và `manual_scenes` không rỗng ⇒ giữ nguyên `Blocked(manual_media_required,
     scenes=manual_scenes)`.
  3. Nếu không quota, không manual, `first_err` Some ⇒ `Err(first_err.into())` như cũ.

**Multishot** (`jobs.rs:2882-3068`):

- Tương tự one-shot:
  - Trong vòng retry 3 lần mỗi group (cả nhánh `use_at_image_tags` `group_*` và nhánh còn lại
    `generate_video_multishot` `2955-2976`): lỗi quota/throttle ⇒ dừng retry ngay.
  - Khi group `Err(err)`:
    - Nếu quota/throttle (hoặc `err.retry_at()` Some): **không** tạo manual cho các slot; đẩy toàn
      bộ `slot.scene_number` vào `quota_scenes`; cập nhật `quota_until = min(...)`; activity
      `VIDEO_QUOTA_WAIT` cho group.
    - Hard error: tạo manual cho từng slot như cũ (`3040-3052`).
  - Sau mỗi wave, nếu `quota_scenes` không rỗng ⇒ `break` outer loop; các group chưa chạy sẽ được
    resume sau. Group đã thành công (và đã slice thành scene clip) được giữ nguyên.
- Cuối cùng thứ tự ưu tiên giống one-shot: quota > manual > first_err.
- Với 666382b2: pending là 3 scene liên tiếp 97, 98, 99 có tổng duration 9.85 + 6.86 + 6.0 =
  22.71s > `max_duration_s=10` ⇒ `pack_multishot_groups` tách thành 3 group đơn:
  `scene-097.mp4` (dur 10), `scene-098.mp4` (dur 7), `scene-099.mp4` (dur 6). Tên group clip
  (`multishot.rs:137-146`) không trùng 84 `group-*.mp4` cũ; **không ghi đè** clip cũ.

#### 4.2.6 Kết quả job & production

- `jobs.rs::run()` (`1052-1085`): giữ `blocked_reason` + `unavailable_scenes`; thêm
  `"retry_at": quota_wait::parse(reason).map(|w| w.until)` và
  `"quota_kind": quota_wait::parse(reason).map(|w| w.kind.as_str())` (optional additive) vào job
  result khi blocked. Không đổi format các block khác (retry_at/quota_kind vắng/null).
- `production.rs::resume_until` (`252-265`):
  - Trước khi `run_video_stage` gọi video, nếu `blocked_reason` hiện tại bắt đầu
    `flow_quota_wait:` ⇒ `repository.set_episode_blocked_reason(episode_id, "")` để UI không hiển
    thị "chờ quota" trong lúc đang render (nếu fail quota mới, `run_video_stage` trả reason và
    dòng `255-257` set lại ngay).
  - `run_video_stage` (`584-622`): khi log activity blocked, phân biệt message:
    - Nếu `quota_wait::parse(reason)` Some ⇒ log `BLOCKED {reason}: {scenes} scene(s) chờ quota
      Google Flow, tự resume lúc <iso>` thay vì "have no starting frame".
    - Giữ nguyên logic `Ok(reason.to_string())` để `resume_until` set `blocked_reason`.
  - Không cần sửa logic quality gate / assemble / review / publish: khi quota hết chặn, `resume`
    chạy tiếp `VideoReady → evaluate_quality_gate → assemble → awaiting_final_review → (auto
    publish nếu đủ điều kiện như hiện tại)`.

#### 4.2.7 `manual_hold` / `manual_media_required` có thời hạn (REVISED 2 — PO 2026-12-30)

PO định nghĩa: `manual_hold` là khi luồng tự động hết giới hạn tạo ảnh/video (hoặc lỗi hard) ⇒ tạm
dừng để **người vào làm hộ và upload media lên khi rảnh** (manual chỉ là hỗ trợ tuỳ chọn, không
phải đường làm việc riêng — xem §11.1); **không được hold vĩnh viễn**.

- `manual_hold` = trạng thái tạm (không phải terminal): giữ `manual_tasks` + UI card upload thủ
  công; người upload xong ⇒ resume ngay như hiện tại.
- **Hạn hold:** `manual_hold_until` = `max(quota reset_at kế tiếp + margin nếu biết, now +
  NIGHTMARE_MANUAL_HOLD_TTL_SECONDS)` (env mới, mặc định 86400s = 24h). Lưu trong `blocked_reason`
  dạng `manual_hold:<until_epoch>` (hoặc cột/JSON riêng nếu schema sẵn có — không đổi schema §0.4
  nếu không cần; parse giống `flow_quota_wait`).
- **Hết hạn:** quota worker (cùng tick 60s) thấy `manual_hold` quá hạn ⇒ clear hold, đưa episode trở
  lại đường tự động (`resume`) cho các scene còn thiếu; nếu vẫn quota ⇒ `flow_quota_wait:*`; nếu
  lỗi hard lại ⇒ tạo/cập nhật manual task + hold mới với hạn mới (không hold vĩnh viễn). Scene đã
  có `asset_path`/`video_path` hợp lệ được giữ nguyên, không render lại.
- **Trong lúc hold:** batch worker bỏ qua; daily scheduler coi là không in-flight (như cũ) để không
  chặn tập mới; UI hiển thị `Đang chờ người upload media — tự thử lại lúc HH:MM dd/mm` (dùng cùng
  helper format).
- `manual_media_required` được xử lý cùng quy tắc (coi như `manual_hold` khi có manual task chờ
  người; hết hạn ⇒ thử lại tự động). Nếu không có manual task nào chờ ⇒ không hold.
- Lưu ý code hiện tại: `manual_hold` chỉ được **đọc** ở `server.rs:62,172` (skip), chưa có nơi set
  trong Rust — cần thống nhất nơi set khi làm manual path.

### 4.3 Scheduler / server layer (`crates/studio-server`)

#### 4.3.1 Lock điều phối trong `AppState`

Thêm vào `AppState` (`state.rs:98-126`):

```rust
pub pipeline_guard: Arc<tokio::sync::Mutex<()>>, // khởi tạo Arc::new(Mutex::new(()))
```

- Mọi entry point pipeline dùng **non-blocking** `try_lock` (không `lock().await` trong worker) để
  không chờ chéo/deadlock; bận ⇒ bỏ tick, lần tick sau thử lại.
- `process_one_queued_batch_step`: `let Ok(_guard) = state.pipeline_guard.try_lock() else { return
  false; };` ở đầu (sau kill switch check, trước khi đọc batch/chọn episode).
- Quota worker tick: `state.pipeline_guard.try_lock()` trước khi chọn/resume episode; giữ guard suốt
  `production.resume(...).await`; bận ⇒ skip tick.
- Daily scheduler: sau khi qua kill switch + in-flight check, lấy
  `state.pipeline_guard.clone().try_lock_owned()`; bận ⇒ `continue` (không set `last_run_day`). Guard
  được move vào task spawn và giữ suốt quá trình discover + `produce`.
- Không lồng guard: mỗi entry point chỉ acquire đúng một lần ở tầng ngoài cùng.
- Mục tiêu: không bao giờ có 2 luồng cùng `production.resume` / `produce`; check job `running` toàn
  cục (batch worker/quota worker) vẫn giữ như lớp phòng thủ thứ hai.

#### 4.3.2 Batch worker không spam episode quota wait

Trong `process_one_queued_batch_step` (`server.rs:110-133`):
- Bỏ qua episode có `blocked_reason` bắt đầu bằng `flow_quota_wait:` (`continue;`) — quota worker là
  chủ sở hữu việc resume các episode này. Không set cooldown, để batch tiếp tục với episode khác
  cùng batch (nếu có) hoặc chờ.
- Bỏ qua cả `manual_hold` và `manual_media_required` (episode chờ người không nên bị resume lặp mỗi
  15s).
- Giữ nguyên điều kiện chỉ chạy 1 job/1 pipeline tại một thời điểm và guard 1 job `running` toàn cục.

#### 4.3.3 Quota-resume worker

Module `crates/studio-server/src/quota_worker.rs` (export trong `lib.rs`):

```rust
pub fn due_quota_wait_episodes(episodes: &[Value], now_epoch: i64, cooldowns: &HashMap<String, Instant>) -> Vec<(String, QuotaWait)>
```

- Hàm thuần (dễ unit test): lọc episodes:
  1. `production_mode` không phải `code`/`gemini` (Mode A; rỗng coi như `flow`).
  2. `status` không thuộc terminal: `awaiting_final_review`, `final_approved`, `completed`,
     `published`, `scheduled` (giống `TERMINAL_BATCH_EP_STATUSES`).
  3. `quota_wait::parse(blocked_reason)` Some.
  4. `wait.until <= now_epoch`.
  5. Không nằm trong `cooldowns`.
  - Sắp xếp theo `until` tăng dần (rồi `updated_at` cũ trước). Trả danh sách.

Vòng worker (spawn trong `serve_api` cùng chỗ daily scheduler/batch worker):
- Env: `NIGHTMARE_QUOTA_WORKER_ENABLED` (mặc định bật; `0/false/no/off` tắt),
  `NIGHTMARE_QUOTA_WORKER_INTERVAL_SECONDS` (mặc định 60, min 5),
  `NIGHTMARE_QUOTA_WORKER_COOLDOWN_SECONDS` (mặc định 900).
- Có stop channel giống scheduler/batch (`oneshot`), ticker `interval`; delay khởi động ~5s trước
  tick đầu để server ổn định.
- Mỗi tick:
  1. Kill switch `active` ⇒ skip.
  2. Nếu có bất kỳ job `status == "running"` trong DB (duyệt episodes như batch worker
     `86-105`) ⇒ skip.
  3. `try_lock` `state.pipeline_guard`; bận ⇒ skip.
  4. `repository.list_episodes(None)` → `due_quota_wait_episodes` → lấy **1** episode đầu.
  5. Log + gọi `state.production.resume(&ep_id, true).await`:
     - `Ok(_)` ⇒ log `quota worker resumed episode`; activity `"quota_worker"`: "Đã tự chạy lại sau
       khi chờ quota Google Flow." Nếu episode vẫn blocked quota với `until` mới, vòng sau sẽ tiếp
       tục chờ tới hạn đó (không resume lặp trước `until`).
     - `Err(err)` ⇒ log error (đã scrub secret), `add_activity(ep_id, "quota_worker", "Lỗi tự chạy
       lại sau quota: {scrub}")`, chèn `cooldowns[ep_id] = Instant::now()`. Cooldown hết hạn sau
       `NIGHTMARE_QUOTA_WORKER_COOLDOWN_SECONDS`; chỉ ảnh hưởng episode đó.
  6. Nhả lock; tick sau tiếp tục (chỉ 1 episode mỗi tick để giữ in-flight=1).
- Khi `NIGHTMARE_QUOTA_WORKER_ENABLED=0/false/no/off`: không spawn worker; episode quota wait vẫn
  giữ nguyên `blocked_reason`, resume thủ công qua API vẫn hoạt động.
- Tôn trọng graceful shutdown: gửi stop như các worker khác; await handle.

**Về `resume(&ep_id, true)`**:
- Episode bị block ở `run_assets` (status `assets_approved`) ⇒ `resume_until` vào nhánh
  `AssetsApproved` → `run_assets` lại, ảnh đã có được adopt, chỉ render ảnh thiếu.
- Episode bị block ở video (status `audio_ready`) ⇒ bỏ qua audio (đã ready), `run_video_stage` lại,
  clear blocked quota cũ khi bắt đầu, skip scene có `video_path` hợp lệ, render nốt.
- Episode bị block ở bước chuẩn bị ảnh trong `run_video` (vẫn `audio_ready`) ⇒ lần resume sau đi vào
  `run_video_stage`, `ensure_starting_frames` adopt ảnh đã có và chỉ tạo ảnh thiếu.
- Các status khác có quota wait (nếu có) đi theo đường `resume` tự nhiên: `run_assets`/`run_video`
  đều gọi `ensure_starting_frames`. Nếu status lạ khiến resume không chạy stage nào, worker thử lại
  theo `until`/cooldown (an toàn, không mất dữ liệu).

#### 4.3.4 Daily scheduler sửa đổi (`server.rs:251-334`)

> **Cập nhật 2026-12-30 (change `auto-production-scheduler`):** phần "daily scheduler đơn lẻ" dưới
> đây đã được thay bằng scheduler **theo từng mode**; chi tiết vận hành ở
> `docs/PRODUCTION-RUNBOOK.md` §9. Tóm tắt thay đổi so với mục này:
> - Lịch nằm ở `production_schedules.{flow,code,gemini}` (`enabled`, `cron_local`); scheduler chạy
>   độc lập từng mode, không dùng `default_production_mode`. Khi khóa mới vắng mặt, `flow` kế thừa
>   `daily_publish_schedule.enabled` + `production_cron_local`; `code`/`gemini` tắt.
> - Trạng thái bền vững ở bảng `production_schedule_runs` (mỗi project/mode/ngày local một row
>   `trigger=cron`), thay cho `last_run_day` in-memory. Cổng theo thứ tự `kill_switch` →
>   `invalid_cron` → `pipeline_busy` → `mode_in_flight` → `discover_failed`; lỗi discover/start ghi
>   trên run và thử lại theo backoff (`NIGHTMARE_SCHEDULE_MAX_ATTEMPTS_PER_DAY` mặc định 3,
>   `NIGHTMARE_SCHEDULE_DISCOVER_BACKOFF_SECONDS` mặc định 600).
> - In-flight = chỉ episode có job `queued`/`running`, đang giữ guard, hoặc `flow_quota_wait:*`
>   (quota-wait **vẫn** tính in-flight, chặn run `flow` mới). Episode `audio_ready` không job là
>   `stalled`: không chặn scheduler, được recovery worker (`NIGHTMARE_RECOVERY_WORKER_ENABLED`,
>   mặc định bật, tick 300s) tự `resume(approve_all=true)`, cooldown lỗi 15 phút → tối đa 4h.
> - Run qua cổng ưu tiên `resume_episode` tập `stalled` cũ nhất rồi mới discover/tạo tập mới
>   (`create_episode`); `post /api/schedule/run` dùng chung đường này với `trigger=manual`.
> - Timezone lấy từ `daily_publish_schedule.timezone`, offset cố định (không DST).

1. **Điều kiện thời gian** (giờ địa phương của server): thay `hour == target && minute == target`
   bằng "đã đến/qua mốc trong ngày và chưa chạy hôm nay":
   - `today = now_local.format("%Y-%m-%d")`;
   - `last_run_day != today`;
   - `now_local.time() >= NaiveTime::from_hms_opt(hour_target, min_target, 0)`.
   ⇒ Nếu đến giờ mà đang bận/in-flight, scheduler thử lại mỗi tick khi rảnh; chạy bù muộn trong ngày
   thay vì bỏ cả ngày.
2. **Thứ tự kiểm tra khi trigger (mỗi tick)**:
   - Điều kiện thời gian như trên.
   - Kill switch `active` ⇒ skip.
   - Lấy `episodes = repository.list_episodes(None)`; nếu có episode `mode_a_in_flight` ⇒ log
     debug/info & `continue` (không set `last_run_day`, không discover).
   - Lấy `pipeline_guard` bằng `try_lock_owned`; bận ⇒ `continue` (không set `last_run_day`).
   - **Chỉ khi tất cả điều kiện qua:** set `last_run_day = today`, spawn task discover + `produce`
     (giữ guard trong task). Lỗi discover/produce không reset `last_run_day` (tránh lặp vô hạn
     trong ngày).
3. **Định nghĩa `mode_a_in_flight(ep)`**:
   - `production_mode` rỗng hoặc `flow` (không phân biệt hoa thường);
   - `status` không thuộc `TERMINAL_BATCH_EP_STATUSES` (`awaiting_final_review`, `final_approved`,
     `completed`, `published`, `scheduled`);
   - `blocked_reason` **không** là `manual_hold` hoặc `manual_media_required` (các episode chờ người
     không chặn kênh);
   - Episode `flow_quota_wait:*` **vẫn tính** là in-flight ⇒ không tạo tập mới khi tập trước chưa
     xong.
   - Mode B (`code`) / Mode C (`gemini`) không chặn daily scheduler Mode A.
4. **Mode**: dùng helper `strategy_default_production_mode(&state, &project_id)` (§4.3.5) — sau khi
   đổi strategy sẽ trả `"flow"`.

#### 4.3.5 `auto_produce_episode` route (`routes_core.rs:656-689`)

- Helper dùng chung `strategy_default_production_mode(state: &AppState, project_id: &str) -> String`:
  đọc `repository.get_strategy(project_id)`; lấy `strategy.default_production_mode` (DB map
  `strategy_json` → `strategy`) hoặc `default_production_mode` cấp ngoài; trim; rỗng/không có ⇒
  `"flow"`.
- `auto_produce_episode` truyền mode đó vào `production.auto_prepare(&project_id, &source, &mode)`
  thay vì hardcode `"flow"`; daily scheduler dùng cùng helper. Nút Auto-produce và scheduler tôn
  trọng `default_production_mode`.

#### 4.3.6 UI (`crates/studio-web`)

- Helper dùng chung trong `crates/studio-web/src/format.rs` (không lặp logic ở 3 view):
  - `quota_wait_parts(raw: &str) -> Option<(&'static str, i64)>`: parse đúng sentinel §0.2; trả
    `("ảnh" | "video", until)`; sai format ⇒ `None`.
  - `is_quota_wait_reason(raw: &str) -> bool`: `quota_wait_parts(raw).is_some()`.
  - `format_blocked_reason(raw: &str) -> String`:
    - quota wait ⇒ `"Đang chờ quota Google Flow ({ảnh|video}) — tự chạy lại lúc {HH:MM dd/mm}"`, với
      `HH:MM dd/mm` là **giờ địa phương của trình duyệt** (wasm: `js_sys::Date` getters local); bản
      native dùng cho unit test format UTC tất định `HH:MM dd/mm`.
    - còn lại ⇒ trả nguyên `raw` (không mất chuỗi gốc).
- Áp dụng tại:
  - `views/mode_a.rs`: quota wait hiển thị `format_blocked_reason` (không prefix `Bị chặn:`); blocked
    khác giữ `Bị chặn: <raw>`.
  - `views/control.rs`: alert row hiển thị `format_blocked_reason(&ep.blocked_reason)`.
  - `views/monitor.rs`: quota wait hiển thị `format_blocked_reason`; blocked khác giữ
    `Bị chặn: <raw>`.
- Không đổi nút Copy prompt / manual task; episode quota wait không có manual task nên không hiện
  card upload oan (trừ nếu có scene hard error kèm theo).
- Job result `retry_at` có thể dùng cho countdown sau này nhưng không bắt buộc; UI chỉ parse từ
  `blocked_reason`.

#### 4.3.7 Settings UI — model setup, hot swap, trạng thái sống/credits

- `GET /api/providers/models` (§4.1.5) đổ động options cho 3 dropdown (thay hardcode
  `VIDEO_MODEL_OPTIONS`/`IMAGE_MODEL_OPTIONS` trong `views/settings.rs`); mỗi option hiển thị
  badge `alive`/`reason` và với `flow-*` hiển thị credits còn lại + giờ reset.
- Settings có: model LLM chính + danh sách fallback (thêm/xoá/sắp thứ tự, kéo lên/xuống),
  model ảnh chính + fallback, model video chính + fallback, và **resolution video** (`360p`/`720p`,
  hiển thị chi phí credits/s tương ứng — REVISED 2). Fallback để trống/`null` = tắt fallback. Nút **Lưu** ghi `project_strategy`
  qua `PATCH /api/settings`; nút **Kiểm tra lại models/credits** gọi
  `POST /api/providers/models/refresh-credits`.
- Hot swap: mọi thay đổi đọc lại trong job kế tiếp (`resolve_mode_a_media_provider` +
  resolver LLM mới); job đang chạy giữ danh sách đã bắt đầu; không restart server.
- Validation: model chính bắt buộc; fallback khác chính, không trùng nhau; cảnh báo (không chặn
  lưu) nếu model không `alive` hiện tại.
- Trạng thái fallback hiển thị rõ: "đã dùng model dự phòng X cho scene N" lấy từ activity/job
  result (§4.1.5 ghi vết).

### 4.4 Cấu hình flow-first

#### 4.4.1 Strategy (SQLite `project_strategy`)

Project `198fbd6d-2db6-49a7-8356-ed88e9f2c522` (row id `b45c9480-9165-47e2-a9c1-840891cc811f`),
`strategy_json` hiện tại (verified):

```json
{
  "default_production_mode": "code",
  "mode_a_image_model": "muse-image",
  "mode_a_video_model": "muse-video-2.0",
  "mode_a_video_duration": 6,
  "mode_a_shot_mode": "multishot",
  "mode_a_multishot_max_seconds": 24,
  "mode_a_multishot_max_scenes": 4,
  "mode_b_gpu": true,
  "bgm_volume": 0.22,
  "art_direction": { "...": "giữ nguyên" }
}
```

Đích:

| Key | Trước | Sau | Ghi chú |
|---|---|---|---|
| `default_production_mode` | `"code"` | `"flow"` | Mode A là mặc định cho daily/auto-produce |
| `mode_a_image_model` | `"muse-image"` | `"flow-image"` | ảnh ưu tiên Google Flow |
| `mode_a_video_model` | `"muse-video-2.0"` | `"flow-video"` | video Flow, clamp 3..=10s |
| `mode_a_video_duration` | `6` | `6` | giữ (one-shot cap; multishot group có cap riêng 10s) |
| `mode_a_video_resolution` | (chưa có) | `"720p"` | **REVISED 2 — cho phép cài đặt**: `"360p"` (1 cr/s) hoặc `"720p"` (3 cr/s); đổi trên UI/strategy, không cần restart (env `NIGHTMARE_MUSE2API_VIDEO_RESOLUTION` chỉ là default) |
| `mode_a_shot_mode` | `"multishot"` | `"multishot"` | giữ |
| `mode_a_multishot_max_seconds` | `24` | `10` | Flow max 10s (AGENTS §4.7) |
| `mode_a_multishot_max_scenes` | `4` | `4` | giữ |
| `mode_a_llm_model` | (chưa có) | `"muse-spark"` | model LLM chính cho Mode A; chọn được trên UI (9Router hoặc gateway Muse) |
| `mode_a_llm_fallback_models` | (chưa có) | `[]` | danh sách LLM fallback có thứ tự (vd `["<model 9Router>"]`) |
| `mode_a_image_fallback_models` | (chưa có) | `["muse-image-2.0"]` | fallback ảnh opaque khi Flow hết quota; `[]` = không fallback |
| `mode_a_video_fallback_models` | (chưa có) | `[]` | fallback video **chỉ khi PO cấu hình**; `[]` ⇒ quota wait như cũ |
| `mode_b_gpu` | `true` | `true` | giữ |

Cập nhật qua API `/settings` hoặc SQL transaction (backup DB trước); không sửa `art_direction`,
`bgm_volume`.

#### 4.4.2 `.env` (local, không commit)

Toàn bộ env media/quota trong một bảng. Giá trị env được đọc lúc tiến trình khởi động ⇒ **restart
server** sau khi đổi `.env`. Không in giá trị key/bí mật khi kiểm tra.

| Biến | Giá trị đích | Default trong code | Ghi chú |
|---|---|---|---|
| `NIGHTMARE_MEDIA_MODE` | `muse2api` | `not_configured` (fail-closed) | giữ nguyên |
| `MUSE2API_KEY` | (local secret) | — | giữ nguyên, không commit/in log |
| `NIGHTMARE_MUSE2API_URL` | `http://127.0.0.1:18610` | — | giữ nguyên |
| `NIGHTMARE_MUSE2API_IMAGE_MODEL` | `flow-image` | `muse-image` | đổi sang Flow cho Mode A |
| `NIGHTMARE_MUSE2API_VIDEO_MODEL` | `flow-video` | `muse-video` | đổi sang Flow cho Mode A |
| `NIGHTMARE_MUSE2API_VIDEO_RESOLUTION` | `720p` | `720p` | 3 credits/s; đổi `360p` (1 credits/s) qua strategy/UI `mode_a_video_resolution` (env chỉ là default) |
| `NIGHTMARE_MANUAL_HOLD_TTL_SECONDS` | `86400` | `86400` | **REVISED 2**: hạn `manual_hold` trước khi tự thử lại (§4.2.7) |
| `NIGHTMARE_MUSE2API_VIDEO_DURATION` | `6` | `5` | một-shot; multishot cap riêng ≤10s |
| `NIGHTMARE_MUSE2API_PROFILE` | `auto` | rỗng (= auto) | `auto`: xoay profile theo credits; tên cụ thể: ghim, không xoay/không fallback muse |
| `NIGHTMARE_VIDEO_CONCURRENCY` | `1` | 1 | giữ 1 (AGENTS §6, tránh throttle Flow) |
| `NIGHTMARE_FLOW_QUOTA_MARGIN_SECONDS` | `60` | `60` | min 0; cộng sau `credits_reset_at` |
| `NIGHTMARE_FLOW_QUOTA_FALLBACK_WAIT_SECONDS` | `1800` | `1800` | min 1; video khi không có reset_at |
| `NIGHTMARE_FLOW_IMAGE_QUOTA_WAIT_SECONDS` | `1800` | `1800` | min 1; ảnh và TTL cache exhausted ảnh |
| `NIGHTMARE_FLOW_THROTTLE_WAIT_SECONDS` | `120` | `120` | min 1; 429 không có Retry-After |
| `NIGHTMARE_QUOTA_WORKER_ENABLED` | `1` | bật (tắt khi `0/false/no/off`) | spawn quota worker |
| `NIGHTMARE_QUOTA_WORKER_INTERVAL_SECONDS` | `60` | `60` | min 5; chu kỳ tick worker |
| `NIGHTMARE_QUOTA_WORKER_COOLDOWN_SECONDS` | `900` | `900` | giãn cách thử lại 1 episode khi resume lỗi |
| `NIGHTMARE_LLM_MODE` | `muse2api` hoặc `router` | `router` | chỉ là default khi strategy thiếu `mode_a_llm_model`; strategy thắng |
| `NIGHTMARE_LLM_BASE_URL` | `http://localhost:20128/v1` | `http://localhost:20128/v1` | 9Router; gateway Muse lấy từ `NIGHTMARE_MUSE2API_URL` |
| `NIGHTMARE_LLM_MODEL` / `NIGHTMARE_LLM_FALLBACK_MODEL` | (theo strategy) | `minh` / rỗng | chỉ default; hot swap qua strategy/UI |

- Env mới có default trong code, chỉ thêm dòng vào `.env` khi muốn override; không cần bật thủ
  công để worker chạy.
- **Không** ghi `.env` vào git (AGENTS §4.2).
- **Mỗi tài khoản Flow ~50 credits free/ngày** (PO 2026-12-30) — quota worker tự resume khi reset.

#### 4.4.3 Ước tính quota (để vận hành chờ đúng) *(số minh họa, không phải cam kết)*

- Video Flow: 360p = 1 credit/s; 720p = 3 credits/s. Clip/group tối đa 10s ⇒ 720p tốn tối đa
  **30 credits/lần**, 360p tối đa **10 credits/lần**. Một profile có `credits_limit < 30` không
  bao giờ chọn được cho group 720p 10s (bị loại; nếu mọi profile đều `< needed` ⇒ `invalid_input`).
- **Mỗi tài khoản Flow có ~50 credits free/ngày**, reset hằng ngày (PO 2026-12-30); pipeline gọi
  Flow đến khi hết rồi tự hẹn chờ `credits_reset_at` (+ margin) hoặc fallback wait.
- Một tập 234 scene multishot 10s (~59 group) ước tính `59 × 30 = 1.770` credits (720p):
  - 1 tài khoản Flow (≈50 credits/ngày): **~36 ngày tài khoản** (account-days);
  - 2 tài khoản active: **~18 ngày**; 4 tài khoản active: **~9 ngày**.
  - Đây chỉ là minh họa: thực tế phụ thuộc số tài khoản active/credit thực từng profile, thời
    điểm reset, packed duration (group ngắn hơn 10s tốn ít hơn), retry/re-render phát sinh.
- 3 scene 97–99 của `666382b2`: 3 clip đơn ~10s/7s/6s ⇒ 720p ~`30+21+18 = 69` credits; nếu credits
  hiện tại không đủ, episode sẽ `flow_quota_wait:video:<retry_at>` và tự resume khi profile reset.
- Ảnh Flow không bị gate bởi `video_credit_cost` trong bridge; nếu bị daily limit, chờ theo
  `NIGHTMARE_FLOW_IMAGE_QUOTA_WAIT_SECONDS`/reset.

### 4.5 Luồng end-to-end

```
Scheduler mode flow (sau giờ production_schedules.flow.cron_local; legacy production_cron_local)
  │  không có episode Mode A active in-flight (quota_wait vẫn tính in-flight)
  ▼
auto_produce / produce mode=flow  (hoặc Mode A tạo tay từ kho truyện)
  │
  ├─ [0] chọn truyện: source_text (kho truyện / URL / tay)
  ├─ [1..2] rewrite → storyboard (image_prompt + video_prompt theo rule)
  │        LLM chính (strategy mode_a_llm_model, có thể là muse-spark @ :18610/v1)
  │          ├─ quota/throttle/unavailable → thử model kế trong mode_a_llm_fallback_models
  │          └─ hết fallback: lỗi job như cũ (chưa thêm kind `llm` — nằm ngoài §0.2)
  ├─ [3] assets: ensure_starting_frames (flow-image + fallback ảnh cấu hình)
  │        ├─ ảnh xong: asset_path/starting_frames ghi DB + file (+ model/fallback_from)
  │        ├─ model ảnh chính quota/throttle → thử mode_a_image_fallback_models (vd muse-image-2.0)
  │        └─ ảnh fallback cũng quota: Blocked(flow_quota_wait:image:<until>) — không manual task
  │
  ├─ [4] audio … status audio_ready
  ├─ [5] video: ensure_starting_frames (skip ảnh đã có) → multishot flow-video (credits-aware)
  │        ├─ hết credits Flow: nếu mode_a_video_fallback_models không rỗng → thử từng model kế
  │        ├─ clip/group xong: ghi video_path + model, giữ file
  │        ├─ hết cả fallback / chưa cấu hình: Blocked(flow_quota_wait:video:<until>), dừng wave,
  │        │    không manual; hết credits 50cr/ngày ⇒ until = reset_at + margin
  │        └─ hard error: bounded retry → manual_tasks (như cũ)
  ├─ [6] BGM/SFX: chọn track/cue theo lời kể → audio_sync mix (bgm_ducking) — xem §0.5
  ├─ [7] assemble theo lời kể/EDL → final master
  ├─ [8] package SEO/thumbnail (youtube_package.json, thumbnail_a.jpg)
  └─ [9] publish (khi đủ điều kiện duyệt)

Quota worker (mỗi 60s, kill switch + 1 job guard + pipeline_guard)
  │  thấy episode flow có blocked_reason flow_quota_wait:* với until <= now
  ▼
production.resume(episode, true)
  │  clear blocked cũ → chạy lại stage (assets hoặc video)
  │  trước khi gọi: đọc lại strategy (hot swap có hiệu lực) + health check model/credits :18610
  │  skip mọi ảnh/clip đã có → chỉ render phần thiếu
  ├─ model chính hết credits từng account nhưng ngày mới đã reset → dùng tiếp credit free
  ├─ còn quota → Blocked(flow_quota_wait:*:<until mới>) → chờ tiếp
  └─ hết thiếu → VideoReady → quality gate → assemble → awaiting_final_review …
```

> Phân biệt **lỗi fallback** (thử model kế trong danh sách cấu hình) và **quota wait** (chờ reset
> credits 50cr/ngày của Flow rồi tự resume). `flow_quota_wait` vẫn chỉ có 2 kind (`image`,
> `video`); LLM quota đi đường fallback → lỗi job như cũ (không thêm kind trừ khi PO duyệt).

### 4.6 Dọn tập `666382b2-d95e-4ff6-9203-16bf25474900`

> **Trạng thái: CHƯA CHẠY — chờ PO duyệt riêng.** Chỉ thực hiện ở bước rollout sau khi code đã
> được triển khai; không thuộc phạm vi hoàn thiện spec. DB, output và backup hiện tại **không bị
> đụng** bởi tài liệu này.

**Mục tiêu:** xoá dấu vết fallback manual oan cho 3 scene 97–99 và để quota worker tự render nốt
bằng Flow.

**Preflight (bắt buộc, trước backup/transaction):**
- Xác nhận đúng episode `666382b2-d95e-4ff6-9203-16bf25474900` (`production_mode='flow'`), **không**
  phải episode bảo vệ `aa207463-c652-495c-a275-61272ccc0915`, `a7491079-dbcc-422c-b15f-951365a69cff`,
  `d61b0c1f-385f-42bb-a29b-56169bfa813f`.
- Đếm và ghi baseline: đúng 3 `manual_tasks` id `57363849-...`, `bde2199a-...`, `800d238f-...`
  (scene 97–99); đúng 1 review `final` stale id `00becbca-...`; 231 scene có `video_path` file tồn
  tại; 234 `starting_frames`; 231 clip `clips/scene-*.mp4` + 84 `clips/group-*.mp4`; không có job
  `status='running'`.
- Kiểm tra không có artifact/upload/bảng khác tham chiếu 3 manual task/review stale ngoài row
  legacy trực tiếp; nếu phát hiện tham chiếu khác ⇒ dừng, xem lại phạm vi xoá.
- Kiểm tra dung lượng trống đủ backup; gateway `muse2api` sống và có profile Flow selected.
- Dry-run in số row sẽ xoá/giữ; lưu output + timestamp vào `README.txt`.

**Backup trước khi đụng (bắt buộc):**
- `data/backups/quota-cleanup-<YYYYMMDD>/studio.db` — `<YYYYMMDD>` là ngày chạy thật; dùng Python
  `sqlite3.Connection.backup` (nhất quán WAL; không copy file thô khi server đang chạy).
- `data/backups/quota-cleanup-<YYYYMMDD>/output-666382b2/` — copy tối thiểu `video_manifest.json` +
  danh sách file `clips/`; nếu đủ dung lượng có thể copy toàn bộ output (231 clip + 84 group clip
  ~vài GB) như backup `aa207463` trước đây.
- Ghi `README.txt` mô tả thao tác + timestamp + preflight counts.

**Thao tác DB (một transaction, kiểm tra trước/sau):**

1. Xoá `manual_tasks` cho episode `666382b2...` scene 97, 98, 99 (id lần lượt:
   `57363849-21b3-49ee-b71d-ccf07c12e372`, `bde2199a-9c12-4c96-96e2-877df73dad9e`,
   `800d238f-7eab-47e6-a70d-b8563d489718`). Trước khi xoá xác nhận không có artifact/upload nào
   khác tham chiếu các task này (summary: không có `manual_artifacts`). Xoá kèm artifact rows nếu
   có.
2. Xoá review `final` approved stale id `00becbca-32f6-4c46-95a2-6ffe6b201e6a` (note "Automatic
   daily publish workflow" tạo lúc publish job fail). Giữ review `script` (`ae017aee-...`) và
   `assets` (`dc5d4156-...`).
3. Cập nhật episode `666382b2...`:
   - `status = 'audio_ready'`
   - `blocked_reason = 'flow_quota_wait:video:<now_epoch>'` (dùng thời điểm cleanup; `until <= now`
     để quota worker nhặt ở tick kế tiếp; hoặc `now + 5` nếu muốn tránh race với scheduler).
   - `updated_at = <UTC now ISO>`
   - Giữ `output_path = 'outputs/666382b2-d95e-4ff6-9203-16bf25474900'`, không đổi `production_mode='flow'`.
4. **Giữ nguyên**: 231 scene có `video_path` tồn tại; 234 `starting_frames` rows + files; 234 ảnh
   `images/`; audio; `clips/scene-*.mp4` 231 + `clips/group-*.mp4` 84; `video_manifest.json` hiện
   tại (sẽ được ghi lại khi `run_video` thành công); toàn bộ job/event history (kể cả job publish
   failed và job video/fallback cũ) để audit.
5. Không đụng `manual_tasks` của episode `aa207463...` (6 scene manual do hard error) hay bất kỳ
   episode khác.

**Sau cleanup:**
- Đảm bảo strategy đã là `flow-video` và `.env` `flow-video` + gateway có profile selected.
- Restart server (quota worker bật) hoặc trigger `resume` thủ công; theo dõi:
  - `run_video` chỉ có 3 pending scene 97–99 (vì 231 scene có `video_path` hợp lệ bị skip).
  - `ensure_starting_frames` adopt 234 starting frames (không gọi ảnh Flow).
  - 3 group đơn được render bằng Flow (`provider`/model flow trong activity/job).
  - Nếu quota hết: episode ở `audio_ready` + `flow_quota_wait:video:<retry_at>`, không có
    manual task mới.
  - Khi xong: `video_manifest.json` 234 entry có path; quality gate chạy; episode chuyển
    `awaiting_final_review`; nếu `should_auto_publish` đúng (có `NIGHTMARE_YOUTUBE_REFRESH_TOKEN`
    + điều kiện) thì tạo review `final` mới và publish job; nếu không, dừng ở review chờ người.
- Verify: `SELECT count(*) FROM scenes/manual_tasks` (hoặc storyboard JSON) 234/234 `video_path`
  file tồn tại; `manual_tasks` cho episode = 0; `blocked_reason=''`.

**Rollback cleanup:**
- Transaction lỗi giữa chừng ⇒ rollback SQL, DB giữ nguyên trạng thái trước cleanup.
- Đã commit nhưng cần hoàn tác ⇒ dừng server, backup lại `studio.db` hiện tại (không ghi đè mất
  dữ liệu mới), khôi phục `data/backups/quota-cleanup-<YYYYMMDD>/studio.db`; không cần khôi phục
  media vì cleanup không xoá clip/ảnh/audio. Có thể đặt `NIGHTMARE_QUOTA_WORKER_ENABLED=0` trước
  khi restart để dừng tự resume cho tới khi xác nhận xong.

---

## 5. Acceptance Criteria (Given / When / Then)

| ID | Given | When | Then |
|---|---|---|---|
| AC-1 | `flow-video` + profile credits đủ | Gọi `generate_video` | Payload `/v1/videos` có `profile` được chọn; không gọi muse; `resolve` đúng |
| AC-2 | 720p, duration 10s (`needed=30`); profile A có 29 credits + `reset_at` sớm, profile B có 50 credits; trường hợp xấu: mọi profile `valid` đều hết credits nhưng có `reset_at > now` | Chọn profile / hết eligible | Không chọn A (29 < 30); chọn B. Khi hết eligible: `retry_at = min(credits_reset_at > now của profile valid có credits_limit>=needed) + margin(60s)`; profile `credits_limit<needed` không đóng góp `reset_at`; không có `reset_at` hợp lệ ⇒ `now + fallback wait` (video 1800s) |
| AC-3 | 360p, duration 10s | Tính credits | `needed=10` (không dùng rate 3) |
| AC-4 | Gateway trả 402 kèm profile A, còn profile B đủ | Trong cùng `generate_video` | Thử profile B; thành công; profile A bị đánh dấu exhausted tới `reset_at + margin` |
| AC-5 | Tất cả profile Flow ảnh hết quota, `mode_a_image_fallback_models=["muse-image-2.0","muse-image"]` (hoặc `null`/`[]`), `background` tùy ý (opaque/transparent) | Gọi `generate_image` | Có danh sách ⇒ thử `muse-image-2.0`; lỗi quota/throttle ⇒ thử `muse-image`; model đầu thành công ⇒ trả ảnh kèm `fallback_from`; hết danh sách ⇒ `QuotaExceeded`/`Throttled` có `retry_at`. `null`/`[]` ⇒ **không fallback** ⇒ `QuotaExceeded`/`Throttled` có `retry_at`. Không có luật cấm riêng theo `transparent` |
| AC-6 | `flow-image`/`flow-video` trả quota/throttle | `run_video` / `run_assets` / `run_starting_frames` | Không tạo `manual_tasks`; `blocked_reason` = `flow_quota_wait:<image\|video>:<until>`; job result có `retry_at` + `quota_kind` (`image`/`video`); clip/ảnh đã xong còn nguyên; ảnh đã tạo được đồng bộ `asset_path` trước khi block |
| AC-7 | Hard error (unavailable/timeout/bad output) sau 3 lần retry | `run_video` | Tạo `manual_tasks` + `manual_media_required` như hiện tại (không đổi) |
| AC-8 | Vừa hard error (scene A) vừa quota (scene B) | `run_video` | `blocked_reason` là `flow_quota_wait:video:...`; manual task scene A được tạo; không tạo manual cho B |
| AC-9 | Episode `production_mode='flow'`, `blocked_reason='flow_quota_wait:video:T'` | Quota worker tick khi now < T | Không resume |
| AC-10 | Như AC-9, now >= T, không job running, kill switch off | Quota worker tick | Gọi `production.resume(ep, true)`; xoá blocked cũ khi bắt đầu; render nốt; chuyển `VideoReady` → quality gate → assemble → `awaiting_final_review` (hoặc blocked mới nếu còn quota) |
| AC-11 | Kill switch active | Quota worker tick | Không resume; log/skip |
| AC-12 | Có job `running` (bất kỳ ep nào) | Quota worker / batch worker tick | Không khởi động job mới |
| AC-13 | Batch có episode `flow_quota_wait:` chưa đến hạn | `process_one_queued_batch_step` | Bỏ qua episode đó, không gọi resume lặp; không cooldown 15m; có thể xử lý episode khác |
| AC-14 | Có episode Mode A non-terminal (kể cả `flow_quota_wait:`) | Daily scheduler đến giờ | Không discover/produce tập mới; không set `last_run_day`; thử lại tick sau |
| AC-15 | Không còn episode Mode A in-flight | Daily scheduler sau 09:00 chưa chạy hôm nay | Trigger đúng 1 lần trong ngày; dùng mode từ strategy; nếu cron 09:00 bị lỡ vì bận, chạy bù khi rảnh trong ngày |
| AC-16 | Episode Mode A có `manual_hold` hoặc `manual_media_required` | Daily scheduler | Không tính là in-flight ⇒ vẫn có thể tạo tập mới |
| AC-17 | `auto_produce_episode` gọi khi strategy `default_production_mode="code"` | POST auto-produce | Tạo episode mode `code` (không hardcode flow); khi strategy `flow` tạo mode `flow` |
| AC-18 | Strategy + `.env` đã đổi | Mở settings / chạy episode mới | `mode_a_image_model=flow-image`, `mode_a_video_model=flow-video`, `mode_a_llm_model`/fallback + `mode_a_image_fallback_models`/`mode_a_video_fallback_models` đúng giá trị đã lưu, multishot max 10s, shot mode multishot; model fallback ảnh được gọi khi Flow ảnh hết quota; video không cấu hình fallback ⇒ quota wait |
| AC-19 | Chạy cleanup `666382b2` | Sau transaction + quota worker | 3 manual tasks đã xoá; review final stale đã xoá; 231 clip cũ còn nguyên; 3 clip 97–99 được render bằng Flow; 234/234 `video_path` tồn tại; `manual_tasks`=0; `blocked_reason=''`; backup tồn tại |
| AC-20 | `666382b2` gặp quota khi render 97–99 | Sau khi hết quota | Episode `audio_ready`, `blocked_reason=flow_quota_wait:video:<retry_at>`, không manual task; tự resume khi đến hạn |
| AC-21 | Episode khác `aa207463` (6 manual task hard) và Mode B/C | Sau thay đổi | Không bị đụng; test Mode B/C hiện có vẫn xanh |
| AC-22 | Episode quota wait hiển thị UI | Mở Mode A / Control / Monitor | Hiện `"Đang chờ quota Google Flow (ảnh\|video) — tự chạy lại lúc HH:MM dd/mm"` (giờ địa phương) thay vì raw `flow_quota_wait:...`; nút Copy prompt vẫn hoạt động |
| AC-23 | `GET /admin/flow/profiles` timeout/500/JSON lỗi | Gọi `flow-video` với `NIGHTMARE_MUSE2API_PROFILE=auto` | Log warn, bỏ gating, gửi `/v1/videos` không kèm `profile`; nếu gateway trả 402 ⇒ vẫn `QuotaExceeded` với `retry_at = now + fallback wait`; nếu ghim profile ⇒ vẫn gửi profile ghim |
| AC-24 | Mọi profile `valid` có `credits_limit < needed` (vd 720p 10s cần 30 mà tất cả limit 20); không cấu hình video fallback | Chọn profile `flow-video` | Trả `ProviderError::invalid_input` với thông điệp nêu `needed` và gợi ý 360p/giảm duration; không gọi `/v1/videos`, không tạo quota wait; profile `credits=None` không tính là `< needed`; nếu có `mode_a_video_fallback_models` thì thử fallback trước |
| AC-25 | Ghim `NIGHTMARE_MUSE2API_PROFILE=flow-2` (kể cả có `mode_a_*_fallback_models` cấu hình) | Request `flow-video`/`flow-image` gặp 402 | Luôn gửi `profile=flow-2`; không xoay profile khác, không fallback model cho ảnh/video; trả `QuotaExceeded` với `retry_at = reset_at(flow-2)+margin` (nếu > now) hoặc `now + fallback wait` |
| AC-26 | Flow trả 429 kèm `Retry-After: 45` / `Retry-After: 5` / không header | Gọi `flow-video` hoặc `flow-image` | `throttled_until` với `retry_at = now+45` / `now+30` (sàn 30s) / `now + NIGHTMARE_FLOW_THROTTLE_WAIT_SECONDS` (120s); không retry 429 trong cùng call, không xoay profile |
| AC-27 | `NIGHTMARE_QUOTA_WORKER_ENABLED=0` (hoặc `false/no/off`) | Server khởi động; episode `flow_quota_wait` quá hạn | Không spawn quota worker; episode giữ nguyên `blocked_reason`; chưa tự resume; gọi resume thủ công qua API vẫn chạy được |
| AC-28 | `pipeline_guard` đang được batch worker/daily task giữ | Quota worker tick / batch step / daily scheduler tick | Mỗi entry point dùng `try_lock` không chờ: bên kia bỏ tick (batch step trả `false`; quota tick skip; scheduler không set `last_run_day`); không có 2 luồng cùng resume/produce |
| AC-29 | Episode có `blocked_reason='flow_quota_wait:video:T'` đã quá hạn | Resume bắt đầu `run_video` | Clear blocked quota cũ trước khi chạy; nếu vẫn quota ⇒ set `flow_quota_wait:video:<until_mới>` (không giữ `T` cũ); nếu xong ⇒ `blocked_reason=''` |
| AC-30 | `flow-image` hết quota, `mode_a_image_fallback_models=["muse-image-2.0"]`, muse cũng 402/429 | Gọi `generate_image` | Đúng 1 request fallback `muse-image-2.0` (không kèm `profile`, giữ `background`), muse 402 ⇒ `QuotaExceeded` có `retry_at = min(reset_at valid)+margin` hoặc `now+1800s`, muse 429 ⇒ `Throttled` |
| AC-32 | `mode_a_video_model=flow-video`, `mode_a_video_fallback_models=["muse-video-2.0"]`, Flow hết credits | Gọi `generate_video` | Thử `muse-video-2.0` (không gửi `profile`); thành công ⇒ trả clip, result ghi `model="muse-video-2.0"`, `fallback_from="flow-video"`; nếu fallback cũng quota/throttle ⇒ `QuotaExceeded`/`Throttled`; nếu fallback lỗi hard ⇒ không quota wait, propagate lỗi hard |
| AC-33 | `mode_a_video_fallback_models=[]` (mặc định), Flow hết credits | Gọi `generate_video` | Không gọi model nào khác; trả `quota_exceeded_until` với `retry_at = min(reset_at)+margin` hoặc `now+1800s`; `run_video` block `flow_quota_wait:video:<until>`, không manual task |
| AC-34 | `mode_a_video_fallback_models` đã cấu hình, Flow hết credits, model fallback thành công | `run_video` | Không tạo `flow_quota_wait`; episode tiếp tục; activity/result ghi model fallback đã dùng |
| AC-35 | Strategy `mode_a_llm_model="muse-spark"`, `mode_a_llm_fallback_models=["<router-model>"]`; gateway `:18610/v1` sống nhưng `muse-spark` lỗi quota | Chạy `rewrite`/`storyboard` | Gọi `POST http://127.0.0.1:18610/v1/chat/completions` model `muse-spark`; lỗi ⇒ thử model fallback trên base URL của nó (9Router); thành công ⇒ job xong, activity ghi model đã dùng |
| AC-36 | `mode_a_llm_model` đổi trên UI (vd `muse-spark` → model 9Router) | Job rewrite/storyboard kế tiếp (không restart) | Request đi model mới; job đang chạy dở không bị đổi giữa stream |
| AC-37 | `mode_a_video_model`/`mode_a_image_model`/`mode_a_llm_model` đổi trên UI | Job kế tiếp | Đọc lại strategy; request dùng model mới, không restart |
| AC-38 | Gateway `:18610` sống | `GET /api/providers/models` | Trả danh sách `llm`/`image`/`video` với `alive` + `reason` từ `GET /v1/models` (gồm `profiles`/`profiles_error` cho `flow-*`) và `flow_profiles` (credits, credits_limit, credits_reset_at) từ `/admin/flow/profiles`; cache ≤60s; timeout 10s |
| AC-39 | Gateway `:18610` chết/timeout | `GET /api/providers/models` | Trả `alive=false` + `reason` cho mọi model, không panic/500; Settings vẫn lưu được strategy (cảnh báo không chặn) |
| AC-40 | Người dùng bấm "Kiểm tra lại credits" | `POST /api/providers/models/refresh-credits` | Gọi gateway `POST /admin/flow/credits` rồi trả snapshot mới; pipeline không tự gọi endpoint này |
| AC-41 | Flow hết 50 credits free/ngày trên mọi profile selectable, `mode_a_video_fallback_models=[]` | `run_video` → quota worker | Blocked `flow_quota_wait:video:<reset_at+margin>`; đến hạn worker resume, đọc lại strategy + health check, dùng tiếp credits ngày mới; nếu ngày mới vẫn hết ⇒ block lại với `until` mới; không mất clip đã render |
| AC-42 | Model trong strategy không `alive` (không có trong `/v1/models`) | Bắt đầu job media | Bỏ qua model chính; dùng model fallback `alive` đầu tiên; không fallback ⇒ lỗi hard `Config` (ảnh/video) thay vì gọi mù |
| AC-43 | `mode_a_video_resolution="360p"` trên UI/strategy | Chạy `run_video` (không restart) | Request `flow-video` dùng `resolution=360p`; `needed` credits tính 1 cr/s (10s = 10 credits); đổi lại `720p` ⇒ 3 cr/s; env chỉ là default |
| AC-44 | Episode `blocked_reason` `manual_hold:<T>` (hoặc `manual_media_required` có manual task) và now >= T | Quota worker tick | Clear hold, thử tự động lại scene thiếu (giữ media đã có); vẫn quota ⇒ `flow_quota_wait:*`; lỗi hard lại ⇒ hold mới với hạn mới; người upload xong trước hạn ⇒ resume ngay |
| AC-31 | `blocked_reason='flow_quota_wait:bogus'` hoặc `flow_quota_wait:video:abc` | Parse worker / render UI | `quota_wait::parse` trả `None`; worker không coi là due quota wait để resume; UI hiển thị nguyên chuỗi raw (không panic, không mất chữ) |

---

## 6. Test plan

> **Trạng thái test (2026-12-30):** các test quota mới trong §6.1–§6.2 **chưa được viết** (code
> đang tạm dừng theo PO). Suite hiện có chỉ là baseline xanh:
> `cargo test -p studio-providers -p studio-pipeline -p studio-server` (log
> `C:\Users\minhd\AppData\Local\Temp\opencode\test_base.log`). Khi triển khai lại: viết test đỏ
> trước theo từng AC, cập nhật bằng chứng RED→GREEN vào
> `docs/testing/mode-a-flow-quota.tdd.md`.

### 6.1 Rust unit tests — file & case bắt buộc

- **File mới `crates/studio-providers/tests/flow_quota.rs`** (mock HTTP server local theo pattern
  `crates/studio-providers/tests/media_llm_discovery_youtube.rs`):
  - `contracts`: constructor cũ `retry_at=None`; `quota_exceeded_until`/`throttled_until` set đúng;
    `retry_at()`/`is_quota_or_throttle()`.
  - `flow_video_needed_credits`: 360p = 1/s, 720p = 3/s với duration 3/6/10.
  - Chọn profile đủ credits, bỏ `is_default`/`selected=false`/`missing=true`, xếp `credits=None`
    sau nhóm biết đủ; `credits < needed` bị loại.
  - Hết eligible ⇒ `retry_at = min(reset_at của valid có credits_limit>=needed) + margin`; không
    có reset_at ⇒ fallback wait; mọi valid `credits_limit < needed` ⇒ `invalid_input` (không gọi
    `/v1/videos`).
  - 402 kèm profile A + còn profile B ⇒ thử B, A bị exhausted tới `reset_at + margin`; profile
    ghim ⇒ không xoay.
  - 429 với `Retry-After` 45 / 5 / thiếu ⇒ `now+45` / `now+30` / `now+120`; không retry 429.
  - `/admin/flow/profiles` timeout/500/JSON lỗi ⇒ bỏ gating, gửi không `profile` (gateway
    `"auto"`) và vẫn xử lý 402/429.
  - Ảnh: hết quota + fallback `["muse-image-2.0"]` ⇒ đúng 1 request fallback `muse-image-2.0`
    (assert body 2 có model muse, không `profile`, giữ `background`); muse cũng 402 ⇒
    `QuotaExceeded` có `retry_at`; danh sách `null`/rỗng ⇒ không gọi fallback (kể cả transparent).
  - **REVISED 2 — fallback chains:** mock `/v1/models` + `/admin/flow/profiles`; video Flow hết
    credits + `fallback=["muse-video-2.0","muse-video"]`: thử đúng thứ tự, dừng ở model đầu thành
    công, ghi `model`/`fallback_from`; fallback lỗi hard ⇒ dừng ngay không thử model sau; fallback
    rỗng ⇒ `quota_exceeded_until` như cũ; 429 Flow + fallback ⇒ thử fallback một lần; ghim profile
    ⇒ không fallback; `invalid_input` khi limit<needed chỉ khi không có fallback; model chính không
    `alive` ⇒ bỏ qua dùng fallback alive đầu tiên.
  - **REVISED 2 — ảnh fallback list:** danh sách 2 model thử lần lượt; rỗng ⇒ không fallback; xoá
    trùng/khác chính.
  - **REVISED 2 — health check:** `alive(model)` cho `flow-*` theo `profiles`/`profiles_error`;
    `flow-video` cần profile `valid` đủ `needed` hoặc `credits=None`; gateway lỗi ⇒ tất cả
    `alive=false` + `reason`, không panic; cache ≤60s.
- **LLM (`crates/studio-providers/src/llm.rs` unit):**
  - **REVISED 2:** `models_to_try` trả `(base_url, model)` theo `[primary, ...fallback]` lấy từ
    strategy (không chỉ env); model `muse-spark` đi base `{NIGHTMARE_MUSE2API_URL}/v1`; đổi
    strategy giữa 2 lần gọi `generate` ⇒ lần sau dùng model mới (hot swap); fallback khi lỗi quota/
    throttle/unavailable; lỗi hard (parse/invalid request) không fallback; fallback rỗng ⇒ lỗi gốc.
  - Chuẩn hoá danh sách: bỏ rỗng, khử trùng, bỏ model chính khỏi fallback.
- **Settings API (`crates/studio-server` unit/integration):**
  - **REVISED 2:** `PATCH /api/settings` nhận + lưu `mode_a_llm_model`,
    `mode_a_llm_fallback_models`, `mode_a_image_fallback_models`,
    `mode_a_video_fallback_models`; từ chối fallback trùng chính/trùng nhau (400); payload
    `GET /api/settings` trả lại đủ; `GET /api/providers/models` gọi mock gateway và map đúng
    `llm/image/video/flow_profiles`; `POST /api/providers/models/refresh-credits` gọi
    `POST /admin/flow/credits` mock (không gọi khi test GET).
- **Pipeline (`pipeline_quota.rs` bổ sung):** episode có `mode_a_video_fallback_models` +
  mock media trả thành công bằng fallback ⇒ không block quota wait; activity/job result có `model`
  + `fallback_from`; `run_rewrite` đọc `mode_a_llm_model` mỗi job.
- **BGM/SFX:** `audio_sync::mix_sfx_and_bgm_onto_track` với `SyncOptions{bgm_track, sfx_cues}`
  cho ra output khác khi bật/tắt; `run_assemble` truyền opts (nếu PO duyệt wiring — xem §0.5).
- **`crates/studio-pipeline/src/quota_wait.rs`** (`#[cfg(test)]` hoặc
  `crates/studio-pipeline/tests/quota_wait.rs`):
  - encode/parse roundtrip `image`/`video`; parse lỗi (thiếu phần, kind lạ, until không phải số,
    until ≤ 0, prefix khác, chuỗi rỗng) → `None`; `provider_wait` với Quota/Throttled có/không
    `retry_at`; thứ tự ưu tiên quota thắng manual; `build_blocked`.
- **`crates/studio-pipeline/tests/pipeline_tests.rs` (hoặc file mới `pipeline_quota.rs`)** — mock
  `MediaProvider` trả `quota_exceeded_until` / `throttled_until` / `unavailable`:
  - `ensure_starting_frames`: quota vào `quota_wait`, không vào `unavailable`; hard vào
    `unavailable`.
  - `run_starting_frames` / `run_assets`: quota → blocked `flow_quota_wait:image:<until>`; ảnh đã
    xong được giữ và `asset_path` được đồng bộ trước khi trả Blocked.
  - `run_video` one-shot & multishot: quota không tạo `manual_tasks`; retry loop không sleep (đếm
    số lần gọi provider = 1 cho quota); clip đã xong giữ nguyên; dừng sớm wave; quota thắng manual
    khi mixed (hard scene vẫn có manual task).
  - Hard error: vẫn 3 lần retry + manual task.
  - `resume_until`: episode `audio_ready` + quota_wait video; mock quota lần 1 → block with until
    mới; lần 2 (hết quota) → render xong → `awaiting_final_review`, quality gate activity tồn tại;
    blocked_reason cũ được clear đầu video stage.
- **`crates/studio-server/src/quota_worker.rs` / `server.rs` (unit tests) hoặc
  `crates/studio-server/tests/quota_runtime.rs`**:
  - Selection helper: lọc mode flow, status non-terminal, until <= now, cooldown, bỏ code/gemini,
    sắp xếp until; parse lỗi (AC-31) không được chọn.
  - Env worker disabled (`0/false/no/off`) ⇒ không spawn/không resume (AC-27).
  - `process_one_queued_batch_step`: bỏ qua episode `flow_quota_wait:` + `manual_hold` +
    `manual_media_required`; guard bận ⇒ trả `false` không đụng batch (AC-13, AC-28).
  - Scheduler helper thuần: in-flight gồm flow quota_wait; `manual_hold`/`manual_media_required`
    không chặn; Mode B/C không chặn; guard bận không set `last_run_day` (AC-14–16, AC-28).
  - `auto_produce_episode` / helper `strategy_default_production_mode`: đọc
    `default_production_mode` từ strategy, fallback `"flow"` (AC-17).
- **`crates/studio-web/src/format.rs`** unit test: `quota_wait_parts`/`format_blocked_reason` cho
  image/video, timestamp UTC tất định `HH:MM dd/mm`, raw giữ nguyên với chuỗi sai format/khác
  (AC-22, AC-31).

### 6.2 Integration / E2E

- **Mô phỏng quota end-to-end**: mock gateway HTTP (hoặc stub `MediaProvider`) trả 402 kèm profile
  + `reset_at` gần; chạy `EpisodeProductionService` trên DB tạm (pattern `pipeline_tests.rs` Mode C
  `~807-900`) với episode Mode A nhỏ; assert blocked wait + không manual task; set `until` đã qua;
  gọi quota worker helper → resume → hoàn thành (`awaiting_final_review`).
- **Gateway thật**: dùng `/admin/flow/profiles` hiện có (không tiêu credit) kiểm tra parse; test
  `needed` bằng unit; nếu muốn test 402 thật chỉ dùng profile đã hết credits, **không** bơm request
  thật để ép quota.
- **Cleanup `666382b2`** (chỉ sau khi PO duyệt riêng): dry-run in row xoá/giữ; backup; transaction;
  verify counts (3 manual task xoá, 1 review final xoá, episode `audio_ready`, 231 scene
  `video_path` còn); sau khi quota worker chạy verify 234/234 clip + manifest + quality gate.
- **UI**: `trunk build --release`; Playwright/ego-browser kiểm tra text "Đang chờ quota Google Flow
  …" ở Mode A/Control/Monitor (chèn tạm blocked_reason trên test DB hoặc chờ `666382b2` trước
  resume); Copy prompt buttons vẫn pass (12 ảnh/12 video/6 brief/6 confirm của `aa207463` hoặc
  view hiện có).
- **Regression**: `cargo test -p studio-providers -p studio-pipeline -p studio-server`;
  `cargo check -p studio-web` (hoặc `trunk build`) cho UI; Mode B/C tests hiện có xanh;
  `pytest -q` (nếu đụng Python; dự kiến không).

### 6.3 Ma trận truy vết AC → test

| AC | Test chính | File |
|---|---|---|
| AC-1, AC-3 | chọn profile đủ credits; `needed` 360p/720p | `studio-providers/tests/flow_quota.rs` |
| AC-2 | loại credits 29 < 30; `retry_at = min(reset_at valid)+margin`/fallback | `flow_quota.rs` |
| AC-4, AC-25 | 402 rotate A→B; pinned không xoay | `flow_quota.rs` |
| AC-5, AC-30 | image fallback theo danh sách / `null` không fallback / fallback lỗi | `flow_quota.rs` |
| AC-6, AC-29 | pipeline quota → sentinel + `quota_kind`; clear blocked cũ khi resume | `pipeline_quota.rs` (hoặc `pipeline_tests.rs`), `quota_wait.rs` |
| AC-7, AC-8 | hard error manual task; mixed quota thắng manual | `pipeline_quota.rs` |
| AC-9–AC-12 | worker due/not-due/kill-switch/job-running | `quota_worker.rs` unit / `quota_runtime.rs` |
| AC-13, AC-28 | batch skip quota; guard bận bỏ tick | `studio-server` unit/integration |
| AC-14–AC-16 | scheduler in-flight, chạy bù, manual_hold không chặn | `studio-server` unit |
| AC-17 | auto-produce đọc mode strategy | `studio-server` integration |
| AC-18 | config strategy/.env → model flow | kiểm tra rollout §7 + test settings hiện có |
| AC-19, AC-20 | cleanup `666382b2` dry-run/verify; quota wait 97–99 | script dry-run + integration (sau duyệt) |
| AC-21 | Mode B/C không đổi | regression suite hiện có |
| AC-22, AC-31 | format UI + malformed sentinel raw | `studio-web/src/format.rs` unit; UI smoke |
| AC-23 | admin endpoint lỗi → bỏ gating, vẫn xử lý 402 | `flow_quota.rs` |
| AC-24 | mọi valid `credits_limit < needed` → `invalid_input` | `flow_quota.rs` |
| AC-26 | 429 Retry-After/sàn 30s/mặc định 120s | `flow_quota.rs` |
| AC-27 | worker disabled không resume | `quota_worker.rs` unit / `quota_runtime.rs` |
| AC-32, AC-33, AC-34 | video fallback chain có cấu hình / rỗng / fallback thành công trong `run_video` | `studio-providers/tests/flow_quota.rs`, `pipeline_quota.rs` |
| AC-35, AC-36 | `models_to_try` từ strategy, `muse-spark` @ `:18610/v1`, fallback, hot swap giữa 2 call | `studio-providers/src/llm.rs` unit / `tests/llm_models.rs` |
| AC-37, AC-38, AC-39, AC-40 | settings lưu/đọc fallback+LLM; `/api/providers/models` alive/cache/lỗi gateway; refresh-credits | `studio-server` integration (mock gateway) |
| AC-41 | hết 50cr → `flow_quota_wait:video:<reset+margin>` → resume dùng credits ngày mới | `pipeline_quota.rs` + `quota_runtime.rs` |
| AC-42 | model chính không alive → dùng fallback alive / lỗi Config | `flow_quota.rs` |
| BGM/SFX | mix BGM/SFX có opts vs không opts | `studio-media` unit (`audio_sync.rs`) |

### 6.4 Coverage & bằng chứng

- Code mới (`quota_wait.rs`, quota-aware trong `media.rs`, worker/helper server, format UI) phải
  có unit test riêng; mục tiêu ≥80% theo `CODING_STANDARDS.md` §1.
- Lưu bằng chứng TDD (RED→GREEN→REFACTOR, lệnh chạy, kết quả test, coverage) vào
  `docs/testing/mode-a-flow-quota.tdd.md` khi triển khai; hiện file này **chưa tồn tại** vì test
  quota chưa được viết.

---

## 7. Rollout / Runbook

> **Trạng thái 2026-12-30: TẠM DỪNG theo PO — phạm vi hiện tại chỉ hoàn thiện spec.** Chưa có bước
> rollout nào được chạy: code WIP chưa phải bản phát hành và chưa được test quota mới; DB,
> strategy, `.env` chưa đổi; cleanup `666382b2` chưa chạy; binary/process hiện tại giữ nguyên.
> Các bước dưới chỉ thực hiện sau khi PO phê duyệt mở lại code.

### 7.1 Preflight (read-only, trước mọi thay đổi)

- Xác nhận commit nhánh dự kiến phát hành; không có `.env`, `data/`, `*.db`, `outputs/`, media
  render trong diff/commit.
- Kiểm tra gateway `muse2api` sống và `GET /admin/flow/profiles` trả JSON có ít nhất 1 profile
  `selected && !isDefault && !missing` kèm `credits`/`creditsResetAt`; ghi snapshot (không in key).
- Xác nhận `.env` local (không in giá trị bí mật): `NIGHTMARE_MEDIA_MODE=muse2api`,
  `NIGHTMARE_VIDEO_CONCURRENCY=1`, `NIGHTMARE_MUSE2API_VIDEO_RESOLUTION=720p`,
  `NIGHTMARE_MUSE2API_PROFILE=auto` (hoặc tên ghim nếu vận hành cố ý ghim).
- Xác nhận 3 episode bảo vệ còn nguyên: `aa207463-c652-495c-a275-61272ccc0915`,
  `a7491079-dbcc-422c-b15f-951365a69cff`, `d61b0c1f-385f-42bb-a29b-56169bfa813f`.
- Không có job `status='running'`; backup dự kiến đủ dung lượng trống.

### 7.2 Thứ tự thực hiện (tất cả bước 1–7: CHƯA CHẠY)

1. **Chuẩn bị (chưa chạy)**: backup `data/studio.db` (SQLite backup API) + output/manifest
   `666382b2` theo đường dẫn ngày chạy §4.6.
2. **Code TDD (chưa chạy — đang tạm dừng)**:
   - Viết test đỏ trước theo §6.1 (provider `retry_at`, `quota_wait`, quota-aware provider,
     pipeline classification, quota worker helper, scheduler/guard helpers, format UI).
   - Implement provider → pipeline → server → UI.
   - `cargo test -p studio-providers -p studio-pipeline -p studio-server` xanh;
     `cargo check -p studio-web` hoặc `trunk build --release` xanh;
     `cargo build --release --bin nightmare-studio`. **Kill listener/process API/Web trước khi ghi
     đè binary release** (xem AGENTS/runbook).
3. **Cập nhật config (chưa chạy)**:
   - SQL/API đổi `project_strategy` (project `198fbd6d-2db6-49a7-8356-ed88e9f2c522`) sang flow-first
     như §4.4.1; backup DB trước.
   - `.env` local đổi model sang `flow-image`/`flow-video` (env quota chỉ thêm khi override);
     verify `NIGHTMARE_VIDEO_CONCURRENCY=1`, `NIGHTMARE_MUSE2API_VIDEO_RESOLUTION=720p`.
4. **Cleanup `666382b2` (chưa chạy — chờ PO duyệt riêng)**: preflight §4.6, backup, transaction,
   verify counts.
5. **Restart server (chưa chạy)** (`nightmare-studio` API :8000 + web :3001 + MCP nếu dùng): quota
   worker tự resume `666382b2` khi `until <= now`.
6. **Theo dõi (chưa chạy)**:
   - Log `quota worker resumed episode`, job video; kiểm tra 3 clip mới thuộc provider Flow; nếu
     block quota, đọc `blocked_reason` và `retry_at`; chờ worker tick.
   - Kiểm tra UI: Mode A/Control/Monitor hiển thị chuỗi "Đang chờ quota Google Flow …" khi blocked;
     234/234 clip sau khi xong.
7. **Smoke flow-first (chưa chạy)**: tạo episode mới (auto hoặc thủ công) ít scene; xác nhận
   ảnh/video gọi Flow; nếu hết quota giữa chừng thấy `flow_quota_wait:*`, không manual task,
   restart server vẫn giữ wait (resumable).
8. **Rollback (khi cần)**:
   - Dừng server, khôi phục `studio.db` từ backup (và output `666382b2` nếu đã xoá gì — cleanup
     không xoá clip nên rủi ro thấp), revert code/config; có thể tắt quota worker bằng
     `NIGHTMARE_QUOTA_WORKER_ENABLED=0` nếu muốn dừng tự resume mà không revert code.
   - Không hoàn tác backup đè lên dữ liệu mới nếu server đã ghi thêm; backup trước khi restore.
   - Rollback cleanup riêng: xem cuối §4.6.

### 7.3 Definition of Done (khi triển khai xong)

- [ ] Test quota mới RED→GREEN theo §6.1–§6.2; `cargo test -p studio-providers -p studio-pipeline
  -p studio-server` xanh; coverage code mới ≥80%; bằng chứng ở
  `docs/testing/mode-a-flow-quota.tdd.md`.
- [ ] `cargo check -p studio-web` (và `trunk build --release` nếu build UI) xanh; UI hiển thị đúng
  chuỗi quota wait, blocked khác giữ raw.
- [ ] Mọi AC trong §5 có test tương ứng hoặc biên bản verify (ma trận §6.3); AC-19/AC-20 chỉ verify
  khi có duyệt cleanup riêng.
- [ ] Config §4.4 đúng; `.env` không commit; strategy project đúng flow-first.
- [ ] 3 episode bảo vệ không bị đổi; Mode B/C regression xanh.
- [ ] **REVISED 2:** LLM/ảnh/video chọn model chính + fallback trên Settings, đổi có hiệu lực không
  restart (AC-36, AC-37); `/api/providers/models` trả alive/credits (AC-38–AC-40); video fallback
  chỉ chạy khi có cấu hình, không cấu hình ⇒ quota wait (AC-32–AC-34); LLM Muse `muse-spark` chạy
  được qua gateway `:18610/v1` (AC-35).
- [ ] Có backup `quota-cleanup-<YYYYMMDD>` và kế hoạch rollback §7.2 bước 8 nếu đã cleanup.

---

## 8. Rủi ro & biện pháp

| Rủi ro | Biện pháp |
|---|---|
| `/admin/flow/profiles` không có trong gateway cũ / lỗi tạm thời | Bỏ qua gating, gửi request không profile (gateway tự failover), vẫn xử lý 402/429; log warn |
| Credits trong gateway lệch thực tế (cache cũ) | Gọi endpoint trước mỗi video; nếu 402 khi đã chọn profile thì rotate/đánh dấu exhausted; retry_at dùng reset_at + margin |
| Tất cả profile `valid` có `credits_limit < needed` (vd 720p 10s cần 30 mà limit 20) | Trả `invalid_input` rõ ràng, không chờ vô hạn; hướng dẫn 360p/giảm duration |
| Quota worker và batch worker chạy chồng | `pipeline_guard` + check job running toàn cục + batch skip quota_wait |
| Episode quota wait bị daily scheduler bỏ qua mãi (nếu không resume) | Quota worker độc lập; daily scheduler chỉ chặn tạo mới, không chặn resume; log rõ |
| Cleanup 666382b2 làm mất lịch sử | Chỉ xoá đúng 3 manual task + 1 review stale; giữ toàn bộ job/event/clip; backup trước |
| `run_video` resume 3 scene 97–99 ghi đè 84 group clip cũ | Đã kiểm tra: 3 clip đơn `scene-097..099.mp4`, tổng duration >10s nên không tạo group chung; không trùng tên `group-*.mp4` |
| UI raw blocked_reason gây khó hiểu | Helper format ở 3 view; fallback raw nếu parse lỗi |
| Mode A old episodes còn `manual_tasks` hard error (`aa207463`) | Không thuộc quota; không bị quota worker chọn vì blocked_reason không prefix quota (hiện `manual_media_required`/manual task) |
| `blocked_reason` sai format `flow_quota_wait:*` (legacy/sửa tay/thiếu phần) | `quota_wait::parse` trả `None`, không panic; quota worker không coi là due để resume; UI hiển thị nguyên chuỗi raw; vận hành sửa tay hoặc resume thủ công |
| Backlog quota nhiều episode/ngày: thời gian chờ dài, dễ tưởng treo | Worker chỉ xử lý 1 episode/tick (60s) + cooldown 900s khi lỗi; `blocked_reason` + `retry_at` + activity `quota_worker` là nguồn theo dõi; ước tính §4.4.3 và quan sát danh sách blocked trong Monitor; không tạo tập mới khi còn episode quota wait (in-flight) |
| Worker resume lỗi liên tục | Cooldown theo episode (`NIGHTMARE_QUOTA_WORKER_COOLDOWN_SECONDS`, mặc định 900s); nếu lỗi hard, pipeline tạo manual task + `manual_media_required`/`manual_hold` nên episode không còn prefix quota để worker chọn nữa |
| `last_run_day` của daily scheduler là biến in-memory | Restart server trong cùng ngày sau khi scheduler đã chạy có thể khiến scheduler thử chạy lại 1 lần trong ngày; vẫn bị chặn bởi in-flight check + `pipeline_guard` + kill switch, nên không tạo trùng tập khi còn episode đang chờ. Nếu cần tuyệt đối, ghi nhận là giới hạn hiện trạng (không thêm bảng state trong spec này) |

---

## 9. Câu hỏi mở — đã chốt (2026-12-30)

1. **Ảnh `flow-image` hết quota** — **PO Q1: *"tạo ảnh thì có thể fall back nhưng mà video thì
   không"*** ⇒ **giữ fallback ảnh** cho ảnh opaque; video chỉ quota-wait. **REVISED 2 (PO
   2026-12-30) đảo phần video:** video **được** fallback khi PO cấu hình
   `mode_a_video_fallback_models`; không cấu hình ⇒ quota-wait như Q1; luôn cấm zoompan/Ken
   Burns/ảnh tĩnh/pink noise. **Sửa thêm (PO 2026-12-30):** bỏ câu "ảnh transparent cấm fallback" —
   fallback chỉ do danh sách cấu hình quyết định (`null`/rỗng ⇒ không fallback), không có luật cấm
   riêng theo `transparent`/Mode B/C. Xem §9.2.
2. **Thời gian chờ mặc định khi không có `credits_reset_at`**: ảnh 1800s, video 1800s, throttle
   120s, margin 60s — **áp dụng đề xuất**. Không tự gọi `POST /admin/flow/credits` trong pipeline;
   chỉ dùng kết quả `/admin/flow/profiles`.
3. **Resolution video**: giữ `720p` mặc định (3 credits/s) — **áp dụng đề xuất**; ghi env
   `NIGHTMARE_MUSE2API_VIDEO_RESOLUTION` để đổi sang `360p` khi cần.
4. **Daily scheduler với episode `manual_hold`/`manual_media_required`**: coi là **không chặn** —
   **áp dụng đề xuất** (chỉ episode Mode A đang tự chạy/chờ quota mới chặn).
5. **Auto-publish sau quota resume**: giữ hành vi hiện tại — **áp dụng đề xuất**.

### 9.1 Làm rõ bổ sung khi hoàn thiện tài liệu (2026-12-30)

Các điểm dưới đây làm rõ hành vi **đã chốt ở Q1–Q5**, không đổi quyết định sản phẩm; dùng làm hợp
đồng chi tiết khi mở lại code TDD:

1. **Chọn profile `flow-video` tất định:** `valid` = có `name` không rỗng và
   `selected && !is_default && !missing`. Thứ tự: (a) profile ghim nếu
   `NIGHTMARE_MUSE2API_PROFILE` khác rỗng/`auto` — không xoay, không fallback muse; (b) auto + có
   `/admin/flow/profiles`: mọi `valid` có `credits_limit < needed` ⇒ `invalid_input`; `eligible` =
   `valid` chưa thử trong call, chưa exhausted cache, và `credits == None || credits >= needed`;
   sắp ổn định theo thứ tự gateway với nhóm `credits >= needed` trước nhóm `credits == None`;
   (c) auto + endpoint lỗi: bỏ gating, gửi request không `profile`.
2. **`retry_at` khi hết eligible:** lấy `min(credits_reset_at > now của valid có credits_limit
   không xác định hoặc >= needed) + margin`; không có ⇒ `now + fallback wait` (video 1800s). Profile
   `credits_limit < needed` không đóng góp `credits_reset_at`.
3. **429 (throttle) cho cả ảnh và video:** `retry_at = now + max(Retry-After, 30)` nếu header hợp
   lệ, ngược lại `now + NIGHTMARE_FLOW_THROTTLE_WAIT_SECONDS` (120s); không retry 429 trong cùng
   call, không xoay profile.
4. **Pipeline entry point dùng non-blocking `pipeline_guard.try_lock`:** bận ⇒ bỏ tick, không
   chờ/deadlock; scheduler bận ⇒ không set `last_run_day`; batch step bận ⇒ trả `false`; quota
   worker bận ⇒ skip tick. Không lồng guard.
5. **Batch worker** bỏ qua episode có `blocked_reason` bắt đầu `flow_quota_wait:`, `manual_hold`,
   hoặc `manual_media_required`.
6. **UI:** helper nằm ở `crates/studio-web/src/format.rs`; chuỗi chính xác
   `"Đang chờ quota Google Flow ({ảnh|video}) — tự chạy lại lúc {HH:MM dd/mm}"` (giờ địa phương);
   blocked khác giữ raw; Parse lỗi ⇒ raw.
7. **Trạng thái công việc:** spec đã hoàn thiện; **code tạm dừng**, test quota mới chưa viết,
   rollout/cleanup chưa chạy. Các thay đổi code WIP đang có trong working tree (nếu còn) **không
   phải** phần đã được duyệt phát hành.

### 9.2 Thay đổi REVISED 2 (PO chốt 2026-12-30, lần 2)

Khác với bản gốc ở các điểm sau (các điểm còn lại giữ nguyên):

1. **Luồng chuẩn 10 bước** §0.5: chọn truyện → viết truyện → viết prompt ảnh (rule) → viết prompt
   video (rule) → tạo ảnh → tạo video → tạo âm thanh → chọn BGM/SFX → ghép theo lời kể → package
   SEO/thumbnail → đăng. Prompt ảnh/video hiện nằm trong `run_storyboard` (chưa tách stage riêng);
   BGM/SFX đã có code `studio-media` nhưng chưa wiring `run_assemble` — ghi trong §0.5/§2.5.
2. **LLM chọn được trên UI/strategy** (`mode_a_llm_model` + `mode_a_llm_fallback_models`), gồm LLM
   Muse `muse-spark` qua gateway `http://127.0.0.1:18610/v1`; đọc strategy mỗi job (hot swap), không
   chỉ env lúc khởi động (§4.1.5, §4.3.7).
3. **Video được fallback** nếu PO cấu hình `mode_a_video_fallback_models` (danh sách có thứ tự);
   không cấu hình ⇒ quota wait như Q1. Fallback **không** phải zoompan/Ken Burns/ảnh tĩnh/pink
   noise. Ảnh fallback cũng thành danh sách `mode_a_image_fallback_models` (default
   `["muse-image-2.0"]`). Ghim profile ⇒ không fallback.
4. **Model setup + hot swap trên UI**: Settings chọn model chính + fallback cho LLM/ảnh/video; ghi
   `project_strategy` mỗi job đọc lại; không restart (§4.3.7).
5. **Health check model qua gateway `:18610`**: `GET /v1/models` (+ `profiles`/`profiles_error` cho
   `flow-*`) và `GET /admin/flow/profiles` (credits/reset); endpoint studio `GET
   /api/providers/models` + `POST /api/providers/models/refresh-credits` (chỉ khi người dùng bấm)
   (§4.1.5).
6. **Dùng tối đa 50 credits Flow free/tài khoản/ngày**: chọn profile đủ credits, gọi đến khi hết,
   `retry_at = reset_at + margin`, quota worker tự resume khi ngày mới/credits về; không bỏ phí
   credits (§3.9, §4.4.3, AC-41).
7. **Nguyên tắc bất biến bổ sung**: mục 8 (hot swap UI) và mục 9 (dùng tối đa credits free); mục 1
   sửa thành fallback có kiểm soát cho LLM/ảnh/video (§3).
8. **AC/test/file**: thêm AC-32…AC-42, case test REVISED 2 (§6), file cần sửa bổ sung (§10).
9. **Sửa sau Q&A PO (2026-12-30):**
   - Bỏ luật "ảnh `transparent` cấm fallback": fallback chỉ do `mode_a_image_fallback_models`
     quyết định; `null`/`[]` ⇒ không fallback (§4.1.3, AC-5, AC-30). `opaque` = ảnh nền đục bình
     thường; `transparent` = ảnh cutout có kênh alpha (Mode B/C dùng).
   - **Resolution video cài đặt được:** `mode_a_video_resolution` (`360p`/`720p`) trên UI/strategy
     (§4.4.1, §4.3.7, AC-43); env chỉ là default.
   - **`manual_hold` có thời hạn** (§4.2.7, AC-44): hold để người upload media hộ, không giữ vĩnh
     viễn; hết `manual_hold_until` ⇒ quota worker tự thử lại đường tự động.
   - **Profile auto:** gateway `:18610` hỗ trợ `profile:"auto"` (tự chọn & tự đổi profile khi hết
     tín dụng); studio vẫn chủ động chọn profile đủ credits khi `/admin/flow/profiles` đọc được,
     còn khi endpoint lỗi thì gửi `profile:"auto"` cho gateway tự xoay (§4.1.2 bước 3, AC-23).

---

## 10. File cần sửa/thêm khi triển khai (chưa thực hiện trong bước hoàn thiện spec)

| File | Thay đổi |
|---|---|
| `crates/studio-providers/src/contracts.rs` | `retry_at: Option<i64>` cho `Throttled`/`QuotaExceeded`; constructors; getters |
| `crates/studio-providers/src/media.rs` | quota-aware `flow-video` (profiles/credits/reset/rotate); `flow-image` giữ fallback muse cho opaque + gắn retry_at; cache exhausted theo kind/until |
| `crates/studio-pipeline/src/quota_wait.rs` (mới) | encode/parse `flow_quota_wait`, `QuotaKind`, `provider_wait`, helper blocked |
| `crates/studio-pipeline/src/lib.rs` | export module/helpers |
| `crates/studio-pipeline/src/jobs.rs` | phân loại quota/throttle ở `ensure_starting_frames`, `run_starting_frames`, `run_assets`, `run_video` (one-shot/multishot), dừng retry sớm, quota ưu tiên manual, job result `retry_at` + `quota_kind` |
| `crates/studio-pipeline/src/production.rs` | clear blocked cũ trước video stage nếu quota wait; activity message phân biệt quota |
| `crates/studio-server/src/state.rs` | `pipeline_guard: Arc<tokio::sync::Mutex<()>>` |
| `crates/studio-server/src/lib.rs` | export module `quota_worker` |
| `crates/studio-server/src/server.rs` | batch worker dùng guard + skip quota wait; quota worker; daily scheduler due-retry + in-flight check + guard |
| `crates/studio-server/src/quota_worker.rs` (mới, hoặc trong server.rs) | chọn episode due + resume + cooldown + env worker |
| `crates/studio-server/src/routes_core.rs` | `auto_produce_episode` dùng `default_production_mode` từ strategy |
| `crates/studio-web/src/format.rs` | helper `quota_wait_parts`/`is_quota_wait_reason`/`format_blocked_reason` + unit test |
| `crates/studio-web/src/views/mode_a.rs`, `control.rs`, `monitor.rs` | dùng helper format `blocked_reason` quota wait thân thiện; giữ Copy prompt |
| `crates/studio-providers/tests/flow_quota.rs` (mới), `crates/studio-pipeline/tests/pipeline_tests.rs` (hoặc `pipeline_quota.rs`), `crates/studio-server/tests/quota_runtime.rs` (hoặc unit trong module) | test unit/integration theo §6 |
| `docs/testing/mode-a-flow-quota.tdd.md` (mới, khi triển khai) | bằng chứng TDD RED→GREEN + coverage cho §6 |
| `data/studio.db` (local, không commit) | cập nhật strategy + cleanup `666382b2` (chưa chạy) |
| `.env` (local, không commit) | `flow-image`/`flow-video` + env quota (chưa đổi) |
| **REVISED 2** `crates/studio-providers/src/llm.rs` | `ProviderSettings`/`RouterLLMProvider` nhận danh sách `(base_url, model)` từ strategy mỗi job; hỗ trợ `muse-spark` qua `{NIGHTMARE_MUSE2API_URL}/v1`; `models_to_try` nhiều fallback; health check LLM |
| **REVISED 2** `crates/studio-providers/src/media.rs` | fallback chain cho `generate_image`/`generate_video*` từ settings (`mode_a_*_fallback_models`); ghi `model`/`fallback_from`; bỏ qua model không alive |
| **REVISED 2** `crates/studio-providers/src/capabilities.rs` | `configured_llm_provider` không build một lần cố định; nhận settings từ strategy |
| **REVISED 2** `crates/studio-pipeline/src/jobs.rs` | `resolve_mode_a_media_provider` + resolver LLM đọc strategy mỗi job (gồm fallback lists); truyền `SyncOptions{bgm_track, sfx_cues}` vào assemble (nếu duyệt wiring BGM/SFX); ghi `model`/`fallback_from` vào activity/result |
| **REVISED 2** `crates/studio-media/src/audio_sync.rs` | (đã có `SyncOptions`/`mix_sfx_and_bgm_onto_track`) chỉ cần test + wiring từ `jobs.rs` |
| **REVISED 2** `crates/studio-server/src/routes_views.rs` | `STRATEGY_SETTING_KEYS` + `update_settings_config` nhận/validate `mode_a_llm_model`, `mode_a_llm_fallback_models`, `mode_a_image_fallback_models`, `mode_a_video_fallback_models`; payload settings trả lại |
| **REVISED 2** `crates/studio-server/src/routes_core.rs` (hoặc module mới `routes_providers.rs`) | `GET /api/providers/models`, `POST /api/providers/models/refresh-credits` (gọi gateway `:18610`, cache 60s, timeout 10s) |
| **REVISED 2** `crates/studio-web/src/views/settings.rs` | bỏ hardcode `IMAGE_MODEL_OPTIONS`/`VIDEO_MODEL_OPTIONS`; options động từ `/api/providers/models`; select LLM + fallback lists (thêm/xoá/sắp thứ tự); badge alive/credits; nút refresh-credits |
| **REVISED 2** `crates/studio-web/src/views/mode_a.rs` | hiển thị model/fallback đã dùng cho ảnh/clip (từ activity/result) |
| **REVISED 2** tests | `crates/studio-providers/src/llm.rs` unit + `tests/llm_models.rs`; `flow_quota.rs` bổ sung fallback/health; `studio-server` integration settings + `/api/providers/models` (mock gateway) |

---

## 11. REVISED 3 — `/mode-a` danh sách tập Mode A + "Mở xem & Hậu kiểm" + storyboard trong `/review` (PO chốt 2026-12-30, lần 3)

### 11.1 Mục tiêu & phạm vi

- **Nguyên tắc (PO 2026-12-30): không còn chế độ "manual" / "workspace manual" như một đường làm
  việc song song.** Mode A là đường **tự động** (Flow-first, quota-aware §4); con người chỉ **hỗ
  trợ khi rảnh**: mở storyboard, thấy scene nào thiếu ảnh/video thì tự làm ngoài hệ thống rồi
  **upload lên đó** (hoặc không làm gì — hệ thống tự chạy tiếp theo §4.2.7 `manual_hold` TTL /
  quota worker). Không có trang, panel, nút hay khái niệm "workspace manual" nào trên UI; chữ
  "manual" chỉ còn là tên kỹ thuật trong DB/API (`manual_tasks`, `mode-a-manual/*`).
- Trang `http://127.0.0.1:3001/mode-a` (view `crates/studio-web/src/views/mode_a.rs`) là nơi
  **tạo tập** và **liệt kê các tập được làm bằng Mode A**; mỗi tập có 1 nút mở màn review.
- Màn `/review` (view `crates/studio-web/src/views/review.rs`) của tập Mode A hiển thị **từng
  storyboard scene** giống grid storyboard hiện tại (STORYBOARD_VIEW_SPEC §3), và **giữ nguyên**
  mọi khối review đang có (toolbar chọn tập, hero master video + packaging + QC, 4 tab Kịch bản /
  Khung hình QC / Góp ý & Quyết định / Thông số & Nhật ký).
- Ngoài phạm vi: không đổi API review, không đổi tab/bố cục review hiện có, không đổi Mode B/C,
  không làm mới spec quota REVISED 2.

### 11.2 `/mode-a` — hiển thị gì

Phần đầu trang:

1. Panel **hero** eyebrow `MODE A`, tiêu đề "Tạo tập bằng Mode A", form tạo tập
   (`title`, `source_url`, `source_text`, nút "Tạo tập bằng Mode A"). Đoạn mô tả dưới tiêu đề đổi
   thành hướng tự động + hỗ trợ tuỳ chọn, vd: *"Tập Mode A chạy tự động và tự chạy tiếp khi hết
   quota. Khi rảnh, bạn có thể mở **Xem & Hậu kiểm** để theo dõi tiến độ và upload ảnh/video tự làm
   cho scene còn thiếu."* (bỏ câu "Nếu đường gọi tự động không thực hiện được, workspace này sẽ chỉ
   rõ…" và bỏ chữ "FALLBACK MANUAL").
2. `ErrorNote` + `notice` sau khi tạo tập.
3. Panel **"Các tập Mode A (N)"** (eyebrow `MODE A · EPISODES`):
   - Nguồn: `GET /api/control` → `episodes[]` lọc **`production_mode == "flow"`** (đúng danh sách
     Mode A như hiện tại), sắp xếp `updated_at` giảm dần; đếm `N` là số tập sau lọc.
   - Rỗng ⇒ `EmptyState` "Chưa có tập Mode A nào" (giữ nguyên reason hiện tại).
   - Mỗi tập 1 `<article class="card">` gồm (giữ nguyên các dòng hiện có):
     - tiêu đề `ep.title` + `StateBadge` trạng thái (tone theo `blocked` / `review` / terminal
       như hiện tại);
     - dòng meta: `Cập nhật {updated_at} · {scene_count} scene` + `· chi phí {:.2}` (nếu > 0) +
       `· master: {url}` (nếu có);
     - nếu `blocked_reason` khác rỗng: `format_blocked_reason` (quota wait) như §4.3.6, còn lại
       `Bị chặn: <raw>` — giữ nguyên;
     - hàng nút: **thay đúng nút `<button type="button" class="button">Mở workspace manual</button>`
       bằng link**:
       ```html
       <a href="/review?episode=<episode_id>" class="button primary">Mở xem &amp; Hậu kiểm</a>
       ```
       `episode_id` phải URL-encode (id UUID không cần escape nhưng vẫn encode bằng
       `js_sys::encode_uri_component`/`urlencoding`). Dùng thẻ `<a>` thật (không `onclick` JS) để
       mở được tab mới / copy link; điều hướng cả trang là chấp nhận được.
4. **Bỏ khỏi `/mode-a`**: panel "Workspace manual Mode A" (`MANUAL WORKSPACE`, danh sách
   `render_manual_task` với `ManualUpload` + nút "Xác nhận tiếp tục") và panel `StoryboardGrid`
   inline. Trạng thái `workspace`, `storyboard_episode_id`, callback `on_open_workspace` và mọi lời
   gọi `GET episodes/{id}/mode-a-manual` từ trang `/mode-a` bị xoá. Trang `/mode-a` **không** tự
   gọi `storyboard-view` nữa.
5. Giữ `EmptyState` hướng dẫn dưới danh sách khi chưa có gì? **Không** — khi bỏ workspace panel,
   trang chỉ còn hero + danh sách (không thêm panel hướng dẫn rỗng).

### 11.3 `/review?episode=<id>` cho tập Mode A

1. **Deep link**: `/review?episode=<id>` phải chọn đúng tập `id` đó trong dropdown "Tập" (hành vi
   `use_query_param("episode")` đã có — giữ nguyên); id không tồn tại ⇒ rơi về tập đầu tiên như
   hiện tại, không lỗi. Dropdown vẫn liệt kê **mọi** tập (Mode A/B/C) như hiện tại; đổi tập thì
   storyboard của tập cũ không được giữ lại trên màn hình.
2. **Điều kiện hiển thị storyboard**: chỉ khi `episode.production_mode == Some("flow")` (Mode A).
   Tập `code` (Mode B) / `gemini` (Mode C) không hiện panel storyboard — màn review của chúng
   giữ y như trước.
3. **Vị trí**: panel `STORYBOARD` (component `StoryboardGrid` hiện có) đặt **ngay sau panel hero
   "Bàn duyệt tổng quan"** và **trước** panel tab "Chi tiết tập theo thẻ" — luôn hiển thị, không
   nằm trong tab. Thứ tự màn review Mode A: toolbar chọn tập → `ErrorNote` → hero → **storyboard**
   → tabs Kịch bản / Khung hình QC / Góp ý & Quyết định / Thông số & Nhật ký.
4. **Nội dung storyboard**: tái dùng đúng `StoryboardGrid` đang có ở `views/mode_a.rs`
   (chuyển thành component dùng chung, vd `crates/studio-web/src/components/storyboard.rs`, nhận
   `episode_id: String`; tự gọi `GET /api/episodes/{id}/storyboard-view` khi mount hoặc khi
   `episode_id` đổi; không truyền `view` từ ngoài):
   - Header `STORYBOARD` + `{title} · {n} scene`;
   - thanh tổng: `Đủ cả: {complete_scenes}`, `Thiếu ảnh: {missing_image_count}` (màu amber),
     `Thiếu video: {missing_video_count}` (màu đỏ nhạt);
   - nút lọc `Chỉ cảnh thiếu` / `Xem tất cả` (lọc `needs_manual`) và nút `Làm mới storyboard`
     (gọi lại `storyboard-view`, thay toàn bộ view đang hiển thị);
   - lưới 3 cột, mỗi frame 1 scene theo đúng `STORYBOARD_VIEW_SPEC §3.2`: `SCENE 001`, `shot`,
     badge `CẦN HỖ TRỢ` (thay chữ "CẦN THỦ CÔNG" — mang nghĩa tuỳ chọn, không bắt buộc) khi có
     `manual_task`, ô ảnh / `THIẾU ẢNH`, `<video controls preload=metadata>`
     / `THIẾU VIDEO`, narration 2 dòng, `⏱ {d}s`, nút `Copy prompt ảnh` / `Copy prompt video`
     (CopyPromptButton hiện có — giữ cơ chế copy execCommand + clipboard fallback), `<details>`
     "Xem prompt" (textarea readonly prompt ảnh / video), viền pastel green khi đủ ảnh+video, amber
     khi còn thiếu; `scene.manual_task.reason` hiển thị dưới dạng `job-error` nếu có (giải thích vì
     sao hệ thống tự làm chưa xong — không phải yêu cầu bắt buộc người phải làm);
   - rỗng ⇒ `EmptyState` như hiện tại.
5. **Upload trong frame = hỗ trợ tuỳ chọn của người** (giữ nguyên hành vi hiện có của
   `StoryboardUpload`): nút `Upload ảnh` (`accept="image/png,image/jpeg,image/webp"`) chỉ hiện khi
   `image_missing`, `Upload video` (`accept="video/mp4,video/webm,video/quicktime"`) chỉ hiện khi
   `video_missing`; khi bấm: `POST /api/episodes/{id}/mode-a-manual/scenes/{scene_number}`
   (tạo/lấy task) rồi `POST /api/episodes/{id}/mode-a-manual/{task_id}/upload` (multipart `file` +
   `role` = `output_image`|`output_video`); thành công ⇒ gọi lại `storyboard-view` để cập nhật lưới,
   tổng, viền và badge (không reload trang). Không upload cũng không chặn gì: hệ thống vẫn đi đường
   tự động/quota (§4.2.7).
6. **Xác nhận tiếp tục** (chuyển từ workspace panel bị bỏ sang frame, vẫn tuỳ chọn): trong frame có
   `manual_task` và `manual_task.missing` rỗng ⇒ hiện nút `Xác nhận tiếp tục`
   (`class="button primary"`), bấm gọi `POST /api/episodes/{id}/mode-a-manual/{task_id}/confirm`
   rồi refresh `storyboard-view`; khi `missing` còn phần tử ⇒ nút `disabled`. (`task_id` lấy từ
   `scene.manual_task.task_id`.) Người không bấm xác nhận thì `manual_hold` hết hạn cũng tự thử lại
   theo §4.2.7. Không mang sang review nút "Copy toàn bộ brief" / danh sách reference của workspace
   panel cũ.
7. Mọi hiển thị khác của review (hero master video, thumbnail A/B, packaging review, QC verdict +
   scores + rig, tab kịch bản/QC/góp ý/nhật ký, nút tải lên YouTube, YouTubeOAuthControl) **giữ
   nguyên** — chỉ thêm panel storyboard ở vị trí §11.3.3.

### 11.4 Hợp đồng dữ liệu

- `crates/studio-web/src/types.rs::Episode`: thêm `pub production_mode: Option<String>` (server đã
  trả cột `production_mode` trong `episode` của `GET /api/episodes/{id}/review` — payload
  `ReviewPayload.episode`; thêm field để WASM đọc được, serde bỏ qua nếu thiếu/`null`).
- Không thêm/sửa endpoint server: dùng `GET /api/episodes/{id}/storyboard-view` (STORYBOARD_VIEW_SPEC
  §2.1), `GET /api/episodes/{id}/review`, `POST .../mode-a-manual/scenes/{n}`,
  `POST .../mode-a-manual/{task_id}/upload`, `POST .../mode-a-manual/{task_id}/confirm` đã có.
- `crates/studio-web/src/views/mode_a.rs` chỉ còn dùng `ModeAStartedEpisode`, `validate_create`,
  `MODE_A_CREATE_ENDPOINT`; `StoryboardGrid`/`StoryboardUpload`/`render_storyboard_frame`/
  `CopyPromptButton` tách sang module dùng chung và import từ cả `mode_a.rs` (nếu còn) và `review.rs`.
- `docs/product/STORYBOARD_VIEW_SPEC.md` §3 ghi chú: vị trí hiển thị chính là `/review` của tập
  Mode A (trước đây là `/mode-a` sau khi bấm mở workspace).

### 11.5 Acceptance Criteria (REVISED 3)

| ID | Given | When | Then |
|---|---|---|---|
| AC-45 | DB có tập `production_mode='flow'`, `'code'`, `'gemini'` | Mở `GET /mode-a` | Chỉ liệt kê tập `flow`, sắp `updated_at` desc; card có tiêu đề, badge trạng thái, meta, blocked reason như cũ; mỗi card có đúng 1 link `<a class="button primary" href="/review?episode=<id>">Mở xem & Hậu kiểm</a>`; không còn nút/chữ "Mở workspace manual", "FALLBACK MANUAL"; không gọi `mode-a-manual`/`storyboard-view` từ trang này |
| AC-46 | Có link `/review?episode=<id>` của tập Mode A | Bấm link | Trình duyệt sang `/review?episode=<id>`, dropdown "Tập" chọn đúng tập đó, hiển thị review của tập đó (kể cả khi tập không đứng đầu danh sách); id sai ⇒ chọn tập đầu tiên, không lỗi |
| AC-47 | Tập `production_mode='flow'` | Mở `/review?episode=<id>` | Có panel `STORYBOARD` ngay sau hero và trước 4 tab, hiển thị lưới 3 cột đúng như storyboard hiện tại (tổng Đủ cả/Thiếu ảnh/Thiếu video, lọc `Chỉ cảnh thiếu`, `Làm mới storyboard`, frame ảnh/video/narration/duration/Copy prompt/Xem prompt, badge `CẦN HỖ TRỢ`, viền green/amber); dữ liệu từ `GET /api/episodes/{id}/storyboard-view` |
| AC-48 | Tập `production_mode='code'` hoặc `'gemini'` | Mở `/review?episode=<id>` | Không có panel storyboard; toolbar, hero, 4 tab, nút YouTube giữ nguyên như trước |
| AC-49 | Frame Mode A thiếu ảnh/video chưa có task | Bấm Upload ảnh/video chọn file | Gọi tạo task scene rồi upload đúng `role`; thành công ⇒ lưới + thanh tổng + viền + badge cập nhật từ `storyboard-view`; lỗi ⇒ hiện message lỗi trong frame, không crash |
| AC-50 | Frame có `manual_task` | `missing` rỗng / không rỗng | Rỗng ⇒ nút "Xác nhận tiếp tục" bật, bấm gọi `POST .../confirm` rồi refresh storyboard; không rỗng ⇒ nút `disabled`; frame vẫn hiện reason và badge `CẦN HỖ TRỢ`; người không bấm gì ⇒ không có UI nào bắt buộc phải làm |
| AC-51 | Đang xem review tập Mode A A | Đổi dropdown sang tập B | Storyboard đổi sang dữ liệu của B (hoặc ẩn nếu B không phải `flow`); không còn frame/tổng của A trên màn hình; các khối review của B tải lại như cũ |
| AC-52 | Tập Mode A đang `flow_quota_wait` | Mở `/review?episode=<id>` | Không crash; storyboard vẫn hiển thị scene đã có clip/ảnh và scene thiếu; trạng thái blocked vẫn theo format §4.3.6 ở nơi đang hiển thị (Mode A/Control/Monitor), review không thêm logic quota mới |
| AC-53 | Toàn bộ UI studio (mode-a, review, control, monitor) | Tìm chuỗi "workspace manual" / "Workspace manual" / "Mở workspace manual" | Không còn xuất hiện (UI chỉ còn tự động + hỗ trợ upload tuỳ chọn trong storyboard); `manual_tasks`/endpoint `mode-a-manual/*` phía server giữ nguyên cho upload hộ |

### 11.6 File cần sửa/thêm khi triển khai REVISED 3

| File | Thay đổi |
|---|---|
| `crates/studio-web/src/views/mode_a.rs` | thay nút bằng link `<a href="/review?episode=…" class="button primary">Mở xem & Hậu kiểm</a>`; bỏ state/callback workspace + storyboard inline + `render_manual_task` + `ManualUpload` khỏi trang; giữ hero form + danh sách `production_mode == "flow"` |
| `crates/studio-web/src/components/storyboard.rs` (mới, tách từ `views/mode_a.rs`) | `StoryboardGrid` (nhận `episode_id`, tự fetch `storyboard-view`), `render_storyboard_frame`, `StoryboardUpload`, `CopyPromptButton`, nút `Xác nhận tiếp tục` cho `manual_task` (AC-50) |
| `crates/studio-web/src/views/review.rs` | thêm panel `StoryboardGrid` sau hero khi `ep.production_mode == Some("flow")`; không đổi khối review khác |
| `crates/studio-web/src/types.rs` | `Episode.production_mode: Option<String>` |
| `crates/studio-web/src/components/mod.rs` | export module `storyboard` |
| `docs/product/STORYBOARD_VIEW_SPEC.md` | ghi chú vị trí hiển thị chính: `/review` tập Mode A |

### 11.7 Kiểm thử REVISED 3

- `cargo check -p studio-web` + `trunk build --release` pass.
- Unit (pure Rust, không cần browser): helper dựng href `review_episode_href(id) -> String` =
  `"/review?episode=<encoded>"`; `is_mode_a(production_mode)` = `Some("flow")`; test `Episode`
  deserialize có/không `production_mode`.
- E2E (ego-browser/Playwright, server :3001 + tập Mode A thật như `666382b2` hoặc DB test):
  `/mode-a` chỉ có tập flow + link đúng `href`; bấm link → `/review?episode=<id>` đúng tập; panel
  storyboard hiện sau hero, 3 cột, đủ tổng/lọc/làm mới/Copy prompt; mở 1 tập `code` → không có
  panel storyboard; đổi tập trong dropdown → storyboard đổi theo.

## 12. Lỗi phát hiện khi test lại luồng trên tập `666382b2` (PO yêu cầu 2026-12-30)

Bối cảnh: reset tập `666382b2-d95e-4ff6-9203-16bf25474900` (giữ ảnh `starting_frames/`, truyện,
audio; backup ở `data/backups/mode-a-redo-20261230/`), chạy `nightmare-studio produce --episode-id
666382b2… --approve-all` từ `audio_ready`, theo dõi trên `/review?episode=666382b2…`. Dừng ở job
video sau khi 4 group (scene 1–10) hoàn tất (~10 phút). Mỗi mục dưới đây là brief sửa cho sub-agent;
**chưa sửa code** cho tới khi PO duyệt.

### 12.1 L1 — BLOCKER: `muse-video*` trả slideshow ảnh tĩnh (pan/zoom), không phải video AI

**Bằng chứng**

- Clip `clips/group-001-003.mp4` + `clips/scene-001..010.mp4`: trong từng shot nội dung đứng yên
  hoàn toàn, chỉ crop/zoom/pan trên đúng ảnh reference (so frame 0.2s vs 5.5s: cùng nhân vật, cùng
  pose, khác crop); các "hard cut" chỉ là cắt sang ảnh reference kế tiếp.
- Gateway `muse2api` (Docker container `muse2api`, `:18610`): task `kind=video`, `model=muse-video`,
  `endpoint=/v1/videos`, `source=muse`, `account=9022e517a10b`, elapsed ~122s; `api_prompt` gửi
  nguyên prompt multi-shot 4 ảnh + "use the Muse built-in channel directly to generate and deliver
  the finished video file". Code container (`app.py`, `engine.py`) **không** có ffmpeg/zoompan/concat
  ⇒ file mp4 là do Muse web trả về (engine chỉ CDP, tải `.mp4` từ page).
- Trong gateway: `resolve_model("muse-video-2.0") == "muse-video"` → `_run_generation(... "video",
  reference_images=...)` (Muse web); chỉ `resolve_model == "flow-video"` mới đi `_flow_generate(
  kind="video")` → host `tools/flow_bridge.py` (`:18701`) → ego-browser → Google Flow (video AI thật).

**Nguyên nhân gốc**

1. Strategy project `198fbd6d-2db6-49a7-8356-ed88e9f2c522` còn
   `default_production_mode="code"`, `mode_a_video_model="muse-video-2.0"`,
   `mode_a_shot_mode="multishot"`; `.env` `NIGHTMARE_MEDIA_MODE=muse2api`,
   `NIGHTMARE_MUSE2API_VIDEO_MODEL=muse-video`. REVISED 2 §4.4 (flow-first) **chưa triển khai**
   (rollout §7.2 chưa chạy) ⇒ Mode A chạy bằng đường `muse-video`.
2. `muse-video*` (Muse web) với prompt nhiều ảnh reference trả video pan/zoom ảnh tĩnh — vi phạm
   §0.5 bước 5 ("cấm sinh clip từ ảnh tĩnh/zoompan/Ken Burns").

**Yêu cầu sửa (mode-a)**

- AC-L1a: Với `production_mode='flow'`, `run_video` **chỉ** chấp nhận model video `flow-video` (hoặc
  fallback trong `mode_a_video_fallback_models`, nếu PO cấu hình; không bao gồm `muse-video*`). Nếu
  model resolve ra `muse-video*` ⇒ fail-fast với `blocked_reason` rõ ràng (vd
  `mode_a_video_model_not_ai:…`), **không** gọi `/v1/videos`, không tạo clip.
- AC-L1b: Cập nhật strategy + `.env` theo §4.4 (`mode_a_video_model="flow-video"`,
  `NIGHTMARE_MEDIA_MODE`/video model flow-first), đảm bảo gateway `flow-video` alive (có ít nhất 1
  profile `valid` + Flow bridge host chạy) trước khi resume.
- AC-L1c: Test hồi quy: `cfg` có `mode_a_video_model="muse-video-2.0"` ⇒ `run_video` trả lỗi trên,
  không gọi provider; model `flow-video` ⇒ gọi provider.
- Phía gateway `muse2api` (ngoài repo, KHÔNG sửa trong repo này): ghi nhận `muse-video` là đường
  Muse-web không dùng cho Mode A nữa; có thể bổ sung cảnh báo ở gateway (tách riêng ngoài phạm vi).
- Dọn trước khi test lại: xoá `clips/group-*.mp4` và `clips/scene-001..010.mp4` (slideshow hiện có)
  vì `run_video` skip clip đã tồn tại size>0; episode đang `audio_ready`.

### 12.2 L2 — Upload/confirm thủ công không nối vào pipeline

- `POST /api/episodes/{id}/mode-a-manual/{task_id}/upload` (`routes_core.rs:635`) chỉ ghi file vào
  `outputs/{ep}/manual/{task_id}/` + 1 row `manual_artifacts`; **không** ghi `video_path`/
  `asset_path` vào scene storyboard, không copy ra `clips/scene-NNN.mp4`. ⇒ Storyboard vẫn báo
  `video_missing` cho scene đó sau khi upload.
- `POST /api/episodes/{id}/mode-a-manual/{task_id}/confirm` (`routes_core.rs:662`) chỉ
  `confirm_manual_task` (cần đủ `output_image` + `output_video`); **không** copy artifact vào media
  thật và **không** resume pipeline.
- Yêu cầu: khi upload artifact đúng role → ghi đường dẫn vào scene (image → `asset_path`/
  `starting_frame_path`, video → `video_path`) hoặc copy sang `clips/scene-NNN.mp4`; khi confirm đủ
  ⇒ task done + resume pipeline (nếu episode không ở trạng thái quota wait). Test: upload video cho
  scene thiếu ⇒ `storyboard-view` scene đó `video_missing=false`, `missing` rỗng; confirm ⇒ job
  video/assemble được kích hoạt.

### 12.3 L3 — Không có đường "tiếp tục" cho tập `audio_ready` từ UI/API

- Sau reset, episode ở `audio_ready` không có manual_hold; route `POST /api/episodes/{id}/jobs/{kind}/run`
  chỉ chạy job lẻ (`assets`/`assemble`), không có endpoint/ nút "Tiếp tục sản xuất" gọi
  `EpisodeProductionService::resume`. UI `/review` không có nút resume. Luồng thực tế phải chạy CLI
  `produce --episode-id … --approve-all`.
- Yêu cầu: thêm `POST /api/episodes/{id}/resume` (hoặc job kind `produce`) spawn đúng
  `resume(&ep_id, approve_all)` như `spawn_mode_c_pipeline`; nút trên `/review` (hoặc Control) khi
  episode `audio_ready`/`assets_ready`/`failed`; test E2E: bấm ⇒ job `video` xuất hiện.

### 12.4 L4 — Nhãn nav còn "Mode A thủ công" (vi phạm tinh thần AC-53)

`crates/studio-web/src/routes.rs:54` `label: "Mode A thủ công"`, hint
`"Tạo tập · prompt · reference · upload thủ công"`. Đổi thành `"Mode A"` + hint
`"Tạo tập · prompt · reference · hỗ trợ upload"`; quét toàn UI không còn "thủ công"/"workspace
manual".

### 12.5 L5 — `GET /api/episodes/{id}` thiếu `blocked_reason`

Client gọi `episode["blocked_reason"]` gây KeyError khi field vắng. Trả `blocked_reason` (chuỗi, có
thể rỗng) trong response list/detail; test deserialize.

### 12.6 L6 — `/review?episode=<id>`: select có lúc hiển thị khác tập đang render

Khi mở `?episode=666382b2…`, snapshot từng thấy `<select>` value là tập khác trong khi lưới storyboard
là của `666382b2`. Kiểm tra `views/review.rs` dòng 41–82 (`use_query_param("episode")`,
`default_episode_id`/`active_episode_id`, `on_select_episode`) và thứ tự render; test E2E AC-46:
select value == `666382b2`, lưới storyboard == dữ liệu `666382b2` ngay lần render đầu.

### 12.7 Thứ tự thực hiện đề xuất cho sub-agent

1. L1 (blocker): guard model + cập nhật strategy/env flow-first + test.
2. L2, L3 (nối upload/confirm và resume), L4, L5, L6 (UI nhỏ).
3. Chạy lại test luồng `666382b2` với `flow-video` sau khi xoá clip slideshow; nghiệm thu bằng
   clip có chuyển động AI thật.

### 12.8 L7 — `flow-video` qua bridge (`F:\muse-flow2api\tools\flow_bridge.py`) timeout 504 hai lần, tốn credits

Sau khi đã sửa L1–L6 và đổi strategy/`.env` sang `flow-video` (backup ở
`data/backups/mode-a-redo-20261230/strategy-198fbd6d.json`, `.env` → `env.bak`), gọi
`POST /api/episodes/666382b2…/resume {"approve_all":true}` (2026-12-30 05:01–05:22 giờ VN):

- Gateway tạo task `model=flow-video`, `source=flow`, `endpoint=/v1/videos`, `profile=Ava`; bridge log:
  `flow boot: profile Ava: credits=50` → `flow video: approved 18 credits` → `flow video: profile Ava:
  timeout 504` (≈10 phút/ lần). Lần 2 (`Ava: credits=32`) cũng `approved 18 credits` → `timeout 504`.
  Lần 3 đổi sang `Ngoc` — job pipeline đã bị dừng tay (`jobs` `failed: operator stopped (flow-video
  bridge timeout 504 x2)`), chưa thấy clip nào trong `clips/`.
- Mỗi lần timeout trừ 18 credits của profile (Ava 50→32→14), tức Flow **đã nhận lệnh generate** nhưng
  bridge không nhận/download được file trong thời gian chờ; cần điều tra phía bridge/Flow UI (chọn
  model/resolution, chờ render, download) — **ngoài repo này**.
- Chưa rõ duration: 18 credits = 6s × 720p (3 cr/s) ⇒ có vẻ pipeline gửi 6s (`mode_a_video_duration`),
  không phải group 10s.
- Không sửa code repo cho tới khi bridge hoạt động; cần bridge/Flow render thử 1 video bằng tay
  (`POST http://127.0.0.1:18701/generate` kind=video) trước khi chạy lại Mode A.

Trạng thái tập `666382b2` sau thử nghiệm: `audio_ready`, `clips/` rỗng, không có clip nào được ghi.
Lưu ý vận hành: `data/rerender_character_videos.py` (Mode C) đang chạy nền giữ server cũ trên :8010
và chiếm `target/release/nightmare-studio.exe` ⇒ chưa thể build lại binary release; bản sửa L1–L6
hiện chạy bằng binary debug (`target/debug/nightmare-studio.exe`).


## 13. REVISED 4 — Xoá tập (`DELETE /api/episodes/{id}`) + dọn 8 tập cũ (PO yêu cầu 2026-12-31)

### 13.1 Mục tiêu & phạm vi

- Thêm chức năng **xoá vĩnh viễn một tập** khỏi DB + media đầu ra (outputs), dùng cho mọi tập
  (`flow` / `code` / `gemini`), từ API và UI.
- Dọn 8 tập cũ trong `data/studio.db` bằng đúng API này:
  `aa207463-c652-495c-a275-61272ccc0915`, `6fb2a4e5-…`, `812b393b-…`, `e82f170f-…`,
  `a87b7580-…`, `ae61c2f4-…`, `c02ad948-…`, `e54b54cb-…` (uuid đầy đủ tra trong DB trước khi xoá).
- Không áp dụng cho 3 tập còn lại (`666382b2`, `d61b0c1f`, `4cf20a30`).

### 13.2 API

`DELETE /api/episodes/{episode_id}`

| Trường hợp | Mã | Body |
|---|---|---|
| Tập không tồn tại | 404 | `{"detail": "Episode not found"}` (format lỗi hiện có) |
| Có job `running`/`queued` của tập đó | 409 | `{"detail": "Episode has running or queued jobs — stop/cancel them first"}` |
| Thành công | 200 | `{"deleted": true, "episode_id": "<id>", "outputs_removed": true|false}` |

- Guard 409 kiểm tra `jobs` của tập có `status IN ('running','queued')`; job `done/failed/cancelled`
  không chặn. Không đụng job của tập khác.
- Xoá DB trong **một transaction**: `DELETE FROM episodes WHERE id = ?` (cascade xoá `reviews`,
  `jobs`, `episode_events`, `assets`, `starting_frames`, `scene_specs`, `llm_call_traces`,
  `canon_entries`, `character_digest_entries`, `agent_tasks`, `agent_decisions`, `quality_reports`,
  `video_metrics`, `acting_directions`, `channel_packaging_reviews`, `video_checkpoints`,
  `channel_learnings`, `episode_casts`, `episode_packages`, `manual_tasks`, `manual_artifacts`;
  `acp_sessions.episode_id` ⇒ `NULL`), kèm dọn các bảng **không** có FK cascade:
  - `DELETE FROM rule_findings WHERE episode_id = ?`
  - `UPDATE production_schedule_runs SET episode_id = NULL WHERE episode_id = ?`
  - `episode_batches.episode_ids_json`: bỏ id khỏi mảng JSON (nếu có), giữ nguyên các id khác.
- Xoá đĩa: `outputs_root/<episode_id>` (mặc định `data/outputs/<episode_id>`) — chỉ xoá khi đường
  dẫn nằm trong `outputs_root` và là directory; lỗi xoá file không rollback DB nhưng trả
  `outputs_removed: false` + log warning (DB đã xoá là kết quả chính).
- Không có khôi phục (hard delete). UI phải hỏi xác nhận trước khi gọi.

### 13.3 UI

- `/mode-a`: mỗi thẻ tập Mode A thêm nút `Xoá tập` (tone nguy hiểm) cạnh `Mở xem & Hậu kiểm`.
- `/review` toolbar: thêm nút `Xoá tập` cho tập đang chọn.
- Bấm nút ⇒ `window.confirm("Xoá vĩnh viễn tập …? Không thể hoàn tác.")`; đồng ý ⇒ gọi
  `DELETE episodes/{id}`; xong ⇒ refresh danh sách (`control` ở `/mode-a`; `episodes` + `review`
  ở `/review`, tập đang chọn chuyển sang tập kế tiếp hoặc rỗng). Lỗi (409/404/500) hiển thị ở
  `ErrorNote` sẵn có của màn hình, không đổi trang.

### 13.4 Acceptance Criteria (REVISED 4)

| ID | Given | When | Then |
|---|---|---|---|
| AC-54 | Tập có jobs/manual_tasks/events/reviews | `DELETE /api/episodes/{id}` | 200 `deleted=true`; `GET /api/episodes/{id}` ⇒ 404; không còn row nào của id trong các bảng `episode_id` (kể cả `rule_findings`, `episode_batches.episode_ids_json` không chứa id, `production_schedule_runs.episode_id` NULL); thư mục `outputs/<id>` không còn |
| AC-55 | Tập có job `running`/`queued` | `DELETE /api/episodes/{id}` | 409; episode + jobs + outputs còn nguyên |
| AC-56 | Id không tồn tại | `DELETE /api/episodes/{id}` | 404; không 500 |
| AC-57 | Mở `/mode-a` hoặc `/review` | Bấm `Xoá tập`, xác nhận | Gọi DELETE, danh sách tải lại không còn tập đó; huỷ confirm ⇒ không gọi API |

### 13.5 File cần sửa/thêm

| File | Thay đổi |
|---|---|
| `crates/studio-db/src/repo.rs` | `delete_episode`: transaction + dọn `rule_findings`, `production_schedule_runs`, `episode_batches.episode_ids_json`; thêm `episode_has_active_jobs(id)` |
| `crates/studio-server/src/routes_core.rs` | route `DELETE /api/episodes/{episode_id}` (`delete_episode` handler): 404/409/200 + xoá outputs dir |
| `crates/studio-web/src/views/mode_a.rs` | nút `Xoá tập` + confirm + `delete_json` + refresh `control` |
| `crates/studio-web/src/views/review.rs` | nút `Xoá tập` + confirm + `delete_json` + refresh `episodes`/`review` |
| tests | `studio-db` unit test delete cascade + cleanup; `studio-server` handler test 200/404/409; `studio-web` pure test confirm text (nếu có helper thuần) |

### 13.6 Dọn 8 tập (chạy sau khi build xong)

1. Backup JSON các row `episodes` (id, title, status) + list outputs dir vào
   `data/backups/deleted-episodes-20261231.json` (không copy DB/media).
2. Gọi `DELETE /api/episodes/{id}` cho từng id trong danh sách 13.1 (hoặc cùng logic repo nếu
   server chưa restart); kiểm tra 8 id không còn trong `episodes`, outputs dir đã xoá, các tập khác
   (`666382b2`, `d61b0c1f`, `4cf20a30`) còn nguyên.
