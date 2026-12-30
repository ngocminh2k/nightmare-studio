# Production Runbook — Sản xuất tập mới

Tài liệu này là quy trình vận hành đã chạy thật cho tập `a87b7580-84af-49b8-a658-36e94a851352`
(155 scene, 18 phút 14 giây, giọng `mrkane`). Mọi lệnh dưới đây đã được verify.

> Agent đọc [`../AGENTS.md`](../AGENTS.md) trước. Nguyên tắc: **đổi tập = đổi `--episode-id`, không sửa code.**

---

## 0. Yêu cầu trước khi bắt đầu

| Service | Port | Kiểm tra |
|---|---|---|
| flowkit (1 instance duy nhất) | 8100 / 9222 | `Invoke-RestMethod http://127.0.0.1:8100/health` |
| VoiceStudio (OmniVoice, CUDA) | 3900 | `Invoke-RestMethod http://127.0.0.1:3900/health` |
| LLM router 9Router | 20128 | `Invoke-RestMethod http://127.0.0.1:20128/v1/models` |
| Chrome extension | WS 9222 | `.\scripts\switch-account.ps1 -List` |

```powershell
cd F:\truyen_ma\nightmare_studio
# Nếu flowkit chưa chạy (mở 1 terminal riêng, giữ terminal này):
cd F:\truyen_ma\flowkit; python -m agent.main
```

**Không chạy game/ứng dụng nặng song song** — GTX 1050 Ti chỉ 4GB VRAM, OmniVoice sẽ bị đẩy sang RAM hệ thống
và mỗi scene sẽ mất 2–3 phút thay vì 30 giây.

---

## 1. Chọn truyện

```bash
# URL cụ thể (khuyến nghị — discovery tự động đã cạn story top tháng)
python -m app.cli queue https://reddit.com/r/nosleep/comments/xxxxxx/xxxxxx/

# Tìm truyện mới (cần FIRECRAWL_API_KEY trong .env)
python -m app.cli find
```

Lệnh `queue` scrape truyện, lưu episode stub vào `data/studio.db` và trả về `episode_id`.

---

## 2. Chạy pipeline chính

```bash
python -m app.cli produce --approve-all
```

Chuỗi stage trong `app/production.py::resume`:

| # | Stage | Job | Sinh ra |
|---|---|---|---|
| 1 | `rewrite` | `app/jobs.py` | Kịch bản tiếng Anh (voice Victor Kane) |
| 2 | `storyboard` | `app/jobs.py` | 155 scene: prompt ảnh, narration, shot, target duration |
| 3 | `assets` | `app/jobs.py` | Ảnh tĩnh mỗi scene qua flowkit (Nano Banana 2 + reference) |
| 4 | `audio` | `app/jobs.py` | `audio/scene-XXX.mp3` (giọng mrkane, chưa warm) |
| 5 | `video` | `app/jobs.py` | `clips/scene-XXX.mp4` (Omni 1.1 Flash 360p 6s) + `edit_decision_list.json` + `final_no_voiceover.mp4` |
| 6 | quality gate | `app/quality_gate.py` | Điểm 5 dimension, ngưỡng pass 8.0/10 |
| 7 | export | `app/production.py` | Manifest, storyboard HTML, CSV, EDL |

Episode bị gián đoạn (hết credit, mất mạng) → chạy lại đúng lệnh trên, pipeline **resume** từ stage chưa xong:

```bash
python -m app.cli produce --episode-id <EPISODE_ID> --approve-all
```

---

## 3. Cân lại lời theo slot thời gian

Storyboard chia lời theo **số từ**, nên nhiều scene bị cắt giữa câu. Script này chia lại đúng số từ, đúng số scene,
cắt ở ranh giới câu/mệnh đề, và kiểm tra bảo toàn từ vựng trước khi ghi DB:

```bash
python scripts/resegment-narration.py --episode-id <EPISODE_ID>          # xem số liệu + ghi DB
python scripts/resegment-narration.py --episode-id <EPISODE_ID> --dry-run  # chỉ xem, không ghi
```

