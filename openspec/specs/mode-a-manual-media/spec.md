# mode-a-manual-media Specification

## Purpose

Cho phép người vận hành Mode A tiếp quản một scene khi đường gọi tự động không thực hiện được: phần mềm tạo manual task, chỉ dẫn media cần làm, nhận artifact người dùng tạo bên ngoài và tiếp tục xử lý mà không ảnh hưởng Mode B/C.

## Requirements

### Requirement: UI SHALL provide a dedicated Mode A episode creation action
UI SHALL có một nút tạo tập riêng cho Mode A, tạo episode với mode được lưu là Mode A và mở workspace manual của tập đó; nút này SHALL không gọi nút tạo tập hoặc pipeline của Mode B/C.

#### Scenario: Tạo tập bằng Mode A
- **WHEN** người dùng nhập thông tin tập và bấm "Tạo tập bằng Mode A"
- **THEN** hệ thống tạo episode Mode A, hiển thị episode trong workspace Mode A và để trạng thái chờ thao tác thủ công

#### Scenario: Tạo tập không đủ dữ liệu
- **WHEN** người dùng bấm nút nhưng thiếu dữ liệu bắt buộc
- **THEN** hệ thống không tạo episode và hiển thị trường cần bổ sung

### Requirement: Mode A SHALL create a manual task when automatic execution is unavailable
Khi provider hoặc đường gọi tự động Mode A không thực hiện được sau chính sách retry, hệ thống SHALL tạo manual task gắn với scene/shot cụ thể thay vì âm thầm bỏ qua hoặc retry vô hạn.

#### Scenario: Provider không gọi được
- **WHEN** đường gọi tự động Mode A hết retry hoặc trả lỗi không thể tiếp tục
- **THEN** hệ thống tạo manual task với scene/shot, lý do lỗi và trạng thái cần người dùng xử lý

### Requirement: Mode A SHALL identify required media for each manual task
Manual task SHALL nêu rõ ảnh nền, ảnh nhân vật và các hình tham chiếu cần dùng, kèm preview hoặc tên artifact để người dùng biết chính xác phải dùng ảnh nào.

#### Scenario: Task có reference
- **WHEN** scene cần một hoặc nhiều hình tham chiếu
- **THEN** UI hiển thị từng reference với thumbnail/tên, vai trò và trạng thái bắt buộc

#### Scenario: Task không có reference
- **WHEN** scene không yêu cầu hình tham chiếu
- **THEN** UI ghi rõ task không có reference thay vì để danh sách trống không giải thích

### Requirement: Mode A SHALL accept manually created image and video artifacts
UI Mode A SHALL cho phép người dùng upload ảnh kết quả và video kết quả vào đúng manual task, đồng thời hiển thị preview, metadata và mapping scene → artifact.

#### Scenario: Upload ảnh thủ công
- **WHEN** người dùng upload ảnh đã tạo theo prompt của task
- **THEN** hệ thống gắn ảnh vào đúng scene/shot và hiển thị preview cùng trạng thái đã nhận

#### Scenario: Upload video thủ công
- **WHEN** người dùng upload video đã tạo theo prompt của task
- **THEN** hệ thống gắn video vào đúng scene/shot và hiển thị preview cùng trạng thái đã nhận

#### Scenario: Upload nhầm task
- **WHEN** client cố gắn artifact vào task không tồn tại hoặc task thuộc mode khác
- **THEN** hệ thống từ chối và không thay đổi mapping hiện tại

### Requirement: Mode A SHALL isolate manual jobs from other modes
API và UI của luồng này SHALL gắn task với Mode A và SHALL không cho phép nó khởi động pipeline hoặc batch worker của Mode B/C.

#### Scenario: Gọi endpoint khác mode
- **WHEN** client gửi yêu cầu manual task với mode khác Mode A
- **THEN** hệ thống từ chối với lỗi mode không được hỗ trợ và không tạo mapping artifact

#### Scenario: Pipeline tự động đang chạy
- **WHEN** batch worker của Mode B/C đang xử lý episode khác
- **THEN** manual task Mode A giữ phạm vi riêng và không thay đổi trạng thái batch worker

### Requirement: Mode A SHALL require explicit user confirmation to continue
Upload artifact SHALL không tự động gọi provider hoặc chuyển task sang hoàn tất; hệ thống SHALL chỉ tiếp tục khi người dùng bấm nút xác nhận/chạy thủ công.

#### Scenario: Upload đủ artifact
- **WHEN** ảnh/video bắt buộc đã upload đủ nhưng người dùng chưa xác nhận
- **THEN** task vẫn ở trạng thái chờ xác nhận và không tạo request render mới

#### Scenario: Xác nhận tiếp tục
- **WHEN** người dùng kiểm tra mapping và bấm xác nhận tiếp tục
- **THEN** hệ thống kiểm tra đủ artifact, ghi nhận snapshot và chuyển task sang bước tiếp theo
