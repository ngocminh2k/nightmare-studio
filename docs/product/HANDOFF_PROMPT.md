# PROMPT CHUYỂN GIAO — Nightmare Studio → Agent khác

> ⚠️ **BẢN NÀY ĐÃ CŨ.** Vòng 8 đã **implement xong** (1106 test xanh, coverage 86%) — trạng thái
> repo ở đây không còn khớp thực tế.
>
> **→ Dùng [`HANDOFF_PROMPT_V2.md`](HANDOFF_PROMPT_V2.md)** (2026-12-14): trạng thái mới + 6 mảng
> còn lại (Mode B renderer · MCP tool surface · nối Mode B vào pipeline · bộ ảnh Mode B · publish ·
> analytics) + prompt bắt đầu để copy.

> **Cách dùng:** copy nguyên khối "PROMPT BẮT ĐẦU" ở cuối file này vào phiên chat của
> phần mềm agent mới (Antigravity / Claude Code / Codex / Cursor…). Agent đó sẽ tự đọc
> toàn bộ tài liệu trong repo, tự phân công sub-agent, và tiếp tục build.
>
> **File này tự nó không đủ context.** Nó là *bản tóm tắt + chỉ dẫn đọc*. Agent mới
> **bắt buộc** đọc 4 nhóm file được liệt kê ở mục 3 trước khi viết dòng code nào.

---

## 1. Dự án là gì

**Nightmare Studio** — pipeline sản xuất tập video kinh dị dạng truyện ngắn
(narration + ảnh AI + video AI + voiceover tiếng Anh) cho kênh YouTube.

- Repo chính: `F:\truyen_ma\nightmare_studio`
- Repo phụ (song song, **không sửa**): `F:\truyen_ma\flowkit` — bridge Google Flow
- Stack: Python 3.12+ (FastAPI/CLI) · Next.js 16 / React 19 web dashboard ·
  SQLite (`data/studio.db`) · **OmniVoice** (TTS, CUDA local) · **flowkit** (điều khiển
  Google Flow qua Chrome CDP) · **HyperFrames CLI v0.10.41** (render Mode B)
- Mỗi "tập" = 1 episode trong `data/studio.db`, **155 scene**, master ~18 phút

**Sản phẩm cuối là gì:** phần mềm tự động chạy, AI agent điều khiển, người chỉ xem
và góp ý qua phân tích của agent. Không có "người duyệt nội dung" trong loop.

---

## 2. Trạng thái hiện tại (tính tới 2026-12-14)

### 2.1 Đã xong

| Hạng mục | File | Trạng thái |
|---|---|---|
| Product spec đầy đủ | `docs/product/*.md` (15 file, ~4200 dòng) | ✅ **107 quyết định đã chốt (D-01…D-107)**, **0 câu hỏi chặn** |
| **Kiến trúc nền tảng v2** | `docs/product/PLATFORM_ARCHITECTURE.md` + `TTS_PROVIDER_SPEC.md` | ✅ **ĐÃ CHỐT 2026-12-14 (D-96…D-107)** — rules-as-data (bỏ gate từ khoá trong code) · provider registry cắm được · song song theo tài nguyên · TTS cắm endpoint bất kỳ · UI đủ 8 route |
| 6 vai trò agent | `docs/product/agents/{narrator,director,artist,qc,publisher}.md` + `AGENT_RUNBOOK.md` | ✅ prompt riêng từng vai trò (D-92) |
| Hợp đồng agent ↔ studio | `docs/product/AGENT_STUDIO_CONTRACT.md` | ✅ MCP tool surface 2 chiều |
| Rubric QC | `docs/product/agents/qc.md` §4 + `app/qc_rubric.py` | ✅ **PO đã duyệt 2026-12-14** |
| Trí nhớ nhân vật | `app/character_memory.py` | ✅ mixin đã wire vào `StudioRepository` |
| Task queue 6 vai trò | `app/agent_roles.py` | ✅ mixin đã wire vào `StudioRepository` |
| YouTube metrics client | `app/youtube_metrics.py` | ✅ stdlib, chờ credential của PO |
| Contract template Mode B | `app/mode_b_contract.py` + `templates/mode_b/` | ✅ validator + ví dụ |

### 2.2 Chưa xong — đây là việc agent mới phải làm