Kết quả tập `a87b7580`: 2.419 từ / 155 scene, 51% kết bằng câu, 49% kết bằng mệnh đề, 0 scene rỗng,
chỉ 1 scene vượt 1.35× slot. Idempotent — chạy lần hai không đổi gì.

---

## 4. Voice `mrkane` — trầm ấm, không generic

```bash
python scripts/regenerate-mrkane-warm-voiceover.py --episode-id <EPISODE_ID>
# thêm --force nếu muốn tạo lại toàn bộ (không resume)
```

Preset (đã chốt trong `.env` + script):

| Tham số | Giá trị | Ý nghĩa |
|---|---|---|
| voice | `mrkane` (`ab36bbf3`) | Profile Voice-Design của bạn trong VoiceStudio |
| model | `omnivoice` | Engine TTS local (CUDA) |
| `num_step` | 32 | Preset chất lượng diffusion |
| `guidance_scale` | 2.0 | Bám instruct chặt |
| `language` | `en` | Bật text normalization + phoneme tiếng Anh |
| `speed` | 0.88 | Slow-burn, chậm có chủ đích |

Warm broadcast DSP (FFmpeg, áp sau mỗi scene):

```
highpass=f=60
equalizer=f=250:t=q:w=1:g=3        # thân giọng, ấm
equalizer=f=1500:t=q:w=1:g=1       # độ rõ của âm tiết
equalizer=f=4000:t=q:w=1:g=-1      # giảm chói
acompressor=threshold=-18dB:ratio=2:attack=10:release=150:makeup=1.5
alimiter=limit=0.85:attack=5:release=50
```

**Resume**: script ghi marker `audio/.batch_start`. File mp3 có mtime ≥ marker là của batch hiện tại → bỏ qua;
file cũ hơn → tạo lại. Xoá marker (hoặc dùng `--force`) để bắt đầu batch mới từ đầu.

**Sau khi synth xong, script tự gọi bước 5.**

> Cần VoiceStudio chạy. Mỗi request timeout 600s, cooldown 5s giữa các request.
> Nếu request treo → restart VoiceStudio (xoá hàng đợi worker tích tụ), đừng spam retry.

---

## 5. Đồng bộ audio–video theo EDL → master

```bash
python scripts/build-master-voiceover-sync.py --episode-id <EPISODE_ID>
```

Cơ chế (chống drift trên 155 điểm cắt):

1. Với mỗi scene: nếu lời dài hơn slot hình → `atempo` (giới hạn `[1.0, 1.35]`), sau đó `apad=whole_dur=<slot>`
   để khớp **đúng** thời lượng cảnh.
2. Concat 155 đoạn WAV đã pad → một track liên tục.
3. Mux với `final_no_voiceover.mp4` (copy video, AAC 192k/48kHz) → `final_master_with_voiceover.mp4`.
4. Cắt lại 155 clip riêng từ master, đồng bộ clip path + `audio_duration_seconds` vào `data/studio.db`.
5. `validate_generated_video()` kiểm tra file đầu ra.

> Windows: file concat của FFmpeg phải dùng **đường dẫn absolute POSIX** (`resolve().as_posix()`) — script đã xử lý.

---

## 6. Kiểm tra & ngưỡng chất lượng

```bash
python -m app.cli rate <EPISODE_ID>      # quality gate blind, pass ≥ 8.0/10
python -m app.cli status --limit 5
ffprobe -v error -show_entries format=duration -of csv=p=0 \
  "data/outputs/<EPISODE_ID>/final_master_with_voiceover.mp4"
```

Ngưỡng tham chiếu của tập `a87b7580`:

| Chỉ số | Giá trị |
|---|---|
| Thời lượng master | 1094.01s (18 phút 14 giây) |
| Audio mean volume | −21.8 dB |
| Audio max peak | −3.0 dB |
| Số clip | 155 (`clips/scene-001.mp4` … `scene-155.mp4`) |
| Dung lượng | ~91 MB |

---

## 7. Lỗi thường gặp

