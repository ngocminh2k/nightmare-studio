# Mode C — code + LLM gọi Gemini API trực tiếp — TDD Evidence

**Ngày:** 2026-12-17
**Traceability:** D-129…D-142 · R-MODA-xx, R-MODB-xx (Mode C giữ nguyên contract Mode B)
**Branch:** `feat/mode-c-gemini-direct` (chưa commit; `main` không bị đụng)
**Yêu cầu PO:** *"nó lấy nguyên luồng hoạt động của mode B nhưng được cụ thể hóa . bản thân nó tự gọi gemini api không phải openrouter . đảm bảo về sau tôi xem được ở mode C nó gửi gì cho llm và llm trả về gì . tức là mode C thay phần làm việc của AI Agent bằng code + llm"*

---

## 1. Bảo đảm đã verify

| Nhánh | Bảo đảm | Test | Kết quả |
|---|---|---|---|
| **Adapter `gemini`** | `generateContent` (text + `responseSchema`) trả `candidates[0].content.parts[0].text` là **chuỗi JSON** → parse 2 lần; `interactions` (ảnh) trả `steps[]→model_output→content[]→image→data` base64 | `tests/test_mode_c.py` (12 test adapter) | PASS |
| **Adapter `gemini`** | Body hỏng / không phải object / base64 sai ⇒ `ProviderBadOutput`, **không** crash | `tests/test_mode_c.py` | PASS |
| **Adapter `gemini`** | Interactions API trả 404 / thiếu `steps[]` ⇒ lùi `generateContent`; **402/429 thì KHÔNG** fallback (che lỗi quota tốn tiền vô ích) | `tests/test_mode_c.py` | PASS |
| **Adapter `router_text`** | 9Router chat-completion: JSON ép bằng **prompt**, cắt bọc markdown, parse + kiểm tra shape; model chết ⇒ retry + model dự phòng | `tests/test_mode_c.py` | PASS |
| **Adapter `gemini`** | `endpoint` **không** chứa credential (`x-goog-api-key` nằm ở header) | `tests/test_mode_c.py` | PASS |
| **`GeminiBridge`** | 1 hàm `generate_json()` phục vụ **4 bước text** (D-133) | `tests/test_mode_c.py` | PASS |
| **`GeminiBridge`** | **Mọi** lời gọi (thành công lẫn lỗi) ghi 1 dòng `llm_call_traces`: request · response raw · parsed · error · duration_ms (D-134) | `tests/test_mode_c.py` | PASS |
| **`GeminiBridge`** | Quota Gemini ⇒ `ModeCBlocked(blocked_reason="gemini_quota")`; lỗi schema ⇒ `ModeCContractError`; **không** fallback im lặng (D-135) | `tests/test_mode_c.py` | PASS |
| **8 bước** | ① `extract_beats` ② `write_script` ③ `build_storyboard` ④ `direct_acting` ⑤ `make_art_set` ⑥ `make_scene_specs` ⑦ `render_clips` ⑧ `build_edl`+`assemble_final` | `tests/test_mode_c.py` | PASS |
| **Bước ④** | Chỉ đạo diễn xuất **validate** theo `config/prompt/acting_direction.yaml` (rig mode lạ ⇒ contract error) | `tests/test_mode_c.py` | PASS |
| **Bước ⑤** | Nhân vật/đạo cụ nền **trong suốt**, nền **bốn cạnh kín**; ghi bảng `assets` (writer chết trước đây) | `tests/test_mode_c.py` | PASS |
| **Bước ⑥** | Scene spec **bắt buộc** có `background` + `character` (D-76/D-95) — thiếu ⇒ `ModeCAssetError` | `tests/test_mode_c.py` | PASS |
| **Bước ⑧** | EDL do LLM chọn nhưng **code giữ luật**: không vượt thời lượng nguồn, không vượt target, `playback_rate ∈ [0.5, 1.7]` | `tests/test_mode_c.py` | PASS |
| **Tích hợp** | Mode C đi trọn đường `selected → awaiting_final_review` với **provider cấm** ⇒ chứng minh **không** chạm Google Flow | `tests/test_mode_c.py` | PASS |
| **Tích hợp** | Lỗi Gemini giữa chừng ⇒ `blocked_reason="gemini_quota"` + trace vẫn được ghi ⇒ `resume()` được | `tests/test_mode_c.py` | PASS |
| **API** | `EpisodeInput.production_mode` nhận `flow`/`code`/`gemini`, mode lạ ⇒ **422** | `tests/test_mode_c_api.py` | PASS |
| **API** | `GET /api/episodes/{id}/llm-calls` — 404 tập không có, `[]` khi chưa có trace | `tests/test_mode_c_api.py` | PASS |
| **API** | **Bí mật không lộ**: khoá `api_key` trong payload ⇒ `***`; `?key=` trong cột `error` ⇒ redact | `tests/test_mode_c_api.py` | PASS |
| **API** | `default_production_mode` nhận `gemini` và **round-trip** đúng (sửa lỗi đọc sai tầng nesting có sẵn) | `tests/test_mode_c_api.py` | PASS |
| **MCP** | `create_episode` enum `["flow","code","gemini"]`; mode lạ ⇒ lỗi, **không** tạo tập | `tests/test_mcp_agent_tools.py` (5 test mới) | PASS |
| **Scheduler** | `stage_resource(kind, production_mode="gemini")`: `rewrite`/`storyboard`/`assets`/`starting_frames` → `gemini.api`; `video` → `code.render`; **không** stage nào của Mode C mang tài nguyên `flow.*` | `tests/test_scheduler.py` (13 test mới) | PASS |
| **Config** | Resource `gemini.api`: concurrency 1, cooldown 2s, `reason` không rỗng | `tests/test_config_loader.py` + `tests/test_scheduler.py` | PASS |
| **Web** | Panel "LLM Trace" — 5 cột, mỗi dòng mở rộng xem *gửi gì* / *nhận về gì* / *parse ra gì*; payload JSON hỏng **không** làm vỡ panel | `web/src/lib/llmTrace.test.ts` (8 test) | PASS |
| **Web** | `default_production_mode` có lựa chọn Mode C | `npm run type-check` | PASS |

