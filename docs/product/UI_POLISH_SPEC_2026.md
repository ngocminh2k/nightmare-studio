# Spec — Sửa lỗi UI sau redesign (2026-12-31)

Nguồn: review độc lập sau khi hoàn tất redesign noir (`UI_REDESIGN_2026.md` P0–P5) và xoá giao diện cũ.
Phạm vi: chỉ sửa trong `crates/studio-web` (6 view noir + `components/ui/noir.rs`, `components/app_shell.rs`,
`format.rs`, `styles/noir.css`). Không thêm dependency, không đụng `crates/studio-db`, `crates/studio-server`,
`views/mode_a.rs` (đã xoá), tài liệu khác.

Nguyên tắc giữ nguyên: tiếng Việt trên mặt tiền, không lộ tên bảng/enum kỹ thuật; mỗi màu một nghĩa
(ember = hành động/đang chạy, gold = chờ, sage = xong, steel/violet = mode); không bịa dữ liệu.

---

## P0 — Bắt buộc

### FIX-01. Tab Mode B không còn là ngõ cụt
- **Vấn đề**: với tập `production_mode = "code"`, tab Storyboard, Ảnh, Video đều render cùng một câu
  "Không có storyboard chi tiết cho mode này — Endpoint storyboard-view chỉ hỗ trợ tập Mode A · Flow."
  Lặp lại y hệt ở 3 tab, còn lộ chi tiết endpoint.
- **Yêu cầu**:
  - Mỗi tab có empty state riêng, tiếng Việt tự nhiên, không nhắc "endpoint":
    - Storyboard: "Mode B dựng storyboard trong bước Code — chưa có bảng cảnh xem chi tiết ở màn này." + link **Tổng quan** tab.
    - Ảnh: hiển thị thông tin thật nếu payload có (`media`/`images`/`asset` count); nếu không có thì "Mode B chưa trả danh sách ảnh cho màn này." + link **QC** tab để xem verdict.
    - Video: nếu payload có `video_url`/clip thật thì hiển thị; nếu không "Mode B chưa trả clip xem trước cho màn này." + link **Tổng quan**.
  - Không render "<câu chung>" dưới cả 3 tiêu đề.
- **Chấp nhận**: mở 1 tập Mode B (`code`) — 3 tab có 3 nội dung khác nhau, không còn chữ "endpoint".

### FIX-02. Một từ điển trạng thái duy nhất
- **Vấn đề**: `components/ui/noir.rs::status_display` ("Audio xong") và `format.rs::label_for`
  ("Đủ giọng đọc") mâu thuẫn. Cùng một tập hiện "AUDIO XONG" ở bảng, "ĐỦ GIỌNG ĐỌC" ở cột Chỉ số,
  "CHỜ QUOTA GOOGLE FLOW" ở chip đầu trang.
- **Yêu cầu**:
  - `status_display` trong `ui/noir.rs` là nguồn duy nhất cho mọi nhãn trạng thái tập trong 6 view noir
    (bảng Tập, Chỉ số tập, lịch, thư viện, palette…). Thay các chỗ còn gọi `format::label_for` cho
    trạng thái tập bằng `status_display(...).0`; bỏ nhánh status trong `label_for` nếu không còn ai dùng
    (hoặc để lại nhưng không được gọi cho trạng thái tập — ưu tiên xoá code chết).
  - Giữ từ điển chuẩn theo `UI_REDESIGN_2026.md` §"Từ điển trạng thái". Tập hợp status đầy đủ:
    `discovered/queued/selected` → "Mới nhận"; `script_ready/script_approved/rewritten/storyboarded` → "Đã có lời";
    `assets_ready/generating_assets` → "Chờ ảnh"; `assets_approved` → "Ảnh xong";
    `awaiting_asset_review/awaiting_images_review` → "Chờ duyệt ảnh";
    `audio_ready/voice_ready/video_ready` → "Audio xong"; `awaiting_final_review` → "Chờ bạn duyệt";
    `final_approved` → "Sẵn sàng đóng gói"; `completed/scheduled` → "Sẵn sàng đăng"; `published` → "Đã đăng";
    `failed/error` → "Lỗi"; `cancelled/archived` → "Đã huỷ"; `awaiting_script_review` → "Chờ duyệt lời".
  - `blocked_reason` chứa `flow_quota_wait` → "Chờ quota Google Flow" (gold).
  - Chip đầu trang tập và Chỉ số dùng đúng nhãn đó (quota wait hiện chip riêng gold, không ghi đè trạng thái gốc ở bảng — bảng vẫn ưu tiên quota wait như hiện tại).
