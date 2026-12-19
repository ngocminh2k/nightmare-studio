# Nightmare Studio — Agent ↔ Studio Contract

**Status:** Updated 2026-12-19 — 8 vai trò + Mode B v2 chuẩn hoá từ Mode C + ACP Workspace ([`MODE_B_ACP_ARCHITECTURE.md`](MODE_B_ACP_ARCHITECTURE.md))
**Traceability:** D-51…D-58, D-80…D-95, D-124…D-128, D-152…D-155, I-13…I-18 · R-AGT-xx, R-SF-xx, R-MODB-xx, R-DOM-xx

> Đây là tài liệu **quan trọng nhất** của đặc tả sau vòng 3. Trước đó, studio là chủ thể và agent là người gọi tool. Sau vòng 3, **agent là chủ thể** và studio là cơ chế thực thi.

---

## 0. Chuỗi 8 vai trò — 1 Orchestrator Tự Điều Phối Subagent Trong `agy` (D-87…D-92, D-124, D-125, cập nhật PO 2026-12-19)

Mỗi vai trò vẫn chạy trong **1 context window sạch và độc lập** (giữ nguyên mục tiêu D-87/D-89), nhưng **PO chỉ tương tác với DUY NHẤT `Orchestrator`**. **`Orchestrator` tự gọi 7 vai trò chuyên môn bằng native subagent của `agy`** (`.agents/agents/*.md` + `invoke_subagent`) — không bắt người dùng mở 8 phiên hay duyệt lặp lại nhiều lần (cập nhật D-91 cho Mode B v2). Mọi vai trò đều nộp sản phẩm vào Studio qua **MCP `:8200`** (có `require_role()` kiểm soát cứng) và ghi vết vào `agent_tasks` để Dashboard theo dõi & resume khi cần.

```text
Orchestrator → Narrator → Director → Acting Director → Artist → (Studio render/audio/assemble) → QC → Channel Manager → Publisher
                                                                                                  │         │
                                              QC trượt ──► về vai trò có lỗi ─────────────────────┘         │
                                              Thumbnail trượt ──► về Artist ────────────────────────────────┘
```

| # | Vai trò | Prompt | Làm gì | Cấm |
|---|---|---|---|---|
| 1 | **Orchestrator** | `AGENT_RUNBOOK.md` | Chọn chủ đề, điều phối, đọc metrics & `channel_learnings`, đổi chiến lược | Không làm thay vai trò khác |
| 2 | **Narrator** | `agents/narrator.md` | Nghiên cứu, nén **beats**, viết lời (đọc digest), **ghi canon + digest** | Không chia scene, không sinh ảnh |
| 3 | **Director** | `agents/director.md` | Chia scene 3–5s (bắt buộc `subject` + `environment`, D-152), trích **episode cast** (`role="entity"` + `aliases`), gán `shot_type`/`beat`/`mood` | Không viết lời, không gắn rig, không sinh ảnh |
| 4 | **Acting Director** | `agents/acting_director.md` | Đọc `list_mode_b_templates`, gán `rig_mode`, `camera_motion`, `tension_level`, `active_joints`, đặt hàng `required_action_asset` & `novel_action_template` (D-124, D-128) | Không viết lời, không vẽ ảnh, không quyết QC |
| 5 | **Artist** | `agents/artist.md` | Đọc `get_art_set_plan` (tận dụng ảnh tái dùng), sinh ảnh RGBA Nano Banana 3 (nhân vật, biến thể hành động, thực thể, cụm nền), code `action_*.html`, override `scene_specs` đặc biệt | Không viết lời, không chia scene, không quyết QC |
| 6 | **QC** | `agents/qc.md` | Chấm sáng tạo bằng vision theo rubric 5 trục + Evidence Rule, định tuyến scene trượt | Không tự sửa, không đổi chiến lược |
| 7 | **Channel Manager** | `agents/channel_manager.md` | Phản biện Thumbnail A/B (`Left-Text -> Right-Subject`), Title/SEO đối chiếu đối thủ (D-125); theo dõi checkpoint 12h/24h/48h & ghi `channel_learnings` | Không viết lời, không tự quyết QC nội dung |
| 8 | **Publisher** | `agents/publisher.md` | Sinh `.srt`, đóng gói metadata, lên lịch & xuất bản (sau khi QC + Channel Manager pass) | Không quyết pass/fail |

