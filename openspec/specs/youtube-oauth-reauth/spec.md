# youtube-oauth-reauth Specification

## Purpose

Cho phép người vận hành cấp lại YouTube refresh token trực tiếp từ giao diện khi token hết hạn, bị thu hồi hoặc chưa được cấu hình, mà không phải chỉnh `.env` thủ công và không làm lộ thông tin xác thực.

## Requirements

### Requirement: Nút Re-auth YouTube OAuth phải luôn có trong Settings
Giao diện SHALL hiển thị một nút có nhãn rõ ràng `Re-auth YouTube OAuth` trong khu vực Settings/publish, cùng trạng thái token hiện tại và hướng dẫn ngắn khi cấu hình còn thiếu.

#### Scenario: Token hợp lệ
- **WHEN** người dùng mở Settings và refresh token đang hợp lệ
- **THEN** giao diện hiển thị trạng thái kênh đã xác minh và vẫn cho phép bấm `Re-auth YouTube OAuth` để cấp lại quyền chủ động

#### Scenario: Token hết hạn hoặc bị thu hồi
- **WHEN** kiểm tra token trả về `invalid_grant`
- **THEN** giao diện hiển thị cảnh báo token hết hạn/bị thu hồi và nút `Re-auth YouTube OAuth` vẫn khả dụng

### Requirement: Nút phải khởi tạo phiên Google OAuth an toàn
Khi người dùng bấm nút, hệ thống SHALL tạo phiên OAuth loopback có thời hạn, state chống CSRF và mở authorization URL Google trong tab mới; hệ thống MUST không đưa secret vào URL ngoài các tham số OAuth chuẩn cần thiết.

#### Scenario: Bắt đầu re-auth thành công
- **WHEN** client ID và client secret đã có và người dùng bấm nút
- **THEN** API trả trạng thái `pending`, redirect URI loopback và authorization URL, còn UI mở URL đó và bắt đầu theo dõi trạng thái

#### Scenario: Thiếu cấu hình client
- **WHEN** client ID hoặc client secret chưa có
- **THEN** API từ chối với lỗi cấu hình có thể đọc được, UI không mở popup và không tạo phiên pending

### Requirement: Callback phải xác minh state và lưu refresh token mới
Callback SHALL từ chối state không khớp hoặc callback thiếu code; khi exchange thành công, hệ thống MUST yêu cầu refresh token, xác minh channel identity, ghi token mới vào `.env` bằng thao tác nguyên tử và không trả token trong response.

#### Scenario: Callback hợp lệ
- **WHEN** Google callback chứa code và state khớp
- **THEN** hệ thống lưu `NIGHTMARE_YOUTUBE_REFRESH_TOKEN`, cập nhật channel id nếu lấy được, chuyển phiên sang `completed` và hiển thị kết quả thành công không chứa secret

#### Scenario: CSRF state không khớp
- **WHEN** callback chứa state khác state của phiên
- **THEN** hệ thống chuyển phiên sang `error`, không exchange code, không ghi `.env` và hiển thị lỗi CSRF

#### Scenario: Google không trả refresh token
- **WHEN** exchange response không có refresh token
- **THEN** hệ thống không ghi token mới, chuyển phiên sang `error` và hướng dẫn người dùng thu hồi quyền cũ rồi thử lại

### Requirement: UI phải phản ánh kết quả và không retry vô hạn
UI SHALL poll trạng thái pending với giới hạn thời gian; sau `completed` hoặc `error`, UI MUST dừng poll, hiển thị tên kênh hoặc lỗi đã scrub secret và cho phép bắt đầu phiên mới.

#### Scenario: Re-auth hoàn tất
- **WHEN** status chuyển sang `completed`
- **THEN** UI dừng polling, báo đã lưu token mới, cập nhật trạng thái kênh và cho phép đóng tab Google

#### Scenario: Phiên timeout hoặc lỗi provider
- **WHEN** phiên vượt quá thời hạn hoặc callback/provider trả lỗi
- **THEN** UI dừng polling, hiển thị lỗi không chứa access/refresh token và nút vẫn có thể được bấm lại
