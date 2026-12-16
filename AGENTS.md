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
**OmniVoice / VoiceStudio** (TTS, CUDA local) · **flowkit** (điều khiển Google Flow qua Chrome CDP
để render ảnh/video) · **HyperFrames CLI** (Node 24, render Mode B) · **9Router** (LLM — chỉ còn ở
đường `produce` cũ, xem ghi chú §3).

---

## 2. Services phải bật trước khi chạy

| Service | Port | Khởi động |
|---|---|---|
| flowkit (instance duy nhất) | 8100 API, 9222 WS | xem bên dưới — **bắt buộc set `FLOW_PROJECT_ID`** |
| MCP server (studio) | 8200 | `.\scripts\start_studio.ps1` |
| VoiceStudio / OmniVoice (GPU) | 3900 | mở app VoiceStudio trên máy |
| LLM router 9Router | 20128 | chạy ngoài repo |

```powershell
Invoke-RestMethod http://127.0.0.1:8100/health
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

### Khởi động flowkit — 3 điều bắt buộc (đã xác minh 2026-12-14)

```bash
cd F:/truyen_ma/flowkit
FLOW_PROJECT_ID="<uuid của account đang active>" FLOW_GENERATION_MAX_CONCURRENT=1 \
  "C:/Users/minhd/AppData/Local/Python/pythoncore-3.14-64/python.exe" -m agent.main
```

1. **flowkit KHÔNG tự nạp `.env`.** `agent/config.py:36` đọc `os.environ.get("FLOW_PROJECT_ID")`
   — không có `load_dotenv` ở bất kỳ đâu. `.env` của flowkit **có BOM** nên `source ./.env` cũng
   **fail** (dòng đầu thành `command not found`) ⇒ phải set biến **trực tiếp** trong lệnh start.
   Thiếu biến ⇒ `/api/flow/status` trả `flow_project_id: null` ⇒ mọi request fail `NO_FLOW_PROJECT`.
2. **Phải khớp account.** `flow_project_id` phải là project của **account đang active**
   (`data/flow-accounts.json` → `active_account`). Mỗi account có project riêng (Flow project
   thuộc account tạo ra nó).
3. **Extension phải kết nối.** `extension_connected: false` ⇒ không render được. Cách đúng là
   dùng script của studio (nó launch Chromium đúng profile + mở đúng project + xoá hold):
   ```powershell
   .\scripts\switch-account.ps1 -List
   .\scripts\switch-account.ps1 -Account 7
   ```
   Script này **restart Chromium** — làm nó **trước** khi start flowkit, rồi start flowkit với
   `FLOW_PROJECT_ID` của account đó.

> **Sau khi start, kiểm tra bằng:**
> ```bash
> curl -s http://127.0.0.1:8100/health          # extension_connected phải true
> curl -s http://127.0.0.1:8100/api/flow/status # flow_project_id phải khớp account đang active
> python -m app.cli providers verify flowkit --health   # bằng chứng, không tốn credit
> ```

**Chrome extension**: mỗi Google account có 1 profile riêng `F:\truyen_ma\chrome-profiles\account-NN`.
Đổi account (khi hết credit / bị throttle):
```powershell
.\scripts\switch-account.ps1 -List
.\scripts\switch-account.ps1 -Account 2
```
> Chỉ dùng **một** flowkit + đổi account **tuần tự**. `app/pool_manager.py` đã bị xoá (code chết, không dùng pool nhiều account).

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
5. **Không chạy song song 2 account** — 1 flowkit, đổi account tuần tự qua `switch-account.ps1`.
6. Quality gate heuristic (blind, không LLM) trong `app/quality_gate.py`, ngưỡng pass **8.0/10**.
7. **Mỗi clip video tối đa 10s.** Omni Flash 1.2 render được tới 15s nhưng dự án cố ý chỉ xin
   tối đa 10s (`clamp_video_duration` trong `app/media.py`, `VIDEO_DURATIONS` trong
   `scripts/google-flow-cdp-runner.ts`). Không nâng lên 15s khi UI có sẵn lựa chọn đó.

### Chọn model video
- **CDP runner** (`scripts/google-flow-cdp-runner.ts`): chọn qua `NIGHTMARE_FLOW_MODEL_VIDEO`
  (mặc định `Omni 1.1 Flash`), ví dụ `NIGHTMARE_FLOW_MODEL_VIDEO="Omni Flash 1.2"`.
  Chỉ chạy được khi account đã có model trong UI (UI có thể hiện "Omni Flash 1.2" hoặc
  "Omni 1.2 Flash" — runner thử cả hai).
- **FlowKit** (`NIGHTMARE_FLOWKIT_MODEL_VIDEO=omni_flash`):
  Chọn phiên bản Omni qua `NIGHTMARE_FLOWKIT_OMNI_VERSION`:
  - `1.1` (mặc định): dùng keys `abra_i2v_<N>s` (4, 6, 8, 10s)
  - `1.2`: dùng keys `macaron_cookie_i2v_<N>s_360p` (flowkit PR #85 đã merge vào local).
    Dù Omni 1.2 cho phép tới 15s, pipeline studio luôn clamp tối đa 10s.

---

## 5. Bản đồ file

| File | Vai trò |
|---|---|
| `app/cli.py` | CLI: `produce`, `queue`, `status`, `rate`, `find` |
| `app/production.py` | `EpisodeProductionService` — điều phối stage của 1 episode |
| `app/jobs.py` | Job runner: `rewrite`, `storyboard`, `assets`, `audio`, `video` + EDL + `final_no_voiceover.mp4` |
| `app/media.py` | `GoogleFlowKitMediaProvider` — gọi flowkit REST (8100) |
| `app/audio.py` | VoiceStudio TTS provider + `AudioSettings` (num_step, speed, language…) |
| `app/quality_gate.py` | Chấm điểm blind 5 dimension |
| `app/systemone.py` | Dynamic pacing / framing cho scene |
| `app/nanobanana_prompt_rules.py` | Image prompt builder theo beat (lighting thích ứng) |
| `app/repository.py` | Truy cập SQLite (`data/studio.db`) |
| `app/mcp_server.py` | MCP server (8200) cho agent gọi tool |
| `app/firecrawl_discovery.py` | Tìm truyện r/nosleep qua Firecrawl |
| `scripts/switch-account.ps1` | Đổi Google Flow account (profile + project UUID + hold) |
| `scripts/regenerate-mrkane-warm-voiceover.py` | TTS 155 scene + warm broadcast DSP |
| `scripts/build-master-voiceover-sync.py` | atempo + apad theo EDL → master + clip |
| `scripts/resegment-narration.py` | Chia lại lời theo slot thời gian, cắt ở ranh giới câu/mệnh đề |
| `data/flow-accounts.json` | Registry account + account đang active |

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
  Block này **theo từng Google account**: đo 2026-11-15, account 7 bị chặn hàng giờ trong khi
  account khác vẫn render bình thường → **đổi account là cách thoát** (`switch-account.ps1` restart
  Chromium + `clear-hijack` xoá hold của FlowKit rồi session mới submit được).
  Lỗi của lần trước là **xoay liên tục không khoảng nghỉ**: mỗi lần xoay lại thử account vừa bị
  chặn → đo được 92 lần đổi account/giờ mà 0 clip render. Nay `rotate_to_next_account()` ghi nhớ
  account bị chặn và **bỏ qua nó** trong `NIGHTMARE_FLOWKIT_ACCOUNT_BLOCK_SECONDS` (mặc định 1800s).
  Nguyên nhân gốc: `NIGHTMARE_VIDEO_CONCURRENCY=3` — giữ **1**.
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
