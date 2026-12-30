# Nightmare Studio — Product Spec Index

**Trạng thái:** Draft — chờ Product Owner review · 2026-12-14
**Nguồn quyết định:** [`PRODUCT_DECISIONS.md`](PRODUCT_DECISIONS.md)

---

## Đọc theo thứ tự nào

| # | Tài liệu | Dành cho | Mô tả |
|---|---|---|---|
| 0 | [`PRODUCT_DECISIONS.md`](PRODUCT_DECISIONS.md) | Tất cả | Decision log: **D-01…D-115** (115 quyết định đã chốt), 9 mâu thuẫn đã reconcile, **không còn câu hỏi chặn implement**. **Đọc đầu tiên.** |
| 0a | [`HANDOFF_PROMPT_V2.md`](HANDOFF_PROMPT_V2.md) | Agent | **BÀN GIAO MỚI (2026-12-14)** — trạng thái vòng 8 đã implement + **6 mảng còn lại** (Mode B renderer · MCP tool surface · nối pipeline · bộ ảnh · publish · analytics) + prompt bắt đầu. [`HANDOFF_PROMPT.md`](HANDOFF_PROMPT.md) là bản cũ. |
| 1 | [`PRODUCT_BRIEF.md`](PRODUCT_BRIEF.md) | PO | Sản phẩm là gì, ai dùng, ranh giới, rủi ro |
| 2 | [`USER_JOURNEYS.md`](USER_JOURNEYS.md) | PO | 7 hành trình, ma trận ai làm gì |
| 3 | [`PRODUCT_REQUIREMENTS.md`](PRODUCT_REQUIREMENTS.md) | PO + dev | requirement có ID, ưu tiên, traceability |
| 4 | [`DOMAIN_MODEL.md`](DOMAIN_MODEL.md) | Dev | Entity, field, quan hệ, state machine, ràng buộc toàn vẹn, migration plan |
| 5 | [`PRODUCTION_WORKFLOW.md`](PRODUCTION_WORKFLOW.md) | Dev | 13 bước pipeline, xử lý lỗi, chốt chặn vận hành |
| 6 | [`TWO_MODE_ARCHITECTURE.md`](TWO_MODE_ARCHITECTURE.md) | Dev | Mode A vs Mode B, interface chung, template Mode B, nguồn ảnh Mode B |
| 6-B | [`MODE_B_ACP_ARCHITECTURE.md`](MODE_B_ACP_ARCHITECTURE.md) | PO + dev | **MỚI (2026-12-19) — Mode B v2 + ACP Workspace:** **1 Orchestrator duy nhất** tự gọi 7 subagent trong `agy` (`.agents/agents/*.md` + `invoke_subagent`), cấu hình quyền 1 lần (`Allow: mcp(nightmare-studio/*)`), ACP Host (`app/acp/`), MCP `:8200` Streamable HTTP, Split-View `/studio` tối giản, **chuẩn hoá workflow Mode C vào Mode B (12 bước + 7 MCP tool mới)** |
| 6-C | [`MODE_C_ARCHITECTURE.md`](MODE_C_ARCHITECTURE.md) | PO + dev | **ĐÃ HIỆN THỰC:** Mode C tự trị — code + LLM gọi Gemini API / 9Router trực tiếp, 8 bước + `llm_call_traces` |
| 6-D | [`MODE_A_FLOW_QUOTA_SPEC.md`](MODE_A_FLOW_QUOTA_SPEC.md) | PO + dev | **ĐÃ HOÀN THIỆN SPEC (D-156, 2026-12-30):** Mode A ưu tiên Google Flow — video không fallback (chờ quota `flow_quota_wait:video:<until>` tự resume), ảnh opaque fallback `muse-image-2.0`, quota worker + daily scheduler in-flight; code tạm dừng, cleanup `666382b2` chưa chạy |
| 6a | [`PLATFORM_ARCHITECTURE.md`](PLATFORM_ARCHITECTURE.md) | PO + dev | **ĐÃ CHỐT — D-96…D-107:** bỏ gate từ khoá trong code (rules-as-data) · provider registry cắm được · song song theo tài nguyên (nhiều tập cùng lúc) · stack Python (Rust = cột mốc) · **UI đủ 8 route** + SSE |
| 6b | [`TTS_PROVIDER_SPEC.md`](TTS_PROVIDER_SPEC.md) | Dev | **ĐÃ CHỐT — D-103, D-104:** TTS cắm **bất kỳ endpoint** qua `config/tts.yaml` · 3 adapter kind · DSP tách rời provider · **không bao giờ** fallback pink noise/silence |
| 7 | [`ANALYTICS_LEARNING_LOOP.md`](ANALYTICS_LEARNING_LOOP.md) | PO + dev | Metrics, đối thủ, ngưỡng bằng chứng, điều Agent được/không được đổi |
| 8 | [`UI_UX_SPEC.md`](UI_UX_SPEC.md) | Dev + designer | 8 route, wireframe, quy tắc kỹ thuật, accessibility |
| 9 | [`AGENT_RUNBOOK.md`](AGENT_RUNBOOK.md) | Agent | Runbook vận hành — **Orchestrator** + nguyên tắc chung + chuỗi 6 vai trò |
| 9a | [`agents/`](agents/) | Agent | **Prompt riêng từng vai trò** (D-92): `narrator.md` · `director.md` · `artist.md` · **`qc.md` (kèm rubric)** · `publisher.md` |
| 9b | [`AGENT_STUDIO_CONTRACT.md`](AGENT_STUDIO_CONTRACT.md) | Agent + dev | **Hợp đồng agent ↔ studio**: 6 vai trò, trách nhiệm, MCP tool hai chiều, luồng nộp ảnh, QC split, rủi ro |
| 10 | [`ACCEPTANCE_CRITERIA.md`](ACCEPTANCE_CRITERIA.md) | Dev + PO | Tiêu chí kiểm chứng được, định nghĩa "v1 xong" |