- **Chấp nhận**: grep `label_for(` không còn lời gọi cho status tập trong `views/*.rs` noir; một tập
  `audio_ready` hiện đúng 1 nhãn "Audio xong" mọi nơi; test từ điển cập nhật.

### FIX-03. Màu trạng thái đúng nghĩa
- **Vấn đề**: trong `status_display`, `script_ready` dùng steel (màu Mode B), `running` dùng steel,
  `assets_approved` ("Ảnh xong") xám `muted` (giống "Chờ ảnh") trong khi `audio_ready` xanh sage.
- **Yêu cầu** (tone trả về từ `status_display` / `status_tone`):
  - done → `sage`: `assets_approved`, `audio_ready`/`voice_ready`/`video_ready`, `final_approved`, `completed`/`scheduled`, `published`.
  - waiting → `gold` (dot): `awaiting_asset_review`, `awaiting_final_review`, `awaiting_script_review`, quota wait.
  - running/active → `ember` (dot): `running`/`processing`/`in_progress`; lỗi `failed`/`error` → `ember`.
  - nhạt/chưa tới → `muted`: `discovered`/`queued`/`selected`, `script_ready`/`rewritten`/`storyboarded`, `assets_ready`/`generating_assets`, `cancelled`.
  - `steel` và `violet` chỉ dành cho chip Mode (Mode B / Mode C); `flow` Mode A dùng ember như hiện tại.
  - Thanh tiến độ ở bảng Tập giữ logic hiện có nhưng đổi màu done → sage, chờ → gold, đang chạy → ember.
- **Chấp nhận**: test `status_display` cập nhật; không còn `steel` trong nhánh trạng thái.

### FIX-04. Một phép đếm dùng chung cho Tổng quan và Tập
- **Vấn đề**: KPI "Đang sản xuất" của Tổng quan = 24 nhưng dòng chi tiết "8 chờ ảnh · 4 chờ video · 8 duyệt"
  cộng lại 20; trang Tập ghi "17 đang sản xuất · 10 chờ bạn duyệt" (gộp cả `awaiting_asset_review`).
- **Yêu cầu**:
  - Tạo một module/helper thuần dùng chung (ví dụ `views/status_counts.rs` hoặc trong `components/ui/noir.rs`):
    `enum Bucket { Producing, Review, Ready, Published, Other }` + `bucket_of(status) -> Bucket` + `counts(episodes) -> Counts`.
    Định nghĩa duy nhất:
    - **Đang sản xuất** = `discovered/selected/queued/script_ready/rewritten/storyboarded/assets_ready/generating_assets/assets_approved/audio_ready/voice_ready/video_ready/running` (không gồm lỗi).
    - **Chờ bạn duyệt** = `awaiting_final_review` + `awaiting_asset_review` + `awaiting_script_review`.
    - **Sẵn sàng** = `final_approved` + `completed` + `scheduled`.
    - **Đã đăng** = `published`. **Lỗi** = `failed` + `error`.
  - `episodes.rs` dùng helper này cho các chip lọc + sub. `overview.rs` dùng cùng helper cho KPI
    "Đang sản xuất" và dòng chi tiết; dòng chi tiết phải **cộng đúng** bằng số lớn (ví dụ
    "8 chờ ảnh · 4 audio · ..." — chỉ liệt kê nhóm con có số > 0, nếu không đủ thì hiện "gồm N tập đang ở các bước trước").
    Tương tự "Chờ duyệt cuối" (chỉ `awaiting_final_review`) phải khớp "Cần bạn xử lý".
  - Bỏ `in_pipeline_count` riêng của overview; `status_bucket` của episodes thay bằng `bucket_of`.
