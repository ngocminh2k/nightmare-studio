# MODE B — AGENT RUNTIME + ACP WORKSPACE ARCHITECTURE (100% Parity Mode C, 100% AI qua Antigravity)

**Status:** Implemented (M1–M4) · Updated 2026-12-20 (**Agent Runtime** — đồng bộ 100% quy trình Mode C mới nhất vào Mode B, thay toàn bộ gọi AI 9Router/Gemini bằng Antigravity)  
**Traceability:** D-30…D-32, D-51…D-57, D-60…D-69, D-73…D-95, D-124…D-128, D-130…D-155 · **Cập nhật D-91 & Mode C Parity (PO 2026-12-19/20)**  
**Liên quan:** [`MODE_C_ARCHITECTURE.md`](MODE_C_ARCHITECTURE.md) · [`TWO_MODE_ARCHITECTURE.md`](TWO_MODE_ARCHITECTURE.md) · [`AGENT_STUDIO_CONTRACT.md`](AGENT_STUDIO_CONTRACT.md) · [`PRODUCTION_WORKFLOW.md`](PRODUCTION_WORKFLOW.md) · [`UI_UX_SPEC.md`](UI_UX_SPEC.md)

> **Nguyên tắc cốt lõi do PO chốt (2026-12-19):**
> 1. **PO chỉ nói chuyện với DUY NHẤT 1 Agent — `Orchestrator`.** Không bắt người dùng mở 8 tab hay nhắn tay từng vai trò.
> 2. **Không duyệt lặt vặt nhiều lần.** Cấu hình quyền **1 lần duy nhất** bằng hệ thống permission gốc của `agy` (`Allow: mcp(nightmare-studio/*)`, workspace `templates/mode_b/*`, subagents).
> 3. **`Orchestrator` tự gọi 7 vai trò chuyên môn bằng native subagent ngay bên trong `agy`** (`.agents/agents/*.md` + `invoke_subagent`). Mỗi vai trò vẫn có **context window sạch và độc lập** (giữ nguyên tinh thần D-87/D-89), nhưng việc điều phối chạy hoàn toàn tự động bên trong 1 phiên `agy acp` duy nhất.
> 4. **Kế thừa trọn vẹn workflow đã chuẩn hoá trên Mode C** (`app/mode_c_pipeline.py`) vào Mode B v2: Agent làm phần sáng tạo/vision/code, còn code Studio làm phần deterministic (gom cụm nền, thư viện tái dùng, dựng baseline `scene_specs` 0 khoá ma, render HyperFrames, TTS/mix/assemble).

---

## 1. Mô hình vận hành thực tế (1 Cửa vào, 0 Micromanagement)

```text
PO (Người dùng)
   │  1 lần bấm [▶ Giao tập mới] hoặc 1 câu nhắn duy nhất
   ▼
Nightmare Studio Web UI (/studio — Split-View)
   │  1 phiên ACP duy nhất (REST + SSE)
   ▼
ACP UI Host (app/acp/ trên FastAPI :8000)
   │  stdio JSON-RPC (1 process `agy acp --agent orchestrator`)
   ▼
┌──────────────────────────────────────────────────────────────────────────┐
│  ANTIGRAVITY (`agy acp`) — NATIVE MULTI-AGENT ORCHESTRATION             │
│                                                                          │
│  [Orchestrator]  (chỉ 1 hội thoại với PO)                                │
│     ├── invoke_subagent("narrator")        → context riêng → MCP :8200  │
│     ├── invoke_subagent("director")        → context riêng → MCP :8200  │
│     ├── invoke_subagent("acting-director") → context riêng → MCP :8200  │
│     ├── invoke_subagent("artist")          → context riêng → Nano Banana │
│     │                                        + code action_*.html + MCP  │
│     ├── (gọi MCP kích hoạt Studio render / TTS / mix / assemble)         │
│     ├── invoke_subagent("qc")              → context riêng (vision)      │
│     │     └─ trượt? Orchestrator tự gọi lại đúng subagent có lỗi!        │
│     ├── invoke_subagent("channel-manager") → context riêng (Thumb/SEO)   │
│     └── invoke_subagent("publisher")       → context riêng (.srt/lịch)   │
└──────────────────────────────────────────────────────────────────────────┘
   │  MCP Streamable HTTP (http://127.0.0.1:8200/mcp) — Allow 1 lần, không hỏi lại
   ▼
Nightmare Studio MCP Server (:8200) + Studio Engine (HyperFrames / VoiceStudio / FFmpeg / SQLite)
```

### 1.1 Đối chiếu với Google Antigravity ToS (§6) & D-53/D-55