## Câu hỏi đã đóng

| ID | Kết luận |
|---|---|
| ~~OQ-01~~ | Mode B lấy starting frame từ **Nano Banana 3 của Antigravity** (không dùng credit Flow). claude-animation-skills vẽ procedural bằng code, **không** phải nguồn ảnh — ta chỉ mượn pipeline `spec → template → render`. |
| ~~OQ-02~~ | **Firecrawl** (đã có sẵn). YouTube Data API deferred — chưa có key. |
| ~~OQ-03~~ | Không có ngân sách cụ thể. Target **~15 phút**, **1 credit/giây**, **re-render 30% là baseline** (không chặn — D-66). **QC tự động chưa tồn tại → phải xây.** |
| ~~OQ-04~~ | **16:9 dài (chính) + 9:16 short** (cắt từ clip có sẵn). Không format thứ 3. |
| ~~OQ-05~~ | Agent **được** sửa source, nhưng **chiến lược thuộc config**. Ranh giới: [`PRODUCT_DECISIONS.md` §2.10](PRODUCT_DECISIONS.md). |
| ~~OQ-06~~ | **MCP là giao diện DUY NHẤT** giữa agent và studio (D-55). |
| ~~OQ-07~~ | **Không có LLM nào viết lời trong studio** — Antigravity agent tự viết (D-52). |
| ~~OQ-08~~ | **Đóng theo hướng khác:** `agy -p` bị **cấm** (D-53); studio không có provider ảnh riêng ngoài Flow (D-52, D-62); Mode B agent tự sinh ảnh rồi nộp qua MCP (D-51, D-57). |
| ~~OQ-15~~ | **Antigravity CÓ hệ thống routine** — `/schedule` (cron 5-field) trong phiên **local**, chạm được MCP studio local `http://127.0.0.1:8200/mcp`. `/automation` (cloud) **không** chạm được studio local ⇒ không dùng. Vòng học tự động chạy **khi còn phiên local mở** (D-59, I-19). |
| ~~OQ-16~~ | **Không** provider ảnh dự phòng. Hết quota ảnh → tập `blocked` (`image_quota_exceeded`) → **đợi quota hồi rồi làm tiếp**, resume được, không fail vĩnh viễn (D-60). |
| ~~OQ-17~~ | Agent nộp ảnh qua MCP bằng **bytes** (base64) (D-61). |
| ~~OQ-09~~ | **Đã đóng (vòng 6):** Mode B dùng **bộ nhân vật + bộ nền tái dùng theo Project** — số ảnh/tập không còn nhân với số scene. Ảnh có **nền trong suốt thật** (Nano Banana 3). Vẫn cần đo quota thật ở tập Mode B đầu (D-68, D-69, D-79). |
| ~~OQ-10~~ | **Đã đóng (vòng 6):** **Agent quyết QC cuối cùng**, theo **rubric** (agent đề xuất → PO duyệt 1 lần → nằm trong `AGENT_RUNBOOK.md`). Điểm 5 dimension của studio = dữ liệu đầu vào, không phải quyền phủ quyết (D-65, D-75). |
| ~~OQ-11~~ | **Đã đóng (vòng 6):** **Agent đánh dấu scene trượt, studio đếm.** **30% KHÔNG còn chặn** — là baseline để so sánh; vượt → **log + tiếp tục** để thu thập dữ liệu lỗi (D-66, D-67). |
| ~~OQ-12~~ | **Đã đóng (vòng 6):** **Có** lớp config trung gian — `config/strategy.yaml` (mặc định toàn cục, trong Git) + bảng `project_strategy` (đè theo Project). YAML trước, DB đè sau (D-71). |
| ~~OQ-13~~ | **Đã đóng (vòng 6):** **9:16 có narration riêng do agent viết** — không cắt lại lời 16:9, không chỉ hình + nhạc (D-72). |
| ~~OQ-14~~ | **Đã đóng (vòng 6):** **Agent tự tạo template Mode B** (không dùng template trong skill), lưu `templates/mode_b/` versioned; **studio giữ hợp đồng** (tên lớp + quy tắc compose + định nghĩa lỗi). Tiêu chí chọn = **retention YouTube thật** (D-73, D-74, D-76). |