---

## 2. Bằng chứng RED → GREEN

### 2.1 RED — 6 nhánh code chạy song song (file-disjoint)

| Nhánh | Lệnh | Kết quả RED |
|---|---|---|
| Adapter + bridge + pipeline | `pytest tests/test_mode_c.py` | `6 failed` — `NameError: name 'build_storyboard' is not defined`, `assert None == ''`, `Cannot transition from discovered to assets_approved`, `FFprobe could not read a duration` |
| API + settings | `pytest tests/test_mode_c_api.py` | `10 failed` |
| MCP | `pytest tests/test_mcp_agent_tools.py` | `2 failed` — `assert {'code','flow'} == {'code','flow','gemini'}`, `assert 'gemini' in "...('flow' or 'code', D-32)."` |
| Scheduler | `pytest tests/test_scheduler.py` | `6 failed` |
| Web | `npm run test` | `8 failed` (file `llmTrace.test.ts` mới) |

### 2.2 GREEN

| Lệnh | Kết quả |
|---|---|
| `pytest tests/test_mode_c.py -q` | **68 passed** |
| `pytest tests/test_mode_c_api.py -q` | **17 passed** |
| `pytest tests/test_scheduler.py -q` | **66 passed** |
| `pytest tests/test_mcp_agent_tools.py tests/test_mcp_server.py -q` | **53 passed** |
| `npm run type-check` | exit 0, không lỗi |
| `npm run test` | **14 passed** (2 file) |
| `pytest -p no:cacheprovider` | **1336 collected, exit 0** (chạy nhiều lần, 0 failed) |

### 2.3 Coverage (`coverage run --source=app -m pytest`)

