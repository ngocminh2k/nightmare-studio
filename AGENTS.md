# AGENTS.md — Nightmare Studio

**Đọc file này trước khi đụng vào repo.** Đây là nguồn sự thật cho agent (Claude Code, Codex, Cursor, agent khác).
Runbook chi tiết sản xuất tập mới: [`docs/PRODUCTION-RUNBOOK.md`](docs/PRODUCTION-RUNBOOK.md).

---

## 1. Dự án làm gì

Pipeline sản xuất tập video kinh dị dạng truyện ngắn (narration + ảnh AI + video AI + voiceover tiếng Anh)
cho kênh YouTube. Mỗi "tập" = 1 episode trong `data/studio.db`. Số scene **không cố định** (D-12):
~180–300 scene cho master ~15 phút (D-43). Các tập cũ trong DB có 155 scene / ~18 phút — đó là dữ liệu
lịch sử, không phải chuẩn.

Stack: Python **3.14.7** (FastAPI/CLI) · Next.js dashboard · SQLite (`data/studio.db`) ·
**OmniVoice / VoiceStudio** (TTS, CUDA local) · **muse2api** (gateway LLM + ảnh + video, cổng 18610 —
provider media đang dùng) · **HyperFrames CLI** (Node 24, render Mode B) · **9Router** (LLM — chỉ còn ở
đường `produce` cũ, xem ghi chú §3).

---

## 2. Services phải bật trước khi chạy

| Service | Port | Khởi động |
|---|---|---|
| muse2api (gateway ảnh + video + LLM) | 18610 | chạy ngoài repo (`NIGHTMARE_MUSE2API_URL`, mặc định `http://127.0.0.1:18610`) |
| MCP server (studio) | 8200 | `.\scripts\start_studio.ps1` |
| VoiceStudio / OmniVoice (GPU) | 3900 | mở app VoiceStudio trên máy |
| LLM router 9Router | 20128 | chạy ngoài repo |

```powershell
Invoke-RestMethod http://127.0.0.1:18610/healthz
Invoke-RestMethod http://127.0.0.1:3900/health
```

### VoiceStudio — phải accept license OmniVoice trước khi sinh giọng

Lần chạy đầu sẽ trả **HTTP 403 `model_licence_required`** (`k2-fsa/OmniVoice`, license
**CC-BY-NC — non-commercial**). Đây là chốt của OmniVoice server, **không** phải lỗi code studio.
Accept một lần rồi là xong:

```bash
# 1. xem fingerprint (bắt buộc đúng fingerprint của model đang cài)
curl "http://127.0.0.1:3900/models/licenses/acceptance/k2-fsa%2FOmniVoice"
# 2. accept
curl -X POST "http://127.0.0.1:3900/models/licenses/accept" -H "Content-Type: application/json" \
  -d '{"repo_id":"k2-fsa/OmniVoice","fingerprint":"<fingerprint từ bước 1>","accepted":true}'
# 3. kiểm tra
python -m app.cli tts verify mrkane
```

> **MCP của VoiceStudio** (`http://127.0.0.1:3900/mcp/`, header `X-OmniVoice-Client-Id`) là giao diện
> agent-friendly: `generate_speech` · `list_voices` · `list_engines` · `clone_voice` · `design_voice` ·
> `transcribe` · `start_dub_prep` · `get_job_status`. Cần `initialize` trước để lấy `mcp-session-id`,
> rồi gửi `notifications/initialized` — thiếu bước này thì mọi tool call trả *"Missing session ID"*.

Media provider đang dùng là **muse2api** (`config/providers.yaml` → `capabilities.video/image: primary: muse2api`).
Không còn flowkit: `GoogleFlowKitMediaProvider`, `scripts/switch-account.ps1` và thư mục `F:\truyen_ma\flowkit` đã bị xoá.
Nếu muse2api chưa sẵn sàng, kiểm tra `NIGHTMARE_MUSE2API_URL` / `MUSE2API_KEY` trong `.env` rồi
`python -m app.cli providers verify muse2api --health`.

---

## 3. Sản xuất tập mới — 6 bước

