# Tasks

## 1. Provider và hợp đồng secret

- [x] 1.1 Rà soát và hoàn thiện provider OAuth exchange/verify để parse refresh token, giữ token cũ khi response không có token mới và verify URL/error redaction; xác minh bằng unit tests provider cho encoding, parsing và không rò secret.
- [x] 1.2 Bổ sung test cho `upsert_env_file` với BOM, key hiện có, key mới, newline injection và rename thất bại; xác minh file kết quả không bị ghi dở.

## 2. Backend session và callback

- [x] 2.1 Chuẩn hóa API status/start/verify và session payload cho các trạng thái `idle`, `pending`, `completed`, `error`, timeout và `invalid_grant`; xác minh bằng integration tests server.
- [x] 2.2 Kiểm tra callback loopback: CSRF mismatch, thiếu code, Google error, thiếu refresh token, exchange lỗi và ghi `.env` thành công; xác minh không exchange/ghi file ở các nhánh bị từ chối.
- [x] 2.3 Kiểm tra giới hạn phiên: hủy pending trước, hết hạn sau 5 phút, xử lý port bị chiếm và không để callback cũ thay đổi session mới; xác minh bằng test cạnh tranh/timeout.

## 3. UI Settings

- [x] 3.1 Gắn `YouTubeOAuthControl` vào Settings release đang được serve, hiển thị nhãn `Re-auth YouTube OAuth`, trạng thái token/kênh và lỗi thiếu cấu hình; xác minh bằng `cargo check` cho crate web và screenshot/component test nếu có.
- [x] 3.2 Hoàn thiện hành vi mở tab, link fallback khi popup bị chặn, polling terminal state và reset để retry; xác minh bằng test contract TypeScript/WASM hiện có hoặc test component tương đương.
- [x] 3.3 Đảm bảo mọi thông báo/UI/API response đều scrub access token, refresh token và authorization code; xác minh bằng test snapshot/response không chứa giá trị bí mật.

## 4. Triển khai và E2E

- [x] 4.1 Build lại release API/web với working directory repo, restart các process đang serve và kiểm tra route `/api/youtube/oauth/status` cùng bundle Settings không bị stale; xác minh bằng health probe.
- [x] 4.2 Chạy E2E browser trên UI thật: mở Settings, thấy nút, bấm nút, quan sát pending/link và nhánh lỗi an toàn bằng mock/provider test, không dùng credential YouTube thật; lưu screenshot/log kiểm chứng vào `docs/testing/e2e-youtube-oauth-pending.png`.
- [x] 4.3 Chạy toàn bộ regression liên quan (`cargo test --workspace`, `cargo check --manifest-path crates/studio-web/Cargo.toml`, OpenSpec strict validation) và ghi kết quả; chỉ đánh dấu hoàn tất khi tất cả pass hoặc lỗi được ghi rõ.

## Workflow follow-up

- Archive change sau khi implementation và E2E được nghiệm thu.
- Sync capability spec vào `openspec/specs/` khi archive.