| Nguyên tắc | Cách thiết kế đảm bảo tuân thủ |
|---|---|
| **Unmodified `agy acp`** | Chạy binary `agy acp` gốc cài trên máy user; dùng chính cơ chế custom agents (`.agents/agents/*.md`), `invoke_subagent`, MCP và permission engine chính thức của Google Antigravity. |
| **Không làm raw model proxy** | Antigravity giữ nguyên toàn bộ harness, system prompt, native tools (`image-generator`, file edit, subagents) và session history. Không strip tools, không dùng `agy acp` thay 9Router/Gemini API ở Mode C. |
| **Local-only, 1 user = 1 account** | ACP Host chỉ bind `127.0.0.1`; dùng phiên `agy login` của chính người dùng trên máy đó; không chia sẻ tài khoản cho user khác. |
| **Cách ly Studio Core (D-53/D-55)** | `app/jobs.py`, `app/mode_b.py`, `app/mode_c_pipeline.py` **không bao giờ import `app/acp/`** (khóa bằng AST unit test). `app/acp/` chỉ là tầng UI client thay thế việc mở cửa sổ terminal/IDE riêng. |
| **Cập nhật D-91 cho Mode B v2** | Trước đây D-91 cấm agent gọi agent vì chưa dùng native subagent của `agy`. Từ 2026-12-19, **Orchestrator tự gọi 7 subagent qua `invoke_subagent` ngay trong `agy`**; bảng `agent_tasks` vẫn lưu vết qua MCP để hiển thị tiến độ và resume khi hết quota/mất điện. Ranh giới quyền theo vai trò (`require_role()` trong `app/agent_roles.py`, D-88) **giữ nguyên tuyệt đối**. |

---

## 2. Cơ chế Không Phải Duyệt Nhiều Lần & Định Nghĩa 8 Agent Gốc Trong `agy`

### 2.1 Khai báo 8 Custom Agents chuẩn Antigravity trong `.agents/agents/`

Antigravity (`agy` CLI và `agy acp`) **tự động phát hiện** file agent định nghĩa trong thư mục `.agents/agents/<name>.md` (Markdown + YAML frontmatter). Subagent tự động thừa kế workspace scope, MCP server và permission policy của parent (`orchestrator`).

```text
.agents/
├── mcp_config.json                 # Đăng ký MCP server `nightmare-studio` (http://127.0.0.1:8200/mcp)
└── agents/
    ├── orchestrator.md             # Entry agent duy nhất (PO chat với agent này) — bật subagent tools + MCP
    ├── narrator.md                 # Subagent: beats, script, canon & digest — MCP + read tools
    ├── director.md                 # Subagent: storyboard (subject+env) + episode cast — MCP + read tools
    ├── acting-director.md          # Subagent: rig_mode, camera_motion, action orders — MCP + read tools
    ├── artist.md                   # Subagent: Nano Banana 3, Art Set, code action_*.html, spec override — MCP + write + image
    ├── qc.md                       # Subagent: vision QC 5 trục + Evidence Rule — MCP + read/vision (chỉ đọc, không sửa)
    ├── channel-manager.md          # Subagent: phản biện Thumb A/B, SEO, checkpoint 12h/24h/48h — MCP + read/vision
    └── publisher.md                # Subagent: .srt, metadata, schedule — MCP + write tools
```

> **Nguồn sự thật không bị nhân đôi:** Nội dung hướng dẫn chi tiết từng vai trò vẫn giữ tại `docs/product/agents/*.md`; file `.agents/agents/*.md` chứa YAML frontmatter (tên, mô tả, capability tối thiểu của vai trò) + chỉ dẫn ngắn trỏ vào tài liệu vai trò + quy tắc gọi MCP với `role="<role>"`.

### 2.2 Cấu hình Permission 1 Lần — Không Bị Hỏi Duyệt Liên Tục

Antigravity đánh giá quyền theo thứ tự **`Deny > Ask > Allow`** và áp dụng thống nhất cho cả `orchestrator` lẫn mọi subagent con được nó gọi. Thay vì bắt user bấm "Cho phép" mỗi lần gọi tool:

1. **Whitelist mặc định (cấu hình 1 lần trong settings của `agy` / màn hình Settings của Studio):**
   - `Allow`: **`mcp(nightmare-studio/*)`** — cho phép toàn bộ tool MCP của Nightmare Studio `:8200` chạy tự động không hỏi lại.
   - `Allow`: ghi file trong phạm vi hẹp của Mode B (`templates/mode_b/*`, `data/outputs/*`) để `artist` code template `action_*.html` và xuất file không bị ngắt quãng.
   - `Allow`: gọi subagent (`invoke_subagent`) và công cụ sinh ảnh (`image-generator`) bên trong `agy`.
2. **Chế độ phiên ACP (`approval_policy` chọn 1 lần trên thanh trên cùng của UI):**
   - **Mặc định khuyến nghị (`trusted_studio`)**: Host tự động cho qua mọi yêu cầu thuộc whitelist Studio ở trên; **chỉ dừng hỏi PO** nếu agent cố chạy lệnh nguy hiểm ngoài phạm vi (ví dụ `git push`, xóa file ngoài repo, upload YouTube công khai nếu PO bật chế độ hỏi trước khi publish).
   - **Chế độ `full_auto`** (nếu PO bật chủ động trong 1 phiên): dùng `--mode auto` của `agy` để chạy mạch lạc 100% từ đầu đến cuối tập.
   - **Chế độ `strict`**: hỏi duyệt mọi thao tác ghi (chỉ dùng khi debug).

---

## 3. Quyết định ACP Host: `app/acp/` (FastAPI `:8000`) vs Node Sidecar (`web/`)