| Triệu chứu | Nguyên nhân | Xử lý |
|---|---|---|
| Master ra im lặng | `NIGHTMARE_AUDIO_MODE` không phải `voice_studio` → fallback pink noise | Đặt lại `NIGHTMARE_AUDIO_MODE=voice_studio`, chạy lại bước 4–5 |
| Request TTS treo / timeout | GPU bị tranh chấp (app nặng khác) | Tắt app nặng; restart VoiceStudio; timeout đã là 600s |
| Lời bị cắt giữa câu | Chưa chạy bước 3 | Chạy `resegment-narration.py` **trước** khi synth voice |
| TTS lỗi chính tả tiếng Anh | Thiếu `language=en` | Kiểm tra `.env`: `NIGHTMARE_AUDIO_LANGUAGE=en` |
| FFmpeg concat fail trên Windows | Đường dẫn tương đối trong file concat | Script đã dùng `resolve().as_posix()` — đừng sửa lại thành `name` |
| `PUBLIC_ERROR_UNUSUAL_ACTIVITY` | Google Flow throttle account | `.\scripts\switch-account.ps1 -Account 2` |
| Quality gate < 8.0 | Scene yếu (prompt ngắn, thiếu beat, pacing lệch) | Xem `data/quality_patches.jsonl`, re-render scene vi phạm, chạy lại `rate` |

---

## 8. Phụ lục: bảng lệnh nhanh

```powershell
# Bật services
cd F:\truyen_ma\flowkit; python -m agent.main      # terminal riêng
cd F:\truyen_ma\nightmare_studio; .\scripts\start_studio.ps1

# Đổi account
.\scripts\switch-account.ps1 -List
.\scripts\switch-account.ps1 -Account 2

# Pipeline
$EP = "<EPISODE_ID>"
python -m app.cli produce --episode-id $EP --approve-all
python scripts/resegment-narration.py --episode-id $EP
python scripts/regenerate-mrkane-warm-voiceover.py --episode-id $EP
python scripts/build-master-voiceover-sync.py --episode-id $EP
python -m app.cli rate $EP
```

Mọi script nhận `--episode-id <uuid>`; nếu không truyền, script dùng env `NIGHTMARE_EPISODE_ID`.

---

## 9. Tự động sản xuất theo Mode (auto-production scheduler)

App Rust (`crates/studio-server`, API `:8000`) chạy scheduler nền tick 60s. Mỗi Mode
(`flow` = Mode A, `code` = Mode B, `gemini` = Mode C) có lịch riêng trong
`config/prompt/channel_manager.yaml`:

```yaml
production_schedules:
  flow:   { enabled: true,  cron_local: "0 9 * * *" }
  code:   { enabled: false, cron_local: "0 9 * * *" }
  gemini: { enabled: false, cron_local: "0 9 * * *" }
```

- Chỉ hỗ trợ cron hằng ngày `M H * * *` (phút 0–59, giờ 0–23). Cron sai bị `PUT /api/settings`
  từ chối; nếu YAML bị sửa tay thì scheduler ghi gate `invalid_cron`.
- Thiếu `production_schedules` ⇒ `flow` kế thừa `daily_publish_schedule.enabled` +
  `daily_publish_schedule.production_cron_local`; `code`/`gemini` tắt. `PUT /api/settings` ghi đủ
  cả ba mode (và serialize lại toàn bộ YAML).
- Timezone lấy từ `daily_publish_schedule.timezone` (mặc định `Asia/Ho_Chi_Minh`), hỗ trợ **offset
  cố định** (map nhỏ IANA: `Asia/Ho_Chi_Minh`/`Asia/Saigon`/`Asia/Bangkok`/`Asia/Jakarta`=UTC+7,
  `UTC`/`GMT`/`Europe/London`=UTC, `Asia/Tokyo`/`Asia/Seoul`=UTC+9,
  `Asia/Singapore`…=UTC+8, `America/New_York`=-5, `America/Los_Angeles`=-8, hoặc `+07:00`). **Không
  có DST**; chuỗi không nhận ra fallback UTC+7.

### 9.1 Scheduler quyết định thế nào

