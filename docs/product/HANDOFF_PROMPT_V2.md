# PROMPT BÀN GIAO — Nightmare Studio: Mode B + Antigravity

> **Cách dùng:** copy nguyên khối "PROMPT BẮT ĐẦU" ở cuối file này vào phiên chat của
> agent khác (Antigravity / Claude Code / Codex / Cursor…). Agent đó sẽ đọc repo, tự phân công
> sub-agent, và làm nốt toàn bộ phần còn lại.
>
> **Trạng thái repo tại lúc bàn giao (2026-12-14):** vòng 8 đã **implement xong** — 1106 test
> xanh, coverage 86%. Phần còn lại là **Mode B** (chưa có code render) + **đường bàn giao cho
> Antigravity** (MCP tool surface) + vài mảnh vận hành nhỏ.

---

## 1. Dự án là gì

**Nightmare Studio** — pipeline sản xuất tập video kinh dị dạng truyện ngắn (narration + ảnh AI +
video AI + voiceover tiếng Anh) cho kênh YouTube.

- Repo: `F:\truyen_ma\nightmare_studio` (branch `feat/v7-agent-roles-and-memory`)
- Stack: Python 3.14.7 (FastAPI/CLI) · Next.js 16 web dashboard · SQLite (`data/studio.db`) ·
  **OmniVoice / VoiceStudio** (TTS, CUDA local, port 3900) · **flowkit** (điều khiển Google Flow qua
  Chrome CDP, port 8100) · **HyperFrames CLI v0.10.41** (Node 24, render Mode B)
- Mỗi "tập" = 1 episode trong `data/studio.db`, master ~15 phút

**Mô hình vận hành (đã chốt — D-51…D-55):** **Antigravity agent** là "bộ não sáng tạo" — nó viết
lời, chia storyboard, sinh ảnh, viết template, chấm QC. **Studio** là cơ chế thực thi — render,
TTS, mix, dựng, publish. Giao tiếp **chỉ qua MCP** (D-55). Studio **không** có LLM viết lời
(D-52), **không** tự sinh ảnh cho Mode B, **không** gọi `agy -p` (D-53).

---

## 2. Bối cảnh: 2 production mode

| | **Mode A — Google Flow** | **Mode B — Code-Driven** |
|---|---|---|
| Cơ chế | AI sinh video (image-to-video) | Agent viết template HTML → studio dựng mp4 |
| Khi nào | Đủ credit | Hết/thiếu credit — **đây là lý do Mode B quan trọng** |
| Render | FlowKit → Chrome extension → flow.google.com | `spec.json → template.html → HyperFrames → mp4` |
| Phụ thuộc | Google Flow credit (1 credit/giây) | **Không** Flow credit, **không** browser automation |
| Ảnh | Studio gọi Flow (`BELUGA`) | **Agent** sinh (Nano Banana 3, RGBA nền trong suốt) → nộp MCP |

**Mode B là đường chạy được khi Flow lỗi/throttle** — vì vậy nó phải **thật**, không phải lý thuyết.

---

## 3. ĐÃ XONG (đừng làm lại)

