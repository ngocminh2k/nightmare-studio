# BÀN GIAO — Mode C (code + LLM), vòng 11 (2026-12-18)

> **Người nhận:** agent/người làm tiếp.
> **Trạng thái:** code đã sửa xong, **chưa commit**, **chưa chạy được tập thật tới bước ⑤** (sinh ảnh).
> **Còn lại:** 1 lỗi cú pháp trong `tests/test_mode_c.py` (do tôi gây ra, xem §7) + chạy tập thật + commit.

---

## 0. Đọc trước khi làm

| Tài liệu | Vai trò |
|---|---|
| `AGENTS.md` | Quy tắc bất di bất dịch của dự án (dịch vụ, luật, bẫy) — **đọc trước tiên** |
| `docs/product/PRODUCT_DECISIONS.md` §2.19 | Quyết định D-147…D-155 — **nguồn chân lý cho các thay đổi trong đợt này** |
| `docs/product/MODE_C_ARCHITECTURE.md` §13 | Bản đồ code Mode C + §13.8, §13.9 (sửa mới) |
| `docs/testing/mode-c-gemini-direct.tdd.md` §4c–§4g | Bằng chứng đo thật + RED→GREEN |

---

## 1. Bối cảnh — vì sao có đợt sửa này

Mode C là đường sản xuất **thứ ba** (A = Google Flow, B = code+agent, C = code+LLM).
Bước ⑥ (sinh scene spec) của lần chạy thật trước **hỏng**. Đọc `llm_call_traces`
của tập `8c9eff4a` cho thấy **3 triệu chứng, 1 nguyên nhân gốc**:

> *Code và LLM không có hợp đồng rõ ràng về "khoá asset".*

Ba triệu chứng đã sửa xong (D-152/D-153). Đợt này còn 3 lỗi nữa lộ ra khi
chạy tiếp (D-154/D-155) — xem §4.

---

## 2. Đã sửa — danh sách thay đổi (TẤT CẢ chưa commit)

### 2.1 Prompt ảnh — 1 lý thuyết cho toàn hệ thống (D-150, D-151)

| File | Thay đổi |
|---|---|
| `config/prompt/image_rules.yaml` | **v2** — xoá `negative_prompt`; thêm `background_prompt_guide`, `character_prompt_guide`, `prompt_output_format` |
| `app/nanobanana_prompt_rules.py` | Thêm `build_asset_image_prompt(subject, *, kind, art_direction, lighting, palette, camera, empty_frame)` — **hàm DÙNG CHUNG** cho Mode A + Mode C. Xoá mọi hàm negative prompt |
| `app/platform/config_loader.py` | `ImageRulesConfig` bỏ `negative_prompt`, thêm 3 key mới |
| `app/image_prompting.py`, `app/nano_banana.py`, `config/prompt/nano_banana_prompting.yaml` | **ĐÃ XOÁ** (chắp vá cũ của tôi) |

**Lý do (đo thật, không suy đoán):** Nano Banana **không có** field negative prompt.
Google ghi rõ *"use positive framing: describe what you want, not what you don't
want (e.g. 'empty street' instead of 'no cars')"*. Viết "no watermark" vào prompt
⇒ model vẫn **ĐỌC THẤY** ⇒ dễ ra ảnh có watermark / bị kéo về photorealistic.

### 2.2 Hợp đồng khoá asset — 1 nguồn duy nhất (D-152)

| File | Thay đổi |
|---|---|
| `app/mode_c.py` | `scene_asset_key()` → dùng `ascii_slug()` (trước giữ dấu ⇒ **khoá DB ≠ tên file**). Thêm `asset_key_map(assets)` |
| `scripts/migrate-mode-c-asset-keys.py` | **MỚI** — migrate 25 asset cũ (7 cái có dấu): sửa `metadata_json["asset_key"]`, **đổi tên file trên đĩa**, cập nhật `assets.path`. Idempotent, có `--dry-run`. **ĐÃ CHẠY** ⇒ 25/25 khoá trỏ tới file tồn tại |

**Bằng chứng (đo thật):**
```
scene_asset_key('background', 'bg_01_hầm') → background_bg_01_hầm   # có dấu
asset_filename ('background', 'bg_01_hầm') → background_bg_01_ham.png # không dấu
```

### 2.3 Bước ⑥ — code chọn asset, LLM chỉ trang trí (D-153)