| Tiêu chí | `app/acp/` trong FastAPI `:8000` **(CHỌN)** | Node sidecar trong `web/` (`:3002`) |
|---|---|---|
| **Vòng đời process trên Windows** | `uvicorn` `:8000` chạy bền vững, không bị Next.js dev HMR kill subprocess. Python 3.14 Windows mặc định `ProactorEventLoop` chạy `asyncio.create_subprocess_exec` mượt. | Next.js App Router HMR sẽ giết tiến trình con; phải dựng thêm **server thứ 4** (`:3002`). |
| **Dependency mới** | **0 dependency mới** (`pyproject.toml` đã có `fastapi>=0.115` + `uvicorn[standard]>=0.30`). | Phải thêm `ws` + supervisor mới trong `web/package.json`. |
| **Tái dùng proxy `web/`** | [web/src/app/api/[...path]/route.ts](../../web/src/app/api/%5B...path%5D/route.ts) **đã proxy sẵn HTTP + SSE (`text/event-stream`) + `Last-Event-Id`** tới `:8000`. | Phải cấu hình proxy / CORS mới. |
| **Đọc metadata Studio** | Đọc trực tiếp episode / `agent_tasks` từ `StudioRepository` (read-only) để gắn ngữ cảnh khi PO bấm *"Giao tập mới"*. | Phải gọi HTTP vòng sang `:8000`. |
| **Cách ly Studio Core** | Cách ly cứng ở mức module + CI AST test cấm `jobs.py` / `mode_b.py` / `mode_c_pipeline.py` import `app.acp`. | Cách ly process. |

### Cấu trúc `app/acp/` (gọn nhẹ vì chỉ quản lý phiên Orchestrator)

```text
app/acp/
├── __init__.py
├── protocol.py        # Codec JSON-RPC 2.0 ACP (NDJSON qua stdin/stdout)
├── process.py         # Spawn 1 process `agy acp --stdio --agent orchestrator --add-dir <repo>`
├── manager.py         # Quản lý phiên Orchestrator, auto-policy whitelist, ring buffer SSE, lưu SQLite
└── router.py          # FastAPI APIRouter (/api/acp/* + tùy chọn /ws/acp/*)
```

---

## 4. Luồng kết nối MCP `:8200` (Nâng cấp bắt buộc ở M1)

### 4.1 Lỗ hổng thực tế trong code hiện tại

[app/mcp_server.py](../../app/mcp_server.py) (dòng 55–200) hiện **chỉ có custom REST** (`GET /`, `GET /tools`, `POST /tools/call`), **chưa có chuẩn MCP JSON-RPC 2.0 Streamable HTTP (`POST /mcp`)** mà `agy acp` yêu cầu.

### 4.2 Thiết kế nâng cấp `app/mcp_server.py` (giữ tương thích ngược 100%)

- Giữ nguyên 3 REST endpoint cũ cho script/test hiện có.
- Bổ sung **Streamable HTTP (`POST /mcp` và `DELETE /mcp`)** đúng chuẩn MCP JSON-RPC 2.0 trên `:8200`:
  - `initialize` → cấp header `mcp-session-id`, trả `capabilities: {"tools": {"listChanged": false}}`.
  - `notifications/initialized` → `202 Accepted`.
  - `tools/list` → trả toàn bộ `TOOLS` (đảm bảo JSON Schema sạch, **không dùng `$ref`/`$defs`** để không gây lỗi compaction trên Gemini).
  - `tools/call` → gọi `_dispatch(name, arguments)` (tự kiểm tra `require_role()` theo tham số `role`).
- Bổ sung **`app/mcp_stdio.py`** (`python -m app.mcp_stdio`) phòng trường hợp client ACP cần stdio transport.
- Đăng ký cố định trong **`.agents/mcp_config.json`** và truyền `mcpServers` trong `session/new` của `agy acp` → cả `orchestrator` lẫn 7 subagent con đều tự động thấy toàn bộ MCP tools của Nightmare Studio.

---

## 5. Transport & Schema REST + SSE (và WS tùy chọn)

### 5.1 Tại sao REST + SSE là kênh chính

- [web/src/app/api/[...path]/route.ts](../../web/src/app/api/%5B...path%5D/route.ts) đã proxy hoàn chỉnh HTTP + SSE (`text/event-stream`) + `Last-Event-Id` tới FastAPI `:8000` mà không cần custom Next.js server.
- Nếu cần WebSocket trực tiếp sau này, FastAPI mở thêm `ws://127.0.0.1:8000/ws/acp/sessions/{id}` dùng **cùng 1 JSON Event Envelope**.

### 5.2 REST Endpoints (`/api/acp/*`)

| Endpoint | Mục đích | Body / Params |
|---|---|---|
| `GET /api/acp/health` | Kiểm tra `agy`, MCP `:8200`, danh sách `.agents/agents/*.md` đã sẵn sàng | — |
| `GET /api/acp/sessions` | Danh sách phiên Orchestrator (lọc theo `episode_id`) | `?episode_id=` |
| `POST /api/acp/sessions` | Mở phiên **Orchestrator** mới (hoặc gắn vào tập sẵn có) | `{episode_id?, project_id?, approval_policy: "trusted_studio"\|"full_auto"\|"strict", model?}` |
| `GET /api/acp/sessions/{id}/events` | **SSE stream** toàn bộ tiến trình Orchestrator + hoạt động subagent con | `Last-Event-Id` / `?after_seq=` |
| `POST /api/acp/sessions/{id}/prompt` | PO giao việc cho Orchestrator (1 câu hoặc nút 1-click *"Sản xuất tập Mode B mới"*) | `{text, client_turn_id}` |
| `POST /api/acp/sessions/{id}/permission` | Chỉ dùng khi gặp ngoại lệ ngoài whitelist (hoặc chế độ `strict`) | `{request_id, decision: "allow_once"\|"allow_session"\|"deny"}` |
| `POST /api/acp/sessions/{id}/cancel` | Dừng khẩn cấp (`session/cancel`) | `{}` |
| `DELETE /api/acp/sessions/{id}` | Đóng subprocess `agy acp` | — |