- **Chấp nhận**: trên dữ liệu thật, sub trang Tập == tổng KPI tương ứng ở Tổng quan; chi tiết cộng lại == số lớn; test đơn vị cho helper.

---

## P1 — Nên sửa

### FIX-05. Bible: không render Markdown thô
- `channel.rs` tab Bible ("Lore kênh") đang in nguyên `#`, `**`, `>`, bảng `|---|`. Viết hàm thuần
  `render_lore_blocks(text) -> Vec<LoreBlock>` (Heading{level,text}, Para(text), Bullet(text), Quote(text), Table(rows))
  và render thành HTML Yew sạch (inline **bold** → `<strong>`, `*italic*`/`_italic_` cơ bản; bảng thành `<table class="ns-table">`).
  Không cần parser đầy đủ — 80% trường hợp tốt hơn thô. Test vài mẫu.

### FIX-06. Rò rỉ tiếng Anh / kỹ thuật trên mặt tiền
- `episode_detail.rs` tab "Nhật ký": không in raw log; mỗi dòng dịch nhãn loại sự kiện (blocked / job / publish / build) sang tiếng Việt, ẩn epoch/ISO thô (dùng ngày `dd/mm` + giờ), tối đa 3–5 dòng, có `<details>` "Chi tiết kỹ thuật" nếu cần.
- `episode_detail.rs` tab QC "Quyết định": `strategy update` → "Cập nhật chiến lược"; lý do tiếng Anh ("Operator updated studio configuration…") hiển thị nhãn "Nguồn: thao tác cấu hình" thay vì nguyên văn nếu khớp mẫu; nếu là text khác thì hiển thị nguyên văn nhưng gắn nhãn "Ghi chú".
- `channel.rs` Analytics: category/verdict/health đều qua bảng tiếng Việt (mở rộng fallback; `weak response` → "Phản hồi yếu", `needs hook fix` → "Cần sửa mở đầu", `low distribution` → "Phân phối thấp", `retention` → "Giữ chân", `approve` → "Đạt"); `audienceWatchRatio` trong "Giữ chân & đối thủ" đổi thành "Tỷ lệ xem trung bình mỗi khán giả".
- `settings_noir.rs` tab YouTube: chuỗi `manual approval required` → "Duyệt thủ công trước khi đăng".
- **Chấp nhận**: screenshot 6 view không còn chuỗi snake_case/English kỹ thuật trên mặt tiền (trừ tên riêng/model).

### FIX-07. Thứ bậc CTA ở đầu trang tập
- `episode_detail.rs`: khi tập đang sản xuất/chờ (`awaiting_final_review`, `final_approved`, `completed`, `audio_ready`, `assets_ready`, `failed`):
  nút chính (ember `.ns-primary`) là hành động chính: "Duyệt & phát hành →" (khi chờ duyệt / sẵn sàng) hoặc "Tiếp tục sản xuất" (khi `audio_ready`/`assets_ready`/`failed`).
  "Xoá tập" chuyển vào menu "⋯" (hoặc nút ghost nhỏ tách sang phải, không đứng cạnh ngang hàng nút chính).
  Tuyệt đối không để nút nguy hiểm là nút nhấn mạnh nhất.

### FIX-08. Lịch: mô tả bucket khớp nội dung + bớt lặp
- `schedule_noir.rs`: bucket "Sẵn sàng đóng gói" chỉ liệt kê tập `final_approved/completed` (có master video) — không đưa `awaiting_final_review`/`audio_ready` vào bucket này (chúng thuộc "Chờ đăng" hoặc "Đang sản xuất" theo mô tả). Sửa mô tả phụ của 3 bucket cho khớp đúng điều kiện lọc.
- Mode card: không lặp câu trạng thái 2 lần (blocker/status chỉ một dòng, không dính "sắp thử lại xem →").
- Mode C "6 tập kẹt": hiện lý do ngắn (blocker đã humanize, hoặc "chưa rõ lý do").
- **Chấp nhận**: không còn dòng nào trong bucket có nút "Tải lên YouTube" khi tập chưa `final_approved`/`completed`.

