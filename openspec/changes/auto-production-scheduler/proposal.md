# Proposal

## Why

App Rust đang chạy bình thường (API `:8000`, watchdog analytics quét mỗi 60 phút) nhưng **không tự sản xuất tập nào** dù `daily_publish_schedule.enabled: true` và cron `0 9 * * *`. Điều tra 2026-12-30 tìm ra bốn nguyên nhân:

1. Daily scheduler (`crates/studio-server/src/server.rs:299-390`) kiểm tra `has_mode_a_in_flight(&episodes)` mỗi 60 giây. Hàm này coi **mọi** episode `production_mode='flow'` chưa terminal (trừ `manual_hold`/`manual_media_required`) là đang dở. DB hiện có 4 episode `flow` kẹt `audio_ready`, `blocked_reason` rỗng (`4cf20a30`, `d61b0c1f`, `aa207463`, `666382b2`) ⇒ scheduler defer vô hạn, không bao giờ tới bước discover/produce, và không set `last_run_day`.
2. Chỉ có **một** lịch chung. Không hề có lịch riêng cho Mode A (`flow`) hay Mode C (`gemini`) hay Mode B (`code`); scheduler lấy mode duy nhất từ `project_strategy.default_production_mode` (hiện là `flow`), còn Mode C chỉ chạy khi bấm nút tay.
3. Các episode kẹt không có job chạy và không có worker nào phục hồi; quota worker chỉ nhìn `blocked_reason = flow_quota_wait:*`.
4. Trạng thái scheduler chỉ là biến in-memory `last_run_day`, lỗi discover bị nuốt (`if let Ok(story) = ...`), không có bản ghi nào cho UI biết scheduler đang chờ gì, đã chạy chưa, tập đang tới bước nào. 4 tập Mode C `final_approved` gần nhất cũng chưa được auto-publish.

## What Changes

- Thêm **lịch sản xuất riêng cho từng mode** (`flow` = Mode A, `code` = Mode B, `gemini` = Mode C): bật/tắt, cron local, timezone; tương thích ngược với `daily_publish_schedule` hiện có (khi chưa cấu hình, `flow` kế thừa lịch cũ, các mode khác tắt).
- Scheduler chạy **độc lập theo từng mode**: một mode đang bận/quota-wait không chặn mode khác; mọi mode dùng chung `pipeline_guard` để không chạy song song hai pipeline.
- Định nghĩa lại "in-flight": chỉ episode **đang thực sự được xử lý** (có job `running`, có pipeline đang giữ guard, hoặc đang chờ quota `flow_quota_wait:*`) mới chặn mode đó. Episode kẹt không có job, không ở trạng thái chờ người duyệt phải được **tự phục hồi** (`resume`) qua một recovery loop có backoff, thay vì chặn scheduler mãi mãi.
- Ghi **bản ghi run bền vững** (`production_schedule_runs`) cho từng (mode, ngày local): trạng thái, cổng đang chờ + lý do, số lần thử, episode được tạo/resume, lỗi, thời điểm bắt đầu/kết thúc. Restart server không tạo trùng tập trong ngày.
- Lỗi discover/selection/produce/publish phải được ghi rõ trên run + activity/tracing và được thử lại trong ngày theo backoff; không còn `if let Ok` im lặng.
- Lịch sản xuất đi tới publish: khi pipeline của run tới `final_approved` và auto-publish bật, chạy bước package + publish (hẹn giờ `publish_hour_vn` như hiện có); lỗi packaging/publish hiện trên run và UI.
- **UI/API**: Settings có cấu hình lịch cho từng mode; `/schedule` (và dashboard) có khối "Tự động sản xuất" hiển thị cho từng mode: lịch kế tiếp, lần chạy gần nhất, cổng đang chờ/lý do, episode đang chạy + tiến độ pipeline từng bước, danh sách episode kẹt; thêm nút "Chạy ngay" đi qua đúng một đường pipeline và được ghi với `trigger=manual`.
- **Không** thay đổi pipeline renderer/LLM của từng mode, preset TTS, quy tắc video ≤10s, cơ chế quota Flow, hay nội dung `channel_manager.yaml` khác ngoài mục lịch sản xuất mới.

## Capabilities

### New Capabilities

- `production-scheduling`: lịch sản xuất theo từng mode, cổng/chặn, chống trùng bền vững, tự phục hồi episode kẹt, xử lý lỗi discover/produce/publish và bàn giao auto-publish.
- `production-automation-visibility`: API và UI cấu hình lịch theo mode, quan sát trạng thái scheduler, cổng đang chờ, episode/tiến độ pipeline và thao tác chạy ngay.

### Modified Capabilities

- Không có spec hiện hữu trong `openspec/specs/` cho lịch sản xuất. Spec này mở rộng hành vi đã mô tả trong `docs/product/MODE_A_FLOW_QUOTA_SPEC.md` (daily scheduler + quota worker) và thay thế cách hiểu "một lịch chung cho mọi mode" trong UI Settings hiện tại.

## Impact

- `crates/studio-server/src/server.rs`: thay daily scheduler đơn lẻ bằng loop theo từng mode, thêm recovery loop cho episode kẹt, ghi run/gate.
- `crates/studio-server/src/quota_worker.rs`, `crates/studio-server/src/state.rs`: dùng chung định nghĩa in-flight/guard; bổ sung trạng thái runtime cần thiết.
- `crates/studio-server/src/routes_views.rs`, `crates/studio-server/src/routes_core.rs`: mở rộng `GET /api/schedule`, `GET/PUT /api/settings`, thêm endpoint chạy ngay theo mode.
- `crates/studio-db`: bảng mới `production_schedule_runs` (migration additive) + truy vấn CRUD.
- `crates/studio-pipeline/src/production.rs`, `crates/studio-pipeline/src/jobs.rs`: đảm bảo auto-publish nằm trong chu trình của scheduled run và trả lỗi publish thay vì bỏ qua.
- `crates/studio-web/src/views/settings.rs`, `crates/studio-web/src/views/schedule.rs`, `crates/studio-web/src/views/control.rs`, `types.rs`, `api.rs`: form lịch theo mode + khối quan sát tự động sản xuất.
- `config/prompt/channel_manager.yaml`: thêm `production_schedules` (tương thích ngược); không đổi `daily_publish_schedule.publish_hour_vn`.
- `tests/`: unit/integration cho cổng scheduler, persistence, recovery, per-mode, API/UI; bằng chứng lưu `docs/testing/`.

**Ngoài phạm vi:** không xóa/đổi dữ liệu 4 episode kẹt bằng tay trong change này (recovery loop sẽ tự `resume` theo policy mới); không thêm scheduler cho crawl story library, không đổi strategy/ranking, không sửa provider/media/TTS, không tự đổi `default_production_mode`.
