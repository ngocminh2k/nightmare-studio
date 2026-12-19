# Nightmare Studio — Two-Mode Architecture Specification

**Status:** Draft for Product Owner review · 2026-12-13
**Traceability:** D-13, D-19, D-20, D-21, D-30, D-31, D-32, D-39, D-40, D-41, D-43…D-47 · R-MODA-xx, R-MODB-xx, R-SF-xx, R-BUD-xx

> ⚠️ **TÀI LIỆU NÀY ĐÃ CŨ Ở PHẦN "2 MODE" (D-141, 2026-12-17).**
> Repo nay có **3 mode**: `flow` (Mode A), `code` (Mode B), `gemini` (Mode C).
> Mode C là đường thứ ba **tự trị** — code studio gọi Gemini API trực tiếp và
> thay phần việc của AI Agent. Tài liệu chuẩn cho Mode C:
> [`MODE_C_ARCHITECTURE.md`](MODE_C_ARCHITECTURE.md).
> Các phần còn lại của file này (contract chung, Mode A, Mode B, đường dẫn ảnh
> D-57) **vẫn đúng** — Mode C tái dùng chúng.
> Dòng cũ khẳng định *"hiện tại chỉ có 2 mode thật … một `if mode == "flow" / "code"`
> là đủ"* ở §2 **không còn đúng**: nay có 3 nhánh.
>
> **Cập nhật 2026-12-19 — Mode B v2 + ACP Workspace:** Workflow Mode B (`code`) đã được
> chuẩn hoá lại theo toàn bộ các bước thực chiến từ Mode C (`beats`, `episode_cast` +
> `role="entity"`, `acting_direction`, `art_set_plan` gom cụm nền + biến thể hành động +
> tái dùng `asset_library`, `build_scene_specs_auto` + override `action_*.html`, khép kín
> `assemble`) và tích hợp **ACP Split-View Workspace (`/studio`)** điều khiển `agy acp`
> qua MCP `:8200`. Tài liệu chuẩn cho Mode B v2:
> [`MODE_B_ACP_ARCHITECTURE.md`](MODE_B_ACP_ARCHITECTURE.md).

---

## 1. Vì sao hai mode

Google Flow credit là tài nguyên có hạn và có thể tắt bất thức. Nếu toàn bộ sản xuất phụ thuộc nó, kênh chết khi credit cạn. Hai engine độc lập giữ kênh sống.

Điểm mấu chốt: **hai mode chia sẻ phần lớn pipeline.** Chỉ khác ở 2 stage: `frames` (sinh ảnh) và `video` (render clip). Tất cả phần còn lại — storyboard, audio, mix, assemble, package, quality, publish — giống nhau.

```
                     ┌──────────── shared ────────────┐
research → scripted → storyboard →                      ├→ mix → assemble → package → quality → schedule → publish
                     │   frames  →   video             │
                     └──────┬──────────────┬───────────┘
                            │              │
                     ┌──────▼──────┐ ┌─────▼──────────────┐
                     │  MODE A     │ │  MODE B            │
                     │  flow       │ │  code              │
                     │  FlowKit    │ │  HyperFrames       │
                     │  AI video   │ │  Agent viết code   │
                     └─────────────┘ └────────────────────┘
```

## 2. Interface chung

Cả hai mode implement cùng một contract (mở rộng `MediaProvider` hiện có ở `app/media.py:56`):

```python
class ProductionMode(Protocol):
    name: str  # "flow" | "code"

    def render_clip(self, frame: FrameResult, scene, output_path) -> ClipResult:
        """Render clip 3–5s từ starting frame + motion plan."""

    def estimate_cost(self, scenes) -> CostEstimate:
        """Ước lượng credit/tài nguyên trước khi bắt đầu tập."""
```

> **Sau D-57:** `generate_starting_frame` **không còn thuộc contract của studio** — ảnh do agent nộp qua MCP
> (`upsert_starting_frame`) vào cả hai mode. Studio chỉ nhận & lưu.