| Việc | Requirement | Vì sao chưa làm |
|---|---|---|
| **P0 — Gỡ chặn pipeline** | R-PIPE-02, R-SF-01…03 | `app/jobs.py:827-835` chặn video nếu chưa approve **mọi** starting frame, nhưng `generate_starting_frame()` (`app/media.py:261`) **không có caller nào** và bảng `starting_frames` có **0 row** ⇒ `are_all_starting_frames_approved()` luôn `False` ⇒ `resume()` dừng ở `audio_ready`, **không bao giờ chạy job video** |
| **P1.5 — Mở rộng MCP tool surface** | R-PIPE-10…13, R-SF-06, R-AGT-08 | `app/mcp_server.py` hiện chỉ có **6 tool** (`find_story`, `queue_story`, `produce_episode`, `episode_status`, `rate_episode`, `regenerate_scenes`). Hợp đồng đòi ~16 tool — xem §5 |
| **P2 — Mode B render thật** | R-MODB-01…13 | Đã có validator, chưa có `spec → template.html → HyperFrames → mp4` |
| **P1 — `config/strategy.yaml`** | R-AGT-05 | Thư mục `config/` **chưa tồn tại** |
| **P3 — Audio 3 lớp** | R-AUD-01…06 | Voice profile · music library · SFX · mix |
| **P4 — Output & publish** | R-OUT-01…08 | 16:9 + 9:16 · thumbnail/title/desc · subtitle · YouTube upload + lịch |
| **P5 — Analytics loop** | R-ANL-01…06 | Metrics đã có client; còn đối thủ qua Firecrawl, bằng chứng, tự điều chỉnh |
| **P6 — UI rewrite** | R-UI-01…10 | 8 route · Monitor · Review · Bible · Library · Schedule · Analytics · Settings |
| **P1.6 — Lớp config + rules engine** (D-96…D-100) | R-AGT-05 | `config/` **chưa tồn tại**. 6 danh sách từ/ngưỡng đang nằm trong code: `app/validation.py:59,63-64,77-109` · `app/nanobanana_prompt_rules.py:143` · `app/systemone.py:41` · `app/quality_gate.py:23`. Phải chuyển thành `config/rules/*.yaml` + `config/prompt/*.yaml` **trước** khi bỏ code cũ |
| **P1.9 — Provider registry** (D-101…D-104) | R-AGT-06, R-AUD-01 | `configured_audio_provider()` (`app/audio.py:375-379`) chọn bằng `if/elif`; nhánh cuối là `DeterministicAudioProvider` = **pink noise** (`:300`) và `audio_mode` **mặc định** `"deterministic"` (`:52`) ⇒ thiếu 1 dòng `.env` là cả tập ra nhiễu. Nay: `config/providers.yaml` + 3 adapter kind, bỏ mặc định |
| **P1.10 — Hàng đợi song song** (D-105) | R-OPS-02, R-PIPE-04 | Bảng `jobs` (`app/repository.py:75-86`) **thiếu** `claimed_by`/`lease_until`/`attempts`/`resource`; khoá là lock trong process (`app/main.py:27`); SQLite **không WAL** (`app/repository.py:30`); `NIGHTMARE_VIDEO_CONCURRENCY` mặc định `"2"` (`app/jobs.py:839`) |

> **Thứ tự bắt buộc:** P0 → **P1.6 → P1.9 → P1.10** → P1.5 → P2.1. Lý do: P0 là điều kiện tiên quyết
> (không có P0 thì không có "một lệnh ra video"); P1.6 phải trước P1.9 (luật là dữ liệu thì provider
> mới sạch); P1.9 trước P1.10 (audio chưa ổn mà xếp hàng thì nhân lỗi timeout GPU lên N tập);
> P1.5 phải trước P2 (không nối được agent qua MCP thì Mode B chỉ là lý thuyết).

---

## 3. BẮT BUỘC đọc trước khi code

### 3.1 Nguồn sự thật (đọc theo thứ tự này)

```
docs/product/README.md                    ← index + trạng thái + 2 việc PO còn phải làm
docs/product/PRODUCT_DECISIONS.md         ← 107 quyết định D-01…D-107. ĐỌC ĐẦU TIÊN.
docs/product/PRODUCT_BRIEF.md             ← sản phẩm là gì, ai dùng, ranh giới
docs/product/PRODUCT_REQUIREMENTS.md      ← R-xxx có ID, ưu tiên, traceability
docs/product/ACCEPTANCE_CRITERIA.md       ← AC-xxx kiểm chứng được
docs/product/DOMAIN_MODEL.md              ← entity, field, quan hệ, state machine, migration
docs/product/PRODUCTION_WORKFLOW.md       ← 13 bước pipeline, xử lý lỗi
docs/product/TWO_MODE_ARCHITECTURE.md    ← Mode A vs Mode B, template Mode B
docs/product/PLATFORM_ARCHITECTURE.md    ← D-96…D-107: rules-as-data, provider registry, song song, stack, UI
docs/product/TTS_PROVIDER_SPEC.md        ← D-103/D-104: TTS cắm endpoint bất kỳ, 3 adapter kind, DSP
docs/product/ANALYTICS_LEARNING_LOOP.md   ← metrics, đối thủ, ngưỡng bằng chứng
docs/product/AGENT_STUDIO_CONTRACT.md     ← hợp đồng MCP 2 chiều, 6 vai trò
docs/product/AGENT_RUNBOOK.md             ← runbook Orchestrator + chung
docs/product/agents/{narrator,director,artist,qc,publisher}.md  ← prompt 5 vai trò
docs/product/UI_UX_SPEC.md
docs/product/USER_JOURNEYS.md
```

### 3.2 Code bắt buộc đọc