### 5.3 Event Envelope thống nhất (SSE / WS)

```json
{
  "seq": 42,
  "session_id": "acp_01",
  "turn_id": "turn_01",
  "ts": "2026-12-19T03:25:00Z",
  "type": "subagent.update",
  "payload": {
    "subagent_id": "conv_artist_01",
    "role": "artist",
    "status": "running",
    "summary": "Đang sinh 3/6 ảnh PNG RGBA (victor_kane__flashlight) bằng Nano Banana 3"
  }
}
```

| Browser Event `type` | Nguồn từ `agy acp` | Ý nghĩa trên UI |
|---|---|---|
| `session.ready` | `initialize` + `session/new` | Orchestrator sẵn sàng, hiện trạng thái kết nối MCP `:8200` |
| `turn.started` | `session/prompt` | Ghi nhận lệnh PO vừa giao |
| `message.delta` / `thought.delta` | `session/update` | Stream câu trả lời & tóm tắt suy nghĩ của Orchestrator |
| `plan.updated` | `session/update (plan)` | Checklist các bước Orchestrator đang chạy |
| `subagent.update` | `tool_call` (`invoke_subagent`) + MCP `agent_tasks` | **Hiển thị trực quan subagent nào đang chạy** (`narrator` / `director` / `acting-director` / `artist` / `qc` / `channel-manager` / `publisher`) — chỉ để theo dõi, PO không cần nhắn |
| `tool.call` / `tool.update` | `session/update` | Hiện gọn các lần gọi MCP (`save_script`, `upsert_project_asset`, ...) |
| `permission.requested` / `permission.resolved` | `session/request_permission` | Chỉ hiện nếu phát sinh thao tác ngoài whitelist `trusted_studio` |
| `turn.completed` | `session/prompt` result | Hoàn tất lệnh (kèm đường dẫn output / điểm QC / trạng thái lịch đăng) |
| `session.error` / `session.closed` | lỗi / tắt tiến trình | Báo rõ lý do (vd: chưa `agy login`, hết quota ảnh Antigravity) |

### 5.4 Lưu bền vững trong SQLite

Thêm 2 bảng nhẹ `acp_sessions` (`id`, `acp_session_id`, `project_id`, `episode_id`, `approval_policy`, `status`, `created_at`, `updated_at`) và `acp_events` (`seq`, `session_id`, `turn_id`, `event_type`, `payload_json`, `created_at`) để F5 tải lại trang vẫn giữ nguyên tiến trình Orchestrator đang chạy.

---

## 6. UI Split-View Tối Giản Cho Mode B (`/studio`)

Không có 8 tab chat phức tạp. Toàn bộ màn hình `/studio` chỉ có **2 nửa rõ ràng**:

```text
┌───────────────────────────────────────────────────────────────────────────────────────────────┐
│ Nightmare Studio  │ Tập: "The Attic Ledger" [Mode B] │ Quyền: [Trusted Studio ▾] │ [● agy]   │
├──────────────────────────────────────────────┬────────────────────────────────────────────────┤
│  PANEL TRÁI — BẢNG THEO DÕI & HẬU KIỂM       │  PANEL PHẢI — ORCHESTRATOR (DUY NHẤT 1 CHAT)   │
│                                              │                                                │
│  [12-Step Mode B Stepper — Live từ DB]       │  ĐANG ĐIỀU PHỐI (Subagents trong agy):         │
│  ●Beats ●Script ●Story ●Cast ●Acting         │  ✓ Narrator  ✓ Director  ✓ Acting  ● Artist    │
│  ◉ArtSet ○ActionTpl ○Specs ○Render           │  ○ Studio Render  ○ QC  ○ ChannelMgr  ○ Pub    │
│  ○AudioMix ○QC ○Package                      │  ───────────────────────────────────────────── │
│                                              │                                                │
│  ┌─ Xem kết quả (Hậu kiểm) ───────────────┐  │  [Bạn] Sản xuất 1 tập Mode B mới chủ đề hầm    │
│  │ [Tổng quan] [Script] [Cast] [Acting]   │  │        nhà cũ, tận dụng bộ nhân vật hiện có.   │
│  │ [Art Set*] [Clips MP4] [QC & Thumb]    │  │                                                │
│  └────────────────────────────────────────┘  │  [Orchestrator] Đã nhận việc. Tiến độ:         │
│                                              │  ✓ Narrator: xong beats + script 2,480 từ      │
│  ART SET (14 asset · 5 tái dùng Library)     │  ✓ Director: xong 142 scene + cast (1 entity)  │
│  ┌──────────┐ ┌──────────┐ ┌──────────┐      │  ✓ Acting Director: đặt 2 biến thể đèn pin     │
│  │ Victor   │ │ Victor__ │ │ Entity   │      │  ⏳ Đang giao Artist sinh 4 ảnh RGBA mới +     │
│  │ [Library]│ │ flashlgt │ │ Shadow   │      │     viết template action_attic_hatch.html...   │
│  │ ✓ Sẵn có │ │ ✓ Đã nộp │ │ ⏳ Đang vẽ│      │                                                │
│  └──────────┘ └──────────┘ └──────────┘      │  ▸ Xem chi tiết 18 MCP tool calls (thu gọn)    │
│                                              │                                                │
│  [Xem video master]  [Tạm dừng / Dừng khẩn]  │  ┌────────────────────────────────────────────┐│
│                                              │  │ [▶ Giao tập mới]  Hoặc nhắn Orchestrator.. ││
└──────────────────────────────────────────────┴──┴────────────────────────────────────────────┴┘
```

