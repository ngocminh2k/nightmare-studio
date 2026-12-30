# Tasks

## 1. Cấu hình lịch theo mode và schema run bền vững

- [x] 1.1 Viết test cho parser/validator lịch cấu hình: đọc `production_schedules` cho `flow`/`code`/`gemini`, fallback tương thích ngược từ `daily_publish_schedule` khi khóa mới vắng mặt, và từ chối cron không phải dạng `M H * * *` hợp lệ (phút 0–59, giờ 0–23).
- [x] 1.2 Thêm `production_schedules` (mặc định flow = lịch cũ, code/gemini tắt) vào `config/prompt/channel_manager.yaml` và hàm đọc/ghi dùng chung trong Rust (timezone lấy từ `daily_publish_schedule.timezone`), làm 1.1 xanh.
- [x] 1.3 Thêm migration additive bảng `production_schedule_runs` + unique `(project_id, mode, local_date, trigger)` và repository CRUD (tạo/cập nhật run, lấy run hôm nay theo mode, liệt kê run gần nhất, lấy run `waiting`/`failed` để retry) kèm unit tests cho duplicate/restart/idempotent update.
- [x] 1.4 Thêm helper thuần `next_run_at(cron, timezone, now)` và `local_date(now, timezone)` (thêm `chrono-tz` hoặc hỗ trợ tối thiểu `Asia/Ho_Chi_Minh` UTC+7 vì workspace chưa có crate timezone) cùng tests cho qua nửa đêm, timezone khác giờ máy, cron vừa qua/vừa tới.

## 2. Cổng scheduler, in-flight và recovery

- [x] 2.1 Viết unit tests cho phân loại episode: `active in-flight` (job running/queued, pipeline đang giữ guard, `flow_quota_wait:*`), `stalled` (`audio_ready` không job, `blocked_reason` rỗng), `parked` (`manual_hold`, `manual_media_required`, `missing_scene_spec`, `awaiting_script_review`, `awaiting_asset_review`, `awaiting_final_review`), terminal; `production_mode` rỗng tính là `flow`.
- [x] 2.2 Thay `mode_a_in_flight`/`has_mode_a_in_flight` bằng classifier theo mode ở 2.1; bảo đảm episode `stalled` không chặn scheduler, episode `flow` in-flight chỉ chặn run `flow`, và các mode khác độc lập.
- [x] 2.3 Viết tests cho thứ tự cổng `kill_switch` → `invalid_cron` → `pipeline_busy` → `mode_in_flight` → `discover_failed` → `starting`: cổng đầu chưa qua được ghi `gate_code`/`gate_detail`/`gate_retry_at`, không đánh dấu succeeded, không tạo episode.
- [x] 2.4 Cài đặt `evaluate_schedule_gates` và `next_scheduled_action` (ưu tiên `resume_episode` cho episode `stalled` cũ nhất, nếu không có mới `create_episode`) làm 2.3 xanh; viết tests cho mode chưa có project (tạo dùng `default_project_id`) và project ghi vào run.
- [x] 2.5 Cài đặt recovery worker (`NIGHTMARE_RECOVERY_WORKER_ENABLED` mặc định bật, interval env mặc định 300s): tick tối đa 1 episode stalled cũ nhất, gọi `resume(approve_all=true)` qua `pipeline_guard.try_lock`, ghi activity `recovery_worker`, cooldown tăng dần khi lỗi; tests cho chọn episode, skip `parked`/`quota_wait`, lỗi + cooldown.

## 3. Thay scheduler và bàn giao auto-publish

