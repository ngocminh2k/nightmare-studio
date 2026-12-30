# Spec Delta

## Purpose

Cho người vận hành thấy và cấu hình được lịch sản xuất tự động cho từng mode, biết scheduler đang thực sự chạy tới đâu (cổng nào đang chờ, lần chạy gần nhất, episode nào, bước pipeline nào) thay vì chỉ thấy một checkbox "bật lịch" rồi không rõ vì sao không có tập nào ra.

## ADDED Requirements

### Requirement: Settings cấu hình lịch từng mode
UI Settings SHALL hiển thị khối "Lịch sản xuất theo Mode" với ba dòng cho Mode A (`flow`), Mode B (`code`), Mode C (`gemini`), mỗi dòng có bật/tắt, cron local, timezone hiển thị và giờ chạy kế tiếp; giá trị SHALL đọc từ config/API và lưu qua API settings, MUST NOT hardcode trong UI.

#### Scenario: Mở Settings
- **WHEN** người dùng mở `/settings`
- **THEN** UI hiển thị đúng trạng thái bật/tắt và cron hiện tại của cả ba mode từ `GET /api/settings`

#### Scenario: Lưu lịch Mode C
- **WHEN** người dùng bật Mode C, nhập cron hợp lệ và bấm lưu
- **THEN** hệ thống ghi `production_schedules.gemini` vào `channel_manager.yaml`, giữ nguyên ngữ nghĩa các khóa khác (định dạng/thứ tự YAML có thể chuẩn hóa lại), và hiển thị giờ chạy kế tiếp mới

#### Scenario: Cron không hợp lệ
- **WHEN** người dùng nhập cron sai định dạng và bấm lưu
- **THEN** UI hiển thị lỗi validate tại chỗ, không ghi YAML và không thay đổi lịch đang chạy

### Requirement: API schedule trả trạng thái tự động sản xuất theo mode
`GET /api/schedule` SHALL trả thêm khối `automation` gồm danh sách theo từng mode với: `enabled`, `cron_local`, `timezone`, `next_run_at`, `state`, `gate {code, detail, retry_at}`, `last_run`, `active_run`, `current_episode` kèm tiến độ pipeline, và danh sách `stalled_episodes`; khối SHALL được tính từ bản ghi run bền vững + DB episode/job nên vẫn đúng sau restart server.

#### Scenario: Scheduler đang chờ do mode in-flight
- **WHEN** run `flow` đang chờ vì episode `flow` active in-flight
- **THEN** `automation.modes[flow].state = waiting`, `gate.code = mode_in_flight`, `gate.detail` nêu id/trạng thái episode, và mode khác vẫn báo trạng thái riêng của nó

#### Scenario: Episode của run đang chạy
- **WHEN** scheduled run đã tạo/resume episode và pipeline đang ở một bước
- **THEN** `current_episode` chứa id, title, status, blocked_reason và tiến độ pipeline (bước hiện tại, số bước hoàn tất/tổng, phần trăm hoặc timeline bước)

#### Scenario: Chưa từng chạy
- **WHEN** mode bật lịch nhưng chưa có run nào trong DB
- **THEN** API trả `last_run = null`, `active_run = null` và UI hiển thị trạng thái empty có giải thích, không trắng khối

#### Scenario: Mode bị tắt
- **WHEN** `production_schedules.flow.enabled = false`
- **THEN** API trả `enabled = false`, `state = disabled`, `next_run_at = null` và UI không hiển thị như đang chờ chạy

### Requirement: UI Schedule hiển thị tiến độ tự động sản xuất
Trang `/schedule` SHALL có khối "Tự động sản xuất" phía trên danh sách lịch đăng, mỗi mode một card hiển thị: trạng thái lịch, lần chạy gần nhất (thời gian, kết quả, lý do/lỗi), giờ chạy kế tiếp, cổng đang chờ, episode đang chạy kèm timeline các bước pipeline, danh sách episode kẹt, và nút "Chạy ngay" cho mode đó.

#### Scenario: Xem khi hệ thống đang chờ
- **WHEN** người dùng mở `/schedule`
- **THEN** card của từng mode cho biết rõ đang chờ cổng gì bằng text + icon và thời điểm thử lại (nếu có), không chỉ dựa vào màu

#### Scenario: Theo dõi episode đang chạy
- **WHEN** scheduled run đang xử lý một episode
- **THEN** card hiển thị tên episode, trạng thái hiện tại, timeline các bước đã/chưa hoàn tất và lý do nếu episode bị chặn, có link tới trang đang liệt kê episode (`/mode-a` hoặc `/review`)

#### Scenario: Tự làm mới
- **WHEN** người dùng để mở trang `/schedule`
- **THEN** UI tự fetch lại trạng thái tự động sản xuất định kỳ 30 giây và cập nhật tiến độ mà không cần tải lại trang

#### Scenario: Lỗi tải hoặc danh sách rỗng
- **WHEN** API schedule lỗi hoặc chưa có dữ liệu run
- **THEN** khối hiển thị trạng thái error/empty rõ ràng, không crash trang và không hiển thị dữ liệu cũ như thể đang chạy

### Requirement: Nút chạy ngay phản hồi rõ ràng
UI SHALL gọi endpoint chạy ngay theo mode và hiển thị kết quả: đã khởi chạy, hoặc cổng đang chặn kèm lý do; nút MUST bị vô hiệu hóa/loading trong lúc gửi và khi mode đó đang có run active.

#### Scenario: Chạy ngay thành công
- **WHEN** người dùng bấm "Chạy ngay" cho Mode C khi không có cổng chặn
- **THEN** UI hiển thị thông báo đã bắt đầu và card Mode C cập nhật sang trạng thái running với episode mới khi dữ liệu về

#### Scenario: Chạy ngay bị cổng chặn
- **WHEN** người dùng bấm "Chạy ngay" khi kill switch bật hoặc pipeline bận
- **THEN** UI hiển thị lý do cổng trả về và không hiển thị như đã khởi chạy thành công