**Trải nghiệm của PO:**
- Bấm **`[▶ Giao tập mới]`** (hoặc nhắn 1 câu ngắn cho **Orchestrator**) → xong.
- Thanh subagent ở đầu Panel Phải cho biết Orchestrator đang gọi ai; Panel Trái tự cập nhật ảnh RGBA (nền caro kiểm tra trong suốt), clip MP4, điểm QC và Thumbnail A/B ngay khi các subagent nộp qua MCP `:8200`.
- Không có 8 khung chat, không có hộp thoại duyệt lặp đi lặp lại. Nếu muốn chỉnh sửa bất kỳ phần nào sau khi xem Panel Trái, PO chỉ nhắn 1 câu cho Orchestrator (*"Sửa lại thumbnail chữ to hơn và đổi góc máy scene 42"*) → Orchestrator tự gọi đúng subagent (`artist` / `channel-manager`) xử lý lại.

---

## 7. Chuẩn hoá Workflow Mode B v2 — Đưa Toàn Bộ Tiến Hoá Từ Mode C Vào Mode B

So với Mode B vòng 6–7 (chỉ có viết lời → storyboard → nộp ảnh rời rạc → viết tay 200 `spec.json`), Mode C ([`app/mode_c_pipeline.py`](../../app/mode_c_pipeline.py)) đã chuẩn hoá ra rất nhiều bước thực chiến có giá trị cao (D-124…D-155). **Mode B v2 đưa toàn bộ chuỗi đó vào 8 vai trò**, trong đó **Orchestrator tự điều phối 7 subagent làm phần sáng tạo/vision/code** còn **Studio chạy phần code deterministic (0 khoá ma, 0 lỗi thủ công)**:

### 7.1 Chuỗi 12 bước sản xuất + 3 bước hậu phát hành (Orchestrator tự điều phối khép kín)

```text
PO giao 1 lệnh cho [Orchestrator]
  │
  ├─ ① topic_research       [Orchestrator]           → đọc metrics + channel_learnings → create_episode
  ├─ ② extract_beats        ↳ subagent: narrator     → nén nguồn thành beats + tension curve → save_beats
  ├─ ③ write_script         ↳ subagent: narrator     → đọc character_digest (current) → lời Victor Kane → save_script
  ├─ ④ build_storyboard     ↳ subagent: director     → chia scene 3–5s (bắt buộc subject + environment, D-152) → save_storyboard
  ├─ ⑤ extract_cast         ↳ subagent: director     → tái dùng roster + khách + role="entity" + aliases → save_episode_cast
  ├─ ⑥ direct_acting        ↳ subagent: acting-dir   → đọc list_mode_b_templates → rig_mode, camera_motion, tension_level,
  │                                                    required_action_asset, novel_action_template → save_acting_direction
  ├─ ⑦ art_set              ↳ subagent: artist       → gọi get_art_set_plan (Studio gom cụm nền + action variants + check asset_library)
  │                                                    → tự sinh PNG RGBA (Nano Banana 3) → upsert_project_asset
  ├─ ⑧ novel_templates      ↳ subagent: artist       → tự code action_*.html (đủ 4 điều kiện D-95) → register_action_template
  │                                                    → smoke test 1 clip + soi vision kiểm tra sạch viền/khớp
  ├─ ⑨ scene_specs          ↳ subagent: artist       → gọi build_scene_specs_auto (Studio gán 100% khoá thật, D-153)
  │                                                    → chỉ override scene đặc biệt (action_*.html / climax) qua upsert_spec
  ├─ ⑩ render_clips         [Orchestrator → MCP]     → trigger_mode_b_pipeline("render_clips") (HyperFrames ≤10s, ffprobe verified)
  ├─ ⑪ audio_mix_assemble   [Orchestrator → MCP]     → trigger_mode_b_pipeline("audio_mix_assemble")
  │                                                    (VoiceStudio mrkane warm DSP → resegment → BGM/SFX ducking → EDL → 16:9 + 9:16)
  ├─ ⑫ qc_and_package       ↳ subagent: qc           → Studio blind gate (≥8.0) + QC soi vision theo rubric 5 trục → submit_qc_verdict
  │                         │  └─ nếu FAIL: Orchestrator TỰ gọi lại đúng subagent có lỗi (narrator/director/acting-dir/artist)
  │                         │               rồi render lại đúng scene trượt (log % re-render, không chặn D-66) và gọi QC chấm lại!
  │                         ↳ subagent: channel-mgr  → phản biện Thumbnail A/B (Left-Text → Right-Subject), Title/SEO → save_packaging_review
  │                         │  └─ nếu Thumb FAIL: Orchestrator TỰ gọi lại artist sửa thumbnail!
  │                         ↳ subagent: publisher    → sinh .srt, submit_package_metadata, schedule_publish
  │
  └─ [Hậu phát hành — Orchestrator kích hoạt theo chu kỳ / `/schedule` local]
     ├─ ⑬ canon_and_digest  ↳ subagent: narrator     → save_canon_entries + save_character_digest (4 trường bắt buộc)
     ├─ ⑭ watchdog_12_24_48 ↳ subagent: channel-mgr  → record_video_checkpoint → swap Thumb B nếu CTR <4% → channel_learnings
     └─ ⑮ metrics_and_learn [Orchestrator]           → đọc metrics + channel_learnings → update_strategy
```

