# Proposal

## Why

Refresh token YouTube hiện có thể hết hạn hoặc bị thu hồi (`invalid_grant`), khiến bước publish thất bại và người vận hành phải sửa `.env` thủ công. Giao diện đã có các endpoint OAuth nền tảng nhưng cần một hợp đồng rõ ràng để người dùng chủ động cấp lại token bằng một nút, theo dõi kết quả và không làm lộ secret.

## What Changes

- Thêm capability re-auth YouTube OAuth từ giao diện Settings, với nút rõ ràng khi token thiếu, hết hạn hoặc bị thu hồi.
- Mở authorization URL Google trong tab mới, dùng loopback callback và CSRF state.
- Hiển thị trạng thái `pending`, `completed` hoặc `error`, tên kênh sau khi xác thực thành công và hướng dẫn xử lý lỗi.
- Đổi authorization code lấy token, yêu cầu Google trả refresh token mới, kiểm tra channel identity, rồi ghi `NIGHTMARE_YOUTUBE_REFRESH_TOKEN` (và channel id nếu có) vào `.env` bằng thao tác nguyên tử.
- Sau khi hoàn tất, tự verify token và cập nhật trạng thái để các màn hình liên quan biết publish đã sẵn sàng.
- Không hiển thị access token/refresh token trong API response, log, UI hoặc thông báo lỗi.
- Bổ sung test API, component/contract và E2E UI cho luồng thành công, thiếu cấu hình, CSRF sai, timeout và `invalid_grant`.

## Capabilities

### New Capabilities

- `youtube-oauth-reauth`: Cấp lại và xác minh YouTube OAuth refresh token từ UI bằng loopback callback an toàn.

### Modified Capabilities

- Không có capability spec hiện hữu để sửa.

## Impact

- Backend Rust: route OAuth YouTube, session state trong `AppState`, callback loopback, provider exchange/verify và cập nhật `.env`.
- Frontend Rust/Yew: component OAuth trong Settings và các điểm hiển thị trạng thái publish.
- Tests: `studio-server`, `studio-providers`, `studio-web`/E2E.
- Runtime configuration: sử dụng `NIGHTMARE_YOUTUBE_CLIENT_ID`, `NIGHTMARE_YOUTUBE_CLIENT_SECRET`, `NIGHTMARE_YOUTUBE_REFRESH_TOKEN`, `NIGHTMARE_YOUTUBE_CHANNEL_ID`; không commit `.env`.