Đây là **điểm mở rộng duy nhất** — không phải interface có nhiều implementation giả. ~~Hiện tại chỉ có 2 mode thật, và Mode B chưa tồn tại, nên không nên tạo registry/factory phức tạp; một `if mode == "flow" / "code"` trong `JobRunner` là đủ (YAGNI).~~

> **Cập nhật D-141 (2026-12-17):** câu trên **đã lỗi thời**. Nay có **3 mode thật**
> (`flow` / `code` / `gemini`) và Mode C **đã tồn tại**. Vẫn đúng nguyên tắc
> "không tạo registry/factory phức tạp" — `JobRunner` nay có **3 nhánh mode**,
> mỗi nhánh là 1 hàm. Chi tiết: [`MODE_C_ARCHITECTURE.md`](MODE_C_ARCHITECTURE.md).

## 3. Mode A — Google Flow

### 3.1 Thành phần (đã có, giữ nguyên)
| Thành phần | Vị trí | Ghi chú |
|---|---|---|
| Provider | `app/media.py:1446` `GoogleFlowKitMediaProvider` | HTTP → flowkit :8100 → WS → Chrome extension → flow.google.com |
| Account registry | `data/flow-accounts.json` | 7 account, `active` |
| Rotation | `rotate_to_next_account`, `_is_quota_error`, `_block_seconds_for`, `_wait_for_cooldown` | pacing 1800s |
| Character ref | `_character_media_id` | giữ khuôn mặt Victor qua các scene |
| Model ảnh | **Không còn trong studio** — ảnh do agent sinh (Nano Banana 3) và nộp qua MCP (D-57) |
| Model video | `omni_flash` (1.1 / 1.2) | cap 10s |
| Motion prompt | `veo_video_prompt_messages`, FlowKit multi-shot breakdown | |

### 3.2 Luồng (sau D-62 — **ảnh Mode A đi qua Google Flow**)
```
scene → build_nanobanana_image_prompt(scene) + character/environment/prop spec
      → [AGENT tự sinh ảnh Nano Banana 3 trong Antigravity] → PNG
      → MCP upsert_starting_frame(bytes) → assets/.../scene-NNN.png
      → studio upsert starting_frames (provider='antigravity', submitted_by='agent')
      → generate_video(starting_frame, motion_prompt) → clips/scene-NNN.mp4
```

> **Thay đổi so với bản trước (D-57):** `generate_image()` của studio **không còn là nguồn ảnh chính**.
> Flow (mode A) chỉ còn làm **image-to-video**; ảnh do agent sinh và nộp qua MCP. Nhờ vậy hai mode
> dùng **cùng một nguồn ảnh** → visual universe nhất quán, và bớt một provider.

### 3.3 Ràng buộc vận hành
- **Concurrency = 1** (R-OPS-02). Code default hiện là `2` → phải đổi.
- **1 account tại một thời điểm**, xoay tuần tự (AGENTS.md §2).
- **Cap 10s/clip** (R-OPS-03).
- Không xoay account liên tục (92 lần/giờ = 0 clip — đã ghi nhận trong AGENTS.md §6).
- Hết credit → dừng cả tập (D-32).

## 4. Mode B — Code-Driven Animation

### 4.1 Nguyên tắc
- **Không AI sinh video.** Agent **sinh code** (D-30).
- Không phụ thuộc Google Flow, FlowKit, browser automation, hay credit của chúng (D-19).
- Không Kira AI (D-22).
- **Không được trở thành slideshow/zoom generic** (D-21). Phải là *truyện tranh chuyển động* (D-31).

### 4.2 Pipeline kỹ thuật (theo mẫu claude-animation-skills)
```
spec.json  ──▶  template.html  ──▶  HyperFrames  ──▶  mp4
```
Mẫu repo tham khảo (đã đọc): mỗi skill có `SKILL.md` + `build.py` + `template.html`; `build.py` điền spec vào template; HyperFrames render 1080×1920 @ 30fps. Thư viện dùng: GSAP (2D), Three.js (3D), Playwright headless (engine nặng).

**Nhưng:** output của repo tham khảo là *explainer/short-form* (1080×1920 dọc, flat vector, low-poly) — **không** phải horror 2.5D comic. Ta chỉ mượn **kỹ thuật** (spec→template→render), không mượn **style** (D-21).