```
AGENTS.md                    ← services, quy tắc bất di bất dịch, bẫy đã biết
CLAUDE.md                    ← trỏ tới AGENTS.md
CODING_STANDARDS.md          ← TDD bắt buộc, coverage ≥ 80%, style, kiến trúc
GIT_WORKFLOW.md
app/repository.py            ← lớp SQLite DUY NHẤT (đã wire 2 mixin)
app/mcp_server.py            ← tool surface (cần mở rộng)
app/domain.py                ← EpisodeStatus + state machine
app/quality_gate.py          ← QC cơ học (8.0/10)
app/providers.py             ← ProviderSettings, env var convention
app/media.py, app/jobs.py, app/production.py, app/cli.py
templates/mode_b/CONTRACT.md ← hợp đồng template (đọc để viết validator tiếp)
```

### 3.3 Bối cảnh bắt buộc (không nằm trong file nào)

- **PO là người duy nhất định nghĩa yêu cầu.** Agent tự đọc code để hiểu hiện trạng,
  nhưng **không tự thêm tính năng ngoài R-xxx đã chốt**.
- **Quy tắc bất di bất dịch** (`AGENTS.md` §4):
  1. **Không bao giờ fallback sang pink noise / silence** — `.env` giữ
     `NIGHTMARE_AUDIO_MODE=voice_studio`. Đây là lỗi nghiêm trọng nhất của dự án.
  2. Không commit `.env`, `data/`, `*.db`, `outputs/`, media render.
  3. **Không commit trực tiếp lên `main`** — tạo branch, mở PR.
  4. Giữ nguyên preset giọng khi sửa: `mrkane` / `omnivoice` / `num_step=32` /
     `guidance_scale=2.0` / `language=en` / `speed=0.88` + warm DSP chain.
  5. **Không chạy song song 2 Google account** — 1 flowkit, đổi account tuần tự.
  6. Quality gate heuristic (blind, không LLM) ngưỡng pass **8.0/10**.
  7. **Mỗi clip video tối đa 10s** — không nâng lên 15s dù UI có sẵn lựa chọn.
- **Ba ranh giới bất di bất dịch của agent** (D-88):
  - Chỉ **Orchestrator** đọc metrics và đổi chiến lược.
  - Chỉ **QC** quyết pass/fail phần sáng tạo.
  - **Không vai trò nào** tự ý đổi `lore` / `protagonist` / `art_direction`.
  - **Không vai trò nào** giao việc cho vai trò khác trực tiếp — qua `agent_tasks`.
- **Cấm tuyệt đối:** `agy -p` (D-53) · LLM viết lời trong studio (D-52) ·
  studio có provider ảnh riêng ngoài Google Flow của Mode A (D-52, D-62) ·
  agent gọi agent (D-91) · **agent đụng DB trực tiếp hoặc đọc log rác — mọi thứ qua MCP** (D-55).
- **Re-render 30% là BASELINE, không phải ngưỡng chặn** (D-66/D-67):
  vượt → **ghi log + tiếp tục**, để thu thập dữ liệu lỗi.
- **Mode B ảnh tách theo mode** (D-62): Mode A → Google Flow (Nano Banana `BELUGA`,
  studio tự gọi) · Mode B → agent sinh (Nano Banana 3, RGBA nền trong suốt thật) →
  nộp MCP bằng **bytes** → studio lưu.
- **Bộ ảnh Mode B** (D-80/D-81): **12 nhân vật có hồ sơ** = 1 protagonist +
  1 phản diện chính + 10 nhân vật phụ, có quan hệ với nhau. Bộ nền tái dùng theo
  Project. Số nền để ngỏ, đo sau tập đầu.
- **Trí nhớ nhân vật 2 tầng** (D-82…D-86): `canon_entries` (append-only, audit) +
  `character_digest_entries` (trạng thái hiện tại, `current`/`superseded`). Mỗi mục
  digest ghi **gặp gì / vì sao gặp / kết quả ra sao / ở đâu** — để agent viết tập sau
  đọc lại đúng chỗ đó, không thể "quên".

### 3.4 Bẫy đã biết (`AGENTS.md` §6 — đừng phát hiện lại)

- **GPU 1050 Ti 4GB**: >~26 từ/scene → request vượt 300s → client timeout, job tích
  tụ. Script đã set timeout 600s + cooldown 5s. **Không chạy game (kenshi…) song song.**
  Nếu timeout → restart VoiceStudio để xoá hàng đợi, đừng retry liên tục.
- **Windows + FFmpeg concat**: phải dùng đường dẫn **absolute POSIX**
  (`path.resolve().as_posix()`) trong file concat, nếu không sẽ ghép hỏng.
- **`atempo` chỉ nhận 0.5–2.0** — giữ speed trong `[1.0, 1.35]`, cần giãn scene thì
  chia nhỏ lời  ở bước `resegment`.
- **Throttle Google Flow**: `PUBLIC_ERROR_UNUSUAL_ACTIVITY_TOO_MUCH_TRAFFIC` (RPC code 8)
  là **giới hạn tốc độ/anti-abuse**, KHÔNG phải hết quota ngày. Block **theo từng Google
  account** → **đổi account là cách thoát** (`scripts/switch-account.ps1` restart
  Chromium + `clear-hijack` xoá hold rồi session mới submit được). Lỗi lần trước là
  **xoay liên tục không khoảng nghỉ** (92 lần đổi account/giờ mà 0 clip render).
  Nay `rotate_to_next_account()` bỏ qua account bị chặn trong
  `NIGHTMARE_FLOWKIT_ACCOUNT_BLOCK_SECONDS` (mặc định 1800s). Nguyên nhân gốc:
  `NIGHTMARE_VIDEO_CONCURRENCY=3` — **giữ 1**.