**Ba ranh giới bất di bất dịch (D-88):**
1. Chỉ **Orchestrator** đọc metrics và đổi chiến lược.
2. Chỉ **QC** quyết pass/fail phần sáng tạo.
3. **Không vai trò nào** đổi `lore` / `narrative_identity` / `art_direction` / `protagonist` (I-5).

**Điều phối:** qua `agent_tasks` (studio ghi → vai trò `claim` → làm → nộp). Không vai trò nào tự giao việc cho vai trò khác (D-91).

---

## 1. Mô hình mới

```
┌─────────────────────────────────────────────────────────────┐
│  Antigravity agent (bộ não sáng tạo)                        │
│  · viết lời (không có LLM nào khác trong studio)            │
│  · chia storyboard                                           │
│  · sinh ảnh (Nano Banana 3)                                  │
│  · sinh thumbnail / title / description                      │
│  · phán đoán chất lượng (có vision)                          │
│  · viết spec.json cho Mode B                                │
│  · điều chỉnh chiến lược sau khi đọc metrics                │
└────────────────────────┬────────────────────────────────────┘
                         │  MCP (giao diện DUY NHẤT, D-55)
                         │  · studio → agent: trạng thái, việc cần làm
                         │  · agent → studio: lời, storyboard, ảnh, đánh giá
                         ▼
┌─────────────────────────────────────────────────────────────┐
│  Nightmare Studio (cơ chế thực thi + trạng thái)             │
│  · render video (Flow image-to-video | HyperFrames)          │
│  · TTS narration + voice profile                             │
│  · music / SFX / mix                                         │
│  · assemble master + 9:16 short                              │
│  · quality gate CƠ HỌC (duration, loudness, file, ratio)     │
│  · budget tracker (credit Flow, quota ảnh, re-render 30%)    │
│  · publish theo lịch                                         │
│  · thu thập metrics                                          │
│  · lưu trạng thái + quyết định của agent vào DB             │
└─────────────────────────────────────────────────────────────┘
```

**Studio không bao giờ gọi agent.** Agent không bao giờ đọc DB trực tiếp, không đọc log rác.
**Chỉ `Orchestrator` điều phối 7 subagent chuyên môn qua `invoke_subagent` trong `agy`** (cập nhật D-91, 2026-12-19) — các vai trò chuyên môn (Narrator, Director, Acting Director, Artist, QC, Channel Manager, Publisher) **không** gọi ngang nhau mà luôn báo cáo lại `Orchestrator` và ghi vết qua `agent_tasks`.

## 2. Chia đôi trách nhiệm (D-54, cột vai trò bổ sung D-88)

| Việc | Agent (Antigravity) | Vai trò | Studio |
|---|---|---|---|
| Chọn chủ đề | ✅ chọn, ghi lý do + bằng chứng | Orchestrator | lưu log |
| Viết lời | ✅ | Narrator | lưu |
| Chia scene | ✅ ghi `shot_type`, `beat`, `mood`, `duration` | Director | lưu, kiểm tra ràng buộc (3–5s) |
| Sinh ảnh | ✅ (Nano Banana 3) | Artist | **nhận & lưu**, không tự sinh |
| Sinh video | ❌ | — | ✅ (Flow / HyperFrames) |
| Voice / nhạc / SFX | chọn voice + track + SFX theo beat | Narrator/Director | ✅ render + mix |
| Assemble | ❌ | — | ✅ |
| Thumbnail / title / desc | ✅ sinh | Publisher | ✅ đóng gói |
| Đánh giá chất lượng **sáng tạo** | ✅ (có vision) | **QC** | — |
| Đánh giá chất lượng **cơ học** | ❌ | — | ✅ (blind heuristic) |
| Quyết định re-render | ✅ đánh dấu scene trượt | QC | ✅ **đếm** tổng thời lượng re-render + ghi log (**không chặn**) — D-66, D-67 |
| Ghi canon + digest | ✅ | Narrator | lưu |
| Lên lịch publish | ✅ đề xuất thời điểm | Publisher | ✅ thực thi đúng giờ |
| Publish | ❌ | — | ✅ upload YouTube |
| Thu thập metrics | đọc | Orchestrator | ✅ thu thập + lưu |
| Đổi chiến lược | ✅ đề xuất + tự áp | **Orchestrator** | lưu config + decision log |