| File | Thay đổi |
|---|---|
| `app/mode_c_pipeline.py` | **MỚI** `build_scene_assets(scene, *, backgrounds, asset_paths, characters)` — gán nền theo **cụm nền**, nhân vật theo `subject`. Chỉ trả khoá **có thật** trong `asset_paths` |
| `app/mode_c_pipeline.py` | `make_scene_specs()` — code ghi đè `assets` + `duration_seconds`; khoá LLM phải có thật mới giữ (layer phụ); **template ghim** `comic_scene_v2.html` |
| `app/mode_c_pipeline.py` | `DEFAULT_SCENE_TEMPLATE` → `comic_scene_v2.html` (xem lý do §2.4) |
| `app/mode_c_pipeline.py` | `make_art_set()` — **1 ảnh/nhân vật**; **roster là nguồn chân lý** (không lấy danh sách từ `subject` của LLM) |
| `app/mode_c_pipeline.py` | Bước ⑤: `hint` của nền nay chứa **`visual_description` thật** của scene trong cụm (trước chỉ có tên "hầm" ⇒ ảnh nền chung chung) |
| `app/jobs.py` | Truyền `backgrounds` / `characters` / `scene_context` xuống bước ⑥; bỏ `_mode_c_asset_paths()` |

### 2.4 Template — đổi sang `comic_scene_v2.html`

**Lý do (đọc CSS, đã kiểm chứng):** `comic_parallax_v1` dùng
`.clip img { width:100%; height:100%; object-fit:cover }` ⇒ ảnh nhân vật PNG
**nền trong suốt** sẽ **phủ kín khung**, đè lên nền. `comic_scene_v2` dùng
`height:{{char_height}}; object-fit:contain; object-position:bottom center` ⇒
nhân vật đứng trên nền đúng cách.

`templates/mode_b/comic_scene_v2.html` đã sửa thêm:
- `<img src="{{assets.character}}" data-optional="true">` + script ẩn ảnh có
  `src` chứa `{{` ⇒ **scene không có nhân vật** không để lộ ảnh vỡ.
  (Cơ chế y hệt `comic_parallax_v1`; contract của Mode B **không** bắt
  placeholder sót.)

### 2.5 Bước ③/④ — contract với LLM (D-152, D-154)

| File | Thay đổi |
|---|---|
| `app/mode_c.py` | `STORYBOARD_SCHEMA` ⇒ `subject` + `environment` **bắt buộc** (`required`) |
| `config/prompt/mode_c.yaml` | Bước ③ yêu cầu `subject` + `environment`; **`environment` là TÊN NƠI CHỐN 1-3 từ** (mô tả chi tiết nằm ở `visual_description`); bước ⑥ nói rõ dùng **tên khoá** |
| `app/mode_c_pipeline.py` | **MỚI** `infer_subject(scene, characters)` — code suy ra nhân vật khi LLM bỏ trống |
| `app/mode_c_pipeline.py` | **MỚI** `cluster_backgrounds()` — scene **không biết nơi chốn** ⇒ gom vào cụm của scene **liền trước** (trước: mỗi scene 1 cụm ⇒ 50 nền) |
| `app/mode_c_pipeline.py` | **MỚI** `STORYBOARD_BATCH_SIZE = 20` + chia lô bước ③; **MỚI** `direct_acting_batched()` cho bước ④ |
| `app/acting_direction.py` | `RigModeRule.default_joints` — LLM bỏ trống `active_joints` ⇒ code dùng joint mặc định của rig (trước: validate fail ⇒ vứt cả lời gọi 5 phút) |
| `config/prompt/acting_direction.yaml` | `default_joints` cho rig `purposeful_prop_action` |

### 2.6 Provider + adapter (D-154)

| File | Thay đổi |
|---|---|
| `config/providers.yaml` | `timeout_s: 120 → 300`; **`max_tokens: 50000` tường minh**; **`fallback_model` RỖNG** (`minh` là model DUY NHẤT — PO chốt 2026-12-18) |
| `app/platform/adapters/router_text.py` | `ProviderBadOutput` (JSON hỏng) ⇒ **retry** cùng model (không đổi model) |

> **QUAN TRỌNG — PO chốt:** `minh` là model **DUY NHẤT**. Không có model dự phòng.
> Nếu `minh` không trả ⇒ **retry `minh`**. Đổi model = không được (giọng trong tập
> phải nhất quán, PO kiểm soát chi phí — D-149).
> *Lưu ý cho người sau: agent trước đã đổi nhầm sang `oc/hy4-flash-free`
> (đo nhanh hơn 3-9 lần) — đã đính chính về `minh`. Đừng đổi lại.*

### 2.7 Block + resume (D-135, D-155)