- **Reddit discovery hết story**: `data/studio.db` đã biết hết top tháng → dùng
  `queue <url>` với URL cụ thể.
- **`python` trên PATH là Microsoft Store alias — hỏng.** Interpreter thật:
  `C:\Users\minhd\AppData\Local\Python\pythoncore-3.14-64\python.exe` (Python 3.14.7).
  Dùng đường dẫn này cho mọi lệnh `pytest`/`python`.
- **`app/repository.py` là hardlink** với `.tmp.driveupload/277` ⇒ công cụ edit
  in-place sẽ báo "hard-linked, không sửa được". Cách sửa: ghi ra file tạm rồi
  copy nội dung qua `open(path,'r+b')` + `f.truncate()` (KHÔNG dùng `os.replace`,
  Windows trả `WinError 5`).

---

## 4. Kiến trúc đã wire (không phải lại)

### 4.1 `app/repository.py` — lớp SQLite duy nhất

```python
from .agent_roles import AgentTaskMixin
from .character_memory import CharacterMemoryMixin

class StudioRepository(AgentTaskMixin, CharacterMemoryMixin):
    def _migrate(self) -> None:
        with self._connection() as conn:
            conn.executescript("""... 9 bảng gốc ...""")
            self.migrate_character_tables(conn)   # characters, canon_entries, character_digest_entries
            self.migrate_agent_tables(conn)       # agent_tasks, agent_decisions, quality_reports,
                                                 # project_strategy, video_metrics
```

Pattern mixin (đã dùng 2 lần, agent mới nên theo):

```python
class SomeMixin:
    @contextmanager
    def _connection(self) -> Iterator[sqlite3.Connection]:
        raise NotImplementedError("requires a repository that provides _connection()")
        yield

    def migrate_some_tables(self, conn: sqlite3.Connection) -> None:
        conn.executescript("""CREATE TABLE IF NOT EXISTS ...""")
```

Mixin **không** được import ngược lại `app.repository` (tránh circular import) —
dùng `utc_now()` local trong mỗi module.

### 4.2 API quan trọng đã có (dùng lại, đừng viết lại)

**`app/character_memory.py`** — `CharacterMemoryMixin`
`create_character(project_id, name, ...)` · `list_characters(project_id)` ·
`get_character(id)` · `update_character(id, **changes)` ·
`character_roster_summary(project_id)` · `save_canon_entries(episode_id, entries)` ·
`list_canon_entries(episode_id=…, character_id=…)` ·
`save_character_digest(episode_id, entries)` *(chỉ khi episode `status='published'`)* ·
`get_character_digest(project_id, character_id=None, status="current")` ·
`get_digest_entry_history(character_id, episode_id=None, scene_numbers=None)`

**`app/agent_roles.py`** — `AgentRole` enum (orchestrator/narrator/director/artist/qc/publisher),
`ROLE_ORDER`, `validate_role()`, `require_role(actual, allowed)`, `next_role()` +
`AgentTaskMixin`: `create_task(role, kind, payload, episode_id=, project_id=, parent_task_id=)` ·
`list_pending_tasks(role=None, limit=50)` · `get_task(id)` · `claim_task(task_id, role)` ·
`submit_task(task_id, role, result, status=)` · `save_decision(...)` · `list_decisions(...)` ·
`save_qc_verdict(episode_id, verdict, role="qc")` · `get_qc_verdict(episode_id)` ·
`get_strategy(project_id)` · `update_strategy(project_id, strategy, rationale, evidence_json, role="orchestrator")` ·
`record_video_metrics(episode_id, metrics)` · `list_video_metrics(episode_id=None)`

**`app/qc_rubric.py`** — rubric máy đọc (PO đã duyệt)
`RubricAxis` (hook/consistency/visual/pacing/retention) · `Verdict` (pass/fail) ·
`PASS_THRESHOLD = 8.0` · `AXES` · `AXIS_KEYS` · `EVIDENCE_THRESHOLD` ·
`overall_score(scores)` · `validate_verdict(payload) -> list[str]` ·
`assert_valid_verdict(payload)` · `route_for_dimension(dimension)` ·
`missing_evidence_requirements(scores, evidence)` · `FailingScene` · `RubricVerdict`

Quy tắc rubric: pass = trung bình 5 trục ≥ 8.0 · điểm 0–10, bội số 0.5 ·
**Evidence Rule**: trục < 8 phải có bằng chứng cụ thể · verdict `fail` phải có ít
nhất 1 scene trượt · `route_to` chỉ được `narrator`/`director`/`artist`
(**không bao giờ** `orchestrator`).