## 3. Cấm

| # | Cấm | Nguồn |
|---|---|---|
| 1 | **Studio Execution Engine** (`jobs.py`, `mode_b.py`, `mode_c_pipeline.py`) gọi `agy -p` / `agy acp` để thay LLM backend | D-53 & Google ToS §6 |
| 2 | Mode B có provider LLM viết lời (9Router trong `rewrite`/`storyboard`) *(Mode C là nhánh riêng dùng `GEMINI_API_KEY` / `router_text`)* | D-52, I-15 |
| 3 | Mode B có provider sinh ảnh tự động thay Artist | D-52, D-58, D-62 |
| 4 | Agent đụng DB trực tiếp hoặc đọc log rác | D-55 |
| 5 | Studio Core tự gọi agent (tầng **ACP UI Host** ở `/studio` chỉ là giao diện để *người dùng* tương tác trực tiếp với `agy acp` giống T3 Code, cách ly hoàn toàn với Studio Core — xem [`MODE_B_ACP_ARCHITECTURE.md`](MODE_B_ACP_ARCHITECTURE.md) §1.2) | D-55 |

## 4. MCP tool surface — studio → agent

Các tool agent dùng để **đọc trạng thái** và **biết việc cần làm**:

| Tool | Mục đích |
|---|---|
| `list_pending_tasks` | Việc nào studio đang chờ agent (thiếu ảnh, cần QC, cần đổi chiến lược) — **lọc theo vai trò** (D-89) |
| `get_episode_context` | Script, storyboard, canon, bible, metrics của tập hiện tại |
| `get_character_digest` | **Trí nhớ nhân vật** (D-83): các mục `status='current'` của 1 nhân vật / cả Project. **Đây là thứ Narrator đọc khi viết** — không phải canon |
| `get_digest_entry_history` | Tra lại mục `superseded` theo `episode_id` / `scene_numbers` (D-85) — dùng khi cần callback/hồi tố |
| `get_project_bible` | Lore, protagonist, characters, art direction, voice profile |
| `get_strategy` | Chiến lược hiện hành (đọc từ `project_strategy`) — **chỉ Orchestrator** |
| `update_strategy` | Ghi chiến lược (kèm rationale + evidence) — **chỉ Orchestrator** |
| `get_metrics` | Metrics nội bộ + đối thủ để agent ra quyết định — **chỉ Orchestrator** |
| `submit_qc_verdict` | Agent nộp kết quả đánh giá: pass / fail + danh sách scene trượt — **chỉ QC** |
| `claim_task` / `submit_task` | Vai trò nhận việc và trả kết quả (D-89, D-91) |

## 5. MCP tool surface — agent → studio

Các tool agent dùng để **nộp sản phẩm**:

| Tool | Input chính | Ý nghĩa |
|---|---|---|
| `create_episode` | `project_id`, `title`, `source_url`, `content_angle` | Mở tập mới (D-26: agent tự quyết) |
| `save_script` | `episode_id`, `script_md` | Lời đã viết |
| `save_storyboard` | `episode_id`, `scenes[]` | Chia scene: `scene_number`, `narration`, `shot_type`, `beat`, `mood`, `target_duration`, `image_prompt`, `motion_prompt` |
| `upsert_starting_frame` | `episode_id`, `scene_number`, `image_bytes` hoặc `image_path`, `prompt`, `model` | **Ảnh do agent sinh** (D-56) |
| `upsert_spec` | `episode_id`, `scene_number`, `spec_json` | Cho Mode B (agent viết code) |
| `submit_package_metadata` | `episode_id`, `title`, `description`, `tags`, `thumbnail_bytes` | Metadata + thumbnail (Publisher) |
| `request_render` | `episode_id`, `scene_numbers[]` | Yêu cầu render lại (dùng cho re-render sau QC) |
| `schedule_publish` | `episode_id`, `planned_for` | Lên lịch (Publisher) |
| `save_canon_entries` | `episode_id`, `entries[]` | Canon append-only sau khi `published` (Narrator) |
| `save_character_digest` | `episode_id`, `entries[]` | Digest: `event`/`cause`/`outcome`/`where` + `status` (Narrator) — D-84, D-85 |
| `log_decision` | `decision_type`, `rationale`, `evidence_json`, `evidence_strength` | Bắt buộc cho mọi quyết định (D-24, R-PIPE-03) |