### 7.2 Bảng chi tiết: Subagent làm gì vs Code Studio làm gì

| Bước | Ai thực hiện | Subagent làm gì (Tư duy / Vision / Nano Banana 3 / Code) | Code Studio làm gì (Deterministic / Guardrail) | MCP Tool |
|---|---|---|---|---|
| **① Research** | `orchestrator` | Đọc metrics kênh, đối thủ, `list_channel_learnings`; chọn chủ đề + góc kể | Chống trùng `source_url`, ghi `agent_decisions` + `episodes` | `get_metrics`, `list_channel_learnings`, `find_story`, `create_episode`, `log_decision` |
| **② Beats** | `narrator` | Nén truyện nguồn dài thành `beats[]` + `tension` 6 nhịp | Validate schema, lưu `episodes.script_draft` | **`save_beats`** *(mới)* |
| **③ Script** | `narrator` | Đọc `get_character_digest` (`current`), viết lời Victor Kane ngôi thứ nhất (+ lời 9:16 nếu bật) | Kiểm tra độ dài, lưu `episodes.script_final` | `get_character_digest`, `get_digest_entry_history`, `save_script` |
| **④ Storyboard** | `director` | Chia 3–5s/scene ở ranh giới câu; gán `shot_type`, `story_beat`, `mood`, `visual_description`, **`subject`**, **`environment`** | Validate bắt buộc `subject` + `environment` (D-152), chạy `pace_scenes` | `get_episode_context`, `get_project_bible`, `save_storyboard` |
| **⑤ Episode Cast** | `director` | Tái dùng nhân vật cố định từ roster; tạo nhân vật khách + **`role="entity"`**; liệt kê đủ **`aliases`** Anh/Việt | Khớp với bảng `characters` của Project, chống trôi ngoại hình roster | **`save_episode_cast`** *(mới)* |
| **⑥ Acting** | `acting-director` | Gọi `list_mode_b_templates`; chốt `rig_mode`, `camera_motion`, `tension_level`, `active_joints`, `required_action_asset`, `novel_action_template` | Validate cứng theo `config/prompt/acting_direction.yaml` (cấm `walk` trên người, cấm `uncanny_horror_rig` trên người, bắt buộc `required_action_asset` khi có prop action) | `list_mode_b_templates`, `save_acting_direction`, `get_acting_direction` |
| **⑦ Art Set** | `artist` | Gọi `get_art_set_plan`; tinh chỉnh prompt; sinh PNG RGBA nền trong suốt (nhân vật, biến thể cầm đạo cụ, thực thể) & nền 16:9 bằng **Nano Banana 3**; tự soi vision trước khi nộp | Chạy `cluster_backgrounds` + `character_states_from_acting` + quét `asset_library` đánh dấu ảnh **tái dùng**; validate PNG/RGBA, lưu bảng `assets` + `characters.image_asset_id` + thư viện Project | **`get_art_set_plan`** *(mới)*, **`upsert_project_asset`** *(mới)*, `upsert_starting_frame` |
| **⑧ Templates** | `artist` | Khi có `novel_action_template` mới: sinh sprite đạo cụ + code HTML/CSS/GSAP HyperFrames + soi vision 2 frame từ clip smoke test | `assert_valid_template` (4 điều kiện bắt buộc D-95), lưu `templates/mode_b/action_<slug>.html`, render 1 clip smoke test | `list_mode_b_templates`, `register_action_template` |
| **⑨ Scene Specs** | `artist` | Gọi `build_scene_specs_auto`; chỉ **override** các scene đặc biệt (`action_*.html`, cú hù climax) qua `upsert_spec` | Chạy `build_scene_assets` + `build_scene_spec_direct` (D-153): 0 khoá ma, ưu tiên action variant, dịch `acting_directions` vào `comic_scene_v2.html`, chống giật nền liên tiếp | **`build_scene_specs_auto`** *(mới)*, `upsert_spec` |
| **⑩ Render** | Studio (Orchestrator gọi MCP) | Theo dõi tiến độ & báo PO | HyperFrames CLI (`render_clips`, ≤10s, `ffprobe` verified, GPU) | **`trigger_mode_b_pipeline`** *(mới)* |
| **⑪ Audio/Mix/Assemble** | Studio (Orchestrator gọi MCP) | Kiểm tra nếu cần chỉnh lời khi `atempo > 1.35` | VoiceStudio TTS (`mrkane` + warm DSP, **không bao giờ pink noise**), `resegment-narration`, mix BGM/SFX/ducking, `build_edl`, `assemble_final` (16:9 + cắt 9:16) | **`trigger_mode_b_pipeline`** *(mới)* |
| **⑫ QC & Packaging** | `qc` → `channel-manager` → `publisher` | **QC**: soi vision 5 trục + Evidence Rule; **Channel Manager**: phản biện Thumb A/B & SEO; **Publisher**: tạo `.srt`, chốt metadata & lịch | Blind heuristic (`quality_gate.py` ≥8.0), `qc_rubric.py` validate verdict, đếm % giây re-render, khóa upload trước khi Channel Manager duyệt | `rate_episode`, `submit_qc_verdict`, `save_packaging_review`, **`submit_package_metadata`** *(mới)*, **`schedule_publish`** *(mới)* |
| **⑬–⑮ Hậu phát hành** | `narrator` / `channel-manager` / `orchestrator` | Ghi canon + digest 4 trường; watchdog 12h/24h/48h (swap Thumb B nếu CTR <4%); tổng hợp bài học & cập nhật chiến lược | Quản lý `current`/`superseded` trên `character_digest_entries`, đọc YouTube API metrics, lưu `channel_learnings` & `project_strategy` | `save_canon_entries`, `save_character_digest`, `record_video_checkpoint`, `list_channel_learnings`, `update_strategy` |