| Hạng mục | Kết quả | Nơi |
|---|---|---|
| **P0 — gỡ chặn pipeline** | `ensure_starting_frames()` sinh + lưu frame thật; `_run_video` đọc `starting_frames.path` → `asset_path`; **approval gate đã gỡ**; thiếu frame ⇒ `blocked` với `blocked_reason='starting_frame_unavailable'` + danh sách scene, **resume được**; `NIGHTMARE_VIDEO_CONCURRENCY` 2→1 | `app/jobs.py`, `app/media.py`, `app/production.py` |
| **P1.6 — rules-as-data** | `config/` **14 file YAML**; **6 danh sách từ/ngưỡng đã rời khỏi code**; mọi luật có `severity`/`rationale`/`expires_at`; config hỏng ⇒ lỗi, không im lặng bỏ luật | `config/**`, `app/platform/{config_loader,rules}.py` |
| **P1.9 — provider registry + TTS** | 3 adapter kind (`openai_compatible`/`http_json`/`command`); `app/platform/tts.py` 4 tầng; **mặc định `deterministic`/pink noise đã bỏ** (thiếu config = lỗi tường minh); cache `data/tts-cache/`; CLI `providers verify --health` + `tts verify` | `app/platform/**`, `app/audio.py`, `app/cli.py`, `config/{providers,tts}.yaml` |
| **P1.10 — scheduler song song** | `ResourcePool`/`ResourceGate` (semaphore theo tài nguyên, `shared_lease_with`, `cooldown_s`, `batch_size` fairness) · `Scheduler` · `Worker` · CLI `nightmare worker` | `app/platform/{scheduler,worker}.py` |
| **P6 — UI** | **đủ 8 route** + SSE `/api/events`; `next build` thành công | `web/**`, `app/main.py` |
| **Repository** | WAL + `busy_timeout`; 6 cột lease `jobs`; bảng `rule_findings`; bảng `control_flags` (kill switch dùng chung giữa các process); `claim_next_job()` / `reclaim_expired_job_leases()` / `upsert_starting_frame()` / `set_kill_switch()` | `app/repository.py` |
| **Quyết định** | **D-01…D-115** trong `docs/product/PRODUCT_DECISIONS.md` (§2.15 = vòng 8, §2.16 = sinh ra khi implement) | `docs/product/` |

**Baseline test: 1106 passed, 0 failed. Coverage 86%.** Không được làm đỏ test nào.

---

## 4. CÒN LẠI — 6 mảng, theo thứ tự nên làm

### M1 — Renderer Mode B ⭐ (quan trọng nhất, chưa có code)

Hiện có **chỉ validator**, chưa có **renderer**:
- `templates/mode_b/CONTRACT.md` — hợp đồng đầy đủ (4 điều kiện bắt buộc, 7 năng lực tuỳ chọn,
  quy tắc compose, định nghĩa lỗi). **Đọc kỹ.**
- `templates/mode_b/example_template.html` — ví dụ hợp lệ tối thiểu
- `app/mode_b_contract.py` — `validate_template(html)`, `assert_valid_template(html)`,
  `extract_layers(html)`, `TemplateContractError` — **dùng lại, không viết lại**
- ❌ **CHƯA CÓ `app/mode_b.py`** — đường `spec → template → HyperFrames → mp4` chưa tồn tại

Cần tạo `app/mode_b.py`:
1. `SceneSpec` — đọc JSON của agent. **Đừng ép schema đầy đủ** (D-73: sẽ giới hạn agent). Chỉ trích
   `scene_number`, `duration_seconds`, `template`, `variables`, `assets`.
2. `build_composition(spec, template_html, *, assets_root) -> str` — điền template của agent:
   thay placeholder `{{...}}` nếu có; nếu không thì override `data-duration`/`data-start`/
   `data-composition-id`/`data-width`/`data-height`; **thêm** `z-index` nếu thiếu, **không** xoá lớp
   `background`/`character`, **không** phá `z-index` đã có.
3. `render_clip(...)` — validate template **trước** (fail sớm, gộp **toàn bộ** vi phạm) → dựng
   composition → gọi
   `hyperframes render -c <comp.html> -o <out.mp4> -f 24 -q delivery --format mp4` → kiểm tra mp4
   thật (`ffprobe` decode được, duration > 0).
4. `motion_capability(template_html)` — Mode B không được thành slideshow/zoom generic ⇒ **≥ 2 lớp
   chuyển động độc lập + camera move**. Không đủ ⇒ **cảnh báo** (`warn`), không phải lỗi cứng.

### M2 — MCP tool surface để Antigravity bàn giao được

MCP hiện chỉ có **6 tool** (`find_story`, `queue_story`, `produce_episode`, `episode_status`,
`rate_episode`, `regenerate_scenes`) — contract `docs/product/AGENT_STUDIO_CONTRACT.md` §5 đòi ~16.

**4 tool chặn Mode B** (thiếu ⇒ Antigravity không nộp được gì):
| Tool | Input chính |
|---|---|
| `save_script` | `episode_id`, `script_md` |
| `save_storyboard` | `episode_id`, `scenes[]` |
| `upsert_starting_frame` | `episode_id`, `scene_number`, `image_bytes` (base64) **hoặc** `image_path`, `prompt`, `model` |
| `upsert_spec` | `episode_id`, `scene_number`, `spec_json`, `template` (optional) |