### 4.3 Template của Nightmare Studio
Ta cần template riêng cho khung hình 16:9 ngang, phong cách 2.5D comic kinh dị:

```
template.html
├── <canvas> hoặc DOM layers
│   ├── layer 0: background plate (starting frame, cel-shaded)
│   ├── layer 1: mid parallax (foreground element, dust/paper)
│   ├── layer 2: subject (protagonist / prop) — có thể tách nền
│   ├── layer 3: FX (haze, grain, vignette, light shafts)
│   └── layer 4: text (chữ truyện tranh, panel border, SFX onomatopoeia)
└── GSAP timeline điều khiển camera + layer motion
```

**Vòng 6 (D-73, D-76): template KHÔNG còn là hằng số của studio.**

- **Agent tự tạo template mới cho dự án này** — không dùng template của claude-animation-skills (chỉ mượn kỹ thuật `spec → template → render`, D-21/D-40 giữ nguyên).
- Lưu ở **`templates/mode_b/`**, version trong Git.
- **Studio giữ HỢP ĐỒNG**, gồm 3 phần:
  1. **Tên lớp cố định**: `background`, `character`, `foreground` (+ `fx`, `text` tuỳ chọn).
  2. **Quy tắc compose**: lớp nào trước/sau, lớp nào được chuyển động.
  3. **Định nghĩa lỗi**: thiếu lớp bắt buộc ⇒ render fail rõ ràng.
- Agent tự do viết phần trình bày, transition, camera move, hiệu ứng **bên trong** khung đó.
- **Không** đặt schema `spec.json` đầy đủ (sẽ giới hạn agent — mâu thuẫn D-73).

**Vòng 7 (D-94, D-95): 4 điều kiện BẮT BUỘC + contract HyperFrames thật.**

Đọc `dist/docs/data-attributes.md` của package `hyperframes` v0.10.41:

| Hiện tượng | Sự thật |
|---|---|
| Composition | là **file HTML**, có `data-composition-id` (**bắt buộc**), `data-width`, `data-height`, `data-start`, `data-duration` |
| **`data-track-index`** | **chỉ để hiển thị — runtime KHÔNG đọc, KHÔNG quyết định thứ tự vẽ** |
| Thứ tự vẽ | do **CSS `z-index`** |
| Element có thời gian | gắn `class="clip"`; runtime bật/tắt theo `data-start` |
| Media | `data-media-start` · `data-volume` · `data-fade-in` · `data-fade-out` · `data-has-audio` |
| Lồng nhau | `data-composition-src` |
| Biến | `data-composition-variables` (mảng `{id,type,label,default}`) + `data-variable-values` (object override) + `window.__hyperframes.getVariables()` |

⇒ **"Lớp" của hợp đồng Mode B = phần tử HTML có `data-start`/`data-duration` + `z-index` tăng dần**, **không** phải khái niệm "layer" sẵn có của HyperFrames. Contract của ta là **lớp trên HyperFrames**.

**4 điều kiện BẮT BUỘC:**
1. Lớp `background` — luôn có.
2. Lớp `character` — ≥1 (template chỉ có nền thì không phải template tập).
3. Mỗi lớp có `data-start` + `data-duration` + `z-index` tăng dần.
4. Composition gốc có `data-composition-id` + `data-width` + `data-height`.

**Tuỳ chọn:** `foreground` · `camera` · `transition` · `motion` · `fx` · `audio` · `variables`.

⇒ Studio validate đúng 4 điều kiện, thiếu ⇒ **fail rõ ràng** (tên lớp/trường thiếu).

**HyperFrames CLI đã cài + xác minh (D-93):** `npm install -g hyperframes` → v0.10.41 (`heygen-com/hyperframes`), trên PATH. `hyperframes doctor` → ✓ Node v24.20.0 · ✓ FFmpeg 9.0.1 · ✓ Chrome headless-shell. Smoke test: `init --example blank` → `render` → **mp4 27.6 KB ra đúng**; `check` pass. Render: `hyperframes render -c <composition> -o <out> -f <fps> -q <quality>`.