**Contract ổn định:** chữ ký tool không đổi giữa các lần iterate (D-55). Thêm tool = version bump.

## 6. ảnh — cơ chế bàn giao (D-56, D-58, **D-62**)

```
agent: sinh ảnh (Nano Banana 3 trong Antigravity)
   ↓  upsert_starting_frame(scene_number, bytes)
studio: ghi starting_frames
        provider='antigravity'  model='nano-banana-3'
        submitted_by='agent'    submitted_at=now
        path=assets/<episode>/scene-NNN.png
   ↓
studio: dùng đúng ảnh đó làm input của
        Mode B → lớp trong template.html
        (Mode A không dùng ảnh này — D-62)
```

**Phạm vi (đã đổi ở vòng 5 — D-62):** cơ chế bàn giao dưới đây áp dụng cho **MODE B**. **Mode A đã đảo chiều: ảnh do studio tự gọi Google Flow** (`POST /api/flow/generate-image`, model Nano Banana `BELUGA`) — agent **không** nộp ảnh cho Mode A nữa.

```
MODE A (D-62 — ảnh do studio gọi Flow):
studio: build_nanobanana_image_prompt(scene)
   ↓  POST /api/flow/generate-image  (model=BELUGA, aspect=16:9, count=1)
        + character_media_ids (giữ nhất quán nhân vật)
   ↓  (auto-rotate account khi dính quota error)
studio: scene-NNN.png  →  image-to-video (Omni 1.2)

MODE B (D-56/D-61 — ảnh do agent nộp):
agent: sinh ảnh (Nano Banana 3 trong Antigravity)
   ↓  upsert_starting_frame(scene_number, bytes)
studio: ghi starting_frames
        provider='antigravity'  model='nano-banana-3'
        submitted_by='agent'    submitted_at=now
        path=assets/<episode>/scene-NNN.png
   ↓
studio: dùng ảnh đó làm lớp trong template.html
```

**Vòng 6 (D-68, D-69, D-79):** ảnh Mode B là **nguyên liệu**, không phải ảnh khung hình.
- Agent sinh **bộ nhân vật + bộ nền tái dùng theo Project** (không nhân với số scene).
- Ảnh sinh ra là **RGBA PNG nền trong suốt thật** (Nano Banana 3 `gemini-nano-banana-3`, `v1beta`, `response_format.background` = `transparent`) ⇒ code ghép trực tiếp, **không** cần tách nền thủ công.
- Bám D-05: protagonist cố định, không AI đổi ngoại hình giữa các tập.

**Vòng 7 (D-80, D-81) — quy mô bộ ảnh Mode B:**
- **12 nhân vật có hồ sơ**: 1 protagonist + 1 phản diện chính + 10 nhân vật phụ, **có quan hệ với nhau** — không phải bộ ảnh trang trí.
- **Số nền chưa chốt** — đề xuất theo truyện, chốt sau tập Mode B đầu. Vì bộ nền tái dùng theo Project nên con số này **không nhân theo số scene** → rẻ, không chặn.
- Ảnh nhân vật = **PNG RGBA nền trong suốt** để code ghép trực tiếp (không phải "nhân vật trong nền").

**Hệ quả (sau D-62):**
- **Nguồn ảnh TÁCH THEO MODE, không còn thống nhất.** Mode A: ảnh Flow (Nano Banana 2.1 / `BELUGA`). Mode B: ảnh Antigravity (Nano Banana 3). ⇒ **2 look khác nhau**, không phải 1 visual universe chung.
- **Quota ảnh KHÔNG còn chung** (I-17 hủy): Mode A hao quota ảnh Flow + credit video Flow; Mode B hao quota ảnh Antigravity — nhưng số ảnh **rất ít** (bộ nhân vật + bộ nền tái dùng theo Project, D-68/D-79).
- **Studio vẫn không có provider ảnh riêng ngoài provider đã cấu hình** (D-52, D-70): ảnh Mode A đi qua provider ảnh (mặc định Google Flow — **Flow chỉ là 1 option**, `configured_media_provider()` có sẵn 6 mode).