**`app/mode_b_contract.py`** — validator template Mode B
`REQUIRED_LAYERS = ("background", "character")` · `REQUIRED_FIELDS` (4 điều kiện bắt
buộc) · `OPTIONAL_FIELDS` (7: foreground/camera/transition/motion/fx/audio/variables) ·
`validate_template(html) -> list[str]` · `assert_valid_template(html)` ·
`extract_layers(html)` · `TemplateContractError`

Quy tắc HyperFrames (đã verify bằng chạy thật, D-93/D-94):
- Composition = **HTML file** với `data-composition-id` (**bắt buộc**), `data-width`,
  `data-height`, `data-start`, `data-duration`.
- Media: `data-media-start`, `data-volume`, `data-fade-in`, `data-fade-out`, `data-has-audio`.
- Lồng nhau: `data-composition-src` · biến: `data-composition-variables` (JSON **array**)
  + `data-variable-values` (JSON **object**).
- **`data-track-index` chỉ để hiển thị — runtime KHÔNG đọc. Thứ tự vẽ = CSS `z-index`.**
- Element có thời lượng: `class="clip"`.
- CLI: `hyperframes render -c <composition.html> -o <out.mp4> -f <fps> -q <quality> --format mp4 --strict`
- `hyperframes doctor` pass: Node v24.20.0 / FFmpeg 9.0.1 / Chrome headless-shell 158 / Docker 29.8.1.

**`app/youtube_metrics.py`** — client đọc metrics (stdlib, chờ credential)
`YouTubeSettings.from_environment()` · `YouTubeMetricsClient(settings, opener=…)` ·
`is_configured()` · `fetch_video_metrics(video_ids)` · `fetch_channel_metrics(channel_id=None)` ·
`fetch_playlist_videos(playlist_id)` · `fetch_video_list(published_after=, max_results=)` ·
`configured_youtube_metrics_client() -> YouTubeMetricsClient | None`

Env var: `NIGHTMARE_YOUTUBE_CLIENT_ID` · `_CLIENT_SECRET` · `_REFRESH_TOKEN` ·
`_ACCESS_TOKEN` · `_CHANNEL_ID` · `_TOKEN_FILE` (optional `_TOKEN_URI`, `_API_BASE`).
Scope: `youtube.readonly`. Module **không** gọi endpoint write.
Chưa làm: YouTube **Analytics API** (`impressions`, `ctr`, `retention_curve`) — API khác,
cần linked-channel account. Chưa làm: pagination `pageToken` (mỗi fetch trang đầu, max 50).

---

## 5. Việc phải làm — hợp đồng MCP

### 5.1 MCP server

- File: `app/mcp_server.py` · cổng **8200** · chạy headless
- Config MCP đã có: `.claude/mcp.json`
  ```json
  {"mcpServers":{"nightmare-studio":{"command":"python","args":["-m","uvicorn","app.mcp_server:app","--host","127.0.0.1","--port","8200"],"cwd":"F:\\truyen_ma\\nightmare_studio","env":{}}}}
  ```
  ⚠️ `command` là `python` — trên máy này `python` là alias hỏng. Phải đổi sang
  `C:\\Users\\minhd\\AppData\\Local\\Python\\pythoncore-3.14-64\\python.exe` (hoặc
  `py -3.14`). Sửa file này là việc của agent mới.
- Dispatch: `_dispatch(name, args)` → `loop.run_in_executor(None, fn, ...)`
- Test: `tests/test_mcp_server.py` có `TOOL_NAMES` (set 6 tên) — **phải cập nhật** khi
  thêm tool. Thêm tool = version bump (contract ổn định, D-55).

### 5.2 Tool studio → agent (đọc trạng thái)

| Tool | Signature gợi ý | Vai trò |
|---|---|---|
| `list_pending_tasks` | `role?: str, limit?: int` | lọc theo vai trò (D-89) |
| `get_episode_context` | `episode_id` | script, storyboard, canon, bible, metrics |
| `get_character_digest` | `project_id, character_id?, status?` | **Narrator đọc khi viết** — đây là trí nhớ, không phải canon |
| `get_digest_entry_history` | `character_id, episode_id?, scene_numbers?` | tra mục `superseded` |
| `get_project_bible` | `project_id` | lore, protagonist, characters, art direction, voice profile |
| `get_strategy` | `project_id` | **chỉ Orchestrator** |
| `update_strategy` | `project_id, strategy, rationale, evidence` | **chỉ Orchestrator** |
| `get_metrics` | `episode_id?, project_id?` | **chỉ Orchestrator** — gọi `configured_youtube_metrics_client()`, `None` ⇒ báo "YouTube chưa cấu hình" (không crash) |
| `submit_qc_verdict` | `episode_id, verdict` | **chỉ QC** — validate bằng `assert_valid_verdict()` trước khi lưu |
| `claim_task` | `task_id, role` | vai trò nhận việc |
| `submit_task` | `task_id, role, result, status?` | vai trò trả kết quả |

### 5.3 Tool agent → studio (nộp sản phẩm)