### FIX-09. Chip "Chờ duyệt" ở tab Ảnh không bấm được
- Xem payload review: xác định status nào mở khoá nút duyệt asset (code đang chỉ hiện panel khi `awaiting_images_review`; server có `awaiting_asset_review`).
  Nếu tập đang `awaiting_asset_review` → hiện panel duyệt. Với chip "chờ duyệt" trên từng scene khi chưa tới trạng thái đó: đổi nhãn thành "Chờ ảnh" (nếu chưa có ảnh) hoặc "Chờ duyệt ảnh" kèm dòng hướng dẫn vì sao chưa duyệt được. Không hiển thị chip gold gợi ý hành động mà không có nút.

### FIX-10. Dialog tạo tập
- `episodes.rs::CreateDialog`: dùng `id` + `<label for>` cho 4 trường; tự focus trường tiêu đề khi mở (`use_effect_with` + `NodeRef.focus()`);
  mặc định mode = mode đang bật trong `/api/schedule` (nếu chưa có dữ liệu: Mode A). Vẫn cho đổi tay.
  "＋ Tập mới" là nút ember duy nhất trên header Tập.

### FIX-11. Cài đặt: trạng thái trung thực
- `settings_noir.rs`: 
  - dòng VoiceStudio: đọc đúng provider đang cấu hình (`providers.local` / `audio` / `muse2api`? xem `SettingsPayload.providers` + `/api/providers` `local.configured`) — nếu TTS provider được cấu hình thì chip "Sẵn sàng", không "Chưa cấu hình"; không có dữ liệu thì "Chưa rõ".
  - Kill switch: khi chưa kích hoạt chip ghi "Sẵn sàng" (sage) thay vì "Đang hoạt động" (dễ hiểu là đang kích hoạt); khi kích hoạt ghi "Đang tạm dừng" (ember) + nút "Mở lại hệ thống".
  - Bỏ dòng YouTube trùng lặp trong bảng provider (đã có card YouTube riêng) hoặc đổi thành "YouTube Data API — xem thẻ YouTube" không chip trạng thái lặp.

### FIX-12. Bảng Tập: không cắt "Tiến độ"
- `episodes.rs` + `noir.css`: cột Tiến độ đủ rộng (hoặc bỏ chữ trạng thái trùng với cột Trạng thái: "95% · QC 8.6/10" thay vì "95% · Sẵn sàng đ…"). Không cắt mép chữ ở 1280; 360 vẫn ẩn cột như hiện tại.

---

## P2 — Nhanh, làm nếu còn thời gian

- **FIX-13 Responsive**: mũi tên/cột ngày không nhất thiết; ít nhất thêm `title={ep.title}` cho tiêu đề bị cắt ở 360; chip scene không bị cắt (wrap).
- **FIX-14 Ngôn ngữ nhãn**: "Bible" → giữ "Bible" là tên riêng chấp nhận (có thể "Kinh lời"/giữ); "Provider" → "Nhà cung cấp"; "Kill switch" → "Công tắc dừng khẩn"; "Watchdog" → "Canh gác tự động"; "account #7" → "tài khoản #7". Không đổi route/query param.
- **FIX-15 Sửa lịch**: bấm "Sửa lịch" cuộn tới form sửa (scroll_into_view + focus).
- **FIX-16 404**: thêm nút "Về Tổng quan" (AppLink `/`).
- **FIX-17 Thư viện**: ẩn KPI "Nhạc nền" khi 0 bản; không hiện đường dẫn tuyệt đối bị cắt (dùng `title` hoặc chỉ tên thư mục cuối).
- **FIX-18 Analytics**: gộp các lesson trùng nhau (cùng category + gần nội dung) thành 1 dòng kèm "×N"; chip category viết hoa chuẩn ("Phản hồi yếu").
- **FIX-19 CSS**: nâng chữ mono nhỏ nhất từ 9px lên 10.5px, log `--dim` sáng hơn một bậc (đảm bảo contrast ≥ 4.5:1 trên ink).

