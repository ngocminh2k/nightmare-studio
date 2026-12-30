# Design

## Context

Mode A cần một workspace riêng cho episode được tạo bằng nút Mode A. Khi đường gọi tự động không thực hiện được, hệ thống phải chuyển sang manual task có đủ thông tin để người dùng tự tạo media bên ngoài rồi đưa kết quả trở lại. Thiết kế phải giữ nguyên các pipeline tự động và batch worker của Mode B/C.

## Goals / Non-Goals

**Goals:**

- Có action UI và API riêng để tạo episode Mode A.
- Tạo manual task theo scene/shot, giữ lý do fallback và trạng thái cần xử lý.
- Lưu một prompt snapshot cho ảnh, một prompt snapshot cho video, cùng danh sách reference images theo đúng scene.
- Hiển thị prompt/reference ở dạng copy được và preview được.
- Nhận ảnh/video do người dùng tạo thủ công, kiểm tra MIME/kích thước, lưu artifact an toàn và gắn đúng task.
- Cho phép xác nhận tiếp tục sau khi artifact đủ; upload không tự gọi provider.
- Có test phân biệt rõ Mode A với Mode B/C.

**Non-Goals:**

- Không thay đổi renderer, provider contract hoặc batch worker của Mode B/C.
- Không tự động sinh prompt mới ngoài prompt đã được pipeline Mode A lập cho task.
- Không tự động publish, upload YouTube hoặc chạy toàn bộ episode sau khi nhận một file.
- Không biến manual task thành cơ chế retry vô hạn.

## Decisions

### 1. Dùng episode mode discriminator và workspace Mode A riêng

Action "Tạo tập bằng Mode A" gửi mode rõ ràng trong request tạo episode. Server lưu mode trên episode và chỉ trả các action manual cho workspace có mode `A`. Cách này an toàn hơn việc suy luận từ tên route hoặc trạng thái job. Nút dùng chung cho mọi mode bị loại vì dễ khởi động nhầm pipeline tự động.

### 2. Tạo manual task ở ranh giới fallback

Khi provider Mode A không thể thực hiện sau retry policy, pipeline tạo một record manual task với scene/shot id, lỗi, prompt snapshots, reference bindings và loại artifact cần nhận. Task có lifecycle `needs_manual_media -> awaiting_confirmation -> accepted` (cùng trạng thái lỗi rõ ràng nếu upload/validation thất bại). Không retry tiếp vô hạn và không coi upload là hoàn tất.

### 3. Tách prompt ảnh và prompt video, dùng clipboard-friendly representation

API trả hai trường prompt độc lập cùng metadata reference. UI dùng textarea/read-only copy block có nút copy từng prompt và nút copy toàn bộ brief của scene. Prompt snapshot được lưu theo task để form chỉnh sửa sau đó không làm thay đổi dữ liệu đã submit.

### 4. Reference binding là danh sách có vai trò

Mỗi reference gồm artifact id, filename/preview URL, loại vai trò (background, character, reference) và thứ tự. UI hiển thị đúng danh sách này trước prompt để người dùng biết ảnh nào phải gửi vào công cụ bên ngoài. Không gửi ảnh ngoài danh sách nếu người dùng chưa chọn hoặc task chưa khai báo.

### 5. Upload qua endpoint Mode A, stream vào artifact storage

Upload dùng multipart endpoint riêng, kiểm tra extension/MIME thực tế, kích thước cấu hình và task ownership trước khi ghi. Ảnh và video do người dùng upload được lưu với artifact id bất biến, checksum và metadata; tên file gốc chỉ là nhãn hiển thị. UI preview dùng artifact id/URL đã kiểm soát, không render path tùy ý từ client.

### 6. Continue là action explicit và idempotent

Nút "Xác nhận tiếp tục" gửi task id và expected artifact set. Server kiểm tra đủ artifact, ghi snapshot mapping và dùng transition có điều kiện để tránh submit hai lần. Nếu thiếu artifact, trả danh sách thiếu; nếu đã accepted, trả trạng thái hiện tại thay vì tạo job lặp.

### 7. Không dùng manual Mode A để điều khiển batch Mode B/C

Các handler mới kiểm tra mode trước khi truy cập repository/pipeline. Tests phải chứng minh upload hoặc continue của Mode A không đổi trạng thái batch worker và request có mode khác A bị từ chối.

## Risks / Trade-offs

- [Upload file lớn làm đầy đĩa] → áp dụng giới hạn cấu hình, stream có giới hạn, checksum và cleanup artifact orphan.
- [Client gửi MIME giả] → sniff magic bytes/codec cơ bản trước khi chấp nhận, không chỉ tin header.
- [Người dùng upload nhầm scene] → task id + ownership + expected media role; hiển thị preview và mapping trước nút xác nhận.
- [Prompt có ký tự đặc biệt hoặc rất dài] → lưu UTF-8 nguyên bản, trả text copy được, giới hạn chỉ dùng để bảo vệ request chứ không cắt snapshot đã lưu.
- [Race giữa upload và continue] → transaction/conditional state transition và test lặp request.

## Migration Plan

1. Thêm schema/repository fields và endpoint mới theo cách additive; episode cũ giữ nguyên mode hiện tại.
2. Thêm UI action Mode A và workspace manual sau feature flag mặc định bật cho Mode A, không đổi route Mode B/C.
3. Bổ sung test unit/integration cho create episode, fallback task, upload, prompt snapshot và continue.
4. Build/test release; nếu rollback, ẩn action Mode A và dừng handler mới, không xóa artifact hay thay đổi episode cũ.