**Chuyển động (R-MODB-06):**
| Loại | Ví dụ | Ưu tiên |
|---|---|---|
| Camera | push-in, pan, pull-out, handheld wobble | Must |
| Parallax | 2–3 tầng depth khác tốc độ | Must |
| Element motion | tóc/áo kéo theo, khói, ngọn nến, bụi | Should |
| FX | haze, grain, flicker, light shaft | Should |
| Panel motion | panel mới trượt vào, hắt bóng | Should |
| Full character animation | xương/khung hình nhân vật đầy đủ | **Later** — không cho v1 |

> Bằng chứng để tránh "slideshow/zoom": v1 phải có **≥2 lớp chuyển động độc lập** + camera move. Chỉ zoom 1 ảnh là fail.

### 4.4 Spec format & Hybrid Scene Spec Generation (cập nhật Mode B v2 — D-153)

Thay vì bắt Agent phải tự viết tay 180–250 file `spec.json` (dễ sinh khoá asset ma và tốn context), **Mode B v2 áp dụng mô hình Hybrid thừa hưởng từ Mode C ([`MODE_B_ACP_ARCHITECTURE.md`](MODE_B_ACP_ARCHITECTURE.md) §6)**:

1. **Baseline tự động bằng code (`build_scene_specs_auto`)**: gọi `build_scene_assets` + `build_scene_spec_direct` (0 LLM call) để gán đúng cụm nền + nhân vật chính/phụ (ưu tiên biến thể hành động từ `acting_directions`), dịch toàn bộ `rig_mode`/`camera_motion`/`tension_level`/`active_joints` thành biến CSS/data cho `comic_scene_v2.html` và chống giật nền liên tiếp.
2. **Agent override có chủ đích (`upsert_spec`)**: Artist / Acting Director chỉ override các scene đặc biệt (chuyển sang `action_*.html` tự đẻ theo D-128, chỉnh biến camera/FX ở cú hù climax) — đảm bảo 100% khoá asset đều tồn tại thật trong `assets`.

Ví dụ 1 scene spec cơ bản (`comic_scene_v2.html` hoặc `action_*.html`):

```json
{
  "scene_number": 42,
  "template": "comic_scene_v2.html",
  "duration_seconds": 4.2,
  "assets": {
    "background": "bg_attic_stairwell",
    "character": "char_victor_kane__flashlight"
  },
  "variables": {
    "camera_motion": "slow_push",
    "tension_level": "dread",
    "rig_mode": "purposeful_prop_action"
  }
}
```

**Vòng 6 (D-73, D-77): ranh giới đã đảo.** Agent sinh **cả** spec **và** template. Studio **không** ép template hằng số nữa.

**Cách giữ "visual universe" (D-31) — xử lý bằng thực nghiệm, không bằng ràng buộc code:**
PO: *"vì test nhiều và tìm ra cái hiệu quả và dùng"*. ⇒ Agent tạo **nhiều** template → test → đo **retention YouTube thật** (D-74) → cái nào hiệu quả thì dùng. **Không** ép token style chung, **không** gate so sánh ảnh tham chiếu.

⇒ Rủi ro được **chấp nhận có chủ đích**: có thể mất visual universe nếu agent tạo template lệch style. Đây là đánh đổi lấy tốc độ tìm ra template hiệu quả.

**Trong lúc chưa có YouTube API (D-78):** agent vẫn test sàng lọc bằng quality gate của studio (điểm QC, visual variety, prompt quality) để loại cái hỏng — nhưng **chưa kết luận** cái nào "tốt hơn" cho tới khi có retention thật.

→ **Chốt (inference):** số template hữu hạn và chuẩn hoá, ví dụ theo `shot_type` × `beat`:
`close_up_dread`, `wide_establishing`, `push_in_reveal`, `over_shoulder`, `detail_insert`, `tracking`.
→ **Đã đóng (vòng 6, D-73):** agent **tự** sinh template, không cần chốt trước số lượng. Tiêu chí chọn = **retention YouTube thật** (D-74).

### 4.5 Nguồn ảnh Mode B (đã chốt — D-39, đã cập nhật theo D-52/D-57)

