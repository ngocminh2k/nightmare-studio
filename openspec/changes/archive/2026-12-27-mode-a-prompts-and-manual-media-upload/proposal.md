# Proposal

## Why

Mode A hiện chưa cung cấp một luồng thao tác thủ công rõ ràng để người dùng đưa ảnh/video vào hệ thống và chạy từng tác vụ từ UI. Điều này khiến người vận hành không thể kiểm tra prompt và media tham chiếu trước khi gửi render, đồng thời dễ nhầm luồng Mode A với các pipeline tự động khác.

## What Changes

- Thêm khu vực thao tác riêng cho Mode A trong UI.
- Thêm nút **Tạo tập bằng Mode A** riêng, không dùng chung nút tạo tập của Mode B/C.
- Cho phép upload ảnh và video từ UI Mode A, hiển thị tên file, loại file, kích thước và trạng thái upload.
- Khi đường gọi tự động của Mode A không thực hiện được, tạo một manual task thay vì âm thầm retry hoặc bỏ qua scene.
- Hiển thị rõ scene/shot cần làm, ảnh nền/nhân vật/reference nào phải dùng, prompt ảnh và prompt video ở dạng copy được.
- Cho phép người dùng copy prompt, tự tạo ảnh/video bên ngoài, rồi upload ảnh/video kết quả vào đúng manual task từ UI Mode A.
- Hiển thị preview media đã upload, mapping scene → ảnh → video, trạng thái thiếu/đủ và nút tiếp tục xử lý.
- Chỉ khi người dùng xác nhận chạy thủ công hoặc upload đủ artifact thì task mới chuyển trạng thái; upload đơn lẻ không tự render.
- Từ chối loại file không hợp lệ, file vượt giới hạn cấu hình, và không cho phép upload/chạy thủ công từ các mode khác qua API Mode A.
- Không thay đổi behavior tự động, batch worker, upload hay nút chạy của Mode B/C.

## Capabilities

### New Capabilities

- `mode-a-manual-media`: Upload media, nhập prompt, chọn hình tham chiếu và chạy một tác vụ Mode A thủ công từ UI/API.
- `mode-a-prompt-inspection`: Hiển thị và chỉnh sửa prompt ảnh, prompt video cùng danh sách hình tham chiếu trước và sau khi chạy Mode A.

### Modified Capabilities

- Không có capability hiện hữu trong `openspec/specs/`; đây là capability mới trong repo hiện tại.

## Impact

- Frontend Rust/WASM và các view/route UI của studio.
- API server Rust: endpoint upload media, tạo job Mode A thủ công, truy vấn trạng thái và kết quả.
- Lớp database/repository để lưu media tạm, prompt, reference bindings và trạng thái job.
- Lớp provider Mode A để nhận prompt và reference images; không thay đổi provider contract của Mode B/C.
- Cấu hình giới hạn kích thước, MIME allow-list, thư mục lưu upload và cleanup artifact tạm.
- Test API, repository, provider và UI cho các luồng hợp lệ/lỗi.