**Rủi ro & cách xử lý (D-60, OQ-16 **đã đóng**):** studio **không** có provider ảnh dự phòng. Nếu agent lỗi hoặc hết quota ảnh:
- Tập → `status='blocked'`, `blocked_reason='image_quota_exceeded'` (hoặc `missing_frames` nếu agent chưa nộp đủ).
- Scene chưa có ảnh = `pending` (**không** phải `failed`).
- **Chờ quota hồi rồi làm tiếp** — `blocked` là trạng thái **tạm thời, resume được**, không phải fail vĩnh viễn.
- Studio **không** tự sinh ảnh thay bằng provider nào (D-52, D-58).

> **Vòng 5 (D-62):** nhánh "Flow sinh ảnh" **đã mở cho Mode A**. Pool quota ảnh Flow là **riêng**, theo Google account, có account rotation — và **không** dùng credit video (1 credit/giây).

**Hình thức nộp (D-61):** agent gửi **bytes** (base64) qua MCP — không path, không prompt để studio gọi API ảnh.

## 7. QC — tách đôi (I-16, D-65…D-67)

| Lớp | Ai chấm | Kiểm tra gì | Ngưỡng |
|---|---|---|---|
| **Sáng tạo** | **Vai trò QC** (có vision) | Hình đúng không, nhịp, kịch bản, chất lượng câu chuyện | Theo **rubric** (D-75) |
| **Cơ học** | Studio (`app/quality_gate.py`) | duration, loudness, clip ≤10s, file tồn tại, tỉ lệ đúng, master không im lặng | 8.0 (config) |

**Ai quyết: AGENT** (D-65). PO: *"agent quyết . phải xây rubric trước"*.

- **Rubric là điều kiện tiên quyết.** Rubric do **agent đề xuất → PO duyệt một lần** → bản chuẩn nằm ở **`docs/product/agents/qc.md`** (vì QC là vai trò duy nhất dùng nó), version trong Git (D-75, D-92). Sau đó agent tự chấm mỗi tập, **không cần PO**.
- Điểm 5 dimension của studio là **dữ liệu đầu vào** cho agent, **không** phải quyền phủ quyết.
- **Re-render 30% KHÔNG còn là ngưỡng chặn** (D-66). 30% là **mức bình thường (baseline)** để so sánh. Vượt 30% → **ghi log + tiếp tục** — mục đích là thu thập dữ liệu "vì sao bị chấm hỏng" để cải thiện hướng dẫn prompt ở các tập sau.
- **Agent đánh dấu scene trượt, studio đếm** (D-67). Studio giữ bộ đếm tổng thời lượng re-render và ghi log; **không** tự chặn.

## 8. Publish — không cần agent online (I-13)

Agent chuẩn bị trọn gói publish tại thời điểm sáng tạo (title, description, thumbnail, tags, thời điểm lên lịch). Studio giữ `schedule_publish` + `publish` job, tự upload đúng giờ. ⇒ D-36 giữ được.

## 9. Vòng lặp học — Antigravity routine (I-14, I-19, D-59; OQ-15 **đã đóng**)

**Đã chốt (D-59):** Antigravity **có** hệ thống routine. Nhưng có **hai loại**, chỉ một loại dùng được:

| Cơ chế | Chạy ở đâu | Chạm được studio local? | Quyết định |
|---|---|---|---|
| **`/schedule`** — timer 1 lần hoặc **cron 5-field**, chạy nền trong **chính conversation hiện tại** (`MaxIterations`, `IsDaemon`) | **Local** (App / CLI / IDE) | ✅ **CÓ** — local surface kết nối được MCP HTTP `http://127.0.0.1:8200/mcp` (Streamable HTTP); config `~/.gemini/config/mcp_config.json` hoặc `<workspace>/.agents/mcp_config.json` | ✅ **Dùng đường này** cho mọi routine cần studio |
| **`/automation`** — lịch lặp (hourly/daily/weekly/custom cron, IANA TZ `CRON_TZ`), mỗi run = conversation mới, mặc định **paused**, có **Run Now** | **Cloud** ("Remote Agents" của Google) | ❌ **KHÔNG** — môi trường cloud không có đường tới server bind `127.0.0.1` | ❌ **Không dùng** cho tác vụ cần studio |

