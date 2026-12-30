# mode-a-prompt-inspection Specification

## Purpose

Cung cấp cho người vận hành Mode A một màn hình minh bạch để xem và chỉnh sửa prompt ảnh, prompt video cùng các hình tham chiếu trước khi chạy, sau đó đối chiếu lại chính xác input đã dùng cho job.

## Requirements

### Requirement: Mode A manual workspace SHALL show the episode action clearly
Trong workspace của tập Mode A, UI SHALL hiển thị tập được tạo bằng Mode A và trạng thái manual/fallback rõ ràng, để người dùng không nhầm với pipeline tự động.

#### Scenario: Mở tập Mode A
- **WHEN** người dùng mở episode được tạo bằng nút Mode A
- **THEN** UI hiển thị nhãn Mode A, nút upload artifact, nút xác nhận tiếp tục và danh sách scene/manual task

#### Scenario: Mở tập của mode khác
- **WHEN** người dùng mở episode Mode B hoặc Mode C
- **THEN** UI không hiển thị nút tạo/chạy manual Mode A trong workspace đó

### Requirement: Mode A SHALL display image and video prompts
UI Mode A SHALL hiển thị riêng prompt ảnh và prompt video, cho phép người dùng chỉnh sửa trước khi gửi job.

#### Scenario: Hiển thị prompt trước khi chạy
- **WHEN** người dùng mở form chạy thủ công Mode A
- **THEN** UI hiển thị hai trường rõ ràng cho prompt ảnh và prompt video

#### Scenario: Chỉnh sửa prompt
- **WHEN** người dùng sửa một hoặc cả hai trường prompt rồi bấm chạy
- **THEN** job được tạo với đúng giá trị prompt đã xác nhận và API trả lại bản ghi input đó

### Requirement: Mode A SHALL display and bind reference images
UI Mode A SHALL hiển thị thumbnail hoặc tên của các ảnh tham chiếu đã upload và SHALL cho phép người dùng chọn ảnh nào được gửi cùng job.

#### Scenario: Chọn ảnh tham chiếu
- **WHEN** người dùng chọn một hoặc nhiều ảnh tham chiếu hợp lệ
- **THEN** UI hiển thị trạng thái đã chọn và job lưu đúng danh sách ảnh tham chiếu

#### Scenario: Không chọn ảnh tham chiếu
- **WHEN** người dùng không chọn ảnh tham chiếu
- **THEN** job vẫn chạy nếu provider Mode A cho phép reference rỗng và UI ghi rõ không dùng ảnh tham chiếu

### Requirement: Mode A SHALL preserve the submitted prompt snapshot
Sau khi tạo job, hệ thống SHALL giữ snapshot prompt ảnh, prompt video và danh sách reference images đã submit để UI hiển thị lại, không phụ thuộc việc form bị chỉnh sửa về sau.

#### Scenario: Xem job đã tạo
- **WHEN** người dùng mở trạng thái hoặc kết quả của một job Mode A
- **THEN** UI hiển thị đúng snapshot prompt và references đã dùng cho job đó

#### Scenario: Job lỗi
- **WHEN** provider Mode A trả lỗi sau khi submit
- **THEN** UI vẫn hiển thị snapshot prompt/references và lỗi provider, không thay bằng giá trị form mới