| Tool | Input chính |
|---|---|
| `create_episode` | `project_id, title, source_url, content_angle` |
| `save_script` | `episode_id, script_md` |
| `save_storyboard` | `episode_id, scenes[]` — `scene_number, narration, shot_type, beat, mood, target_duration, image_prompt, motion_prompt` |
| `upsert_starting_frame` | `episode_id, scene_number, image_bytes` (base64), `prompt, model` |
| `upsert_spec` | `episode_id, scene_number, spec_json` (Mode B) |
| `submit_package_metadata` | `episode_id, title, description, tags, thumbnail_bytes` |
| `request_render` | `episode_id, scene_numbers[]` |
| `schedule_publish` | `episode_id, planned_for` |
| `save_canon_entries` | `episode_id, entries[]` |
| `save_character_digest` | `episode_id, entries[]` — 4 trường `event`/`cause`/`outcome`/`where` + `status` |
| `log_decision` | `decision_type, rationale, evidence_json, evidence_strength` |

### 5.4 Ràng buộc bắt buộc khi implement

- `save_character_digest` → `require_role(role, {"narrator"})`; chỉ chạy khi episode
  `status='published'` (mixin đã enforce).
- `update_strategy` → `require_role(role, {"orchestrator"})`.
- `save_qc_verdict` → `require_role(role, {"qc"})` **+** `assert_valid_verdict()`.
- `claim_task`/`submit_task` → vai trò phải khớp `task.role`; `submit_task` chỉ
  được gọi sau `claim_task`.
- `create_task(parent_task_id=…)` → vai trò mới phải đúng bước kế tiếp trong chuỗi
  `orchestrator → narrator → director → artist → qc → publisher`, hoặc là
  `narrator`/`director`/`artist` khi QC fail (mixin đã enforce).
- Mọi lỗi tool trả message **nói rõ người dùng làm gì tiếp theo** (`CODING_STANDARDS.md` §4).

---

## 6. Cách làm việc bắt buộc

### 6.1 TDD

`CODING_STANDARDS.md` §1 — **RED → GREEN → REFACTOR**, coverage ≥ 80%,
bằng chứng lưu vào `docs/testing/`. Không được sửa test để làm xanh.

### 6.2 Git

- Branch hiện tại: `feat/v7-agent-roles-and-memory` (đã có, trỏ cùng commit với
  `fix/flowkit-503-retry`).
- **Không commit lên `main`.** Tạo branch riêng cho từng work stream, mở PR.
- **Không rewrite history.** Không xoá file, untracked work, DB record.
- ⚠️ Worktree này **dùng chung** với session khác → `.git/index` hay bị khoá.
  `git checkout -b` có thể fail với *"unable to write new index file"*.
  Workaround đã dùng: `printf 'ref: refs/heads/<branch>\n' > .git/HEAD`
  (ghi HEAD trực tiếp), hoặc `GIT_INDEX_FILE=.git/tmpidx` cho commit.
- `data/`, `*.db`, `.env`, `outputs/`, media render **không được commit** (đã khai
  trong `.gitignore`).

### 6.3 Phân công sub-agent (PO yêu cầu: "1 agent làm quá nhiều việc, chia thành nhiều agent mỗi agent load 1 việc")

Nguyên tắc:
- **1 sub-agent = 1 work stream = 1 tập file disjoint.** Không có 2 agent cùng ghi
  một file → tránh conflict.
- Mỗi sub-agent nhận: đường dẫn interpreter thật, baseline lỗi test hiện có,
  danh sách file **không được đụng**, chữ ký API chính xác phải implement,
  yêu cầu TDD + coverage.
- **Không cho sub-agent chạy git** (không commit, không branch) — agent chính lo.
- **Không thêm dependency mới** — stdlib trước, rồi dependency đã cài.
- Xem skill `team-agent-orchestration`, `parallel-execution-optimizer`,
  `agent-harness-construction` nếu có.

Work stream đề xuất cho lượt tiếp theo (file disjoint):

| # | Work stream | File được sở hữu | Requirement |
|---|---|---|---|
| A | Gỡ chặn starting-frame + nối `_run_video` vào `starting_frames.path` | `app/media.py`, `app/jobs.py`, `app/production.py` | R-PIPE-02, R-SF-01…03 |
| B | Mở rộng MCP tool surface | `app/mcp_server.py`, `tests/test_mcp_server.py` | R-PIPE-10…13, R-AGT-08 |
| C | `config/strategy.yaml` + đọc ngưỡng từ config | `config/strategy.yaml`, `app/quality_gate.py` | R-AGT-05, R-BUD-04 |
| D | Mode B render thật (`spec → template → HyperFrames → mp4`) | `app/mode_b.py` (mới), `templates/mode_b/` | R-MODB-01…13 |
| E | Publish + output 2 format | `app/publish.py` (mới), `scripts/` | R-OUT-01…08 |

**Không** để 2 agent cùng sửa `app/repository.py`, `app/mcp_server.py`,
`app/jobs.py`, `app/media.py`. Nếu cần, agent chính làm phần lõi và giao phần
rìa cho sub-agent.

### 6.4 Skill & MCP

