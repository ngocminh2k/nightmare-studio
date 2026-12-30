# Design

## Context

Backend đã có provider functions để build authorization URL, exchange code, verify channel và cập nhật `.env`; server đã có session OAuth trong `AppState`, callback loopback tại `localhost`, CSRF state và ba route status/start/verify. Frontend Yew đã có component `YouTubeOAuthControl` với nút, mở tab mới và polling. Phần còn lại của change là bảo đảm component được gắn vào Settings/runtime bundle, contract đồng nhất, kiểm thử hồi quy và E2E sau khi restart đúng binary/WASM.

## Goals / Non-Goals

**Goals:**

- Giữ một flow OAuth loopback duy nhất dùng chung cho Settings và các màn hình cần trạng thái publish.
- Bảo đảm secret chỉ nằm trong `.env` và không xuất hiện trong JSON/UI/log.
- Bảo đảm UI hoạt động cả khi token hợp lệ, invalid_grant, thiếu cấu hình và callback lỗi.
- Có bằng chứng test API và E2E thao tác nút thật.

**Non-Goals:**

- Không thay đổi YouTube upload API, metadata SEO hoặc lịch publish.
- Không thêm database credential store mới.
- Không tự động đăng nhập Google bằng cookie/profile hoặc lưu access token lâu dài.
- Không thay đổi các flow Mode A/B/C khác ngoài trạng thái OAuth dùng chung.

## Decisions

### 1. Reuse loopback callback hiện có

Giữ `http://localhost:<port>/` làm redirect URI và listener tạm thời theo phiên. Cách này tương thích Google OAuth desktop/loopback và không cần public callback service. Mỗi phiên tạo state ngẫu nhiên, hết hạn sau 5 phút và hủy phiên pending trước đó.

**Đã cân nhắc:** callback cố định qua backend public — bị loại vì tăng bề mặt bảo mật và không cần cho app chạy local.

### 2. Giữ token trong `.env`, ghi nguyên tử

Sau khi exchange thành công và lấy được channel identity, cập nhật `NIGHTMARE_YOUTUBE_REFRESH_TOKEN` và tùy chọn `NIGHTMARE_YOUTUBE_CHANNEL_ID` bằng helper upsert hiện có với file staging + rename. Response chỉ trả boolean trạng thái, channel metadata và lỗi đã scrub.

**Đã cân nhắc:** lưu token vào SQLite — bị loại để giữ tương thích với runbook và cơ chế cấu hình hiện tại.

### 3. UI dùng một component tái sử dụng

`YouTubeOAuthControl` là nguồn hiển thị và hành vi duy nhất; Settings render full card, các màn hình khác chỉ dùng compact control nếu cần. Nút mở authorization URL bằng tab mới, sau đó poll status 2 giây một lần và dừng khi terminal state.

**Đã cân nhắc:** để Settings tự gọi ba endpoint — bị loại vì dễ lệch trạng thái và tạo nhiều implementation OAuth.

### 4. Kiểm chứng channel ngay sau exchange

Dùng access token ngắn hạn để gọi `channels?mine=true`; nếu endpoint tạm lỗi nhưng refresh token đã exchange được thì không coi thành công mù: flow phải báo rõ lỗi/metadata fallback theo hợp đồng hiện có và test cả nhánh này. Bước verify bằng refresh token vẫn là nút độc lập.

### 5. Test theo tầng và E2E sau deploy

- Provider unit tests: URL encoding, env upsert, token exchange parsing và secret redaction.
- Server integration tests: thiếu config, start pending, CSRF mismatch, timeout/status và invalid_grant.
- Web build/check: component render và contract types.
- E2E cloud/browser: mở Settings, thấy nút, bấm nút, kiểm tra popup/link và trạng thái lỗi có thể quan sát; không dùng credential thật trong test.

## Risks / Trade-offs

- [Google OAuth không trả refresh token lần hai] → hiển thị hướng dẫn revoke app permission rồi thử lại; không ghi đè token cũ.
- [Port loopback bị chiếm] → trả lỗi cụ thể và cho phép retry sau khi giải phóng port.
- [Process đang chạy binary/WASM cũ] → build release, restart với working directory repo và kiểm tra endpoint/UI bằng E2E trước khi kết luận.
- [Lỗi provider chứa secret trong body] → scrub lỗi ở server trước khi lưu session/trả JSON và thêm test không rò token.
- [Popup bị trình duyệt chặn] → UI giữ authorization URL dạng link để người dùng mở thủ công.

## Migration Plan

1. Build/test provider và server, sau đó build lại WASM frontend.
2. Restart API/web từ release binary với working directory repo.
3. Chạy integration tests và E2E Settings; xác minh không có token thật trong artifact/log.
4. Rollback bằng binary/bundle trước đó; `.env` chỉ bị thay đổi khi người dùng hoàn tất OAuth thành công.