> **Trạng thái thật (2026-12-14) — đọc trước khi chạy:**
>
> - **P0 đang chặn: pipeline không bao giờ ra video.** `app/jobs.py:827-835` chặn video nếu chưa
>   approve mọi starting frame, nhưng `generate_starting_frame()` (`app/media.py:261`) không có caller
>   và `starting_frames` có 0 row ⇒ `resume()` dừng mãi ở `audio_ready`. Gỡ chặn này là việc số 1.
> - **Viết lời hiện vẫn đi qua 9Router** ở đường `produce` cũ. Đích D-52 là *agent viết rồi nộp qua
>   MCP* (`save_script`/`save_storyboard`) — **chưa implement** (MCP hiện có 6 tool, cần ~16).
> - **Không có từ khoá nội dung nào trong code** (D-96). Luật phải là dữ liệu ở `config/rules/*.yaml`,
>   có `severity`/`rationale`. Code chỉ là evaluator.
> - Kiến trúc/stack/song song nhiều tập: [`docs/product/PLATFORM_ARCHITECTURE.md`](docs/product/PLATFORM_ARCHITECTURE.md)
>   (D-96…D-107). TTS cắm endpoint bất kỳ: [`docs/product/TTS_PROVIDER_SPEC.md`](docs/product/TTS_PROVIDER_SPEC.md).

```bash
# 1. Chọn truyện
python -m app.cli queue https://reddit.com/r/nosleep/comments/xxx/...
python -m app.cli find                                   # auto-discover (cần FIRECRAWL_API_KEY)

# 2. Pipeline chính: rewrite → storyboard → ảnh → audio → video → quality gate → package
python -m app.cli produce --approve-all

# 3. Cân lại lời theo slot thời gian từng scene (chạy SAU khi có edit_decision_list.json)
python scripts/resegment-narration.py --episode-id <EPISODE_ID>

# 4. Voice mrkane trầm ấm (TTS 155 scene + warm DSP) — tự gọi bước 5
python scripts/regenerate-mrkane-warm-voiceover.py --episode-id <EPISODE_ID>

# 5. Đồng bộ audio theo EDL → master + 155 clip
python scripts/build-master-voiceover-sync.py --episode-id <EPISODE_ID>

# 6. Chấm điểm + kiểm tra
python -m app.cli rate <EPISODE_ID>
python -m app.cli status --limit 5
```

Output: `data/outputs/<EPISODE_ID>/final_master_with_voiceover.mp4` + `clips/scene-001..155.mp4`.

Mọi script nhận `--episode-id <uuid>` (hoặc env `NIGHTMARE_EPISODE_ID`). **Không sửa code để đổi tập.**

---

## 4. Quy tắc bất di bất dịch

1. **Không bao giờ fallback sang pink noise / silence.** `.env` phải giữ `NIGHTMARE_AUDIO_MODE=voice_studio`.
   Tập trước từng ra master im lặng vì fallback này — đây là lỗi nghiêm trọng nhất của dự án.
2. **Không commit** `.env`, `data/`, `*.db`, `outputs/`, media render (đã khai trong `.gitignore`).
3. **Không commit trực tiếp lên `main`** — tạo branch, mở PR (xem `GIT_WORKFLOW.md`).
4. **Giữ nguyên preset giọng** khi sửa: `mrkane` / `omnivoice` / `num_step=32` / `guidance_scale=2.0` /
   `language=en` / `speed=0.88` + warm DSP chain trong `scripts/regenerate-mrkane-warm-voiceover.py`.
5. **Không chạy song song 2 account** — 1 tài khoản Google Flow tại một thời điểm (`NIGHTMARE_VIDEO_CONCURRENCY=1`).
6. Quality gate heuristic (blind, không LLM) trong `app/quality_gate.py`, ngưỡng pass **8.0/10**.
7. **Mỗi clip video tối đa 10s.** Omni Flash 1.2 render được tới 15s nhưng dự án cố ý chỉ xin
   tối đa 10s (`clamp_video_duration` trong `app/media.py`, `VIDEO_DURATIONS` trong
   `scripts/google-flow-cdp-runner.ts`). Không nâng lên 15s khi UI có sẵn lựa chọn đó.

