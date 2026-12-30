# Runbook Mode A — fallback thủ công

Mode A là nhánh Google Flow (`production_mode = "flow"`). Khi provider không thực hiện được sau chính sách retry giới hạn, hệ thống tạo `manual task` cho đúng scene/shot thất bại. Không retry vô hạn và không tự dùng artifact giả.

## 1. Tạo tập Mode A

Mở UI tại `/mode-a`, nhập tiêu đề và nội dung, rồi bấm **Tạo tập bằng Mode A**. API tương ứng:

```http
POST /api/episodes/mode-a
Content-Type: application/json

{"project_id":"<project-id>","title":"<title>","source_url":"<url>","source_text":"<story>","production_mode":"flow"}
```

Endpoint này chỉ tạo episode Mode A; không khởi động batch worker hoặc pipeline Mode B/C.

## 2. Khi nào chuyển sang manual task

Nếu provider Mode A lỗi sau 3 lần thử cho một scene, task được tạo với:

- số scene và `shot_id`;
- lý do lỗi provider;
- `image_prompt_snapshot` và `video_prompt_snapshot`;
- danh sách reference dự kiến.

Workspace lấy bằng:

```http
GET /api/episodes/<episode-id>/mode-a-manual
```

Mỗi task có trạng thái `needs_manual_media` cho tới khi người vận hành upload đủ output và xác nhận.

## 3. Làm media thủ công

Trong UI, dùng đúng background/character/reference được hiển thị trong task. Bấm **Copy prompt ảnh**, **Copy prompt video** hoặc **Copy toàn bộ brief** rồi tạo media ở công cụ bên ngoài. Không thay reference bằng ảnh khác nếu task không yêu cầu.

Upload vào đúng task:

```http
POST /api/episodes/<episode-id>/mode-a-manual/<task-id>/upload
Content-Type: multipart/form-data

role=output_image | output_video
file=<media file>
```

Ảnh phải có magic bytes PNG/JPEG/WebP hợp lệ; video phải có container WebM/MP4/MOV hợp lệ và nằm trong giới hạn kích thước. Hệ thống lưu checksum SHA-256 và mapping scene → artifact. Upload không gọi provider và không chuyển task sang hoàn tất.

## 4. Xác nhận tiếp tục

Sau khi đã upload cả `output_image` và `output_video`, bấm **Xác nhận tiếp tục**:

```http
POST /api/episodes/<episode-id>/mode-a-manual/<task-id>/confirm
```

Server kiểm tra đủ artifact rồi chuyển task sang `accepted`. Gọi lặp là idempotent; thiếu artifact trả lỗi `409` kèm lý do. Không dùng các endpoint manual Mode A cho episode `code` (Mode B) hoặc `gemini` (Mode C).

## 5. Kiểm tra nhanh

```bash
curl http://127.0.0.1:8001/api/episodes/<episode-id>/mode-a-manual
```

Nếu task vẫn `needs_manual_media`, kiểm tra mapping output và upload thiếu. Nếu provider lỗi lại, giữ nguyên prompt snapshot và xử lý đúng task scene được nêu; không tạo task trùng cho cùng scene/shot.
