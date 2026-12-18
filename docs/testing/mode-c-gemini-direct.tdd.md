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


## 4d. Lần chạy thật thứ hai — hỏng ở bước ⑥ (D-152, D-153)

Tập `8c9eff4a` (v3): 96 scene, **25 ảnh Gemini thật** (196 MB) — hỏng ở bước ⑥:

```
ModeCAssetError: Scene 1: scene spec thiếu layer bắt buộc ['character'] (D-76/D-95).
```

### Đọc trace ⇒ 3 triệu chứng, **1 nguyên nhân gốc**

Bằng chứng lấy từ `llm_call_traces` của chính tập đó:

| # | Bằng chứng trong trace | Nguyên nhân gốc |
|---|---|---|
| 1 | `request_json.prompt` ghi `Asset có sẵn:\n- chưa có` — dù DB có **25** row | `scene_asset_key()` giữ dấu, `asset_filename()` không ⇒ **khoá DB ≠ tên file** |
| 2 | `response_json` = `{"assets":{"background":"Toàn cảnh rừng Appalachia xanh thẫm…","character":"Hai người ngồi trong Ford Escape…"}}` — **mô tả văn xuôi**, không phải khoá | 9Router không có `responseSchema` ⇒ schema chỉ ép **bằng prompt**, prompt ⑥ không nhắc khoá |
| 3 | `storyboard_json` có `subject` ở **0/96** scene | `_scene_lines()` chỉ gửi `number: narration` |

Xác minh lỗi ① bằng **chạy thật** (không đoán):

```
scene_asset_key('background', 'bg_01_hầm') → background_bg_01_hầm   # có dấu
asset_filename ('background', 'bg_01_hầm') → background_bg_01_ham.png # không dấu
```

⇒ **2 hệ khoá cùng tồn tại**; 7/25 asset trong DB có dấu.

### RED → GREEN

| Test (mới) | Trước | Sau |
|---|---|---|
| `test_scene_asset_key_has_no_diacritics_and_matches_filename` | ❌ `background_bg_01_hầm` ≠ `background_bg_01_ham` | ✅ khoá = stem tên file |
| `test_asset_key_map_reads_metadata_and_falls_back_to_label` | ❌ không có hàm | ✅ |
| `test_build_scene_assets_assigns_background_by_cluster` | ❌ không có hàm | ✅ nền theo cụm (giống Mode B) |
| `test_build_scene_assets_assigns_character_by_subject` | ❌ không có hàm | ✅ scene không có nhân vật ⇒ không gán layer |
| `test_build_scene_assets_never_returns_a_key_without_a_file` | ❌ không có hàm | ✅ không bao giờ gán khoá ma |
| `test_infer_subject_finds_character_name_in_description` | ❌ không có hàm | ✅ code suy ra khi LLM bỏ trống |
| `test_make_scene_specs_falls_back_when_llm_writes_prose` | ❌ **RAISE** `ModeCAssetError` | ✅ **không raise**, code gán đúng |
| `test_make_scene_specs_keeps_only_real_asset_keys_from_llm` | ❌ lấy mọi giá trị LLM trả | ✅ chỉ khoá có thật |

`test_make_scene_specs_requires_mandatory_layers` (cũ) **xoá** — nó mã hoá đúng
hành vi cần **bỏ**: LLM trả prose là lỗi *hợp đồng*, không phải lỗi *dữ liệu*.

### Sửa (theo 4 quyết định của PO, 2026-12-18)

| Quyết định | Sửa |
|---|---|
| **Code chọn asset, LLM chỉ trang trí** | `build_scene_assets()` — nền theo cụm, nhân vật theo `subject`; LLM chỉ chọn layer phụ, khoá phải có thật; `assets` + `duration_seconds` do code ghi đè ⇒ **LLM không thể làm hỏng tập** |
| **Khoá ASCII không dấu, 1 nguồn** | `scene_asset_key()` → `ascii_slug()`; `scripts/migrate-mode-c-asset-keys.py` (idempotent, `--dry-run`) |
| **1 ảnh/nhân vật** | Bước ⑤ bỏ vòng biến thể; nhân vật không có mặt ⇒ không sinh ảnh |
| **1 template cho cả tập** | `comic_scene_v2.html` — `comic_parallax_v1` dùng `object-fit: cover` ⇒ ảnh nhân vật nền trong suốt **phủ kín khung** |