**Chốt vòng 5 (D-62): nguồn ảnh TÁCH THEO MODE.** Mode A sinh ảnh trong studio (Google Flow image API). Mode B sinh ảnh ở agent (Nano Banana 3 của Antigravity) rồi nộp qua MCP `upsert_starting_frame`.

**Chốt vòng 6 (D-68, D-69): ảnh Mode B là NGUYÊN LIỆU, không phải khung hình.**

PO: *"mode B chúng ta có ảnh được sinh bởi agent trong antigravity . và ảnh đó là ảnh nguyên liệu để diễn ra 1 tập"*.

⇒ Mode B dùng **bộ nhân vật + bộ nền tái dùng theo Project** (D-79, D-80), ghép bằng code thành từng scene. **KHÔNG cần ảnh khung hình theo số scene.**

⇒ Ảnh sinh ra có **nền trong suốt thật**: Nano Banana 3 (`gemini-nano-banana-3`, API `v1beta`) với `response_format.background` kiểu `image` + `mime_type` = `image/png` → **RGBA PNG thật**. Đã verify qua tài liệu Google AI Studio: hỗ trợ `background`: `transparent` / `opaque` / `auto`, **object segmentation** (tách vật thể ra PNG trong suốt, giữ chi tiết viền tóc/lông/kính), và **layer decomposition** (3–6 lớp: Layer 0 = nền đã inpaint, Layers 1..N = từng nhân vật trên nền trong suốt).

⇒ **Không cần** tách nền thủ công, **không** cần `rembg`, **không** cần chromakey.
Lưu ý kỹ thuật: prompt tránh "checkerboard" / "white background" / "solid background" (tạo viền rác); tính bounds coi `alpha < 16` là rỗng.

**Vòng 6 (D-70): FlowKit chỉ là 1 option.** `app/media.py` đã có sẵn 6 mode qua `configured_media_provider()`: `flowkit`, `canvas_cdp`, `google_flow_cdp`, `kira_api`, `google_veo`, `not_configured`. Mọi quyết định về ảnh/video Mode A phải viết theo dạng *"studio gọi provider ảnh qua interface"*, không hard-code Flow. (`kira_api` đã bị loại theo D-22.)

Hệ quả:
- Mode B **không** dùng credit Flow, FlowKit, browser automation (D-41) — nhưng cũng không có ảnh *dự phòng*.
- Hai mode dùng **cùng một nguồn ảnh** → visual universe nhất quán (giải quyết rủi ro "Mode B lệch visual").
- Studio chỉ **lưu trữ + kiểm tra** ảnh agent nộp lên (kích thước, khớp scene, trùng hash) — không sinh, không chỉnh.

Antigravity là runtime chính của hệ thống; blog của họ xác nhận Nano Banana 3 image generation đã rollout cho user Antigravity trên tài khoản Google cá nhân, **không cần setup thêm**, hỗ trợ reference image, tách nền trong suốt, mã hex chính xác, và revision nhất quán hơn. Pricing model `gemini-nano-banana-3`: 1K **$0.0336**/ảnh, 2K $0.0504, 4K $0.113 (batch/flex: $0.0168 / $0.0252 / $0.0567).

**Claude-animation-skills KHÔNG phải nguồn ảnh** (D-40). Đã đọc repo: skill `zach-d-films` sinh hình **hoàn toàn bằng code three.js/canvas** — procedural cartoon people, props, effects; textures vẽ trực tiếp trên canvas (`src/textures.js`, `src/materials.js`, `src/human.js`, `src/props.js`, `src/anim.js`, `src/shots.js`). Không có model ảnh AI, không có luồng import ảnh. Ta mượn **pipeline** (`spec.json → template.html → HyperFrames → mp4`), **không** mượn cách làm ảnh (R-MODB-09).