Kèm 2 tool đọc: `get_episode_context(episode_id)` · `get_character_digest(project_id, character_id?, status?)`.

Ràng buộc:
- `upsert_starting_frame` nhận **bytes base64** (D-61) → kiểm tra magic bytes PNG thật → ghi
  `data/outputs/<ep>/assets/scene-NNN.png` → `upsert_starting_frame()` với `provider='antigravity'`,
  `model='nano-banana-3'`, `submitted_by='agent'`.
- Role là **tuỳ chọn** trong args (tool phải dùng được qua HTTP không có role). Nếu có thì
  `require_role()` phải hợp lệ.
- `upsert_spec` lưu **nguyên** cấu trúc JSON của agent.
- Cần bảng `scene_specs` + `upsert_spec()`/`get_spec()`/`list_specs()` trong `app/repository.py`.
- **Cập nhật `TOOL_NAMES` trong `tests/test_mcp_server.py`** khi thêm tool (contract ổn định, D-55).

### M3 — Nối Mode B vào pipeline

- `app/jobs.py`: thêm stage render Mode B (hiện `_run_video` chỉ làm Mode A).
- `app/production.py`: `resume()` phải tôn trọng `production_mode` của episode.
- **D-32**: không tự đổi mode giữa chừng — mode chọn **một lần** khi mở tập.

### M4 — Bộ ảnh Mode B (nguyên liệu, D-68/D-79/D-80)

Ảnh Mode B **không nhân với số scene**. Cần:
- **12 nhân vật có hồ sơ** (1 protagonist + 1 phản diện chính + 10 nhân vật phụ, có quan hệ với nhau)
- + **bộ nền tái dùng theo Project** (số nền **chưa chốt** — đo sau tập Mode B đầu, D-81)
- Ảnh **RGBA PNG nền trong suốt thật** (Nano Banana 3 `gemini-nano-banana-3`, API `v1beta`,
  `response_format.background` = `transparent`) — **không** cần tách nền thủ công/rembg/chromakey
- Bám D-05: protagonist **cố định**, không AI đổi ngoại hình giữa các tập
- Bảng `characters` đã có (`app/character_memory.py`) nhưng **chưa có ảnh nào**

### M5 — Publish + output 2 format (R-OUT-01…08)

- 16:9 (bản chính, luôn bật) + 9:16 short
- 9:16 có **narration riêng do agent viết** (D-72) — không cắt lại lời 16:9
- thumbnail/title/description/tags · subtitle · YouTube upload + lịch đăng
- `app/youtube_metrics.py` đã có client đọc metrics (chờ credential của PO)

### M6 — Analytics loop (R-ANL-01…06)

- metrics + đối thủ qua Firecrawl + bằng chứng + tự điều chỉnh
- **Chỉ Orchestrator** được đọc metrics và đổi chiến lược (D-88)
- Tiêu chí chọn template Mode B = **retention YouTube thật** (D-74) — đang bị chặn vì thiếu
  credential YouTube

---

## 5. Ba ranh giới bất di bất dịch của agent (D-88)

1. **Chỉ Orchestrator** đọc metrics và đổi chiến lược.
2. **Chỉ QC** quyết pass/fail phần sáng tạo.
3. **Không vai trò nào** tự ý đổi `lore` / `protagonist` / `art_direction`.

**Không vai trò nào giao việc cho vai trò khác trực tiếp** — qua bảng `agent_tasks` (D-91).

**Cấm tuyệt đối:** `agy -p` (D-53) · LLM viết lời trong studio (D-52) · studio có provider ảnh riêng
ngoài Google Flow của Mode A (D-52, D-62) · agent gọi agent (D-91) · **agent đụng DB trực tiếp hoặc đọc
log rác — mọi thứ qua MCP** (D-55).

**Re-render 30% là BASELINE, không phải ngưỡng chặn** (D-66/D-67): vượt → **ghi log + tiếp tục**.

---

## 6. Bẫy đã biết — đừng mất thời gian phát hiện lại