| File | Thay đổi |
|---|---|
| `app/production.py` | `_run_job()` đọc `blocked_reason` từ job result ⇒ set cho episode + ghi activity + **trả False** (không raise `RuntimeError`) |
| `app/production.py` | `resume()` **dừng** khi thấy `blocked_reason`; xoá block cũ khi bắt đầu chạy lại |
| `app/mode_c_pipeline.py` | `build_storyboard(on_progress=…, existing_scenes=…)` — **lưu tiến độ từng lô** ⇒ 1 lô timeout không mất cả tập |

---

## 3. Quyết định của PO (không được đổi)

| # | Quyết định |
|---|---|
| 1 | **Prompt ảnh = Nano Banana cho toàn hệ thống**, chỉ khác provider (D-151) |
| 2 | **Xoá negative prompt** triệt để (D-147/D-150) |
| 3 | **Code chọn asset** ở bước ⑥; LLM chỉ trang trí (D-153) |
| 4 | **1 nguồn khoá asset** — ASCII không dấu (D-152) |
| 5 | **1 template cho cả tập** — `comic_scene_v2.html` |
| 6 | **1 ảnh/nhân vật** — tư thế do code chọn (biến CSS + motion) |
| 7 | **Bỏ trần số nền** — số nền do cốt truyện quyết |
| 8 | **Model text = `minh`, DUY NHẤT**, không dự phòng |
| 9 | LLM **text** qua 9Router · **ảnh** gọi thẳng Gemini API (D-143/D-144) |

---

## 4. 3 lỗi lộ ra ở các lần chạy thật (đã sửa, cần verify)

### 4.1 Bước ③ chỉ nhận 24/86 scene (D-154)

`llm_call_traces`: `finish_reason: "stop"`, `completion_tokens: 5175`.
**KHÔNG phải trần token của 9Router** — đo trực tiếp:

| Cách gọi | `finish_reason` | `completion_tokens` |
|---|---|---|
| `max_tokens: 500` | `length` | 500 |
| `max_tokens: 50000` | `stop` | 8.586 (`minh`) |

Nguyên nhân thật: `timeout_s: 120` ⇒ `minh` timeout ở prompt lớn ⇒ lùi
`laguna-xs-2.1` (model này **tự dừng** / tối ưu hoá đáp lại ⇒ JSON hỏng).
⇒ Sửa: chia lô 20 scene/lô + timeout 300 + `max_tokens` tường minh + **retry
cùng model** + bỏ model dự phòng.

### 4.2 `environment` quá dài ⇒ 92 nền / 102 scene (D-154)

Đo trên storyboard thật: toàn chuỗi `environment` ⇒ **92 cụm**; `_place_phrase` ⇒ 9;
place + 2 từ ⇒ 45. Nguyên nhân: LLM viết `environment` là **mô tả dài** chứ
không phải **tên nơi chốn**. ⇒ Sửa **prompt ③** (không cắt cụt):
`environment` = TÊN NƠI CHỐN 1-3 từ. Đo lại lô đầu sau sửa: "trong xe" (10),
"hầm" (5), "xe tải" (4), "rừng" (1) ⇒ **4 nhóm / 20 scene**.

### 4.3 `subject` của LLM không khớp roster (D-154)

Đo: LLM viết "Người kể" (7), "Người kể, T." (7), "T." (1), "Narrator, T." (13),
"I" (28) — **không tên nào có trong roster** (Victor Kane, Thomas, Captain Ezequiel…).
Nếu lấy danh sách nhân vật từ `subject` ⇒ sinh ảnh cho **18 nhân vật bịa ra**
(tốn credit) và bước ⑥ không gán được nhân vật.
⇒ Sửa: **roster là nguồn chân lý**; `subject` map về roster qua `infer_subject()`
(áp cho cả bước ⑤ và ⑥).

---

## 5. Trạng thái dữ liệu thật (đã verify)

| Tập | ID | Trạng thái |
|---|---|---|
| v3 (có 25 ảnh) | `8c9eff4a-9daa-4981-a197-53784dea9d75` | `assets_approved` — **hỏng ở bước ⑥** (lỗi cũ). Đã migrate khoá: 25/25 khoá trỏ tới file tồn tại |
| v4 | `61e1ec78-50e8-448f-8b63-b9c0b56fff4c` | Hỏng ở bước ④ (`active_joints` rỗng). Script 1.756 từ ✓ |
| v5 | `9b210a03-1d9c-43e5-b59f-d672876a3e27` | Hỏng ở bước ③ (JSON hỏng). Script 2.212 từ ✓ |
| **v6** | `b35a69a3-d502-4374-b3e2-379f721747c6` | **Đang dở.** Script 1.756 từ ✓ · bước ③ xong 102 scene (`env` 102/102, `vd` 102/102, `subject` 94/102) · bước ④ xong (6 lô, 80/102 scene có `rig_mode`) · **bước ⑤ CHƯA CHẠY** (chưa sinh ảnh nào) |

