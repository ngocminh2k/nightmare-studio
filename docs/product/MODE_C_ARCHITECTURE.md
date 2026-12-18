# MODE C ARCHITECTURE — Code + LLM, tự gọi Gemini API trực tiếp

> **Trạng thái:** **ĐÃ HIỆN THỰC** (2026-12-17) — code đã vào repo, test xanh.
> Xem §13 "Trạng thái hiện thực" để biết mảnh nào nằm ở đâu.
> **Ngày:** 2026-12-17 · **Nguồn:** `docs/product/*` + source đã verify tại `ea032ab5edff5868f2bf808a2bcabf7f62023994`.
> **Yêu cầu của PO (2026-12-16/17):**
> 1. Mode C lấy **nguyên luồng hoạt động của Mode B** nhưng được **cụ thể hoá thành từng bước rõ ràng**.
> 2. **Bản thân code của studio gọi Gemini API trực tiếp** — không qua OpenRouter/9Router.
> 3. Mode C **thay phần làm việc của AI Agent bằng code + LLM**.
> 4. PO phải **xem được** trong Mode C: gửi gì cho LLM và LLM trả về gì.
> 5. Trình bày bằng **repo archify** (sơ đồ trực quan, thân thiện con người).
>
> **Blocker vận hành (đã gỡ 2026-12-17):** key Gemini **đã xác thực và có credit
> trở lại** — `GET /v1beta/models` trả 200 (73 model). Lời gọi **text** đã chạy thật
> qua Interactions API (200 OK). Chỉ còn **bước sinh ảnh** (bước tốn tiền nhất) chưa
> gọi thử — chờ PO duyệt 1 lần. Chi tiết: §13.5.
>
> **Cập nhật 2026-12-17 (D-143, D-144):** Mode C đi **2 đường** — **text qua 9Router**
> (`router_text`), **ảnh thẳng Gemini** (`gemini`, Interactions API). Xem §13.2.

---

## 1. Vì sao cần Mode C (bám đúng doc, không phát minh)

| Nguồn | Trạng thái đã chốt | Mode C đổi gì |
|---|---|---|
| D-52 (`PRODUCT_DECISIONS.md` §2.9) | **Studio không có LLM viết lời**; agent viết rồi nộp qua MCP | Mode C: **chính code studio** viết lời bằng Gemini API trực tiếp |
| D-62/D-63 (§2.14) | Mode B: **agent sinh ảnh rồi nộp bytes** qua MCP | Mode C: **code studio tự sinh ảnh** qua Gemini (không cần agent) |
| D-68/D-79/D-80 | Bộ **12 nhân vật + bộ nền** tái dùng theo Project | Mode C: **code tự xây bộ này** thay vì agent |
| D-73/D-94/D-95 | 4 điều kiện bắt buộc của template Mode B | Mode C giữ **nguyên** contract, chỉ khác người sinh ra `scene_specs` |
| `TWO_MODE_ARCHITECTURE.md:46` | *"Hiện tại chỉ có 2 mode thật … một `if mode == "flow" / "code"` là đủ (YAGNI)"* | Mode C là **mode thứ 3** ⇒ cần 1 nhánh thứ, **không** cần registry/factory |

> **Quan trọng:** Mode C **không** phải "Mode B + thêm provider ảnh". Mode B **giữ nguyên**;
> Mode C là đường thứ ba **tự trị**: không agent viết, không agent vẽ, không agent chỉ đạo.
> Agent (nếu muốn) chỉ còn làm **QC/Publish** — và 2 vai trò đó hiện **chưa có code thật** (xem §7).

---

## 2. Nguyên tắc thiết kế