### Vận hành
- **`python` trên PATH là Microsoft Store alias — hỏng.** Interpreter thật:
  `C:\Users\minhd\AppData\Local\Python\pythoncore-3.14-64\python.exe` (Python 3.14.7).
- **flowkit KHÔNG tự nạp `.env`** (`agent/config.py:36` đọc thẳng `os.environ`). File `.env` của
  flowkit **có BOM** ⇒ `source ./.env` fail. Phải set biến **trực tiếp**:
  ```bash
  cd F:/truyen_ma/flowkit
  FLOW_PROJECT_ID="<uuid của account active>" FLOW_GENERATION_MAX_CONCURRENT=1 \
    "C:/Users/minhd/AppData/Local/Python/pythoncore-3.14-64/python.exe" -m agent.main
  ```
  Thiếu biến ⇒ `flow_project_id: null` ⇒ mọi request fail `NO_FLOW_PROJECT`.
- **Extension phải kết nối**: `extension_connected: false` ⇒ không render được. Dùng script của studio
  (nó launch Chromium đúng profile + mở đúng project + xoá hold):
  ```powershell
  .\scripts\switch-account.ps1 -List
  .\scripts\switch-account.ps1 -Account 7
  ```
  Làm nó **trước** khi start flowkit.
- **VoiceStudio cần accept license OmniVoice** (HTTP 403 `model_licence_required` nếu chưa):
  ```bash
  curl "http://127.0.0.1:3900/models/licenses/acceptance/k2-fsa%2FOmniVoice"   # lấy fingerprint
  curl -X POST "http://127.0.0.1:3900/models/licenses/accept" -H "Content-Type: application/json" \
    -d '{"repo_id":"k2-fsa/OmniVoice","fingerprint":"<fingerprint>","accepted":true}'
  ```
- **MCP của VoiceStudio** (`http://127.0.0.1:3900/mcp/`, header `X-OmniVoice-Client-Id`): phải
  `initialize` trước để lấy `mcp-session-id`, rồi gửi `notifications/initialized` — thiếu bước 2 thì
  mọi tool call trả *"Missing session ID"*.
- **`app/repository.py` là hardlink** (2 link) ⇒ công cụ edit in-place báo "hard-linked, không sửa
  được". Cách sửa: ghi ra file tạm rồi copy nội dung qua `open(path,'r+b')` + `f.truncate()`.
  **KHÔNG dùng `os.replace`** (Windows trả WinError 5).

### Kỹ thuật
- **GPU 1050 Ti 4GB**: >~26 từ/scene ⇒ request vượt 300s ⇒ timeout, job tích tụ. Script đã set
  timeout 600s + cooldown 5s. **Không chạy game song song.** Timeout thì restart VoiceStudio để xoá
  hàng đợi, đừng retry liên tục.
- **Windows + FFmpeg concat**: phải dùng đường dẫn **absolute POSIX** (`path.resolve().as_posix()`)
  trong file concat, không thì resolve sai và ghép hỏng.
- **`atempo` chỉ nhận 0.5–2.0**: giữ speed trong `[1.0, 1.35]`.
- **Throttle Google Flow**: `PUBLIC_ERROR_UNUSUAL_ACTIVITY_TOO_MUCH_TRAFFIC` (RPC code 8) là
  **giới hạn tốc độ/anti-abuse THEO ACCOUNT**, KHÔNG phải hết quota ngày. Đổi account là cách thoát.
  **Nguyên nhân gốc: `NIGHTMARE_VIDEO_CONCURRENCY=3` — giữ 1.**
- **`str` subclass với buffer rỗng để lazy-load config HỎNG serialize**: `json.dumps` đọc buffer thô,
  không gọi `__str__` ⇒ field lưu vào DB thành **chuỗi rỗng**. Dùng module `__getattr__` (PEP 562)
  + helper nội bộ (vì `__getattr__` không áp dụng cho global lookup trong function body). → D-111
- **`ffmpeg astats`** ghi tiền tố `[Parsed_astats_0 @ 0x...]` và báo silence là `-inf` (không phải
  float) — bộ chặn silence cũ **chạy nhưng không bắt được gì**. → D-113
