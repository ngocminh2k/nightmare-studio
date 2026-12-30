# Spec Delta

## Purpose

Làm cho việc sản xuất tự động thực sự chạy theo lịch cho từng production mode (Mode A `flow`, Mode B `code`, Mode C `gemini`), với trạng thái bền vững, cổng chặn rõ ràng, tự phục hồi episode kẹt và bàn giao tới auto-publish mà không cần thao tác tay.

## ADDED Requirements

### Requirement: Mỗi production mode có lịch sản xuất riêng
Hệ thống SHALL lưu cấu hình lịch sản xuất cho từng mode trong `config/prompt/channel_manager.yaml` (khóa `production_schedules`) gồm `enabled` và `cron_local`; scheduler SHALL đánh giá từng mode độc lập và MUST NOT dùng `default_production_mode` để quyết định mode của run theo lịch.

#### Scenario: Chỉ Mode A được bật
- **WHEN** `production_schedules.flow.enabled = true`, `code` và `gemini` tắt, đến giờ cron của `flow`
- **THEN** scheduler tạo run cho mode `flow` và không tạo run cho `code`/`gemini`

#### Scenario: Mode C có lịch riêng
- **WHEN** `production_schedules.gemini.enabled = true` với cron riêng và đến giờ
- **THEN** scheduler tạo run `gemini` và khởi chạy pipeline Mode C kể cả khi `default_production_mode` là `flow`

#### Scenario: Tương thích ngược khi chưa có `production_schedules`
- **WHEN** YAML chỉ có `daily_publish_schedule` cũ (không có `production_schedules`)
- **THEN** mode `flow` kế thừa `enabled` và `production_cron_local` cũ, còn `code`/`gemini` được coi là tắt

#### Scenario: Cron không hợp lệ
- **WHEN** `cron_local` không phải dạng hằng ngày 5 trường `M H * * *` hợp lệ
- **THEN** API settings từ chối lưu và scheduler ghi run ở cổng `invalid_cron` thay vì đoán giờ chạy

### Requirement: Ghi run theo lịch bền vững và chống trùng
Mỗi lần lịch đến hạn, hệ thống SHALL tạo hoặc cập nhật một bản ghi `production_schedule_runs` cho (project, mode, ngày local, trigger `cron`) với trạng thái `waiting|running|succeeded|failed`, cổng/lý do, số lần thử, episode và lỗi; dữ liệu MUST tồn tại qua restart và MUST NOT tạo quá một run cron cho cùng (project, mode, ngày local).

#### Scenario: Đến giờ chạy lần đầu trong ngày
- **WHEN** giờ hiện tại (theo timezone cấu hình) đã qua giờ cron, hôm nay chưa có run cron cho mode đó
- **THEN** hệ thống tạo run `waiting` cho mode đó với `attempts = 0`

#### Scenario: Restart server sau khi run đã thành công
- **WHEN** server khởi động lại trong cùng ngày sau khi run cron của mode đã `succeeded`
- **THEN** scheduler không tạo thêm run/tập thứ hai cho mode đó trong ngày

#### Scenario: Tick lặp khi chưa qua cổng
- **WHEN** tick 60 giây lặp lại trong khi run đang `waiting` vì một cổng
- **THEN** hệ thống cập nhật cùng bản ghi run (gate, thời điểm kiểm tra, attempts nếu có thử) và không tạo bản ghi mới

### Requirement: Cổng chặn có thứ tự và ghi rõ lý do
Scheduler SHALL kiểm các cổng theo thứ tự `kill_switch`, `invalid_cron`, `pipeline_busy`, `mode_in_flight` trước khi bắt đầu pipeline; nếu `discover` thất bại sau khi qua cổng thì ghi `gate_code = discover_failed` (không phải cổng kiểm trước). Cổng đầu tiên chưa qua MUST được ghi vào `gate_code`/`gate_detail` của run và MUST NOT làm run bị đánh dấu đã hoàn thành trong ngày.

#### Scenario: Kill switch đang bật
- **WHEN** kill switch active khi đến lịch
- **THEN** run ở trạng thái `waiting`, `gate_code = kill_switch`, không discover/produce và tick sau vẫn thử lại

#### Scenario: Pipeline khác đang chạy
- **WHEN** `pipeline_guard` đang được một mode khác hoặc worker khác giữ
- **THEN** run ở trạng thái `waiting`, `gate_code = pipeline_busy`, và khi guard rảnh tick sau run được thử lại

#### Scenario: Mode đang có episode active
- **WHEN** mode `flow` có episode active in-flight (job đang chạy, pipeline đang giữ guard, hoặc `flow_quota_wait:*`)
- **THEN** run `flow` ở trạng thái `waiting`, `gate_code = mode_in_flight` kèm id episode, còn run `gemini`/`code` không bị chặn bởi episode `flow` đó

### Requirement: Episode kẹt không chặn vô hạn và được tự phục hồi
Hệ thống SHALL coi episode chỉ "active in-flight" khi có job `running`/`queued`, pipeline đang giữ guard, hoặc đang chờ quota `flow_quota_wait:*`; episode non-terminal không có job/guard, không ở trạng thái `manual_hold`/`manual_media_required`/`missing_scene_spec` và không ở `awaiting_*` SHALL được phân loại là `stalled`, MUST NOT chặn scheduler tạo run mới, và MUST được recovery worker tự động `resume` với backoff có giới hạn. Episode có `production_mode` rỗng SHALL được coi là `flow`.