**Cơ chế chạy không giám sát (unattended):** quy tắc `Deny > Ask > Allow`; ở chế độ unattended mọi hành động **cần approval bị auto-deny**. ⇒ Routine chỉ được gọi những tool **đã được grant** (ví dụ `mcp(<server>/<tool>)`) và **không** được làm việc phá huỷ.

**Hệ quả thẳng cho PO (I-19):** *"AI tự cải thiện"* **vẫn bám phiên** — nhưng đã **lên lịch** (cron) thay vì cần user thao tác. Điều kiện: **giữ một phiên Antigravity local sống**. Hết phiên ⇒ routine không chạy ⇒ việc nằm trong hàng đợi `agent_tasks` chờ phiên sau.

**Bố cục đề xuất (routine):**

| Cron (IANA TZ) | Routine | Tool MCP |
|---|---|---|
| `0 */6 * * *` | Quét `agent_tasks` → xử lý task `pending` | `list_pending_tasks` |
| `30 3 * * *` | Rà soát metrics 3 tập gần nhất → đề xuất đổi chiến lược | `get_metrics`, `get_strategy`, `update_strategy`, `log_decision` |
| `0 4 * * 1` | Rà soát kênh đối thủ (Firecrawl) | `get_metrics` |

> Tất cả mốc giờ nằm ở **config** (`config/strategy.yaml` + `project_strategy`) theo §2.10 của `PRODUCT_DECISIONS.md`, không hardcode.

## 10. Rủi ro

| Rủi ro | Giảm thiểu |
|---|---|
| Agent lỗi → tập kẹt thiếu ảnh | Studio `blocked` + `blocked_reason` rõ ràng; **đợi quota hồi rồi resume** (D-60) |
| Vòng học không tự chạy | `/schedule` cron trong phiên **local** (D-59); nói rõ giới hạn "bám phiên" với user (I-19) |
| Template explosion (agent viết template mới mỗi scene) | **Đã chấp nhận** (D-73): agent tự tạo template, lưu `templates/mode_b/` versioned; studio giữ **hợp đồng** (tên lớp + quy tắc compose + định nghĩa lỗi — D-76) |
| Mất visual universe khi nhiều template lệch style (D-31) | **Đã chấp nhận có chủ đích** (D-77): giải bằng đo **retention YouTube thật** rồi dùng cái hiệu quả. Chưa có API → dùng QC nội bộ để sàng lọc, chưa kết luận (D-78) |
| Agent chấm QC không có rubric | Rubric là điều kiện tiên quyết (D-65, D-75) — chưa có rubric thì chưa cho agent quyết QC |
| Agent nộp ảnh sai kích thước / sai scene | Studio validate (kích thước, scene có tồn tại, dpi) rồi mới nhận |
| Studio ngầm gọi lại provider ảnh | Cấm rõ ràng (D-52, D-58); test khẳng định zero call image provider |
| Quota ảnh cạn | **Số ảnh/tập Mode B nay rất ít** — bộ nhân vật + bộ nền tái dùng theo Project (D-79, D-80); **không** nhân với số scene. Hết quota ⇒ `blocked` chờ hồi (D-60). Vẫn cần đo quota thật ở tập Mode B đầu |
| **Tập sau "quên" tập trước** | **Đã gọi tên nguyên nhân gốc**: `canon_entries` append-only ⇒ đọc hết để viết tập sau vỡ context. Đã tách **2 tầng**: canon (audit) + **`character_digest_entries`** (trạng thái hiện tại, `current`/`superseded`) (D-82…D-86). Narrator đọc digest, không đọc toàn bộ canon |
| **1 context làm hết → nhiễu chéo, tốn token** | Đã tách 6 vai trò, mỗi vai trò 1 context riêng, giao qua `agent_tasks` (D-87…D-91) |
| **Agent tự gọi agent (ẩn)** | Cấm — chỉ Orchestrator + `agent_tasks` là kênh điều phối (D-91) |
| **Template Mode B thiếu lớp bắt buộc** | Studio validate **4 điều kiện bắt buộc** (`background` + `character` + `data-start`/`data-duration`/`z-index` mỗi lớp + `data-composition-id`/`data-width`/`data-height`), thiếu ⇒ fail rõ ràng (D-76, D-95) |