- [x] 3.1 Viết integration tests cho loop scheduler mới: mỗi mode có cron riêng chạy đúng giờ, restart cùng ngày không tạo trùng, tick lặp cập nhật cùng row, nhiều mode cùng giờ tuần tự qua `pipeline_guard` (mode sau thấy `pipeline_busy` rồi chạy ở tick sau).
- [x] 3.2 Cài đặt scheduler loop theo từng mode thay vòng daily đơn lẻ trong `server.rs`, dùng `production_schedule_runs` làm trạng thái bền vững và ghi activity/tracing cho từng lần tạo run, qua cổng, trigger, lỗi.
- [x] 3.3 Xử lý discover/produce lỗi: bỏ `if let Ok(story)`, ghi `discover_failed`/lỗi đã scrub secret vào run + activity, backoff trong ngày và giới hạn `max_attempts_per_day` (mặc định 3); tests cho lỗi một lần rồi thành công, hết lượt trong ngày, không tạo episode rỗng.
- [x] 3.4 Rà và sửa đường auto-publish trong `production.resume`/publish job + wrapper `spawn_pipeline_resume` (hiện bỏ kết quả, chỉ ghi activity) để kết quả/lỗi pipeline cập nhật row run (`succeeded`/`failed` + `error` đã scrub secret), episode đạt `final_approved` + auto-publish bật được tạo phê duyệt cuối và hẹn giờ `publishAt`; tests cho auto-publish bật/tắt và trường hợp publish lỗi.
- [x] 3.5 Viết test hồi quy tái hiện lỗi 2026-12-30: fixture có episode `flow` `audio_ready` không job + schedule `flow` đến giờ ⇒ scheduler không bị chặn vô hạn, recovery/resume được episode đó, và tạo được run mới khi không còn active.

## 4. API cấu hình và quan sát

- [x] 4.1 Mở rộng `GET /api/settings`/`PUT /api/settings` cho `production_schedules` (validate cron, giữ nguyên khóa YAML khác) và viết API tests cho đọc, ghi từng mode, từ chối cron sai, tương thích ngược.
- [x] 4.2 Mở rộng `GET /api/schedule` với khối `automation` (modes[], gate, next_run_at, last_run, active_run, current_episode + tiến độ/timeline, stalled_episodes, recovery); viết API tests cho các trạng thái disabled/waiting theo từng cổng/running/succeeded/failed/chưa từng chạy và dữ liệu vẫn đúng sau restart (đọc từ DB).
- [x] 4.3 Thêm `POST /api/schedule/run` nhận `{mode}` dùng chung cổng/guard/in-flight, ghi run `trigger=manual`, trả lỗi rõ cho mode sai/cổng chặn; API tests cho thành công, kill switch, pipeline bận, mode đang active.

## 5. UI Settings và Schedule

- [x] 5.1 Thêm khối "Lịch sản xuất theo Mode" trong `crates/studio-web/src/views/settings.rs`: bật/tắt + cron + timezone + next run cho Mode A/B/C, đọc/ghi qua API, validate lỗi tại chỗ, hiển thị trạng thái loading/error; thêm tests đơn vị cho map form/validate và kiểm tra không hardcode giá trị.
- [x] 5.2 Thêm khối "Tự động sản xuất" trong `crates/studio-web/src/views/schedule.rs`: card từng mode với trạng thái, giờ chạy kế tiếp, lần chạy gần nhất, cổng đang chờ (text + icon), episode đang chạy + timeline `<ol>` các bước, danh sách tập kẹt, nút "Chạy ngay"; poll 30s, có empty/loading/error, link tới `/mode-a` hoặc `/review` (chưa có route chi tiết episode).
- [x] 5.3 Nối nút "Chạy ngay" tới `POST /api/schedule/run`: disable/loading khi gửi hoặc mode đang active, hiển thị thông báo thành công hoặc lý do cổng; viết UI/component tests cho các trạng thái này.
- [x] 5.4 Cập nhật điều hướng/nhãn Control & Schedule để người vận hành thấy khối tự động sản xuất và lịch từng mode, không còn ngộ nhận chỉ có một lịch chung.

## 6. Tài liệu và kiểm chứng tích hợp

- [x] 6.1 Cập nhật tài liệu vận hành (`docs/PRODUCTION-RUNBOOK.md`, `docs/product/MODE_A_FLOW_QUOTA_SPEC.md`, `docs/product/UI_UX_SPEC.md` §7/§9, `AGENTS.md` nếu cần) mô tả `production_schedules`, bảng run, recovery worker, env mới, cách đọc UI và cách tắt khẩn cấp.
- [x] 6.2 Chạy `cargo test` cho `studio-db`/`studio-pipeline`/`studio-server`/`studio-web` và test liên quan; xác minh coverage các nhánh cổng, per-mode, restart, recovery, publish lỗi.
- [ ] 6.3 Chạy smoke trên bản build mới với DB hiện tại: xác minh 4 episode `flow` `audio_ready` kẹt được báo stalled và recovery worker resume (hoặc ghi lỗi có lý do), scheduler tạo run/đi tiếp khi hợp lệ, UI `/settings` và `/schedule` hiển thị đúng trạng thái/cổng/tiến độ; lưu log + screenshot vào `docs/testing/`.