### Chọn model video
- **CDP runner** (`scripts/google-flow-cdp-runner.ts`): chọn qua `NIGHTMARE_FLOW_MODEL_VIDEO`
  (mặc định `Omni 1.1 Flash`), ví dụ `NIGHTMARE_FLOW_MODEL_VIDEO="Omni Flash 1.2"`.
  Chỉ chạy được khi account đã có model trong UI (UI có thể hiện "Omni Flash 1.2" hoặc
  "Omni 1.2 Flash" — runner thử cả hai).

---

## 5. Bản đồ file

| File | Vai trò |
|---|---|
| `app/cli.py` | CLI: `produce`, `queue`, `status`, `rate`, `find` |
| `app/production.py` | `EpisodeProductionService` — điều phối stage của 1 episode |
| `app/jobs.py` | Job runner: `rewrite`, `storyboard`, `assets`, `audio`, `video` + EDL + `final_no_voiceover.mp4` |
| `app/media.py` | Media providers (muse2api qua `config/providers.yaml` + adapter) |
| `app/audio.py` | VoiceStudio TTS provider + `AudioSettings` (num_step, speed, language…) |
| `app/quality_gate.py` | Chấm điểm blind 5 dimension |
| `app/systemone.py` | Dynamic pacing / framing cho scene |
| `app/nanobanana_prompt_rules.py` | Image prompt builder theo beat (lighting thích ứng) |
| `app/repository.py` | Truy cập SQLite (`data/studio.db`) |
| `app/mcp_server.py` | MCP server (8200) cho agent gọi tool |
| `app/firecrawl_discovery.py` | Tìm truyện r/nosleep qua Firecrawl |
| `scripts/regenerate-mrkane-warm-voiceover.py` | TTS 155 scene + warm broadcast DSP |
| `scripts/build-master-voiceover-sync.py` | atempo + apad theo EDL → master + clip |
| `scripts/resegment-narration.py` | Chia lại lời theo slot thời gian, cắt ở ranh giới câu/mệnh đề |

---

## 6. Bẫy đã biết (đừng mất thời gian phát hiện lại)

- **GPU 1050 Ti 4GB**: dài hơn ~26 từ/scene thì request có thể vượt 300s → client timeout, job tích tụ trong hàng đợi
  và làm nghẽn. Script đã set timeout 600s + cooldown 5s. **Không chạy game (kenshi…) song song**, và nếu timeout
  thì restart VoiceStudio để xoá hàng đợi, đừng retry liên tục.
- **Windows + FFmpeg concat**: phải dùng đường dẫn **absolute POSIX** (`path.resolve().as_posix()`) trong file concat,
  nếu không sẽ resolve sai và ghép hỏng.
- **`atempo` chỉ nhận 0.5–2.0**: giữ speed trong `[1.0, 1.35]`, cần giãn scene thì chia nhỏ lời ở bước `resegment`.
- **Throttle Google Flow** — `PUBLIC_ERROR_UNUSUAL_ACTIVITY_TOO_MUCH_TRAFFIC` (RPC code 8) là
  **giới hạn tốc độ/anti-abuse của Google**, KHÔNG phải hết quota ngày (chưa bao giờ thấy
  `PUBLIC_ERROR_PER_MODEL_DAILY_QUOTA_REACHED` / `PUBLIC_ERROR_USER_QUOTA_REACHED` trong log).
  Block theo từng Google account; đừng xoay liên tục không khoảng nghỉ (đo được 92 lần đổi
  account/giờ mà 0 clip render). Giữ `NIGHTMARE_VIDEO_CONCURRENCY=1`.
- **Reddit discovery hết story**: `data/studio.db` đã biết hết top tháng → dùng `queue <url>` với URL cụ thể.

---

## 7. Kiểm thử

```bash
pytest -q                       # test suite (Python)
python scripts/test_generate_scene.py   # smoke test render 1 scene
python -m app.cli rate <episode_id>     # quality gate
```
TDD bắt buộc theo `CODING_STANDARDS.md` §1 (RED → GREEN → REFACTOR), coverage ≥ 80%,
bằng chứng lưu vào `docs/testing/`.