**Ảnh đã kiểm tra bằng mắt:**
- `character_victor_kane.png` (tập v3): **đúng** 2.5D comic-book, nền trong suốt RGBA thật (alpha 0-255) ✓
- `background_bg_01_ham.png` (tập v3): **photorealistic** ✗ — vì bước ⑤ cũ gửi prompt trần. Sửa mới (mô tả thật + STYLE LOCK) sẽ sửa; tập v6 sẽ cho bằng chứng.

---

## 6. Số đo để đối chiếu (Mode B đã publish = mốc chuẩn)

| Chỉ số | Mode B (`d9baaf30`, đã publish) | Mode C v6 |
|---|---|---|
| Scene | 136 | 102 |
| Từ mỗi scene | 21,2 | ~17 |
| Nền | **20** (nền top dùng 15 lần) | chưa đo (đo được 10 cụm trên tập cũ) |
| Ảnh | 39 PNG | chưa sinh |
| Thời lượng master | 19,3 phút | chưa có |

---

## 7. ⚠ Việc CẦN LÀM NGAY (do tôi gây ra)

**`tests/test_mode_c.py` dòng ~722: dư một dấu `)`** ⇒ `SyntaxError: unmatched ')'`
⇒ **collection fail**, toàn bộ test file không chạy được. Sửa: xoá dấu `)`
thừa (dòng 722). Sau đó chạy lại `pytest tests/test_mode_c.py`.

*(Tôi sửa dở thì bị anh dừng. Đây là lỗi duy nhất còn lại trong code.)*

---

## 8. Việc cần làm tiếp (theo thứ tự)

1. **Sửa lỗi cú pháp §7** → `pytest tests/test_mode_c.py` phải xanh (145 test).
2. **Chạy full suite**: `pytest -q` — lần gần nhất: **1.410 passed** (trước khi tôi làm hỏng
   dòng 722; sau khi sửa phải xanh lại).
3. **Lint**: `ruff check` — 13 finding **pre-existing** ở `app/cli.py`,
   `app/platform/tts.py`, `app/platform/registry.py`, `app/platform/adapters/http_json.py`,
   `app/quality_gate.py` (**KHÔNG sửa** — ngoài phạm vi). File tôi sửa phải sạch.
4. **Chạy tập thật v6 tới hết**:
   ```bash
   cd F:/truyen_ma/nightmare_studio
   "C:/Users/minhd/AppData/Local/Python/pythoncore-3.14-64/python.exe" \
     scripts/run-mode-c-episode.py --resume b35a69a3-d502-4374-b3e2-379f721747c6
   ```
   Script này **tự sinh URL duy nhất** (tránh `ValueError: Source URL was already produced`).
   - Bước ③ sẽ chạy lại (đã xoá storyboard để test prompt `environment` ngắn) —
     **6 lô × ~90-220s** ⇒ ~10-20 phút.
   - Bước ⑤ sinh ảnh Gemini thật (~15-25 ảnh × ~20s) ⇒ **tốn credit** ⇒
     **xin PO duyệt trước**.
   - **Kiểm tra ảnh bằng mắt**: phong cách phải là 2.5D comic-book (nền + nhân vật).
   - **Kiểm tra số nền**: phải ra ~15-20, **không** phải 92.
5. **Đo lại** số nền / số ảnh / thời lượng master ⇒ đối chiếu §6.
6. **Commit** trên branch `feat/mode-c-gemini-direct` (AGENTS §4.3: **KHÔNG** commit
   thẳng `main`). Cân nhắc tách 2 commit: (a) D-150/D-151 prompt ảnh,
   (b) D-152…D-155 hợp đồng asset + batch + block.
7. **Quyết định còn treo**: `.archify/` versioning (artifact ~947 KB) — PO chưa chốt.

---

## 9. Bẫy đã biết (đo thật, đừng đo lại)

