# Tasks

## 1. Hợp đồng dữ liệu và repository

- [x] 1.1 Bổ sung discriminator Mode A cho action tạo episode, tạo endpoint/request model riêng và kiểm thử rằng nút "Tạo tập bằng Mode A" tạo đúng episode mode A, không gọi pipeline Mode B/C.
- [x] 1.2 Thêm model/repository cho manual task theo scene/shot, gồm lý do fallback, trạng thái, image prompt snapshot, video prompt snapshot và expected reference bindings; kiểm thử tạo task và đọc lại nguyên bản.
- [x] 1.3 Thêm model/repository cho manual artifacts và mapping role → artifact (background, character, reference, output image, output video); kiểm thử chống gắn artifact sai task hoặc sai mode.

## 2. Fallback Mode A và API manual

- [x] 2.1 Nối điểm thất bại của đường gọi tự động Mode A vào việc tạo manual task sau retry policy, bảo đảm không retry vô hạn và không bỏ qua scene; kiểm thử provider failure tạo task có lý do.
- [x] 2.2 Thêm API lấy workspace Mode A, danh sách scene/manual task, prompt snapshots và reference metadata/preview; kiểm thử response xác định rõ scene và ảnh cần dùng.
- [x] 2.3 Thêm multipart upload endpoint chỉ cho Mode A, kiểm tra ownership, MIME/magic bytes, kích thước, checksum và loại artifact; kiểm thử upload ảnh/video hợp lệ và các lỗi từ chối.
- [x] 2.4 Thêm endpoint xác nhận tiếp tục có conditional/idempotent transition, chỉ chấp nhận khi đủ artifact bắt buộc và không gọi provider khi mới upload; kiểm thử thiếu artifact, gọi lặp và xác nhận thành công.

## 3. UI workspace Mode A

- [x] 3.1 Thêm nút "Tạo tập bằng Mode A" và form dữ liệu tối thiểu; kiểm thử hiển thị nút ở khu vực tạo tập và không hiển thị trong workspace Mode B/C.
- [x] 3.2 Thêm màn hình manual task hiển thị nhãn Mode A, scene/shot, lý do fallback, trạng thái và danh sách ảnh/reference bắt buộc bằng thumbnail hoặc tên artifact.
- [x] 3.3 Hiển thị prompt ảnh và prompt video riêng biệt với nút copy từng prompt và copy toàn bộ brief; kiểm thử text copy đúng snapshot, không bị thay bởi nội dung form mới.
- [x] 3.4 Thêm upload ảnh/video cho output thủ công, preview sau upload, metadata, mapping scene → artifact và lỗi validation; kiểm thử upload không tự chạy render.
- [x] 3.5 Thêm nút "Xác nhận tiếp tục" và hiển thị rõ artifact còn thiếu/đã đủ; kiểm thử chỉ chuyển trạng thái sau explicit confirmation.

## 4. Cô lập mode và kiểm thử tích hợp

- [x] 4.1 Thêm test API chứng minh manual Mode A không thay đổi batch worker hoặc episode Mode B/C, và request có mode khác A bị từ chối.
- [x] 4.2 Thêm test UI/API cho luồng đầy đủ: tạo tập Mode A → fallback task → copy prompt/reference → upload ảnh/video → xác nhận tiếp tục; xác minh mapping và snapshot.
- [x] 4.3 Chạy toàn bộ test workspace Rust và kiểm tra build release; xác minh các route/pipeline Mode B/C hiện hữu không bị thay đổi.
- [x] 4.4 Cập nhật tài liệu vận hành Mode A: khi nào chuyển manual, ảnh nào cần dùng, cách copy prompt, upload artifact và xác nhận tiếp tục; kiểm tra các lệnh/route trong tài liệu khớp implementation.