## 2 câu hỏi đã đóng ở vòng 7

| ID | Câu hỏi | Chặn requirement nào |
|---|---|---|
| ~~OQ-24~~ | ~~Số nhân vật / số nền trong bộ Mode B~~ — **Đã đóng (vòng 7):** **12 nhân vật có hồ sơ** = 1 protagonist + 1 phản diện chính + 10 nhân vật phụ, có quan hệ. **Số nền để ngỏ** — đo sau tập đầu, không chặn (D-80, D-81) | R-CHR-01, R-SF-11 |
| ~~OQ-25~~ | ~~Trường nào bắt buộc, trường nào tuỳ chọn trong contract template~~ — **Đã đóng (vòng 7):** bắt buộc = `background` + `character` + (`data-start`/`data-duration`/`z-index` mỗi lớp) + (`data-composition-id`/`data-width`/`data-height`); tuỳ chọn = `foreground`/`camera`/`transition`/`motion`/`fx`/`audio`/`variables` (D-94, D-95) | R-MODB-12 |

## Không còn câu hỏi chặn implement

**Tất cả OQ đã đóng.** OQ-24 và OQ-25 đóng ở vòng 7.

### 2 việc PO còn phải làm (không phải OQ)

| Việc | Ai | Trạng thái | Chặn |
|---|---|---|---|
| **Cấp YouTube OAuth credential** | PO | **Đang chuẩn bị** — code đọc metrics + OAuth **đang dựng** (vòng 8, `app/youtube_metrics.py`, stdlib, không thêm dependency). Chỗ đọc env đã có sẵn (`app/providers.py:75-76`) | AC-G-05/06, tiêu chí chọn template Mode B (D-78) |
| ~~**Duyệt rubric QC 1 lần**~~ | PO | **✅ ĐÃ DUYỆT 2026-12-14** — bản chuẩn [`agents/qc.md` §4](agents/qc.md); bản máy đọc `app/qc_rubric.py` | ~~R-QC-01, AC-I3-05~~ (D-75) |
| **Chốt số nền Mode B** | Đo sau tập đầu | Chưa chốt — **không chặn** (bộ nền tái dùng theo Project) | — (D-81) |

> Đã đóng ở vòng 7: OQ-24, OQ-25. Đã đóng ở vòng 6: OQ-09…OQ-14. Đã đóng ở vòng 5: OQ-18. Đã đóng ở vòng 4: OQ-15…OQ-17.
>
> **HyperFrames CLI: đã cài + xác minh bằng chạy thật** (v0.10.41, `doctor` pass, render mp4 27.6 KB) — **không còn là điều kiện chặn** (D-93).


## Con số chốt (vòng 2)