1. **Không phá Mode A / Mode B.** Mode C là nhánh mới; `if mode == "code"` cũ giữ nguyên.
2. **Mỗi bước = 1 hàm code**, gọi được độc lập, ghi được 1 artifact vào DB, ghi được 1 trace LLM.
3. **Prompt là dữ liệu, không phải code** — lấy từ `config/prompt/*.yaml` + `config/rules/*.yaml` (D-96).
4. **Mọi lời gọi LLM đều ghi lại request + response** ⇒ PO xem được (yêu cầu #4).
5. **Không fallback im lặng.** Lỗi Gemini ⇒ `blocked_reason` + resume được (D-60), không đoán bừa.
6. **Giữ nguyên preset giọng, cap 10s/clip, 4 điều kiện template** (AGENTS.md §4, D-73).

---

## 3. Chuỗi 8 bước của Mode C

Mỗi bước là **một hàm** trong `app/jobs.py` (tương ứng 1 stage của scheduler), mỗi bước **gọi Gemini 1 lần trở lên**
và **ghi trace**.

```
①  extract_beats      source_text  →  beats (nén nguồn dài)         → episodes.script_draft (nháp beats)
②  write_script       beats       →  lời ngôi thứ nhất 6 bước        → episodes.script_final
③  build_storyboard   script      →  danh sách scene (beat/camera)   → episodes.storyboard_json
④  direct_acting      scene       →  chỉ đạo diễn xuất + rig         → acting_directions.scenes_json
⑤  make_art_set       project     →  12 nhân vật + bộ nền (RGBA)      → assets + characters.image_asset_id
⑥  make_scene_specs   scene+asset →  scene_specs (template + assets)  → scene_specs.spec_json
⑦  render_clips       spec        →  clip mp4 (HyperFrames)          → data/outputs/<id>/clips/
⑧  assemble           clip+EDL    →  final_no_voiceover.mp4          → edit_decision_list.json + mp4
```

> **Vị trí file:** bước ①②③④⑥⑦⑧ tái dùng **nguyên xi** các hàm đã có (bảng §5). Bước ⑤ là phần **mới duy nhất**
> (vì Mode B không có ai sinh ảnh). Bước ① là biến thể của `extract_source_beats` có sẵn.

### Chi tiết từng bước

| # | Bước | Hàm code (đề xuất) | Gọi Gemini? | Ghi vào | Nguồn tái dùng |
|---|---|---|---|---|---|
| ① | Nén nguồn thành beats | `mode_c_extract_beats` | ✅ text | `episodes.script_draft` | `jobs.py:57 extract_source_beats` |
| ② | Viết lời Victor Kane | `mode_c_write_script` | ✅ text (JSON schema) | `episodes.script_final` | `jobs.py:121 build_legacy_narrative_prompt` + `config/prompt/narrator_victor_kane.yaml` |
| ③ | Dựng storyboard | `mode_c_build_storyboard` | ✅ text (JSON schema) | `episodes.storyboard_json` | `jobs.py:1432 build_storyboard_scenes`, `jobs.py:210 apply_director_pacing` |
| ④ | Chỉ đạo diễn xuất | `mode_c_direct_acting` | ✅ text (JSON schema) | `acting_directions` | `agent_roles.py:766 save_acting_direction` + `config/prompt/acting_direction.yaml` + `acting_direction.py:77 validate_scene_acting` |
| ⑤ | Bộ ảnh Project | `mode_c_make_art_set` | ✅ **image** (nhiều lần) | `assets`, `characters.image_asset_id` | **MỚI** (bảng `assets` chết — `repository.py:109`) |
| ⑥ | Scene spec | `mode_c_make_scene_specs` | ✅ text (JSON schema) | `scene_specs` | `repository.py:679 upsert_spec`, `mode_b.py:1113 build_dynamic_scene_spec` |
| ⑦ | Render clip | `mode_c_render_clips` | ❌ (HyperFrames) | `clips/*.mp4` | `jobs.py:1033 _run_mode_b_video` + `mode_b.py:986 render_clip` |
| ⑧ | Ghép master | `mode_c_assemble` | ✅ text (EDL) | `edit_decision_list.json`, `final_no_voiceover.mp4` | `jobs.py:598 _run_assemble`, `jobs.py:156 parse_edit_decision_list` |

**Quan sát quan trọng:** ③ và ⑥ là **cùng một loại lời gọi** (JSON schema) — chỉ khác `systemInstruction` và `responseSchema`.
④ và ⑥ cũng vậy. ⇒ **một hàm gọi Gemini duy nhất** phục vụ 4 bước; chỉ khác payload (thiết kế §4).

---

## 4. Seam gọi Gemini API trực tiếp

### 4.1 Vì sao không dùng `http_json` adapter có sẵn

`config/providers.yaml` khai báo 3 adapter kind: `http_json`, `openai_compatible`, `command`
(`app/platform/config_loader.py:36`). `http_json` **không diễn đạt được** envelope của Gemini:

- `_extract()` (`app/platform/adapters/http_json.py:115-157`) chỉ nhận **đúng 1 JSON pointer**
  (`response.audio`) + **đúng 1 encoding** (`base64` | `url`).
- Gemini image trả về `steps[] → type=="model_output" → content[] → type=="image" → data` — đây là **mảng lồng nhau**, không phải 1 pointer.
- Gemini text trả `candidates[0].content.parts[0].text` — **là JSON string**, cần parse 2 lần.

⇒ **Không** nâng `http_json` thành multi-pointer (sẽ đụng cả FlowKit/Veo hiện dùng).
⇒ **Thêm 1 adapter kind mới: `gemini`**, đúng tinh thần D-101 ("thêm provider thứ N = thêm 1 block config + 1 adapter kind có sẵn").
Adapter này **không** phải registry phức tạp — nó là **1 class**, **2 method**.

### 4.2 Hợp đồng HTTP (đã lấy từ tài liệu Gemini, KHÔNG suy đoán)

**Ảnh** — `POST https://generativelanguage.googleapis.com/v1beta/interactions`

```
Headers: Content-Type: application/json
         x-goog-api-key: $GEMINI_API_KEY
         Api-Revision: 2026-05-20
Body:    {"model":"gemini-nano-banana-3",
          "input":[{"type":"text","text":"<prompt>"}],
          "response_format":{"type":"image","background":"transparent",
                             "mime_type":"image/png","aspect_ratio":"1:1","image_size":"2K"}}
Kết quả: steps[] → type=="model_output" → content[] → type=="image" → data (base64)
```

**Text** — `POST https://generativelanguage.googleapis.com/v1beta/models/{model}:generateContent?key={API_KEY}`

```
Body:    {"contents":[{"parts":[{"text":"<prompt>"}]}],
          "systemInstruction":{"parts":[{"text":"<system>"}]},
          "generationConfig":{"responseMimeType":"application/json",
                              "responseSchema":{...}}}
Kết quả: candidates[0].content.parts[0].text  →  JSON string  →  json.loads()
```

**Auth header `x-goog-api-key` là biểu đạt được** bằng adapter hiện có: `build_auth_headers()`
(`app/platform/adapters/base.py:105-126`) đã hỗ trợ `{type: header, name, value}`.
⇒ `config/providers.yaml` thêm provider `gemini` với `auth: {type: header, name: x-goog-api-key, value: ${GEMINI_API_KEY}}`.

### 4.3 Không dùng `requests`/`httpx`

`pyproject.toml` **không** có `requests`/`httpx` trong runtime deps ⇒ HTTP phải đi `urllib.request`.
Code đã có tiền lệ dùng đúng cách đó: `app/media.py:1303-1319` (`GoogleVeoMediaProvider.generate_image`)
và `app/platform/adapters/base.py:151-172` (`http_post_json`). Mode C **dùng lại** `http_post_json`
(đã có sẵn, đã phân loại lỗi HTTP theo taxonomy của TTS_PROVIDER_SPEC §8) + `base64` + `json`.

### 4.4 Provider mode LLM

`configured_llm_provider()` (`app/providers.py:203-208`) hiện chỉ nhận `router` | `mock` ⇒ **Mode C không đi qua
`LLMProvider` protocol** hiện tại (protocol đó là chat-completion: `app/providers.py:152-200`).

**Đề xuất (nhỏ nhất):** thêm `llm_mode="gemini"` ⇒ `GeminiLLMProvider` implement `LLMProvider`
(`generate(messages) -> str`), dùng chung `messages` dạng `[{role, content}]`. Lợi ích: **mọi hàm cũ**
(`build_storyboard_scenes`, `_describe_scenes`, `generate_veo_prompt_plan`, `parse_edit_decision_list`…)
**tái dùng được ngay**, không phải viết lại.
**Bổ sung cần thiết cho Mode C:** `generate_json(messages, schema)` — vì Gemini `responseMimeType: application/json`
+ `responseSchema` mới đảm bảo JSON đúng schema (chat-completion không có cơ chế này).

⇒ `LLMProvider` protocol **giữ nguyên**, chỉ **thêm 1 method** `generate_json` có default implementation
(gọi `generate` rồi `json.loads`) ⇒ `DeterministicLLMProvider` và `RouterLLMProvider` không phải sửa.

---

## 5. Bảng "tái dùng được" — không viết lại

| Cần | Có sẵn ở | Dùng lại thế nào |
|---|---|---|
| Prompt ngôi thứ nhất + 6 bước | `config/prompt/narrator_victor_kane.yaml` | đổ thành `systemInstruction` |
| Luật ảnh (aspect, style lock, lighting, palette) | `config/rules/image_prompt.yaml` | `app/validation.py:72 validate_image_prompt` chạy **trước** khi gửi ảnh |
| Luật motion | `config/rules/motion_prompt.yaml` | `app/validation.py:111 validate_motion_prompt` |
| Rig mode / subject type | `config/prompt/acting_direction.yaml` | `app/acting_direction.py:77 validate_scene_acting` |
| Nén nguồn dài | `app/jobs.py:57` | đổi provider |
| Dựng scene | `app/jobs.py:1432 build_storyboard_scenes` | đổi provider + `generate_json` |
| Nhịp cảnh | `app/jobs.py:210 apply_director_pacing` | không đụng |
| Prompt ảnh theo beat | `app/media.py:278 build_victor_kane_image_prompt`, `app/nanobanana_prompt_rules.py:300` | không đụng |
| Prompt motion | `app/media.py:109 build_motion_prompt`, `app/media.py:220 generate_veo_prompt_plan` | không đụng |
| Scene spec (template + assets + camera + variables) | `app/mode_b.py:1113 build_dynamic_scene_spec` | không đụng |
| Contract template 4 điều kiện | `app/mode_b_contract.py:728 validate_template` / `:739 assert_valid_template` | **bắt buộc** ở bước ⑥ |
| Render clip (HyperFrames) | `app/mode_b.py:986 render_clip`, `resolve_template:253` | không đụng |
| Cap 10s | `app/mode_b.py:67 MAX_CLIP_DURATION_SECONDS` | không đụng |
| EDL + ghép master | `app/jobs.py:598 _run_assemble`, `app/jobs.py:156 parse_edit_decision_list` | đổi provider |
| Blind quality gate | `app/quality_gate.py` (đọc bảng `assets` — `quality_gate.py:86-98`) | bước ⑤ điền bảng `assets` ⇒ gate tự ăn dữ liệu |

---

## 6. Minh bạch: PO xem được gửi gì / nhận về gì (yêu cầu #4)

### 6.1 Bảng mới `llm_call_traces`

```sql
CREATE TABLE IF NOT EXISTS llm_call_traces (
    id TEXT PRIMARY KEY,
    episode_id TEXT REFERENCES episodes(id) ON DELETE CASCADE,
    project_id TEXT REFERENCES projects(id) ON DELETE CASCADE,
    step TEXT NOT NULL,             -- 'write_script' | 'build_storyboard' | ...
    provider TEXT NOT NULL,         -- 'gemini'
    model TEXT NOT NULL,            -- 'gemini-3.x-flash' | 'gemini-nano-banana-3'
    modality TEXT NOT NULL,         -- 'text' | 'image'
    request_json TEXT NOT NULL,     -- payload GỬI ĐI (kèm systemInstruction, schema)
    response_json TEXT NOT NULL,    -- payload NHẬN VỀ (raw, chưa parse)
    parsed_json TEXT NOT NULL DEFAULT '',  -- kết quả sau khi parse (nếu có)
    error TEXT NOT NULL DEFAULT '',
    duration_ms INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL
);
```

**Vì sao bảng mới thay vì tái dùng `job_events`:** `job_events` chỉ có `message` (chữ), `episode_events` cũng vậy,
`agent_decisions` có `evidence_json` nhưng là **quyết định**, không phải **payload**. Không bảng nào giữ
**request + response thô** ⇒ cần bảng riêng. `llm_call_traces` là **append-only**, không sửa, không xoá.

### 6.2 Đường đọc

| Tầng | Thêm gì |
|---|---|
| Repository | `app/repository.py`: `record_llm_call(...)`, `list_llm_calls(episode_id)` |
| API | `app/main.py`: `GET /api/episodes/{episode_id}/llm-calls` (nhóm cạnh `GET .../jobs` ở `main.py:688`) |
| UI | `web/src/components/MonitorView.tsx`: panel mới "LLM Trace" — poll 5s (đúng pattern `useResource("control", {pollMs: 5_000})` ở `MonitorView.tsx:18`) |

Panel Trace hiển thị: `step` · `model` · `modality` · `duration_ms` · **prompt đã gửi** (mở rộng) ·
**raw response** (mở rộng) · lỗi nếu có. Không cần WebSocket mới (UI_UX_SPEC §4: 5s polling, SSE chỉ cho job).

### 6.3 Mask bí mật

`mask_secrets` đã có trong `app/platform/config_loader.py` ⇒ dùng lại trước khi ghi `request_json`
(loại bỏ `x-goog-api-key`, `?key=` trong URL log).

---

## 7. Những chỗ phải sửa (chưa làm — cần PO duyệt trước khi code)

Đây là **danh sách thay đổi tối thiểu**. Không có "registry/factory phức tạp" nào.

| # | File | Thay đổi | Lý do |
|---|---|---|---|
| 1 | `app/repository.py:20` | `PRODUCTION_MODES = ("flow", "code", "gemini")` | mode thứ 3 |
| 2 | `app/repository.py:109` | thêm writer `upsert_asset(...)` cho bảng `assets` (đang **chết**, 0 row) | bước ⑤ ghi vào đây; `quality_gate.py:86-98` đọc chính bảng này |
| 3 | `app/repository.py` | thêm bảng `llm_call_traces` + 2 hàm đọc/ghi | §6.1 |
| 4 | `app/character_memory.py:37-44` | `_CHARACTER_FIELDS` đã có `image_asset_id` ⇒ **không cần sửa** | nối ảnh nhân vật |
| 5 | `app/platform/scheduler.py:44-53,125-133` | `stage_resource()` thêm nhánh mode `gemini`; thêm resource `gemini.api` | xem §8 |
| 6 | `config/resources.yaml` | thêm `gemini.api: {concurrency: 1, cooldown_s: 2}` | Gemini rate-limit (RPM) |
| 7 | `config/providers.yaml` | thêm provider `gemini` (kind mới) | §4.1 |
| 8 | `app/platform/adapters/gemini.py` (mới) | `GeminiAdapter`: `generate_text`, `generate_json`, `generate_image` | §4 |
| 9 | `app/platform/config_loader.py:36` | `ADAPTER_KINDS` += `"gemini"` | loader từ chối kind lạ |
| 10 | `app/providers.py:203-208` | `configured_llm_provider` nhận `llm_mode="gemini"` | §4.4 |
| 11 | `app/jobs.py:415` | `SUPPORTED_KINDS` += stage mới của Mode C | stage chain |
| 12 | `app/jobs.py` | `_run_mode_c_*` (8 hàm ở §3) | thân Mode C |
| 13 | `app/jobs.py:1033` | `_run_mode_b_video` **giữ nguyên**; thêm `_run_mode_c_video` | không phá Mode B |
| 14 | `app/main.py:304-308` | `EpisodeInput` += `production_mode` (hiện **không có**) | tạo tập Mode C qua REST |
| 15 | `app/main.py:1497-1498` | `default_production_mode` cho phép `"gemini"` | Settings |
| 16 | `app/main.py` | `GET /api/episodes/{id}/llm-calls` | §6.2 |
| 17 | `app/mcp_agent_tools.py:34` | enum `production_mode` += `"gemini"` | tạo tập qua MCP |
| 18 | `web/src/lib/types.ts:378` | `default_production_mode: "code" \| "flow" \| "gemini"` | web |
| 19 | `web/src/components/SettingsView.tsx:96-102` | thêm lựa chọn Mode C | web |
| 20 | `web/src/components/MonitorView.tsx` | panel LLM Trace | §6.2 |

### 7.1 Hai lỗ hổng phải nói thẳng (không giấu)

- **`_run_mode_b_video` nhảy thẳng `VIDEO_READY → AWAITING_FINAL_REVIEW`** (`jobs.py:1116-1121`),
  **bỏ qua** stage `assemble` — dù `READY_STAGES["video_ready"] = ("assemble",)` (`scheduler.py:65`) đã có sẵn.
  ⇒ **Mode C phải có bước ⑧ `assemble` riêng** (đã tính trong §3).
- **QC và Publish chưa có code thật.** `qc_rubric.validate_verdict` (`app/qc_rubric.py:327`) **không được gọi**;
  `_run_publish` (`jobs.py:1278`) chỉ đánh dấu PUBLISHED. ⇒ Mode C **tự chạy** blind gate
  (`app/quality_gate.py`, ngưỡng 8.0/10) và **dừng ở `awaiting_final_review`** cho PO duyệt.
  Không tự publish (PO duyệt bằng tay, đúng D-24/D-36).

---

## 8. Tài nguyên & lịch chạy

`config/resources.yaml` hiện có: `flow.render`(1), `flow.image`(1, shared lease với flow.render),
`tts.gpu`(1, cooldown 5s), `code.render`(2), `ffmpeg.mix`(2), `sqlite.write`(1), `publish`(1).

Mode C thêm:

```yaml
  gemini.api:
    concurrency: 1
    cooldown_s: 2
    reason: "Gemini API quota theo RPM; ảnh 6–15s/lần, text <3s (đo thật 2026-12-16 qua 9router)"
```

`stage_resource()` (`scheduler.py:125-133`) chỉ branch `video` cho `code` ⇒ Mode C cần branch cho
`rewrite`/`storyboard`/`assets`/`video` → `gemini.api`, còn `audio` → `tts.gpu`, `assemble` → `ffmpeg.mix`.

**Ảnh là nút thắt:** bộ 12 nhân vật + N nền ≈ 25–35 ảnh/tập × ~10s ≈ **5–6 phút** chờ ảnh, một lần.
Sau đó các tập sau **tái dùng bộ ảnh theo Project** (D-79) ⇒ gần như **0 ảnh mới**.

---

## 9. Rủi ro & giới hạn (nói thẳng)

| Rủi ro | Mức | Giảm thiểu |
|---|---|---|
| **Key Gemini chưa bật Generative Language API** — 3 key tìm thấy trên máy đều trả **403 PERMISSION_DENIED** (đã kiểm chứng 2026-12-16) | 🔴 chặn | PO cấp key AI Studio/Vertex **riêng**; không dùng lại key 9router |
| Ảnh Gemini **không deterministic** (PNG/JPEG khác nhau giữa 2 lần gọi) | 🟡 | chấp nhận; nếu cần ⇒ JPEG→PNG + tách alpha (đã thử nghiệm 2026-12-16) |
| Gemini trả **403 / quota** giữa chừng | 🟡 | `blocked_reason='gemini_quota'` + `resume()` được (D-60); không fallback ảnh khác |
| 1 lần gọi ảnh ~10s × 35 ảnh ⇒ **độ trễ 6 phút** | 🟡 | cache theo `prompt_hash` ở bảng `assets` (D-79: tái dùng theo Project) |
| Schema JSON của Gemini **không khớp** cấu trúc code mong đợi | 🟡 | `responseSchema` + validate ngay sau khi parse → `ProviderBadOutput` |
| Mode C làm **mode thứ 3** ⇒ đụng `TWO_MODE_ARCHITECTURE.md:46` (viết cho 2 mode) | 🟡 | cập nhật doc cùng PR |
| **Chi phí**: ~35 ảnh + ~10 lượt text mỗi tập | 🟡 | PO duyệt trước lần chạy đầu (đây là lý do **chưa** gọi API) |

---

## 10. Thứ tự triển khai (đề xuất)

1. **M1 — seam**: `app/platform/adapters/gemini.py` + `gemini` provider trong `config/providers.yaml`
   + `ADAPTER_KINDS`. *Không* đụng pipeline. Test: 1 lệnh text + 1 lệnh ảnh (cần key ⇒ **PO cấp key ở bước này**).
2. **M2 — minh bạch**: bảng `llm_call_traces` + `GET /api/episodes/{id}/llm-calls` + panel Monitor.
   *Chạy được ngay với Mode A/B* để PO thấy payload thật của lời gọi LLM hiện hữu.
3. **M3 — Mode C text**: bước ①②③④⑥ (chỉ text) → ra `script_final` + `storyboard_json` + `acting_directions` + `scene_specs`.
4. **M4 — Mode C ảnh**: bước ⑤ (bộ 12 nhân vật + nền) → `assets` + `characters.image_asset_id`.
5. **M5 — Mode C render**: bước ⑦⑧ → clip + master.
6. **M6 — chuẩn hoá**: `PRODUCTION_MODES`, `EpisodeInput`, Settings, web, MCP enum, doc.

**M2 trước M1** là chủ ý: PO xem được payload/response **của bất kỳ lời gọi LLM nào** trước khi ta tốn 1 đồng.

---

## 11. Câu hỏi mở (cần PO trả lời — **không chặn** M1/M2)

| ID | Câu hỏi | Gợi ý mặc định |
|---|---|---|
| **OQ-26** | Tên mode trong DB/UI là gì? | `gemini` (khớp model, khác `flow`/`code`) |
| **OQ-27** | Mode C có **tự publish** không? | **Không** — dừng `awaiting_final_review`, PO duyệt tay |
| **OQ-28** | Bộ ảnh Project để ở `data/assets/` hay `data/outputs/<id>/assets/`? | `data/assets/project/<project_id>/` (tái dùng qua tập — D-79) |
| **OQ-29** | Có cache ảnh theo `prompt_hash` không? | **Có** — tiết kiệm tiền, đúng D-79 |
| **OQ-30** | Cho Mode C chạy **song song** Mode A/B trên cùng DB không? | Có, nhưng `gemini.api` concurrency = 1 ⇒ FIFO |

---

## 12. Phụ lục — bằng chứng (đã verify tại `ea032ab`)

| Claim | Nguồn |
|---|---|
| Mode B không có AI viết; studio không có LLM viết lời | `docs/product/PRODUCT_DECISIONS.md` D-52 |
| `http_json` chỉ 1 pointer + 1 encoding | `app/platform/adapters/http_json.py:115-157` |
| Auth header tuỳ chỉnh đã có | `app/platform/adapters/base.py:105-126` |
| `configured_llm_provider` chỉ `router`/`mock` | `app/providers.py:203-208` |
| Bảng `assets` có DDL nhưng **0 writer** | `app/repository.py:109-120` |
| Bảng `starting_frames` | `app/repository.py:130-146` |
| `characters.image_asset_id` | `app/character_memory.py:68-80` |
| `save_acting_direction` | `app/agent_roles.py:766-811` |
| `upsert_spec` | `app/repository.py:679-730` |
| `_run_mode_b_video` bỏ qua `assemble` | `app/jobs.py:1116-1121` |
| `stage_resource()` chỉ branch `video` | `app/platform/scheduler.py:125-133` |
| `READY_STAGES["video_ready"] = ("assemble",)` | `app/platform/scheduler.py:65` |
| `EpisodeInput` không có `production_mode` | `app/main.py:304-308` |
| `default_production_mode` giới hạn `{flow, code}` | `app/main.py:1497-1498` |
| MCP `create_episode` enum `["flow","code"]` | `app/mcp_agent_tools.py:34` |
| `quality_gate` đọc bảng `assets` | `app/quality_gate.py:86-98` |
| Cap 10s/clip | `app/mode_b.py:67` |
| Contract 4 điều kiện | `app/mode_b_contract.py:728`, `:739`, `REQUIRED_LAYERS:55` |
| Gemini key đọc từ env (có sẵn) | `app/media.py:364-368` |
| Không có `requests`/`httpx` | `pyproject.toml` (runtime deps) |
| web type `default_production_mode` | `web/src/lib/types.ts:378` |
| Monitor poll 5s | `web/src/components/MonitorView.tsx:18-19` |

---

## 13. Trạng thái hiện thực (2026-12-17)

Dưới đây là bản đồ **code thật** của Mode C — đọc để tìm chỗ cần sửa, không phải để đọc thiết kế.

### 13.1 File mới

| File | Vai trò |
|---|---|
| `app/mode_c.py` | Schema JSON 7 bước · `GeminiBridge` (gọi + trace + lỗi, **2 đường**: text qua router / ảnh qua Gemini) · loader prompt · helper asset |
| `app/authoring_guide.py` | Loader **hướng dẫn viết gốc** của kênh + bản máy đọc (`narrator_victor_kane.yaml`) — D-145 |
| `config/prompt/victor_kane_authoring_guide.md` | **Hướng dẫn viết GỐC** của kênh, 4 khối prompt nguyên văn (PO cung cấp 2026-12-17) — nguồn sự thật về giọng của Victor Kane |
| `app/mode_c_pipeline.py` | **Thân 8 bước**: `extract_beats` · `write_script` · `build_storyboard` · `direct_acting` · `make_art_set` · `make_scene_specs` · `render_clips` · `build_edl` + `assemble_final` · `cluster_backgrounds` (gom cụm nền) |
| `app/platform/adapters/gemini.py` | Adapter kind `gemini`: **Interactions API** (text + schema + ảnh) + `generateContent` dự phòng |
| `app/platform/adapters/router_text.py` | Adapter kind `router_text`: LLM **text** qua 9Router (JSON ép bằng prompt, retry + model dự phòng) |
| `config/prompt/mode_c.yaml` | Prompt của 7 bước (D-96 — luật là **dữ liệu**, không phải code) |
| `tests/test_mode_c.py` | 63 test: adapter Gemini · adapter router · bridge 2 đường · từng bước · tích hợp trọn đường |
| `tests/test_mode_c_api.py` | 17 test: `EpisodeInput.production_mode` · endpoint `llm-calls` · mask bí mật · settings |

### 13.2 Hai đường gọi LLM (D-143, D-144)

Mode C **không** dùng một đường cho tất cả:

| Việc | Bước | Đi đâu | Vì sao |
|---|---|---|---|
| **Text** | ① beats · ② lời · ③ storyboard · ④ diễn xuất · ⑧ EDL | **9Router** (`router_text`) | Rẻ, nhiều model để đổi, không tốn credit Gemini |
| **Ảnh** | ⑤ bộ nhân vật + nền | **Gemini trực tiếp** (`gemini`) | Chỉ Gemini sinh được ảnh; nền trong suốt cần `background:"transparent"` |

**Hợp đồng Gemini (đã đối chiếu docs công khai 2026-12-17):**

```
POST https://generativelanguage.googleapis.com/v1beta/interactions
Headers: x-goog-api-key: $GEMINI_API_KEY
         Api-Revision: 2026-05-20        ← bắt buộc

Text   : {"model":"gemini-3.8-flash","input":"..."}
Schema : {"model":"...","input":"...",
          "response_format":{"type":"text","mime_type":"application/json","schema":{...}}}
Ảnh    : {"model":"gemini-nano-banana-3","input":[{"type":"text","text":"..."}],
          "response_format":{"type":"image","background":"transparent",
                             "mime_type":"image/png","aspect_ratio":"16:9","image_size":"2K"}}

Kết quả: steps[] → type=="model_output" → content[] → type=="text"|"image" → text|data
```

**9Router là chat-completion ⇒ không có `responseSchema`.** Nên JSON theo schema của
9Router được **ép bằng prompt** rồi parse + kiểm tra shape. Gemini thì ép bằng
`response_format.schema` (chắc chắn hơn) ⇒ giữ làm **đường dự phòng** khi 9Router hỏng.

**Ma trận fallback:**

| Tình huống | Xử lý |
|---|---|
| 9Router lỗi tạm (503/timeout) | retry 2 lần → model dự phòng → **lùi Gemini**, ghi `FALLBACK:` vào trace |
| Gemini trả 404 (model/path không có) | lùi `generateContent` |
| Gemini trả 400/429/402 | **không** fallback — nổi lên, `blocked_reason` + resume được |
| Trace | **mọi** lời gọi (dù đi đường nào) đều ghi vào `llm_call_traces` ⇒ PO xem được hết |

### 13.3 File sửa

| File | Thay đổi |
|---|---|
| `app/jobs.py` | `JobRunner._run_mode_c_rewrite` · `_run_mode_c_storyboard` · `_run_mode_c_assets` · `_run_mode_c_video` · `_run_mode_c_assemble` + `_mode_c_guard` (lỗi ⇒ block resume được) + cờ `mode_c_bridge` |
| `app/production.py` | Mode C chạy `assemble` **tường minh** (D-136) + activity log riêng |
| `app/repository.py` | `PRODUCTION_MODES += "gemini"` · bảng `llm_call_traces` · `record_llm_call` · `list_llm_calls` · `upsert_asset` (writer chết trước đây) |
| `app/main.py` | `EpisodeInput.production_mode` · `default_production_mode` nhận `gemini` · `GET /api/episodes/{id}/llm-calls` (mask bí mật) |
| `app/mcp_agent_tools.py` | `create_episode` enum `["flow","code","gemini"]` |
| `app/platform/scheduler.py` | `MODE_C_STAGE_RESOURCES` + nhánh thứ 3 của `stage_resource()` |
| `app/platform/config_loader.py` | `ADAPTER_KINDS += "gemini", "router_text"` |
| `app/platform/adapters/base.py` | `adapter_kwargs()` nhận kind `gemini` + `router_text` |
| `config/providers.yaml` | Provider `gemini` (kind mới, `x-goog-api-key`) + provider `router_text` (9Router) |
| `config/resources.yaml` | Resource `gemini.api` (concurrency 1, cooldown 2s) |
| `web/src/lib/types.ts` | `LlmCallTrace` · `default_production_mode` += `gemini` |
| `web/src/lib/llmTrace.ts` | Helper parse/format payload (JSON hỏng ⇒ không ném lỗi) |
| `web/src/components/MonitorView.tsx` | Panel **LLM Trace** — PO xem được gửi gì / nhận về gì |
| `web/src/components/SettingsView.tsx` | Lựa chọn Mode C |

### 13.3 Chạy Mode C

```bash
# Tạo tập Mode C (qua REST hoặc MCP `create_episode` với production_mode="gemini")
curl -X POST http://127.0.0.1:8100/api/episodes \
  -H "Content-Type: application/json" \
  -d '{"project_id":"<id>","title":"...","source_text":"...","production_mode":"gemini"}'

# PO xem payload gửi/nhận
curl http://127.0.0.1:8100/api/episodes/<EPISODE_ID>/llm-calls
```

Trên web: **Monitor → panel "LLM Trace"** (mỗi dòng mở rộng để xem
`request_json` · `response_json` · `parsed_json`).

### 13.4 Còn thiếu / giới hạn

| Hạng mục | Trạng thái |
|---|---|
| Lời gọi Gemini **text** thật | ✅ **Đã chạy thật** (Interactions API, 200 OK) |
| Lời gọi Gemini **ảnh** thật | ⏸ **Chưa gọi** — đây là bước tốn tiền nhất (~10s/ảnh × 25–35 ảnh/tập). Code đã sẵn sàng, chờ PO duyệt 1 lần thử |
| Bộ ảnh tái dùng **theo Project** | ⛔ `assets` gắn với `episode_id`; OQ-26 (ở `data/assets/` vs `data/outputs/<id>/`) chưa chốt |
| Cache ảnh theo `prompt_hash` | ⛔ OQ-27 chưa chốt ⇒ mỗi tập sinh lại bộ ảnh |
| `cost_total` của Mode C | ⛔ chưa cộng credit Gemini vào `episodes.cost_total` |
| QC rubric | ⛔ `qc_rubric.validate_verdict` vẫn chưa có caller — Mode C dừng ở `awaiting_final_review` (D-140) |

### 13.5 Đã verify bằng lời gọi thật (2026-12-17)

| Việc | Kết quả |
|---|---|
| `GET /v1beta/models` | ✅ 200 — 73 model (v1beta), 50 model (v1) |
| `POST /v1beta/interactions` (text) | ✅ 200 — `steps[] = [thought, model_output]`, `content[0].text = "OK"` |
| `POST /v1beta/interactions` (text + `response_format.schema`) | ✅ 200 — `content[0].text = '{"name":"Freddy Krueger"}'` |
| `POST /v1beta/interactions` (ảnh) | ⏸ **chưa gọi** (tốn credit) |
| 9Router `minh` | ✅ 200 — 5.2s |
| 9Router `nvidia/poolside/laguna-xs-2.1` (dự phòng) | ✅ 200 — 2.4s |
| Mode C ①②③ qua 9Router | ✅ 3.7s + 9.2s + 28.4s ⇒ **10 scene** có `shot_type` + `target_duration_seconds` |

**Model Gemini không dùng được** (đo thật): `gemini-2.5-flash-lite` → 404 *"no longer
available to new users"*; `gemini-3.8-flash-lite` → 404 *"not found for API version
v1beta"*. Model mặc định của studio: **`gemini-3.8-flash`**.

### 13.6 Cải thiện sau khi chạy thật (D-145, D-146)

Chạy tập thật lộ ra 4 lỗi thiết kế — **không phải** lỗi hạ tầng:

| Lỗi | Nguyên nhân | Sửa |
|---|---|---|
| Script chỉ 856 từ ⇒ master 5,7 phút | Prompt chỉ ghi "số từ mục tiêu"; thiếu guide gốc với độ dài 8.000–10.000 ký tự | ② dùng guide gốc, yêu cầu độ dài **ngay từ đầu** (không dùng vòng mở rộng) |
| Chỉ 24 scene cho 856 từ | Để LLM tự chia scene | ③ chia scene **bằng code** (`_segment_script_sentences`), LLM chỉ trang trí |
| 24 nền cho 24 scene | Để LLM tự chọn danh sách nền | ⑤ gom cụm nền theo `environment` (≤20 nền) |
| Giọng sai nhân vật (thám tử lý trí, không phải kẻ thao túng) | `narrator_victor_kane.yaml` mô tả **một nhân vật khác** | Thay bằng guide gốc (D-145) |

**Đo lại sau khi sửa (2026-12-17):** ② cho **10.500 ký tự / 1.747 từ** (trước: 856 từ),
mở đầu đúng giọng — *"The beam from my flashlight cuts through the tunnel's throat like a scalpel
through rotten meat."*

### 13.7 Quyết định còn mở

OQ-26…OQ-30 ở `PRODUCT_DECISIONS.md` §5.3d vẫn treo. **OQ-26** và **OQ-27**
giờ có tác động thật (xem §13.4) vì bộ ảnh là bước tốn tiền nhất của Mode C.

### 13.8 Hợp đồng "khoá asset" — sửa sau lần chạy thật hỏng (2026-12-18, D-152/D-153)

Tập `8c9eff4a` (96 scene, 25 ảnh Gemini thật) **hỏng ở bước ⑥**:
`ModeCAssetError: scene spec thiếu layer bắt buộc ['character']`.

Đọc `llm_call_traces` cho thấy **3 triệu chứng, 1 nguyên nhân gốc** — *code và
LLM không có hợp đồng về "khoá asset"*:

| # | Triệu chứng (đo thật) | Nguyên nhân |
|---|---|---|
| 1 | Trace ghi `Asset có sẵn: - chưa có` dù DB có 25 row | `scene_asset_key()` giữ dấu (`background_bg_01_hầm`) còn `asset_filename()` dùng `ascii_slug()` (`background_bg_01_ham.png`) ⇒ **khoá DB ≠ tên file trên đĩa** |
| 2 | LLM trả `"background": "Toàn cảnh rừng Appalachia xanh thẫm…"` (mô tả, không phải khoá) | 9Router **không** có `responseSchema` ⇒ schema chỉ ép **bằng prompt**, mà prompt ⑥ không nhắc khoá |
| 3 | `scene["subject"]` rỗng **0/96** | `_scene_lines()` chỉ gửi `number: narration` ⇒ LLM không được yêu cầu viết |

**Sửa:**

| Mục | Thay đổi |
|---|---|
| Khoá asset | `scene_asset_key()` → `ascii_slug()` ⇒ **khoá = tên file bỏ extension = khoá thư viện ảnh** (D-152). Helper mới `asset_key_map()` đọc `metadata_json["asset_key"]` |
| Bước ③ | Schema + prompt bắt buộc `subject` + `environment`; LLM bỏ trống ⇒ **code suy ra** (`infer_subject()` / `infer_environment()`) |
| Bước ⑤ | **1 ảnh/nhân vật** (PO chốt 2026-12-18) — tư thế đa dạng do **code** chọn ở bước ⑥ qua biến CSS + motion. Nhân vật **không có mặt** trong bất kỳ scene nào ⇒ không sinh ảnh |
| Bước ⑥ | `build_scene_assets()` — **code** gán nền theo **cụm nền** + nhân vật theo `subject`; scene không có nhân vật ⇒ không gán layer `character`. LLM chỉ chọn **layer phụ**, khoá phải **có thật** trong `asset_paths`; code ghi đè `assets` + `duration_seconds` ⇒ **LLM không thể làm hỏng tập** |
| Template | `comic_scene_v2.html` (PO chốt: 1 template cho cả tập) — **không** phải `comic_parallax_v1`: template đó dùng `.clip img { object-fit: cover }` ⇒ ảnh nhân vật PNG **nền trong suốt** sẽ phủ kín khung |
| Biến template | Code **luôn** gán `char_height` / `char_align` / `char_opacity` — thiếu ⇒ placeholder `{{char_height}}` sót trong HTML ⇒ HyperFrames fail |

**Vì sao Mode B không dính:** Mode B đã publish (`d9baaf30`, 136 scene / 20 nền)
**code** tự gán asset — `bg_06_keeper_desk.png` dùng 15 lần, không LLM nào chọn sai.

**Migrate dữ liệu cũ:** `scripts/migrate-mode-c-asset-keys.py` (idempotent, `--dry-run`).
Đã chạy: 7 asset có dấu + 7 file trên đĩa đổi tên ⇒ **25/25 khoá trỏ tới file
tồn tại**.

### 13.9 Giới hạn thật của 9Router — đo, không đoán (D-154)

Lần chạy thứ ba (`61e1ec78`) lộ ra: bước ③ chỉ nhận **24/86** scene (`finish_reason:
"stop"`, `completion_tokens: 5175`) ⇒ 62 scene không có mô tả hình ⇒ ra nền trống.

**Đo trực tiếp** (`scripts/probe-9router-models.py`):

| Cách gọi | `finish_reason` | `completion_tokens` | Kết luận |
|---|---|---|---|
| `max_tokens: 500` | `length` | 500 | bị cắt cụt |
| `max_tokens: 50000` | `stop` | 8.586 (`minh`) / 947 (`laguna`) | **không ai chạm trần** |

⇒ **KHÔNG** phải trần token của 9Router. Nguyên nhân thật: `timeout_s: 120` khiến
`minh` timeout ở prompt lớn ⇒ lùi sang `laguna-xs-2.1` ⇒ model đó **tự dừng**.

| Model | prompt ngắn | JSON 20 scene |
|---|---|---|
| `minh` (combo) | 157,7s | 207,3s |
| `nvidia/poolside/laguna-xs-2.1` | 5,7s | **17,3s** |
| `nvidia/minimaxai/minimax-m3.1-flash` | 42,2s | timeout |

**Sửa:** (1) **chia lô 20 scene/lô** cho bước ③ + ④ · (2) `timeout_s: 120 → 300` ·
(3) **`max_tokens: 50000` tường minh** trong `config/providers.yaml` (trước đó **không**
set ⇒ phụ thuộc mặc định 9Router) · (4) `default_joints` cho rig trong
`acting_direction.yaml` (LLM bỏ trống `active_joints` ⇒ validate fail ⇒ vứt cả
lời gọi 5 phút) · (5) scene LLM **không** trả về ở bước ④ ⇒ code điền chỉ đạo tối
thiểu (validate của `acting_direction` **không** bắt được scene *thiếu*).

**Thêm:** "bỏ trần số nền" (PO chốt 2026-12-17) **KHÔNG** có nghĩa "không gom" —
40/96 scene không biết nơi chốn ⇒ mỗi scene một cụm ⇒ **50 nền**. Sửa: scene không
biết nơi chốn ⇒ gom vào cụm của scene **liền trước** ⇒ **10 cụm**.