- **Không bao giờ fallback sang pink noise/silence** — `.env` giữ `NIGHTMARE_AUDIO_MODE=voice_studio`.
  Đây là lỗi nghiêm trọng nhất của dự án.

### Git
- **Không commit lên `main`** — tạo branch, mở PR (`GIT_WORKFLOW.md`).
- Worktree dùng chung với session khác ⇒ `.git/index` hay bị khoá. Workaround:
  `printf 'ref: refs/heads/<branch>\n' > .git/HEAD` hoặc `GIT_INDEX_FILE=.git/tmpidx` cho commit.
- **Không xoá** file, untracked work, DB record, Git history.

---

## 7. Cách làm việc bắt buộc

1. **TDD** theo `CODING_STANDARDS.md` §1 — RED → GREEN → REFACTOR, coverage ≥ 80%, bằng chứng lưu
   `docs/testing/`. **Không sửa test để làm xanh.**
2. **Baseline: 1106 passed.** Không làm đỏ test nào; nếu đỏ thì đó là do bạn ⇒ phải sửa.
3. **Không chạy git** trong sub-agent (agent chính lo commit/branch).
4. **1 sub-agent = 1 work stream = 1 tập file disjoint.** Không có 2 agent cùng ghi một file.
5. **Không thêm dependency** — stdlib trước, rồi dependency đã cài.
6. Mọi khẳng định về trạng thái repo phải có **đường dẫn + số dòng** hoặc output lệnh thật.
   Phân biệt rõ: **Verified fact** (đọc từ code/log) · **Product decision** (có D-xx) · **Inference**
   (suy luận, đánh dấu rõ) · **Open question**.
7. Khi tài liệu mâu thuẫn thực tế repo → **dừng lại và báo**, không tự quyết.
8. Quyết định mới ⇒ ghi vào `docs/product/PRODUCT_DECISIONS.md` với ID tiếp theo (**D-116 trở đi**).

---

## 8. Prompt vai trò (đã có sẵn trong repo)

`docs/product/agents/` — **5 file prompt riêng** (D-92):
`narrator.md` · `director.md` · `artist.md` · `qc.md` · `publisher.md`

Đọc `docs/product/AGENT_RUNBOOK.md` (Orchestrator + nguyên tắc chung + chuỗi 6 vai trò) và
`docs/product/agents/artist.md` — **Artist là vai trò viết template Mode B + sinh bộ ảnh**.

---

## 9. Báo cáo khi xong

Mỗi work stream trả về:
1. **Public API** — danh sách tên hàm + chữ ký chính xác.
2. **File đã tạo/sửa** + số dòng thêm/bớt.
3. **Test** — số test mới, coverage của file đó, output full-suite.
4. **Phần chưa làm** + lý do + điều kiện để làm tiếp.
5. **Quyết định cần PO chốt** (nếu có) → `PRODUCT_DECISIONS.md` (D-116 trở đi).

---

# ═══════════════════════════════════════════════════════════════════════
# PROMPT BẮT ĐẦU — copy nguyên khối dưới đây
# ═══════════════════════════════════════════════════════════════════════

Bạn là **agent kỹ thuật chính** của dự án **Nightmare Studio**, làm việc tại
`F:\truyen_ma\nightmare_studio`.

## Nhiệm vụ

Làm nốt **Mode B** và **đường bàn giao cho Antigravity**. Đặc tả đầy đủ nằm trong repo — bạn
**phải đọc trước khi code**.

## Bước 0 — Đọc (bắt buộc, theo thứ tự)

1. `docs/product/HANDOFF_PROMPT.md` — trạng thái repo + bẫy
2. `docs/product/README.md` — index đặc tả
3. `docs/product/PRODUCT_DECISIONS.md` — **D-01…D-115**. Nguồn sự thật số 1. Đọc hết.
4. `docs/product/AGENT_STUDIO_CONTRACT.md` — **hợp đồng MCP 2 chiều** (chữ ký tool chính xác)
5. `docs/product/TWO_MODE_ARCHITECTURE.md` §4 — **Mode B** (spec format, template, motion)
6. `templates/mode_b/CONTRACT.md` — **hợp đồng template Mode B** (4 điều kiện bắt buộc, 7 năng lực
   tuỳ chọn, quy tắc compose, định nghĩa lỗi)