#### Scenario: Episode `audio_ready` không có job
- **WHEN** mode `flow` có episode `audio_ready`, `blocked_reason` rỗng, không có job `running`/`queued` và pipeline không giữ guard
- **THEN** episode được coi là `stalled`; scheduler không bị chặn bởi nó và recovery worker đủ điều kiện resume episode đó

#### Scenario: Episode chờ quota
- **WHEN** episode `flow` có `blocked_reason` bắt đầu bằng `flow_quota_wait:`
- **THEN** episode được coi là active in-flight (chặn run `flow` mới) nhưng không bị recovery worker coi là stalled; quota worker vẫn chịu trách nhiệm resume khi đến hạn

#### Scenario: Episode chờ người duyệt hoặc manual hold
- **WHEN** episode ở `awaiting_script_review`/`awaiting_asset_review`/`awaiting_final_review` hoặc `blocked_reason` là `manual_hold`/`manual_media_required`/`missing_scene_spec`
- **THEN** episode không chặn scheduler và recovery worker không tự resume

#### Scenario: Recovery worker resume thành công
- **WHEN** recovery worker tick và chọn được episode stalled cũ nhất
- **THEN** hệ thống gọi resume với `approve_all=true`, ghi activity `recovery_worker` kèm episode id, và mỗi tick chỉ xử lý tối đa một episode

#### Scenario: Recovery worker gặp lỗi
- **WHEN** resume episode stalled trả lỗi
- **THEN** hệ thống ghi activity lỗi đã scrub secret và đặt cooldown tăng dần cho episode đó, không retry liên tục mỗi tick

### Requirement: Lịch đến hạn ưu tiên tiến trình đang dở trước khi tạo tập mới
Khi một run theo lịch qua được các cổng và mode đó còn episode `stalled`, hệ thống SHALL resume episode stalled cũ nhất (ghi `action = resume_episode`) thay vì tạo episode mới; chỉ khi không còn episode stalled hợp lệ thì SHALL discover nguồn và tạo episode mới (`action = create_episode`).

#### Scenario: Có tập stalled khi đến giờ
- **WHEN** run `flow` đến lịch, qua cổng và có episode `flow` `stalled`
- **THEN** run ghi `episode_id` của tập stalled, `action = resume_episode`, và không tạo episode mới

#### Scenario: Không có tập stalled
- **WHEN** run qua cổng và không có episode stalled hợp lệ
- **THEN** hệ thống discover source, tạo episode với `production_mode` đúng mode của run, ghi `episode_id` và `action = create_episode`

### Requirement: Lỗi discover/produce không bị nuốt
Khi discover nguồn hoặc khởi chạy pipeline thất bại, scheduler SHALL ghi `gate_code = discover_failed` (hoặc lỗi tương ứng), thông điệp lỗi đã scrub secret vào run, ghi activity/tracing, và MUST thử lại theo backoff trong ngày thay vì bỏ qua im lặng; số lần thử trong ngày bị giới hạn bởi cấu hình.

#### Scenario: Discover trả lỗi
- **WHEN** `source_provider.discover` trả lỗi
- **THEN** run ở trạng thái `waiting`/`failed` với `gate_code = discover_failed`, có `error` và `gate_retry_at`, không có episode nào được tạo

#### Scenario: Hết số lần thử trong ngày
- **WHEN** run đã thử quá `max_attempts_per_day`
- **THEN** run chuyển `failed` với lỗi cuối cùng và không thử lại cho tới ngày local kế tiếp

### Requirement: Scheduled run bàn giao tới auto-publish
Run theo lịch SHALL chạy pipeline với `approve_all=true` để tiếp tục tới bước package và publish khi auto-publish được bật (`daily_publish_schedule.enabled` và có YouTube refresh token); lỗi chuẩn bị package/publish MUST được ghi vào run/activity và làm run `failed` có thể thử lại, MUST NOT im lặng để episode `final_approved` không bao giờ được hẹn đăng.

#### Scenario: Pipeline tới final_approved và auto-publish bật
- **WHEN** scheduled run đưa episode tới `final_approved`, auto-publish bật và chưa có `youtube_publication.json`
- **THEN** hệ thống tạo phê duyệt cuối tự động, chạy package/publish, upload private với `publishAt` theo `publish_hour_vn`, và cập nhật trạng thái published/scheduled trên episode

#### Scenario: Publish lỗi
- **WHEN** bước package hoặc upload YouTube trả lỗi
- **THEN** lỗi được ghi vào run/activity (không chứa secret) và run chuyển `failed` thay vì báo thành công

#### Scenario: Auto-publish tắt
- **WHEN** `daily_publish_schedule.enabled = false` hoặc không có refresh token
- **THEN** run kết thúc `succeeded` ở trạng thái `final_approved` và UI hiển thị lý do `auto-publish disabled`

### Requirement: Chạy ngay theo mode đi qua đúng một đường pipeline
API SHALL cho phép kích hoạt thủ công một run sản xuất cho mode hợp lệ; run này MUST dùng cùng cổng, in-flight check và `pipeline_guard` như run theo lịch, được ghi `trigger = manual`, và MUST NOT bypass kill switch hay chạy song song với pipeline khác.

#### Scenario: Người dùng bấm chạy ngay một mode
- **WHEN** client gửi yêu cầu chạy ngay cho mode `gemini` khi không có cổng nào chặn
- **THEN** hệ thống tạo run `manual` cho `gemini`, khởi chạy pipeline và trả về run/trạng thái ban đầu

#### Scenario: Chạy ngay khi có cổng chặn
- **WHEN** kill switch active hoặc pipeline đang bận hoặc mode có episode active in-flight
- **THEN** hệ thống không khởi chạy pipeline mới và trả về/ghi rõ `gate_code` tương ứng