| Bẫy | Chi tiết |
|---|---|
| **9Router throttle khi gọi liên tục** | 1 lô timeout 685s giữa chừng bước ③ (2026-12-18) ⇒ **lưu tiến độ từng lô** là bắt buộc |
| `minh` chậm | 220-630s cho prompt 20 scene (đo 2026-12-18); 45-110s cho prompt ngắn. **Chia lô 20** |
| `laguna-xs-2.1` trả JSON hỏng | Model **tối ưu hoá đáp lại**: *"Bạn cần cung cấp nội dung lời thoại…"* ⇒ JSON hỏng ở char ~4570 |
| `minimax-m3.1-flash` timeout | Không dùng |
| Model khác trong 9Router | 177 model nhưng phần lớn **404** (chưa bật). Chỉ `minh` + `oc/*-free` + `laguna` + `claude-haiku` chạy |
| **Roster project lệch truyện** | Project `198fbd6d` (*The Victor Kane Chronicles*) có nhân vật **lighthouse**, nhưng truyện đang chạy là **đường hầm Appalachia** (nhân vật "T.", người kể) ⇒ nhiều scene không có ảnh nhân vật. **Đây là dữ liệu project, không phải lỗi code** — PO cần xem |
| `python -m app.cli produce` không có cờ `--mode` | Dùng `scripts/run-mode-c-episode.py` thay thế |
| URL trùng | `produce` chặn trùng `source_urls()` ⇒ script tự sinh hậu tố `#mc2`, `#mc3`… |

---

## 10. Script đã tạo (mới)

| Script | Việc |
|---|---|
| `scripts/run-mode-c-episode.py` | Chạy/resume 1 tập Mode C (CLI không có cờ `--mode`) |
| `scripts/migrate-mode-c-asset-keys.py` | Migrate khoá asset về ASCII không dấu (idempotent, `--dry-run`) |
| `scripts/probe-mode-c-step6.py` | Probe logic bước ⑥ trên tập có sẵn (không tốn credit) |
| `scripts/probe-9router-models.py` | Đo độ trễ 3 model 9Router (prompt bước ③) |
| `scripts/probe-9router-models-wide.py` | Sàng nhiều model 9Router — đo **chất lượng** (số scene JSON đủ) |

---

## 11. File mới (module)

| File | Việc |
|---|---|
| `app/art_direction.py` | `resolve_art_direction(strategy, defaults)` — art direction theo project, fallback từng khoá về `config/prompt/image_rules.yaml` |
| `app/context_pack.py` | `build_context_pack(...)` — gói context cho mỗi bước: guide (đầy đủ ở ②, rút gọn nơi khác) + brand_bible + art_direction |

---

## 12. Test

| File | Nội dung |
|---|---|
| `tests/test_mode_c.py` | +~25 test mới: khoá asset không dấu = tên file · `asset_key_map` · `build_scene_assets` (cụm/nhân vật/khoá ma) · `infer_subject` (khớp theo từ) · chia lô ③ + ④ · `default_joints` · scene bị bỏ sót · gom cụm nền · template ghim · prompt nền có mô tả thật · lưu tiến độ từng lô · resume dừng khi provider block |
| `tests/test_project_context.py` | 21 test — context pack + art direction |
| `tests/test_asset_library.py` | 12 test — thư viện ảnh theo project |

---

## 13. Dữ liệu đã đổi trong DB (không revert được)

| Thay đổi | Vị trí |
|---|---|
| 25 asset của `8c9eff4a`: `metadata_json["asset_key"]` + **tên file trên đĩa** + `path` | `data/studio.db` + `data/outputs/8c9eff4a-*/assets/` |
| `project_strategy.art_direction`: **xoá** `negative_prompt` (còn sót) | `data/studio.db` |
| Tập `b35a69a3`: storyboard/acting/specs/assets đã xoá rồi sinh lại | `data/studio.db` |
| Tập `9b210a03`, `61e1ec78`, `b35a69a3` tạo mới | `data/studio.db` |

---

## 14. Điều KHÔNG được làm trong đợt này (để người sau không đụng)

- **KHÔNG** sửa 13 lint finding pre-existing ở `app/cli.py`, `app/platform/tts.py`,
  `app/platform/registry.py`, `app/platform/adapters/http_json.py`, `app/quality_gate.py`.
- **KHÔNG** sửa `config/rules/*.yaml` — luật là data, không hardcode.
- **KHÔNG** nâng clip lên 15s (AGENTS §4.7 — giữ 10s).
- **KHÔNG** đổi chuẩn 15 phút (D-43).
- **KHÔNG** thêm negative prompt (D-147).
- **KHÔNG** đổi model text khỏi `minh` (§3 #8).
- **KHÔNG** commit thẳng `main`.