```
Name                            Stmts   Miss  Cover
app\mode_c.py                     129     10    92%
app\mode_c_pipeline.py            205     22    89%
app\platform\adapters\gemini.py   116      8    93%
app\platform\scheduler.py         548     53    90%
app\jobs.py                       897    109    88%
app\repository.py                 384     15    96%
app\mcp_agent_tools.py            195     11    94%
TOTAL                           11334   1556    86%
```

Ngưỡng ≥ 80% — **đạt** cho mọi file mới (`mode_c.py`, `mode_c_pipeline.py`, `gemini.py`, `router_text.py`).
`app\main.py` ở 68% là **mặt bằng có sẵn** (file 865 dòng, phần lớn là endpoint cũ); 3 dòng
chưa phủ nằm ở nhánh thừa của `_masked_trace_payload` / `_masked_trace_error`.

---

## 3. Bug có sẵn phát hiện & sửa trong lúc làm

| Bug | Nơi | Triệu chứng | Sửa |
|---|---|---|---|
| **`self` trong `@staticmethod`** | `app/platform/adapters/gemini.py::_decode` | Body Gemini hỏng ⇒ `NameError: name 'self' is not defined` thay vì `ProviderBadOutput` ⇒ lỗi HTTP 500 thay vì lỗi có phân loại | Bỏ `@staticmethod`, thành method thường dùng `self.provider_id` |
| **Đọc sai tầng nesting** | `app/main.py` `GET /api/settings` | `default_production_mode` đã lưu `"flow"` bị báo lại `"code"` | Thêm `_strategy_settings()` đọc payload lồng + hỗ trợ row phẳng (legacy) |
| **Trộn metadata của row** | `app/main.py` PUT `/api/settings` | `strategy_json` bị ghi kèm `id`/`rationale` của row, và ghi đè setting anh em | `update_strategy` giờ merge vào payload lồng, không đụng key metadata |

---

## 4. Định tuyến tài nguyên Mode C (D-138) — bảng đã verify

| Stage | `flow` (Mode A) | `code` (Mode B) | `gemini` (Mode C) |
|---|---|---|---|
| `rewrite` | `code.render` | `code.render` | **`gemini.api`** |
| `storyboard` | `code.render` | `code.render` | **`gemini.api`** |
| `assets` | `code.render` | `code.render` | **`gemini.api`** |
| `starting_frames` | `flow.image` | `flow.image` | **`gemini.api`** |
| `video` | `flow.render` | `code.render` | **`code.render`** |
| `audio` | `tts.gpu` | `tts.gpu` | `tts.gpu` |
| `assemble` | `ffmpeg.mix` | `ffmpeg.mix` | `ffmpeg.mix` |
| `publish` | `publish` | `publish` | `publish` |

**Không stage nào của Mode C mang tài nguyên `flow.*`** ⇒ Mode C **không** tiêu 1
Google Flow credit nào. Test `test_mode_c_episode_never_plans_a_google_flow_job`
duyệt tập Mode C qua 6 status và khẳng định điều đó.

> **Ghi chú (cố ý để trống):** `gemini.api` **không** có trong `_RESOURCE_CAPABILITY`.
> Thêm route capability `llm` sẽ phá hợp đồng capability-set của platform, còn map
> sang `video`/`image` sẽ lấy **sai đơn vị chi phí** (flowkit tính `credit`/giây,
> Gemini tính `credit`/lần gọi) ⇒ tính tiền sai. Hệ quả: job Mode C phải khai báo
> `cost` trong result để ledger tính tiền — `_cost_of()` ưu tiên cost đã khai báo.

---

## 4b. Hai đường gọi LLM (D-143, D-144) — verify bằng lời gọi thật

PO (2026-12-17): *"làm thêm đường gọi từ api gemini platform của google . tự kiếm docs
công khai mà xem nhé . llm sẽ dùng llm từ 9router"*.

| Việc | Đường | Kết quả đo thật |
|---|---|---|
| Text (bước ①②③④⑧) | **9Router** (`router_text`) | ✅ `minh` 200 — 5.2s |
| Ảnh (bước ⑤) | **Gemini trực tiếp** (`gemini`) | ⏸ **chưa gọi** (tốn credit) |
| Schema JSON ở 9Router | ép bằng **prompt** (9Router không có `responseSchema`) | ✅ `{"name":"Freddy Krueger"}` |
| Schema JSON ở Gemini | `response_format.schema` | ✅ 200 |
| Fallback 9Router → Gemini | có, ghi `FALLBACK:` vào trace | ✅ test |