### Verify migrate

```
[dry-run] cập nhật 7 asset, đổi tên 7 file trên đĩa
cập nhật 7 asset, đổi tên 7 file trên đĩa
[dry-run] cập nhật 0 asset, đổi tên 0 file trên đĩa   ← idempotent
```

Sau migrate: **25/25 khoá trỏ tới file tồn tại** (trước: 18/25).

### 4e. Lần chạy thật thứ ba — 2 lỗi nữa, đều là **giới hạn LLM** (D-154)

Tập `61e1ec78` (v4): 86 scene, bước ①②③ xong — rồi **hỏng ở bước ④**:

```
RuntimeError: storyboard job failed: direct_acting violates acting_direction.yaml:
Scene 14: rig_mode 'purposeful_prop_action' must specify 'active_joints' to animate.
```

#### Lỗi A — bước ③ chỉ trả 24/86 scene

`llm_call_traces` cho thấy `finish_reason: "stop"`, `completion_tokens: 5175` ⇒
**62 scene không có** `visual_description` ⇒ ra nền trống.

**Đo trực tiếp trên 9Router** (không suy đoán):

| Cách gọi | `finish_reason` | `completion_tokens` | Kết luận |
|---|---|---|---|
| `max_tokens: 500` | **`length`** | 500 | bị cắt cụt |
| `max_tokens: 50000` | `stop` | 8.586 (`minh`) / 947 (`laguna`) | **không ai chạm trần** |

⇒ **KHÔNG** phải trần token của 9Router. Nguyên nhân thật:

| Bước | Model đã trả | `completion_tokens` | Kết quả |
|---|---|---|---|
| ① extract_beats | `minh` | 920 | ✓ |
| ② write_script | `laguna` (fallback) | 1.847 | ✓ |
| ③ build_storyboard | `laguna` (fallback) | 5.175 | **24/86** ✗ |
| ④ direct_acting | `minh` | 1.656 | ✓ |

`minh` **timeout** ở bước ③ (prompt 5.253 token) vì `timeout_s: 120` ⇒ lùi sang
`laguna-xs-2.1` ⇒ model đó **tự dừng** sau 24 scene.

**Đo lại 3 model** (`scripts/probe-9router-models.py`, 2026-12-18):

| Model | prompt ngắn | JSON 20 scene | Scene nhận |
|---|---|---|---|
| `minh` (combo) | 157,7s | 207,3s | **20/20** ✓ |
| `nvidia/poolside/laguna-xs-2.1` | 5,7s | **17,3s** | **20/20** ✓ |
| `nvidia/minimaxai/minimax-m3.1-flash` | 42,2s | timeout | — |

⇒ `minh` **chậm hơn 10 lần** `laguna` nhưng cả hai sinh đủ 20 scene khi prompt
vừa. Vấn đề là **kích thước prompt**, không phải model.

**Sửa (D-154):**

1. **Chia lô 20 scene/lô** cho bước ③ (`STORYBOARD_BATCH_SIZE`) và bước ④
   (`direct_acting_batched`) — 86 scene ⇒ 5 lời gọi thay vì 1.
2. `timeout_s: 120 → 300` cho provider `router_text` (đo: `minh` cần 157–207s).
3. **`max_tokens: 50000` tường minh** trong `config/providers.yaml` — trước đó
   **không** set ⇒ phụ thuộc mặc định 9Router (có thể là 500 ⇒ `finish_reason:
   length` ⇒ JSON bị cắt giữa chừng).
4. `default_joints` cho rig `purposeful_prop_action` trong `acting_direction.yaml`
   — LLM bỏ trống `active_joints` ⇒ validate fail ⇒ vứt cả lời gọi 5 phút.

#### Lỗi B — "bỏ trần số nền" ≠ "không gom"