### 7.3 Bảy MCP Tools mới cần bổ sung vào `app/mcp_agent_tools.py`

| # | Tên MCP Tool mới | Role được phép | Backend tái dùng trực tiếp |
|---|---|---|---|
| 1 | `save_beats` | `narrator` | Lưu `beats[]` chuẩn hoá vào `episodes.script_draft` |
| 2 | `save_episode_cast` | `director`, `acting_director` | Lưu cast tập (roster reuse + guest + `role="entity"` + `aliases`) |
| 3 | `get_art_set_plan` | `artist`, `acting_director`, `orchestrator` | Gọi `cluster_backgrounds()` + `character_states_from_acting()` + quét `asset_library` |
| 4 | `upsert_project_asset` | `artist` | Nhận PNG base64 (`kind`, `label`, `variant`, `prompt`) → validate RGBA → ghi `assets` + `characters.image_asset_id` + `asset_library` |
| 5 | `build_scene_specs_auto` | `artist`, `director`, `acting_director` | Gọi `build_scene_assets()` + `build_scene_spec_direct()` (D-153), giữ nguyên các scene có `manual_override=true` |
| 6 | `trigger_mode_b_pipeline` | `orchestrator`, `artist`, `publisher` | Đẩy job cơ học (`render_clips` / `audio` / `mix` / `assemble`) theo thứ tự (**sửa lỗ hổng `_run_mode_b_video` cũ bỏ qua `assemble`**) |
| 7 | `submit_package_metadata` + `schedule_publish` | `publisher` | Lưu metadata + `.srt` + Thumbnail A/B (đã ghi trong `publisher.md:51`) + tạo lịch đăng |
| 8 | `create_episode_batch` + `get_batch_progress` | `orchestrator` | **Hàng đợi Batch nhiều tập (vd: "Tạo 10 tập"):** tạo N tập trong `episode_batches` (`serialized` \| `anthology`), trả về tóm tắt gọn + `next_episode_id` để Orchestrator chạy tuần tự từng tập không vỡ context và resume đúng chỗ khi hết quota ảnh |
| 9 | `list_sfx_catalog` + `save_sfx_plan` | `acting_director`, `director`, `orchestrator` | **Thay bước LLM SFX của Mode C:** đọc danh mục `data/assets/sfx/` + BGM → Agent Runtime tự lập `sfx_plan.json` (ăn thẳng vào `sfx_mixer.py` +30% loudnorm + -18 LUFS horror BGM fast-remix) |
| 10 | `save_story_tts_markup` | `narrator`, `acting_director`, `orchestrator` | **Thay bước LLM Story markup (9Router `minh`) của Mode C:** Agent Runtime viết `[emotion:...]`, `[pause Xs]`, `[slow]` → ghi `story_voice_markup.json` để `regenerate-mrkane-story.py` tái dùng **0 gọi 9Router** |
| 11 | `save_edl` | `director`, `orchestrator` | **Thay bước LLM EDL của Mode C:** ghi `edit_decision_list.json` cho `_run_mode_b_assemble` (hoặc Studio tự dựng EDL 1:1 deterministic, **0 gọi LLM**) + auto-run lossless 1:1 Story Audio/Video sync |
| 12 | `get_youtube_seo_evidence` + `compose_thumbnail_ab` | `channel_manager`, `artist`, `publisher`, `orchestrator` | **Thay bước LLM SEO (9Router) + Gemini Thumbnail của Mode C:** Studio gom bằng chứng đối thủ + US Autocomplete + `.srt`/`00:00` chapters từ `story_alignment.json`; Artist sinh ảnh nền bằng **Nano Banana 3** → Studio ghép chữ sans-serif chuẩn **`text_left_subject_right` (`1280x720`, <2MB)** |

> **Chroma-Green HSV Cutout tự động (Mode C `ebb32ad` → Mode B Agent Runtime):** Khi Artist nộp sprite nhân vật/đạo cụ qua `upsert_project_asset`, nếu ảnh không có alpha sẵn mà dùng nền xanh `#00FF00`, Studio tự chạy `_extract_transparent_rgba()` (global HSV cutout + 4px de-spill + zeroed transparent RGB) trước khi lưu vào `assets` và `asset_library`.
>
> **HyperFrames 3x Retry & Full Assemble Parity (`1cf9edf`, `ca4ca4f`, `de69cce` → Mode B):** `_run_mode_b_video` đọc cả `asset_key_map(list_assets)` lẫn `starting_frames` và retry 3 lần khi gặp lỗi Chromium buffer; `_run_mode_b_assemble` nối thẳng `assemble_final` + `build-master-voiceover-sync.py --story-mode` (0 gọi LLM ngoài).