### Lời gọi thật đã chạy (đều rẻ, không sản xuất tập)

| Lệnh | Kết quả |
|---|---|
| `GET /v1beta/models` | ✅ 200 — 73 model (v1beta) |
| `POST /v1beta/interactions` — text | ✅ 200 — `steps[] = [thought, model_output]`, `content[0].text = "OK"` |
| `POST /v1beta/interactions` — text + `response_format.schema` | ✅ 200 — `content[0].text = '{"name":"Freddy Krueger"}'` |
| 9Router "Say OK" cho 12 model | tìm được model hoạt động |
| **Mode C ①②③** trên nguồn 3 câu (DB tạm) | ✅ 3.7s + 9.2s + 28.4s ⇒ **10 scene** có `shot_type` + `target_duration_seconds` |

### Model không dùng được (đo thật — đừng cấu hình)

| Model | Lỗi |
|---|---|
| `gemini-2.5-flash-lite` | 404 *"no longer available to new users"* |
| `gemini-3.8-flash-lite` | 404 *"not found for API version v1beta"* |
| `minh` (9Router, tạm thời) | 503 *"upstream did not send response headers within 60000 ms"* ⇒ cần retry + dự phòng |

### Bài học vận hành

Timeout 600s × 3 retry của 9Router làm **1 lời gọi text mất 31 phút**. Đã sửa:
timeout **120s** × 2 retry, delay 5s, model dự phòng, và lùi Gemini nếu cả hai hỏng.


## 4c. Lần chạy thật đầu tiên — 4 lỗi thiết kế, không phải lỗi hạ tầng (D-145, D-146)

Chạy tập thật ("I Found an Abandoned Tunnel In Rural Appalachia", 11.607 ký tự) lộ ra
điều mà test không bắt được:

| # | Triệu chứng đo được | Nguyên nhân | Sửa |
|---|---|---|---|
| 1 | Script **856 từ** ⇒ master **5,7 phút** (chênh chuẩn 15) | Prompt chỉ ghi "số từ mục tiêu"; thiếu **hướng dẫn viết gốc** của kênh | ② dùng guide gốc, yêu cầu **8.000–10.000 ký tự ngay từ đầu** (PO: không dùng vòng mở rộng) |
| 2 | Chỉ **24 scene** cho 856 từ (36 từ/scene) | Để **LLM tự chia scene** | ③ chia scene **bằng code** (`_segment_script_sentences`), LLM chỉ trang trí |
| 3 | **24 nền** cho 24 scene | Để LLM tự chọn danh sách nền | ⑤ gom cụm nền theo `environment` (≤20 nền) |
| 4 | Giọng **thám tử lý trí**, không phải kẻ thao túng | `narrator_victor_kane.yaml` mô tả **một nhân vật khác** | Thay bằng guide gốc (D-145) |

### Bốn lỗi validate của bước ④ (enum do 9Router bịa)

9Router không có `responseSchema` ⇒ không ép được enum. Ba lần chạy thật lộ ra:
`subject_type: "surfer_man"` · `active_joints: ["spine"]` không thuộc rig mode ·
`uncanny_horror_rig` (chỉ dành cho `entity`) gán cho `environment`. Mỗi lần fail
**3–5 phút lời gọi** ⇒ 4 lần fail ≈ 20 phút lãng phí.

Cách sửa: enum hợp lệ **đưa vào prompt** (đọc từ `acting_direction.yaml`, không
hardcode) **+** chuẩn hoá giá trị lạ về giá trị hợp lệ gần nhất thay vì fail cả tập.

### Đối chiếu với tập Mode B đã publish ("The Marrow Point Beacon")