- Skill global sẵn có ở `C:\Users\minhd\.claude\skills\` — dùng được:
  `coding-standards` · `tdd-workflow` · `git-workflow` · `team-agent-orchestration` ·
  `parallel-execution-optimizer` · `agent-harness-construction` · `codebase-memory` ·
  `codebase-onboarding` · `api-design` · `fastapi-patterns` · `database-migrations` ·
  `python-patterns` · `python-testing` · `contract-first` · `mcp-server-patterns` ·
  `agentic-engineering` · `verification-loop` · `quality-gate` · `repo-scan` ·
  `cost-tracking` · `continuous-agent-loop` · `santa-loop` · `ralph-loop` ·
  `video-editing` · `manim-video` · `remotion-video-creation` · `react-patterns` ·
  `nextjs-turbopack` · `web/src/hooks` skill web (`ecc/web/*`).
- **MCP `codebase-memory`** đã index repo này (project `F-truyen_ma-nightmare_studio`).
  Dùng `search_graph` / `trace_path` / `get_code_snippet` / `query_graph` thay vì
  grep rác. Đọc `check_index_coverage` trước khi kết luận.
- MCP `firecrawl` (đã có key) — dùng cho Reddit discovery + phân tích đối thủ.
- MCP `exa` — web search.
- MCP `nightmare-studio` (port 8200) — **giao diện DUY NHẤT** agent ↔ studio.

---

## 7. Lệnh kiểm tra

```bash
PY="C:/Users/minhd/AppData/Local/Python/pythoncore-3.14-64/python.exe"

$PY -m pytest -q                      # full suite
$PY -m pytest tests/test_x.py -q      # 1 file
$PY -m pytest --cov=app --cov-report=term-missing -q
```

**Baseline lỗi hiện có (KHÔNG phải do bạn, đừng sửa trừ khi được giao):**
```
tests/test_jobs.py::test_full_production_chain_preserves_each_approved_editorial_artifact
tests/test_jobs.py::test_video_job_creates_a_clip_for_every_generated_scene
tests/test_production.py::test_production_service_rebuilds_the_final_review_package_without_publishing
```
Cả 3 đến từ **work-in-progress chưa commit của PO** (5 file modified: `app/cli.py`,
`app/jobs.py`, `app/media.py`, `app/production.py`, `app/repository.py`).

**Khác biệt so với lúc bàn giao:** sau khi wire mixin, `app/repository.py` **đã**
được sửa (thêm import + 2 dòng `migrate_*` + base class). Đây là phần **đã
commit-được** của vòng 8, tách khỏi thay đổi của PO.

**Khởi động service:**
```powershell
Invoke-RestMethod http://127.0.0.1:8100/health   # flowkit
Invoke-RestMethod http://127.0.0.1:3900/health   # OmniVoice
# MCP studio:
& "C:\Users\minhd\AppData\Local\Python\pythoncore-3.14-64\python.exe" -m uvicorn app.mcp_server:app --host 127.0.0.1 --port 8200
```

---

## 8. Việc PO còn phải làm (agent không tự làm được)

| Việc | Trạng thái | Chặn |
|---|---|---|
| **Cấp YouTube OAuth credential** | PO đang chuẩn bị | AC-G-05/06, tiêu chí chọn template Mode B (D-78) |
| ~~Duyệt rubric QC 1 lần~~ | ✅ **ĐÃ DUYỆT 2026-12-14** | ~~R-QC-01, AC-I3-05~~ |
| Chốt số nền Mode B | đo sau tập đầu | không chặn (D-81) |

---

## 9. Ranh giới cứng

- **Không tự thêm tính năng** ngoài R-xxx đã chốt trong `PRODUCT_REQUIREMENTS.md`.
- **Không hỏi lại** câu đã đóng. Mọi OQ đã đóng (OQ-01…OQ-25) — xem
  `docs/product/README.md` §"Câu hỏi đã đóng".
- **Phân biệt rõ** trong mọi báo cáo: **Verified fact** (đọc từ code/log, có
  đường dẫn + số dòng) · **Product decision** (có D-xx) · **Inference** (suy luận,
  đánh dấu rõ) · **Open question** (chưa có nguồn).
- Khi tài liệu mâu thuẫn thực tế repo → **dừng lại và báo**, không tự quyết
  (`AGENT_RUNBOOK.md` phần đầu).
- **Không xoá** file, untracked work, DB record, hay Git history.

---

## 10. Báo cáo khi xong

Mỗi work stream trả về:
1. **Public API** — danh sách tên hàm + chữ ký chính xác.
2. **File đã tạo/sửa** + số dòng thêm/bớt.
3. **Test** — số test mới, coverage của file đó, output full-suite.
4. **Phần chưa làm** + lý do + điều kiện để làm tiếp.
5. **Quyết định cần PO chốt** (nếu có) — ghi vào
   `docs/product/PRODUCT_DECISIONS.md` với ID tiếp theo (D-108 trở đi).

---

# ═══════════════════════════════════════════════════════════════════════
# PROMPT BẮT ĐẦU — copy nguyên khối dưới đây
# ═══════════════════════════════════════════════════════════════════════

Bạn là **agent kỹ thuật chính** của dự án **Nightmare Studio**, làm việc tại
`F:\truyen_ma\nightmare_studio`.

## Nhiệm vụ

Tiếp tục build Nightmare Studio theo đặc tả sản phẩm đã chốt. Đặc tả đầy đủ
nằm trong repo — bạn **phải đọc trước khi code**.

## Bước 0 — Đọc (bắt buộc, theo thứ tự)

1. `docs/product/HANDOFF_PROMPT.md` ← file bạn đang đọc. Có **toàn bộ context**:
   trạng thái repo, API đã có, quy tắc bất di bất dịch, bẫy đã biết, cách phân
   công sub-agent, việc cần làm.
2. `docs/product/README.md` — index đặc tả.
3. `docs/product/PRODUCT_DECISIONS.md` — **107 quyết định D-01…D-107**. Nguồn sự
   thật số 1. Đọc hết.
4. `docs/product/PRODUCT_REQUIREMENTS.md` — R-xxx có ID + acceptance.
5. `docs/product/ACCEPTANCE_CRITERIA.md` — AC-xxx.
6. `docs/product/AGENT_STUDIO_CONTRACT.md` — hợp đồng MCP 2 chiều.
7. `docs/product/AGENT_RUNBOOK.md` + `docs/product/agents/*.md` — 6 vai trò.
8. `AGENTS.md` + `CODING_STANDARDS.md` — quy tắc repo.
9. `app/repository.py`, `app/mcp_server.py`, `app/quality_gate.py`,
   `app/character_memory.py`, `app/agent_roles.py`, `app/qc_rubric.py`,
   `app/mode_b_contract.py`, `app/youtube_metrics.py`, `templates/mode_b/CONTRACT.md`
   — code đã có.

## Bước 1 — Báo cáo hiện trạng (ngắn, không hỏi lại PO)

Trước khi viết code, trả lời trong ≤ 15 dòng:
- Bạn đọc được gì, khớp với `HANDOFF_PROMPT.md` ở đâu, lệch ở đâu.
- Trạng thái thật của P0 (starting-frame gate) — xác minh bằng cách đọc code, không
  đoán. Nếu `generate_starting_frame()` đã có caller thì báo lại.
- Work stream nào bạn định làm trước, tách file disjoint thế nào.
- 1–3 câu hỏi **thật sự còn mở** (nếu không có thì nói "không có").

**Không hỏi lại bất kỳ OQ nào đã đóng.** Xem `docs/product/README.md` §"Câu hỏi đã đóng".

## Bước 2 — Lập kế hoạch, rồi mở sub-agent

- Chia work stream thành **phần disjoint về file** — 2 agent không được ghi cùng
  một file.
- Mỗi sub-agent nhận đủ: mục tiêu, file được sở hữu, file **không được đụng**,
  chữ ký API cụ thể phải implement, yêu cầu TDD (RED→GREEN→REFACTOR, coverage
  ≥ 80%), interpreter thật, baseline lỗi test, **không chạy git**, **không thêm
  dependency**.
- Agent chính giữ: `app/repository.py`, `app/mcp_server.py`, và việc tích hợp.

## Bước 3 — Implement theo thứ tự

`P0 (gỡ chặn video) → P1.5 (mở rộng MCP tool surface) → P2.1 (Mode B render) → …`

Mỗi bước: test đỏ → code → test xanh → refactor → full suite xanh (trừ 3 lỗi
baseline đã biết) → commit trên branch riêng (không lên `main`).

## Bước 4 — Bàn giao

Cập nhật `docs/product/PRODUCT_DECISIONS.md` nếu có quyết định mới (ID tiếp theo
từ D-96). Cập nhật `docs/product/ACCEPTANCE_CRITERIA.md` nếu API lệch spec.
Trả báo cáo theo mục 10 của `HANDOFF_PROMPT.md`.

## Ràng buộc

- **Ưu tiên sự thật**: PO decision (D-xx) > verified source behavior > audit report >
  tài liệu cũ. Đề xuất của agent **không bao giờ** là requirement đã duyệt.
- **Bất di bất dịch** (không được lật): không fallback pink noise/silence ·
  không commit `.env`/`data/`/`*.db`/outputs · không lên `main` ·
  giữ preset giọng `mrkane`/`omnivoice`/`num_step=32`/`guidance_scale=2.0`/
  `language=en`/`speed=0.88` · 1 Google account tại một lúc ·
  QC cơ học ngưỡng 8.0 · clip ≤ 10s · `agy -p` bị cấm ·
  LLM viết lời trong studio bị cấm · agent không đụng DB trực tiếp ·
  agent không gọi agent · re-render 30% chỉ ghi log không chặn ·
  chỉ Orchestrator đổi chiến lược · chỉ QC quyết pass/fail.
- **Bằng chứng**: mọi khẳng định về trạng thái repo phải có đường dẫn + số dòng,
  hoặc output lệnh thật. Không suy đoán.
- **Bảo toàn công việc người**: không xoá file, untracked work, DB record, Git
  history.
- Dùng `codebase-memory` MCP để tra cấu trúc code thay vì grep rác.

Bắt đầu Bước 0 ngay.