### 7.4 Xử lý bài toán "Tạo 10 tập" (Batch Queue + Bảo vệ Context + Bảo vệ GPU & Quota)

Khi PO nhắn *"Tạo 10 tập Mode B"* cho Orchestrator:
1. **Không nhồi 10 tập vào 1 context:** Orchestrator gọi `create_episode_batch(..., count=10, production_mode="code", series_mode="serialized")`, lưu toàn bộ hàng đợi vào bảng `episode_batches` trong SQLite.
2. **Vòng lặp tuần tự gọn nhẹ qua `get_batch_progress`:** Mỗi lượt xử lý đúng **1 tập (`next_episode_id`)** bằng các subagent con (`narrator` → `director` → `acting-director` → `artist` → Studio render/TTS/assemble → `qc` → `channel-manager` → `publisher`). Mỗi subagent nộp kết quả thẳng vào MCP rồi chỉ trả về 1 tóm tắt ngắn ⇒ context của Orchestrator qua 10 tập không bị phình.
3. **Tái dùng Art Set xuyên 10 tập (`asset_library`, D-79):** Tập 1 sinh bộ nhân vật chính + nền chủ đạo (~15–25 ảnh); từ tập 2 → tập 10, `get_art_set_plan` đánh dấu tái dùng 60–80% ảnh có sẵn ⇒ chỉ tốn vài ảnh khách/biến thể mới mỗi tập.
4. **Giữ canon xuyên 10 tập & bảo vệ GPU 1050 Ti 4GB:** Với `series_mode="serialized"`, tập N chốt `canon` + `character_digest` trước khi `narrator` viết tập N+1 để không quên tình tiết cũ. Mọi job cơ học (HyperFrames + VoiceStudio TTS) đi qua hàng đợi `jobs` + semaphore `config/resources.yaml` (`tts.gpu: concurrency 1, cooldown 5s`) nên **không bao giờ** đập 2 request TTS vào GPU 4GB cùng lúc.
5. **Hết quota ảnh giữa chừng (vd tập 4/10):** Dừng sạch ở tập 4 với `blocked_reason='image_quota_exceeded'`. Khi quota hồi, PO chỉ cần nhắn *"Tiếp tục batch"* hoặc bấm nút `[Tiếp tục batch]` trên `/studio` ⇒ `get_batch_progress` trả đúng `next_episode_id` của tập 4 để làm tiếp.

---

## 8. Lộ trình triển khai (Milestone M1 → M5)

| Milestone | Phạm vi | Tiêu chí xong (Definition of Done) |
|---|---|---|
| **M1 — MCP Streamable HTTP + 7 Tools Mode B v2** | Thêm `POST /mcp` (JSON-RPC 2.0) vào `app/mcp_server.py` + `app/mcp_stdio.py`; thêm 7 tool vào `app/mcp_agent_tools.py`; nối `_run_mode_b_video` sang `assemble`. | `agy` CLI kết nối `http://127.0.0.1:8200/mcp`, chạy `tools/list` và test trọn chuỗi Mode B v2 (TDD ≥ 80%). |
| **M2 — 8 Custom Agents (`.agents/agents/`) + Permission Policy 1 Lần** | Tạo `.agents/mcp_config.json` + 8 file `.agents/agents/*.md` (`orchestrator` + 7 subagent); hướng dẫn/script cấu hình `Allow: mcp(nightmare-studio/*)` 1 lần. | Chạy thử `agy --agent orchestrator` ở terminal: PO chỉ giao 1 lệnh, Orchestrator tự gọi subagent `narrator` → `director` mà **không hỏi duyệt lặt vặt**. |
| **M3 — ACP Host (`app/acp/`)** | Viết `protocol.py`, `process.py`, `manager.py`, `router.py`; thêm bảng `acp_sessions`/`acp_events`; cài AST test cấm Studio Core import `app.acp`. | FastAPI `:8000` mở 1 phiên `agy acp --agent orchestrator`, stream SSE `message.delta`/`subagent.update`/`tool.call`, tự duyệt whitelist `trusted_studio`. |
| **M4 — Split-View UI tối giản (`/studio`)** | Thêm `web/src/app/studio/page.tsx`: Panel Trái (12-step stepper + Art Set RGBA + Clips MP4 + QC) & Panel Phải (**1 khung chat duy nhất với Orchestrator** + thanh tiến độ subagent). | Trên `localhost:3001/studio`, bấm 1 nút `[▶ Giao tập mới]`, xem Orchestrator chạy qua các subagent và artifact hiện trực tiếp bên trái. |
| **M5 — Chạy thật 1 tập Mode B v2 End-to-End** | Sản xuất thật 1 tập ngắn (~10–15 scene) bằng 1 câu giao cho Orchestrator trên `/studio`. | Ra `final_master_with_voiceover.mp4` + `final_short.mp4`, QC ≥ 8.0, lưu bằng chứng vào `docs/testing/`. |