| Chỉ số | Giá trị |
|---|---|
| Thời lượng tập | ~15 phút (config) |
| Đơn giá Mode A | 1 credit/giây → ~900 credit/tập |
| Hạn mức re-render QC | 30% thời lượng tập (≈270 s) |
| Format | 16:9 (chính, luôn bật) + 9:16 (hậu kỳ cắt) |
| Runtime | **Antigravity agent** — 6 vai trò, mỗi vai trò 1 phiên riêng (D-87…D-92) |
| Giao tiếp | **MCP là kênh DUY NHẤT** (D-55) — studio không bao giờ gọi agent |
| Ảnh | **Tách theo mode (D-62):** Mode A → **Google Flow** sinh ảnh (Nano Banana `BELUGA`, studio tự gọi) · Mode B → **agent** sinh (Nano Banana 3) → nộp MCP (bytes) → studio lưu |
| Bộ ảnh Mode B | **12 nhân vật có hồ sơ** (1 protagonist + 1 phản diện chính + 10 nhân vật phụ, có quan hệ) + bộ nền tái dùng theo Project. Số nền đo sau tập đầu (D-79, D-80, D-81) |
| Runtime agent | **6 vai trò** — Orchestrator · Narrator · Director · Artist · QC · Publisher. Mỗi vai trò 1 context riêng, giao qua MCP `agent_tasks`, **không** agent gọi agent (D-87…D-92) |
| Trí nhớ nhân vật | **2 tầng:** canon (append-only, audit) + **digest** (trạng thái hiện tại). Mỗi mục digest ghi **gặp gì / vì sao / kết quả / ở đâu**. Agent viết tập sau dựa trên digest ⇒ không thể "quên" (D-82…D-86) |
| Routine agent | `/schedule` cron trong phiên **local** Antigravity (D-59) — `/automation` cloud không chạm được studio local |
| HyperFrames | **v0.10.41 đã cài**, `doctor` pass, render mp4 thật thành công. Thứ tự vẽ do CSS `z-index`, **không** phải `data-track-index` (D-93, D-94) |
| Cấm | `agy -p` (D-53) · LLM viết lời trong studio (D-52) · provider ảnh **riêng** trong studio — ngoài Google Flow của Mode A (D-52, D-62) · agent gọi agent (D-91) |

## Phát hiện quan trọng từ verify repo (2026-12-13)

**Auto-pipeline hiện đang chặn cứng ở bước video** — và nguyên nhân nằm ở code Phase 1 chưa commit:

- `app/jobs.py:827-835` + `app/production.py:79` chặn video nếu chưa approve **mọi** starting frame.
- Nhưng `generate_starting_frame()` (`app/media.py:261`) **không có caller nào**; không có `INSERT INTO starting_frames` ở bất kỳ đâu; bảng có **0 row**.
- ⇒ `are_all_starting_frames_approved()` luôn `False` ⇒ `resume()` luôn dừng ở `audio_ready`, **không bao giờ chạy job video**.
- Ngoài ra `_run_video` đọc `scene["asset_path"]` (ảnh upload thủ công), không đọc `starting_frames.path` — hai cấu trúc song song chưa gắn vào nhau.

Ngoài ra: `GoogleFlowKitMediaProvider` **có** tồn tại (`app/media.py:1446`) và là provider đang chạy thật — audit cũ nói ngược lại là sai.

Chi tiết đầy đủ: [`PRODUCT_DECISIONS.md` §3–4](PRODUCT_DECISIONS.md).

## Thứ tự triển khai đề xuất (sau khi duyệt)

| Phase | Nội dung | Requirement |
|---|---|---|
| **P0 — Gỡ chặn + nền tảng domain** | Bỏ approval gate · bật starting-frame thật · bảng domain mới + migration · state machine tự tiến | R-PIPE-02, R-SF-01…03, R-DOM-01…06 |
| **P1 — Agent runtime + background worker** | Vòng lặp agent · decision log · scheduler · kill switch · budget cap · **lớp config trung gian** · MCP headless | R-AGT-01…07, R-CONTROL-05, R-PIPE-04…07 |
| **P1.5 — Nối agent ↔ studio qua MCP** | Tool `save_script` / `save_storyboard` / `upsert_starting_frame` / `upsert_spec` / `submit_qc_verdict` · hàng đợi `agent_tasks` | R-PIPE-10…13, R-SF-06, R-AGT-08 (OQ-09) |
| **P2 — Mode B** | Template comic · spec format · HyperFrames integrate · dùng chung nguồn ảnh của agent | R-MODB-01…10 |
| **P2.5 — QC tự động** | Quality gate trả danh sách scene trượt · re-render có chọn lọc trong hạn 30% | R-BUD-02…04 (OQ-10, OQ-11) |
| **P3 — Audio đủ 3 lớp** | Voice profile · music library · SFX · mix | R-AUD-01…06 |
| **P4 — Output & publish** | 2 format (16:9 + 9:16) · thumbnail/title/desc · subtitle · YouTube OAuth + upload + lịch | R-OUT-01…08 |
| **P5 — Analytics loop** | Metrics · đối thủ qua Firecrawl · bằng chứng · tự điều chỉnh | R-ANL-01…06 |
| **P6 — UI rewrite** | 8 route · Monitor · Review · Bible · Schedule · Analytics · Settings | R-UI-01…10, U-9 |