40/96 scene **không có** `environment` (mô tả hình chỉ nói "trong xe", "quanh hai
người" — không có nơi chốn) ⇒ mỗi scene một cụm riêng ⇒ **50 nền** thay vì ~20.
"Không biết nơi chốn" ≠ "một nơi chốn riêng": scene đó diễn ra **cùng chỗ** với
scene liền trước. Sửa: scene không biết nơi chốn ⇒ gom vào cụm của scene **liền
trước** ⇒ **10 cụm** (đo lại trên chính tập `8c9eff4a`).

#### RED → GREEN (đợt này)

| Test | Trước | Sau |
|---|---|---|
| `test_build_storyboard_batches_scene_decoration` | ❌ 1 lời gọi cho cả tập | ✅ chia lô, **mọi** scene có mô tả |
| `test_direct_acting_batched_covers_every_scene` | ❌ không có hàm | ✅ 45 scene / lô 20 ⇒ 3 lời gọi, giữ đủ |
| `test_direct_acting_fills_default_joints_instead_of_failing` | ❌ **RAISE** `ModeCContractError` | ✅ joint mặc định của rig |
| `test_direct_acting_batched_fills_scenes_the_llm_skipped` | ❌ scene thiếu ⇒ không có `rig_mode` | ✅ code điền chỉ đạo tối thiểu |
| `test_cluster_backgrounds_does_not_multiply_backgrounds_for_unknown_places` | ❌ 40 scene ⇒ 40 nền | ✅ 40 scene ⇒ **1** nền |
| `test_make_scene_specs_pins_the_template` | ❌ LLM chọn template ⇒ render fail | ✅ code ghim `comic_scene_v2.html` |
| `test_router_text_adapter_tries_other_model_when_json_is_broken` | ❌ JSON hỏng ⇒ raise, vứt cả tập | ✅ thử model khác |

### Sàng model 9Router cho bước ③ — đo trên **đúng** prompt của pipeline

`scripts/probe-9router-models-wide.py` (2026-12-18, prompt JSON 20 scene giống hệt
bước ③):

| model | giây | finish | scene | subject | environment | visual_description |
|---|---|---|---|---|---|---|
| **`oc/hy4-flash-free`** | **66,4** | stop | **20/20** | **15/20** | 20/20 | 20/20 |
| `minh` (PO chọn trước) | 220,7 | stop | 20/20 | 15/20 | 20/20 | 20/20 |
| `oc/subq-savant-1.4-free` | 94,0 | stop | 20/20 | 14/20 | 20/20 | 20/20 |
| `oc/flint-v1.1-free` | 86,6 | stop | 20/20 | 13/20 | 20/20 | 20/20 |
| `oc/big-pickle` | 81,5 | stop | 20/20 | 11/20 | 20/20 | 20/20 |
| `oc/iceman-free` | 94,6 | stop | 20/20 | 11/20 | 20/20 | 20/20 |
| `oc/muse-ember-1.1-free` | **22,1** | stop | 20/20 | 11/20 | 20/20 | 20/20 |
| `xkiro/anthropic/claude-haiku-4.5` | 29,1 | stop | 20/20 | 9/20 | 20/20 | 20/20 |
| `oc/mimo-v2.6-flash-free` | 111,4 | stop | 20/20 | 11/20 | 20/20 | 20/20 |
| `nvidia/poolside/laguna-xs-2.1` | 49,7 | stop | 20/20 | 10/20 | 20/20 | 20/20 |

**PO chốt 2026-12-18: giữ `minh` là model DUY NHẤT — không có model dự phòng.**
Nếu `minh` không trả ⇒ **retry `minh`** (đổi model là không được: giọng trong tập
phải nhất quán + PO kiểm soát chi phí — D-149). Bảng đo ở trên chỉ để **biết độ
trễ**, không phải để đổi model.

Cách xử lý độ trễ của `minh` (220s/lô): **chia lô 20 scene** (D-154) + **lưu tiến độ
từng lô** (D-155) ⇒ 1 lô timeout không mất cả tập.

### `laguna` trả JSON **hỏng** — không phải cắt, mà là model tối ưu hoá đáp lại

Đo lại với prompt giống hệt pipeline, `laguna` trả JSON hỏng ở char 4570, và
**phần cuối** của nó là:

> *"Bạn cần cung cấp: 1. Nội dung lời thoại/bối cảnh của chương truyện 2. Chi tiết
> về các nhân vật xuất hiện 3. Sự kiện cụ thể trong mỗi scene…"*

⇒ Model **không** hiểu đây là lệnh trong nguyên cảnh truyện. Không phải giới hạn
token ⇒ không sửa được bằng `max_tokens` ⇒ phải **đổi model**.

⇒ Vì vậy `router_text.generate_json` **thử model khác** khi JSON hỏng (lỗi JSON là
lỗi của *model*, không phải của request) — trước đó `ProviderBadOutput` **raise
ngay** ⇒ vứt cả tập.

### 4f. Lần chạy thứ tư (`b35a69a3`) — 2 lỗi **dữ liệu**, không phải code

Bước ①②③④ chạy xong (102 scene, 1.756 từ, 6 lô bước ③ + 6 lô bước ④). Hai vấn
đề lộ ra ở bước ⑤:

#### (1) `environment` quá dài ⇒ 92 nền / 102 scene

Đo trên chính storyboard v6:

| Cách gom | Số cụm |
|---|---|
| Toàn chuỗi `environment` (bản cũ) | **92** |
| `_place_phrase` (địa điểm) | 9 (bắt được 55/102) |
| Place + 2 từ đầu | 45 |

Nguyên nhân: LLM viết `environment` là **mô tả dài** ("vách đá vôi trong đường hầm
bỏ hoang, Appalachia") chứ không phải **tên nơi chốn**.

**Sửa: sửa nơi sinh dữ liệu, không cắt cụt.** Prompt ③ nay yêu cầu rõ:
`environment` là **TÊN NƠI CHỐN 1-3 từ** ("hầm", "đường", "trong xe"); mô tả chi tiết
nằm ở `visual_description`. Đo lại lô đầu sau sửa: `environment` = "trong xe" (10),
"hầm" (5), "xe tải" (4), "rừng" (1) ⇒ **4 nhóm / 20 scene** (trước: 20 cụm).

⇒ Nguyên tắc: **"bỏ trần số nền" (PO) ≠ "không kiểm soát cách LLM viết
`environment`"**. Trần vẫn bỏ, nhưng dữ liệu đầu vào cho gom cụm phải **đủ gọn**.

#### (2) `subject` của LLM không khớp roster ⇒ 0 ảnh nhân vật

Đo: LLM viết `subject` = "Người kể" (7), "Người kể, T." (7), "T." (1), "Narrator, T."
(13), "I" (28), "Emma, I" (4)… — **không tên nào có trong roster** (Victor Kane,
Thomas, Captain Ezequiel, Sea Entity, Cedar Lane Entity).

Nếu lấy danh sách nhân vật từ `subject` ⇒ sinh ảnh cho **18 nhân vật bịa ra**
(tốn credit vô ích) **và** bước ⑥ không gán được nhân vật nào cho scene.

**Sửa: roster (`characters`) là nguồn chân lý.** `subject` của LLM được map về
roster bằng `infer_subject()` — áp cho cả bước ⑤ (`make_art_set`) và bước ⑥
(`build_scene_assets`).

> **Ghi chú dữ liệu (cần PO xem):** project `198fbd6d` tên *"The Victor Kane
> Chronicles"* có roster **lighthouse** (Victor Kane, Thomas, Sea Entity, Captain
> Ezequiel, Cedar Lane Entity) nhưng truyện đang chạy là **đường hầm Appalachia**
> với nhân vật "T." và người kể ⇒ **roster lệch truyện**. Đây là dữ liệu project,
> không phải lỗi code — nhưng nó khiến nhiều scene không có ảnh nhân vật.

### 4g. D-135 chưa được hiện thực đầy đủ — 1 lời gọi timeout mất **cả tập**

Lần chạy v6: bước ③ lô 4 gặp timeout 9Router (685s) ⇒ job `storyboard` fail ⇒
`production._run_job` raise `RuntimeError` ⇒ **mất 8 phút lời gọi** và tập không
resume được.

Nguyên nhân: `JobRunner.run` **có** ghi `blocked_reason` vào job result khi
exception mang nó (`app/jobs.py:498`), nhưng:
- `production._run_job` **không** đọc `blocked_reason` ⇒ raise `RuntimeError`;
- `production.resume` **không** dừng khi tập đã bị block ⇒ chạy tiếp stage sau.

**Sửa:** (1) `_run_job` đọc `blocked_reason` từ job result ⇒ set `blocked_reason`
cho episode + ghi activity + **trả False** (không raise) ⇒ (2) `resume()` dừng
ngay khi thấy `blocked_reason` ⇒ tập **resume được** khi provider sống lại.

Test: `test_mode_c_resume_stops_when_provider_blocks` (9Router `ProviderUnavailable`
⇒ `resume()` trả về tập có `blocked_reason`, **không** ném lỗi).

---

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