Mỗi tick 60s: mode bật + đã qua giờ cron trong ngày (local date theo timezone trên) ⇒ tạo/đọc row
`production_schedule_runs` cho `(project, mode, local_date, trigger='cron')` rồi kiểm cổng theo thứ
tự; cổng đầu chưa qua được ghi `gate_code`/`gate_detail` và run ở `waiting`:

1. `kill_switch` — kill switch active.
2. `invalid_cron` — cron cấu hình không hợp lệ.
3. `pipeline_busy` — `pipeline_guard` đang bị giữ (mode khác hoặc worker khác).
4. `mode_in_flight` — có episode **active in-flight** cùng mode.
5. `discover_failed` — ghi khi discover lỗi (không phải cổng kiểm trước): run `waiting`,
   `gate_retry_at = now + NIGHTMARE_SCHEDULE_DISCOVER_BACKOFF_SECONDS` (mặc định 600s); khi
   `attempts >= NIGHTMARE_SCHEDULE_MAX_ATTEMPTS_PER_DAY` (mặc định 3) ⇒ `failed`. Lỗi ghi trên run
   + tracing (không ghi activity vì chưa có episode).
6. Qua cổng: **ưu tiên resume episode stalled cũ nhất của mode** (`action=resume_episode`); nếu
   không có mới discover + `production.start(project, story, mode)` (`action=create_episode`, lỗi
   ⇒ `failed`, `gate_code=pipeline_failed`). Pipeline chạy `approve_all=true`; xong không lỗi ⇒
   run `succeeded`, lỗi ⇒ `failed` + `pipeline_failed` + backoff.

Run `succeeded`/`running` thì tick sau bỏ qua; `failed`/`waiting` được thử lại khi `attempts <
max_attempts_per_day` và `gate_retry_at` đã qua.

Phân loại episode (dùng chung scheduler/recovery/UI):

| Loại | Điều kiện |
|---|---|
| `active in-flight` | non-terminal, không parked; có job `queued`/`running`, hoặc đang giữ `pipeline_guard` cho chính nó, hoặc `blocked_reason` bắt đầu `flow_quota_wait:` (quota-wait **vẫn tính** in-flight) |
| `parked` | `blocked_reason` là `manual_hold` / `manual_media_required` / `missing_scene_spec`, hoặc status bắt đầu `awaiting_*` — không chặn, không tự resume |
| `terminal` | `published`, `failed`, `blocked`, `completed`, `scheduled`, `final_approved`, `discovered` |
| `stalled` | còn lại (vd `audio_ready` không job, `assets_ready`, `storyboarded`) — không chặn mode, được recovery worker resume |

`production_mode` rỗng tính là `flow`. Mode `flow` in-flight chỉ chặn run `flow`; một mode bận
không chặn mode khác (hai mode cùng giờ nối tiếp qua `pipeline_guard`).

### 9.2 Recovery worker

Vòng nền riêng, khởi động sau 10s, tick mặc định 300s, qua `pipeline_guard`:

| Env | Mặc định | Ý nghĩa |
|---|---|---|
| `NIGHTMARE_RECOVERY_WORKER_ENABLED` | bật (`0`/`false`/`no`/`off` tắt) | Tắt/bật recovery worker (đọc lúc khởi động) |
| `NIGHTMARE_RECOVERY_WORKER_INTERVAL_SECONDS` | `300` (min 5) | Chu kỳ quét |
| `NIGHTMARE_SCHEDULE_MAX_ATTEMPTS_PER_DAY` | `3` | Số lần thử/ngày cho run cron |
| `NIGHTMARE_SCHEDULE_DISCOVER_BACKOFF_SECONDS` | `600` | Backoff sau discover/pipeline lỗi |

Mỗi tick: bỏ qua nếu kill switch bật / có job `running`–`queued` toàn cục / guard bận; lấy **1**
episode stalled cũ nhất theo `updated_at` chưa cooldown, gọi `production.resume(id, true)`, ghi
activity `recovery_worker`. Lỗi ⇒ cooldown theo episode 15 phút → 30 phút → 1h → 2h → tối đa 4h
(reset khi thành công). **Cooldown recovery lưu trong bộ nhớ** (mất khi restart); `gate_retry_at`
của run lưu trong DB.

