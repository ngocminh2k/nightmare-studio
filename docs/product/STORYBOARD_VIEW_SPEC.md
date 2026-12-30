# STORYBOARD_VIEW_SPEC — Storyboard View cho Manual Workspace

Trạng thái: **Đã duyệt bởi PO (2026-12-28) — theo khuyến nghị cho 4 câu hỏi mở.**
Phạm vi: Mode A (`flow`) trước; component dùng chung để Mode B/C tái sử dụng sau.
Tham chiếu thiết kế: Canva "TV & Film Storyboard — Dark Green / Pastel Green / Pastel Blue".

## 1. Vấn đề

Manual workspace hiện chỉ liệt kê manual task rời rạc. Người vận hành không thấy:
- Cảnh nào đang thiếu video, cảnh nào thiếu ảnh (phân biệt hai loại thiếu);
- Tổng thể tiến độ của tập so với tổng số scene;
- Thứ tự scene trong câu truyện khi upload tay.

## 2. Hợp đồng dữ liệu — API

### 2.1 GET `/api/episodes/{episode_id}/storyboard-view`

Trả về trạng thái từng scene để render grid. Nguồn dữ liệu: bảng `episodes.storyboard_json`
(`starting_frame_path`, `video_path`, `asset_path`, `narration`, `number`, `shot_id`) +
`starting_frames` (DB) + `manual_tasks` (DB). Không đọc filesystem ngoài các path đã ghi
trong storyboard JSON.

Response (mỗi phần tử `scenes[]`):

```json
{
  "scene_number": 97,
  "shot": "main",
  "narration": "Victor Kane flinches as carpet fibers…",
  "duration_seconds": 7.2,
  "image_url": "/api/media/episode/{id}/starting_frames/scene-097.png | null",
  "image_missing": true,
  "image_prompt": "16:9 full-bleed …",
  "video_url": "/api/media/episode/{id}/clips/scene-097.mp4 | null",
  "video_missing": true,
  "video_prompt": "Slow cinematic camera push-in …",
  "manual_task": {
    "task_id": "…",
    "status": "pending",
    "missing": ["output_video"],
    "reason": "Mode A provider failed after 3 attempts: …"
  } | null,
  "needs_manual": true
}
```

Quy ước trạng thái (`image_missing` / `video_missing`):
- Ảnh: thiếu khi `starting_frame_path` rỗng hoặc file không tồn tại.
- Video: thiếu khi `video_path` rỗng hoặc file không tồn tại.
- `needs_manual` = thiếu ảnh hoặc thiếu video, HOẶC scene có manual task đang mở.

### 2.2 POST upload nối vào manual task (tái dùng endpoint hiện có)

`POST /api/episodes/{episode_id}/mode-a-manual/{task_id}/upload` — giữ nguyên.
Nếu scene thiếu media nhưng **chưa có** manual task, UI gọi
`POST /api/episodes/{episode_id}/mode-a-manual` (nếu chưa có) hoặc tạo task qua
`create_mode_a_manual_fallback` phía server khi API GET trả `manual_task: null` và
client yêu cầu upload — để tránh thêm endpoint mới, server **tự tạo task thiếu** khi
nhận upload cho scene chưa có task: dùng cùng `task_id` convention `scene-{num:03}-main`.

## 3. UI — Storyboard Grid (WASM, `crates/studio-web`)

> **Cập nhật (REVISED 3, MODE_A_FLOW_QUOTA_SPEC §11):** vị trí hiển thị chính là màn `/review`
> của tập Mode A (`/review?episode=<id>`, mở từ link "Mở xem & Hậu kiểm" ở `/mode-a`), panel
> `STORYBOARD` ngay sau hero và trước 4 tab — không còn trong `/mode-a`.

### 3.1 Layout

- Lưới **3 cột**, mỗi frame 1 scene, sắp theo `scene_number` tăng dần, cuộn dọc.
- Thanh tổng cố định đầu panel:
  `Tập: {title} · {n} scene · Đủ cả: {ok} · Thiếu ảnh: {miss_img} · Thiếu video: {miss_vid}`
- Bộ lọc: `[Tất cả] [Chỉ thiếu]` — "Chỉ thiếu" hiện các frame `needs_manual = true`.

### 3.2 Frame mỗi scene

```
┌─────────────────────────────────┐
│ SCENE 097            SHOT: main │
│ ┌─────────────────────────────┐ │
│ │ ảnh khung hoặc ô "THIẾU ẢNH"│ │
│ └─────────────────────────────┘ │
│ ┌─────────────────────────────┐ │
│ │ video preview hoặc "THIẾU   │ │
│ │ VIDEO"                      │ │
│ └─────────────────────────────┘ │
│ narration (2 dòng, cắt …)       │
│ ⏱ 7.2s   [Copy prompt ảnh]      │
│ [Upload ảnh] [Upload video]     │ ← chỉ hiện đúng nút thứ còn thiếu
└─────────────────────────────────┘
```

- Video preview: thẻ `<video controls preload="metadata">` với `video_url`.
- Màu viền (palette template, thích ứng theme tối hiện có):
  - Đủ cả hai: pastel green;
  - Thiếu ảnh: viền + nhãn cảnh báo màu amber ở ô ảnh;
  - Thiếu video: viền + nhãn cảnh báo màu đỏ nhạt ở ô video;
  - Đang có manual task mở: badge "CẦN THỦ CÔNG" góc phải trên.

### 3.3 Tương tác upload

- Nút upload dùng `<input type="file">` ẩn, chấp nhận `image/*` cho ảnh, `video/*` cho clip.
- Sau upload thành công: gọi lại `GET storyboard-view` cho frame đó (refresh 1 scene,
  không reload cả grid), cập nhật màu viền + thanh tổng.

## 4. Không nằm trong phạm vi

- Xuất/in PDF storyboard — để sau.
- Kéo-thả sắp xếp scene.
- Sửa narration/prompt ngay trên frame (chỉ copy).

## 5. Kiểm thử

- Rust: unit test hợp đồng `storyboard-view` (case đủ/thiếu ảnh/thiếu video/have manual task).
- WASM: build pass + verify bằng ego-browser trên tập `666382b2` (234 scene, 3 thiếu video).