**Quy mô ảnh cần thiết (vòng 6 — D-68, D-79 đã đảo):**
- Tập ~15 phút (900 s), scene 3–5 s → **~180–300 scene/tập**, nhưng **KHÔNG phải 180–300 ảnh/tập**.
- Mode B chỉ cần **bộ nhân vật + bộ nền tái dùng theo Project**: **12 nhân vật có hồ sơ** (1 protagonist + 1 phản diện chính + 10 nhân vật phụ, **có quan hệ với nhau** — D-80) + bộ nền (**số chưa chốt — D-81**, gợi ý 3–5) ⇒ **sinh 1 lần cho cả Project**, dùng lại mọi tập.
- Ở $0.0336/ảnh (1K) → **<$0.30/Project** cho ảnh. Rào cản tài chính gần như không còn; rào cản còn lại là **quota Antigravity** (Free tier có quota agent theo tuần; Pro/Ultra refresh mỗi 5 giờ).
- **Lưu ý (D-62, vòng 5 — I-17 đã hủy):** quota ảnh **KHÔNG còn dùng chung**. Mode A dùng quota ảnh **Flow** (Nano Banana, theo Google account) + credit video; Mode B dùng quota ảnh **Antigravity**. Hết quota ở mode nào ⇒ **chỉ mode đó** dừng (`blocked`, chờ hồi rồi resume), mode kia chạy tiếp.

**Đã đóng (OQ-08):** không còn spike `agy -p`. PO đã cấm `agy -p` (D-53) và chốt "agent tự handle tạo ảnh" (D-51). Studio **không** bao giờ gọi Antigravity CLI; agent sinh ảnh trong chính session của nó rồi nộp bytes qua MCP.

**Đã đóng (OQ-16 — D-60):** studio **không** có *fallback* provider ảnh. Thiếu ảnh ⇒ scene `pending` ⇒ tập `blocked` với `blocked_reason` ⇒ **đợi quota hồi rồi làm tiếp** (resume được).

**Đã chốt (vòng 5 — D-62):** Mode A **tự sinh ảnh qua provider ảnh** (mặc định: Google Flow Nano Banana `BELUGA` qua `POST /api/flow/generate-image`; Flow chỉ là 1 option — D-70). ⇒ ảnh **KHÔNG còn thống nhất 2 mode** — nó tách theo mode. Xem `PRODUCT_DECISIONS.md` §2.13.

### 4.6 Render
- HyperFrames CLI (D-13) — chưa cài, chưa tích hợp, **0 hit trong repo**.
- Cần: cài HyperFrames, xác nhận CLI contract (input spec, output path, fps, resolution), chạy headless.
- Phương án dự phòng: Playwright + `MediaRecorder`/ffmpeg trực tiếp (Playwright đã là dev dependency).

## 5. So sánh hai mode

| Tiêu chí | Mode A (flow) | Mode B (code) |
|---|---|---|
| Phụ thuộc credit | **Có** (1 credit/giây, D-44) | Không credit Flow; **quota ảnh Antigravity** (đơn vị khác, I-06) |
| Chi phí | ~900 credit/tập 15 phút | compute local + rất ít ảnh (bộ nhân vật/nền tái dùng) |
| Nguồn ảnh | **studio gọi provider ảnh** (mặc định Google Flow `BELUGA`; Flow chỉ là 1 option — D-62, D-70) | **agent** (Nano Banana 3, RGBA PNG nền trong suốt — D-62, D-69) |
| Chất lượng hình | cao (AI) | cao; **nhiều lớp** (nhân vật tách riêng + nền) |
| Số ảnh/tập | ~một ảnh mỗi scene | **bộ nhân vật + bộ nền tái dùng** — không nhân với số scene (D-68, D-79) |
| Tốc độ | chậm (render AI, có throttle) | nhanh (render deterministic) |
| Kiểm soát look | thấp (model quyết định) | **cao** (spec quyết định) |
| Nhất quán nhân vật | qua character_media_id | qua reference image + prompt |
| Dùng khi nào | đủ credit | hết/thiếu credit (D-32) |

## 6. Chuyển đổi giữa hai mode

- **Không trộn trong cùng một tập** (D-32, handoff §1.9).
- Mode cố định cả vòng đời tập (`episodes.production_mode`).
- Khi Mode A dừng vì hết credit → Agent **báo user**. User có 2 lựa chọn:
  1. Chờ credit → chạy lại tập đó (giữ `production_mode='flow'`).
  2. Cho phép **restart tập đó bằng Mode B** → tạo Episode mới hoặc reset `production_mode` (cần xoá clip cũ vì khác engine).