| Chỉ số | Mode B (đã publish) | Mode C (trước sửa) | Mode C (sau sửa) |
|---|---|---|---|
| Scene | 136 | 24 | **102** |
| Từ mỗi scene | 21,2 | 35,7 | **17,1** |
| Thời lượng master | 19,3 phút | 5,7 phút | **12,1 phút** |
| Ảnh nền | 20 (tái dùng, nền top dùng 15 lần) | 24 | **20** |
| Ảnh nhân vật/prop | 19 | — | 5 (+ sprite tái dùng) |
| **Tổng ảnh** | **39** | ~29 | **25** |

### Đo lại sau khi sửa

- ② cho **10.500 ký tự / 1.747 từ** (trước: 856 từ), mở đầu đúng giọng:
  *"The beam from my flashlight cuts through the tunnel's throat like a scalpel through
  rotten meat."* — đúng Forensic Dwell + giọng Victor thao túng.
- ③ cho **102 scene / 17,1 từ mỗi scene / 12,1 phút**.
- ⑤ gom cụm nền: **20 nền cho 102 scene** (nền "hầm" dùng 14 lần) — đúng chuẩn
  D-122 `min_unique_backgrounds_full_episode: 18`.

### Về bước chấm theo rubric

Có **hai** hệ thống chấm, dễ nhầm:

| Hệ thống | Trục | Ai chạy | Tập đã publish |
|---|---|---|---|
| `app/quality_gate.py` — heuristic mù | story_voice · visual_variety · acting_discipline · audio_mix · subtitles | **tự động** trong `production.py` | ✅ row `quality_reports` 9.24/10 |
| `app/qc_rubric.py` — rubric PO duyệt | hook · consistency · visual · pacing · retention | **chỉ MCP tool** `submit_qc_verdict` | ❌ 0 row |

⇒ Rubric **thật** (qc.md §4) chưa từng được nộp; tập publish chỉ có heuristic.
Mode C dùng chung heuristic với Mode A/B (`production.py` gọi `_run_quality_gate`
cho mọi mode) — `qc_rubric` thì không, giống Mode B.


## 5. Blocker vận hành (không phải lỗi code)

| Việc | Kết quả |
|---|---|
| Key Gemini trên máy | ✅ **Đã xác thực** (`GET /v1beta/models` → 73 model, 200) |
| Credit Gemini | ✅ **Đã có trở lại** — 402 `RESOURCE_EXHAUSTED` đã hết |
| Lời gọi Gemini **text** | ✅ **200** qua Interactions API |
| Lời gọi Gemini **ảnh** | ⏸ **chưa gọi** — bước tốn tiền nhất, chờ PO duyệt 1 lần thử |
| 3 key cũ của flowkit/9router | ⛔ HTTP 403 `PERMISSION_DENIED` — chỉ dành cho Flow API, không dùng lại được |

⇒ Lời gọi **text** đã chạy thật thành công. Bước **ảnh** cần PO duyệt vì tốn credit.

---

## 6. Chưa làm (có lý do)

| Việc | Vì sao |
|---|---|
| Chạy lời gọi Gemini thật | ⛔ Hết credit (402) — mỗi lần thử tốn tiền |
| Bộ ảnh tái dùng **theo Project** (OQ-26) | Chờ PO chốt đường dẫn (`data/assets/project/<id>/` vs `data/outputs/<id>/assets/`) |
| Cache ảnh theo `prompt_hash` (OQ-27) | Chờ PO chốt — nhưng bước ⑤ là bước tốn tiền nhất, nên quyết định này có tác động thật |
| Cộng `cost_total` credit Gemini | Chưa có câu trả lời cho OQ-27 + `_RESOURCE_CAPABILITY` không map `gemini.api` (mục 4) |
| QC rubric + publish | `qc_rubric.validate_verdict` chưa có caller ⇒ Mode C dừng ở `awaiting_final_review` (D-140) |
| `.archify/` trong version control | Chờ PO chốt (artifact 947 KB) |

Bản đồ code đầy đủ: [`docs/product/MODE_C_ARCHITECTURE.md`](../product/MODE_C_ARCHITECTURE.md) §13.