P0 là điều kiện tiên quyết: **không có P0 thì không có "một lệnh ra video"** — hiện tại nó dừng ở `audio_ready`.
P1.5 phải nằm **trước P2**: không nối được agent qua MCP thì Mode B chỉ là lý thuyết.

### Bổ sung vòng 7 (D-80…D-95)

| Phase | Nội dung | Requirement |
|---|---|---|
| **P1.7 — Domain nhân vật + trí nhớ** | Bảng `characters` (12 nhân vật/Project, `is_primary_antagonist`) · `canon_entries` · **`character_digest_entries`** (4 trường, 2 tầng `current`/`superseded`) · MCP `get_character_digest` + `get_digest_entry_history` | R-CHR-01, R-DOM-04, R-DOM-05 |
| **P1.8 — Tách 6 vai trò agent** | `agent_tasks` có cột vai trò · `claim_task`/`submit_task` · prompt 6 vai trò trong `docs/product/agents/` · ràng buộc: chỉ Orchestrator đổi chiến lược, chỉ QC quyết pass/fail | R-AGT-13…R-AGT-16 |
| **P2.1 — HyperFrames + contract template** | Studio validate 4 điều kiện bắt buộc (fail rõ ràng) · render `spec → template.html → HyperFrames → mp4` | R-MODB-12, R-MODB-13 |

> **P1.7 và P1.8 đi trước P2**: Mode B cần cả ảnh nguyên liệu có hồ sơ (bộ 12 nhân vật) lẫn agent tách vai trò, nếu không thì mỗi tập lại gom hết vào 1 context và nhân vật lại "quên".

### Bổ sung vòng 8 — kiến trúc nền tảng v2 (D-96…D-107) · **ĐÃ IMPLEMENT**

| Phase | Nội dung | Requirement | Trạng thái |
|---|---|---|---|
| **P0** | Gỡ chặn starting-frame — **vẫn là việc đầu tiên**, không đổi | R-PIPE-02, R-SF-01…03 | ✅ |
| **P1.6 — lớp config + rules engine** | `config/*.yaml` + loader + rules engine (D-96…D-100); **bỏ 6 danh sách từ/ngưỡng khỏi code** (`validation.py`, `nanobanana_prompt_rules.py`, `systemone.py`, `quality_gate.py`) | R-AGT-05, D-48 | ✅ |
| **P1.9 — provider registry** | `config/providers.yaml` + `config/tts.yaml` + 3 adapter kind + `providers verify`/`tts verify` (D-101…D-104); bỏ mặc định `deterministic` | R-AGT-06, R-AUD-01 | ✅ |
| **P1.10 — hàng đợi song song** | Lease cột `jobs` + scheduler + `config/resources.yaml` + kill switch trong DB (D-105, D-108) ⇒ nhiều tập chạy cùng lúc | R-OPS-02, R-PIPE-04 | ✅ |
| **P6 — UI** | **Đủ 8 route** (D-107), SSE từ `job_events` | R-UI-01…10 | ✅ |

> Thứ tự cứng: **P0 → P1.6 → P1.9 → P1.10**. Bỏ danh sách từ khoá (P1.6) khi chưa có luật thay thế = mất kiểm soát;
> xếp hàng song song (P1.10) khi audio chưa ổn = nhân lỗi timeout GPU lên N tập.

> **Quyết định sinh ra khi implement: D-108…D-113** — kill switch phải nằm trong DB · 7 media mode vào
> YAML · `ConfigError` kế thừa `ValueError` · hằng module đọc từ config phải là `str` thật (PEP 562,
> không dùng `str` subclass rỗng) · tài nguyên không suy từ tên · bộ chặn silence phải đọc đúng `astats`.

## Trạng thái source code

**Không sửa source code.** Chỉ tạo mới tài liệu trong `docs/product/`.
Working tree vẫn giữ nguyên: branch `fix/flowkit-503-retry`, 5 file modified (chưa commit), 55 file untracked — **không xoá gì**.
`docs/product/` nay có thêm `agents/` (5 file vai trò) — **tài liệu mới**, không phải source.