- **Restart bằng Mode B** là hành động phá huỷ work cũ → cần xác nhận rõ của user (đây là *xác nhận hành động phá huỷ*, không phải *approval gate*).
- Mode B dừng giữa chừng → có thể chuyển sang Mode A nếu credit đã về (điều kiện đảo ngược, không tự ý).

## 7. Rủi ro

| Rủi ro | Giảm thiểu |
|---|---|
| Mode B lệch visual so với Mode A | Shared art-direction tokens (R-MODB-04) + cùng starting-frame pipeline + cùng narration pacing |
| Mode B thành slideshow/zoom | Bắt buộc ≥2 lớp chuyển động + camera move (R-MODB-06). Bằng chứng đo được bằng retention thật (D-74) |
| Template explosion | **Đã chấp nhận** (D-73): agent tự tạo nhiều template, mỗi template một thư mục versioned trong `templates/mode_b/`. Quản lý bằng đo lường, không bằng cấm |
| HyperFrames chưa sẵn sàng | Fallback Playwright; đặc tả contract trước khi code |
| Agent tự tạo template → mỗi template khác look, mất visual universe (D-31) | **Đã chấp nhận có chủ đích** (D-77): giải bằng đo retention thật rồi dùng cái hiệu quả. Bù trợ: studio giữ hợp đồng tên lớp + compose (D-76) |
| Chưa có YouTube API → không chọn được template tốt | Tôi dựng code, PO cấp key sau (D-78). Tạm dùng QC nội bộ để sàng lọc, chưa kết luận |
| **Antigravity không có API sinh ảnh được tài liệu hoá** (OQ-08 — **đã đóng**) | Đã đóng: studio **không** gọi Antigravity; agent tự sinh trong session của nó rồi nộp qua MCP (D-51, D-53) |
| **Quota ảnh Antigravity** — OQ-09 đã đóng: số ảnh/tập Mode B nay rất ít (bộ nhân vật + bộ nền tái dùng theo Project, D-68/D-79) | Đo quota thật ở tập Mode B đầu tiên; hết quota ⇒ **dừng mode đó**, báo user, chờ hồi rồi làm tiếp (D-60) |
| **Agent không nộp ảnh** (thiếu ảnh cho scene) | Scene `pending` → tập `blocked` → **chờ quota hồi rồi làm tiếp**; studio **không** tự sinh ảnh thay (D-60). Với Mode B, số ảnh rất ít (bộ nhân vật + bộ nền tái dùng — D-68/D-79) nên rủi ro này nhỏ hơn nhiều |
| **Agent tự sửa code phá hệ thống** (D-48, I-11) | Lớp config trung gian (R-AGT-05) + branch/test/diff-hash bắt buộc (R-AGT-06) |

## 8. Đường dẫn ảnh — **THỐNG NHẤT HAI MODE** (D-57)

```
scene → build_nanobanana_image_prompt(scene) + character/environment/prop spec
      → [AGENT tự sinh ảnh Nano Banana 3 trong Antigravity]
      → MCP upsert_starting_frame(scene_number, bytes, prompt, model)
      → studio kiểm tra + lưu: starting_frames (provider='antigravity', model='nano-banana-3', submitted_by='agent')
      → assets/.../scene-NNN.png
      ├── MODE A: generate_video(frame, motion_prompt) → clips/scene-NNN.mp4
      └── MODE B: render_clip(spec.json) → clips/scene-NNN.mp4
```

Hai mode **giống nhau hoàn toàn** ở đường dẫn ảnh; khác nhau chỉ ở bước render clip. `starting_frames` là điểm hội tụ (R-SF-03, R-SF-07).

> **Đã đóng OQ-08** (PO chặn `agy -p`, D-53), **OQ-16** (không fallback provider; chờ quota hồi rồi resume — D-60), **OQ-17** (agent gửi **bytes** — D-61), **OQ-18** (nguồn ảnh tách theo mode — Mode A qua Flow, Mode B từ agent — **D-62/D-63**).