---

## Thứ tự thực hiện

1. FIX-02, FIX-03, FIX-04 (nền: từ điển + đếm) — chạm `ui/noir.rs`, `format.rs`, `overview.rs`, `episodes.rs`.
2. FIX-01, FIX-07, FIX-06 (chi tiết tập).
3. FIX-08 (lịch), FIX-09, FIX-12 (tập/ảnh).
4. FIX-05 (Kênh Bible), FIX-11 (Cài đặt), FIX-10 (dialog).
5. FIX-13…19.

## Kiểm thử & nghiệm thu

- `cargo test --bin studio-web` pass (hiện 111 test; thêm test cho từ điển/bucket/lore/palette…).
- `trunk build` trong `crates/studio-web` thành công.
- Chụp headless Chrome 1280 và 360 các route `/`, `/episodes`, 1 tập Mode A, 1 tập Mode B, `/schedule`,
  `/channel?tab=bible|analytics`, `/settings?tab=provider|youtube`, `/404`; đọc ảnh kiểm tra:
  - Không còn chuỗi tiếng Anh/snake_case kỹ thuật trên mặt tiền.
  - Mode B: 3 tab 3 nội dung khác nhau.
  - Số đếm Tổng quan khớp trang Tập và cộng đúng.
  - Không còn nút nguy hiểm đứng ngang hàng nút chính; tiến độ không bị cắt.
- Không gọi API ghi (PUT/POST/DELETE) trong lúc kiểm tra UI.

---

## Phần 2 — Hoàn thiện sau P1/P2 (2026-12-31)

Nguyên tắc: **manual không phải chế độ chính**. Con người chỉ *giúp đỡ* phần mềm (bơm ảnh/video cho
scene lỗi cứng); pipeline tự chạy tiếp, không dừng chờ người, không có "mode thủ công" trên mặt tiền.

- **FIX-20 Người làm giúp (episode detail)**: scene thiếu media có nút "Nhờ người làm giúp" → tạo task
  (`POST episodes/{id}/mode-a-manual/scenes/{n}`) → upload file (`POST .../{task_id}/upload`, multipart
  `role` + `file`) → xác nhận (`POST .../{task_id}/confirm`) → làm mới storyboard. Nhãn "Cần người giúp"
  thay "Cần thủ công"; không chặn CTA tự chạy. Nêu rõ "phần mềm vẫn tự chạy tiếp".
- **FIX-21 Tạo tập**: thêm Mode B (code) bên cạnh Mode A/C; Mode A có tuỳ chọn chạy tự động ngay
  (`resume {approve_all:true}`).
- **FIX-22 Lịch & Chi tiết tập**: chọn biến thể thumbnail/title (A/B) khi đăng.
- **FIX-23 Cài đặt › Nâng cao**: trả lại *Trợ lý AI (ACP)* (tạo phiên, gửi prompt, xem sự kiện,
  phê duyệt quyền, huỷ, xoá) và *Nhật ký hệ thống* (agent/tasks, LLM calls) bằng tiếng Việt.
- **FIX-24 Dọn mặt tiền**: hero film strip chỉ hiện frame thật (không placeholder giả); bỏ trùng lặp
  thời gian ở chi tiết tập; hàng dịch vụ ở Cài đặt nói đúng trạng thái cấu hình; chữ Anh còn sót.
- **FIX-25 URL cũ → chuyển hướng**: `/bible`, `/library`, `/analytics` → `/channel?tab=…`;
  `/review` → `/episodes`; `/studio`, `/monitor` → `/settings?tab=nangcao`; `/mode-a` → `/episodes?taomoi=1`.
- **FIX-26 Mobile 360**: thêm gợi ý cuộn ngang cho spine/tabs; thông tin ngày/tiến độ không bị mất.
- **FIX-27 Kiểm thử**: smoke trình duyệt các route chính + cập nhật trạng thái `UI_REDESIGN_2026.md`.