7. `docs/product/agents/artist.md` — vai trò viết template + sinh bộ ảnh
8. `docs/product/PLATFORM_ARCHITECTURE.md` §4 + `docs/product/TTS_PROVIDER_SPEC.md` — kiến trúc
   provider đã có (để viết code mới theo đúng kiểu)
9. `AGENTS.md` + `CODING_STANDARDS.md` — quy tắc repo
10. Code: `app/mode_b_contract.py` (validator có sẵn) · `app/mcp_server.py` (tool surface) ·
    `app/repository.py` (SQLite + mixin) · `app/jobs.py` (job hiện có) · `app/production.py` ·
    `app/platform/{config_loader,rules,registry,tts,scheduler,worker}.py` (pattern để theo)

## Bước 1 — Báo cáo hiện trạng (ngắn, ≤ 15 dòng)

- Đọc được gì, khớp với `HANDOFF_PROMPT.md` ở đâu, lệch ở đâu.
- Xác minh bằng **đọc code** (không đoán): Mode B hiện có renderer chưa? MCP có bao nhiêu tool?
  Bảng `scene_specs` tồn tại chưa?
- Work stream nào làm trước, tách file disjoint thế nào.
- 1–3 câu hỏi **thật sự còn mở** (nếu không thì nói "không có").

**Không hỏi lại** bất kỳ OQ nào đã đóng (xem `docs/product/README.md` §"Câu hỏi đã đóng").

## Bước 2 — Lập kế hoạch, rồi mở sub-agent

- Chia work stream thành **phần disjoint về file** — 2 agent không được ghi cùng một file.
- Mỗi sub-agent nhận đủ: mục tiêu, file được sở hữu, file **không được đụng**, chữ ký API cụ thể,
  yêu cầu TDD (RED→GREEN→REFACTOR, coverage ≥ 80%), interpreter thật, baseline test, **không chạy
  git**, **không thêm dependency**.
- Agent chính giữ: `app/repository.py`, `app/mcp_server.py`, `app/jobs.py`, `app/production.py` và việc
  tích hợp.

## Bước 3 — Implement theo thứ tự

`M1 (renderer Mode B) → M2 (MCP tool surface) → M3 (nối vào pipeline) → M4 (bộ ảnh) → M5/M6`

Mỗi bước: test đỏ → code → test xanh → refactor → full suite xanh (trừ lỗi baseline đã biết nếu có)
→ commit trên branch riêng (không lên `main`).

## Bước 4 — Bàn giao

Cập nhật `docs/product/PRODUCT_DECISIONS.md` nếu có quyết định mới (ID từ **D-116**).
Cập nhật `docs/product/ACCEPTANCE_CRITERIA.md` nếu API lệch spec. Trả báo cáo theo §9.

## Ràng buộc

- **Ưu tiên sự thật**: PO decision (D-xx) > verified source behavior > audit report > tài liệu cũ.
  Đề xuất của agent **không bao giờ** là requirement đã duyệt.
- **Bất di bất dịch**: không fallback pink noise/silence · không commit `.env`/`data/`/`*.db`/outputs ·
  không lên `main` · giữ preset giọng `mrkane`/`omnivoice`/`num_step=32`/`guidance_scale=2.0`/
  `language=en`/`speed=0.88` · 1 Google account tại một lúc · QC cơ học ngưỡng 8.0 · clip ≤ 10s ·
  `agy -p` bị cấm · LLM viết lời trong studio bị cấm · agent không đụng DB trực tiếp ·
  agent không gọi agent · re-render 30% chỉ ghi log không chặn · chỉ Orchestrator đổi chiến lược ·
  chỉ QC quyết pass/fail · **không tự đổi mode giữa chừng** (D-32).
- **Bằng chứng**: mọi khẳng định về trạng thái repo phải có đường dẫn + số dòng, hoặc output lệnh
  thật. Không suy đoán.
- **Bảo toàn công việc người**: không xoá file, untracked work, DB record, Git history.
- Dùng MCP `codebase-memory` để tra cấu trúc code thay vì grep rác.

Bắt đầu Bước 0 ngay.