### 9.3 Quan sát, chạy ngay, DB

- UI `/schedule`: khối **"Tự động sản xuất"** phía trên 3 cột lịch đăng — mỗi mode một card:
  trạng thái (Đã tắt lịch / Đang chờ / Chờ hạ nhiệt / Đang chạy / Thành công / Thất bại), cron +
  timezone, giờ chạy kế tiếp, cổng đang chờ (text + icon), lần chạy gần nhất, episode đang chạy
  kèm progress + timeline `<ol>` và link xem episode, danh sách tập bị kẹt, nút **"Chạy ngay"**
  (disable/loading khi đang gửi hoặc mode đang chạy). Trang tự poll 30s; dòng dưới hiển thị trạng
  thái recovery worker.
- UI `/settings`: khối **"Lịch sản xuất theo Mode"** (bật/tắt + cron cho Mode A/B/C, hiển thị
  timezone và giờ chạy kế tiếp); lưu bằng nút "Lưu cấu hình" phía trên, lỗi cron hiện tại chỗ.
- `GET /api/schedule` → khối `automation`: `modes[] { mode, label, enabled, cron_local, timezone,
  next_run_at, state, gate {code, detail, retry_at}, last_run, active_run, current_episode {...,
  progress {completed_jobs, total_steps, current_step, percent}, stage_timeline[]},
  stalled_episodes[] }` và `recovery { enabled, interval_seconds, last_scan_at, last_action,
  last_error }`. `state=cooling_down` khi run gần nhất `failed`/`waiting` có `gate_retry_at` ở
  tương lai.
- `POST /api/schedule/run` body `{"mode":"flow|code|gemini"}` → tạo row `trigger=manual` (luôn
  mới, không giới hạn 1/ngày) rồi đi qua đúng các cổng trên (kể cả kill switch/guard/in-flight);
  trả `{ok, started, mode, status, gate, gate_code, detail, run}`. Mode hợp lệ nhưng đang tắt lịch
  vẫn chạy tay được (cron lấy từ config; cron config sai ⇒ gate `invalid_cron`).
- Bảng `production_schedule_runs` (`data/studio.db`): `project_id`, `mode`, `local_date`,
  `trigger` (`cron|manual`), `status` (`waiting|running|succeeded|failed`), `gate_code`,
  `gate_detail`, `gate_retry_at`, `episode_id`, `action` (`create_episode|resume_episode`),
  `attempts`, `error`, `started_at`, `finished_at`. Unique index **chỉ cho `trigger='cron'`** trên
  `(project_id, mode, local_date)`; row manual không giới hạn. `succeeded` = pipeline chạy xong
  không lỗi (episode vẫn có thể dừng ở `awaiting_*`/`final_approved` nếu auto-publish tắt).
- Auto-publish: `production.resume(..., approve_all=true)` tạo review final approved và chạy job
  `publish` khi `should_auto_publish` (có `NIGHTMARE_YOUTUBE_REFRESH_TOKEN`, env
  `NIGHTMARE_YOUTUBE_AUTO_PUBLISH` nếu set, else `daily_publish_schedule.enabled`, chưa có
  `youtube_publication.json`). Lỗi tạo gói SEO/Thumbnail khi auto-publish bật hoặc lỗi publish
  **trả lỗi** (không nuốt) ⇒ run `failed` + `pipeline_failed`; episode `final_approved` được retry
  publish ở lần resume sau.

### 9.4 Tắt khẩn cấp

1. Tắt recovery: `NIGHTMARE_RECOVERY_WORKER_ENABLED=0` rồi khởi động lại server (env đọc lúc
   khởi động).
2. Tắt lịch từng mode: `production_schedules.<mode>.enabled: false` trong YAML hoặc bỏ tick ở
   Settings → Lưu cấu hình (scheduler bỏ qua mode tắt; nút "Chạy ngay" vẫn gọi tay được).
3. Chặn toàn bộ pipeline (scheduler, recovery, quota worker, batch worker): bật **kill switch** —
   mọi đường đều kiểm kill switch trước khi chạy.
