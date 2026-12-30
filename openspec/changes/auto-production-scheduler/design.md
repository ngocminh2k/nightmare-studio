# Design

## Context

Scheduler hiện tại (`crates/studio-server/src/server.rs:299-390`) là một vòng `tokio::spawn` duy nhất, tick 60 giây, đọc `config/prompt/channel_manager.yaml` → `daily_publish_schedule`, dùng `chrono::Local::now()` so với phút/giờ đầu của cron, chặn bởi kill switch + `has_mode_a_in_flight` + `pipeline_guard` (dùng chung cho batch worker/quota worker), chọn project đầu tiên trong `list_projects()` (sắp theo `updated_at DESC`), chọn mode từ `project_strategy.default_production_mode`, gọi `source_provider.discover(&existing)` rồi `prod.produce(&project_id, &story, true, &mode)`. `last_run_day` chỉ nằm trong bộ nhớ; không có bản ghi run; lỗi discover bị bỏ qua im lặng.

Trạng thái DB 2026-12-30 (đối chiếu sau khi merge `663a671` vào `main` lúc 13:28): project `198fbd6d…` strategy mode `flow`; 4 episode `flow` `audio_ready` không có job chạy (`4cf20a30`, `d61b0c1f`, `aa207463`, `666382b2`); nhiều episode `gemini`/`flow` dừng ở `audio_ready`/`awaiting_final_review`/`final_approved`; server debug build 12:57 vẫn chạy scheduler cũ. Code sau merge chưa có phần nào của change này (`production_schedules`, `production_schedule_runs`, recovery worker, `/api/schedule/run`, `automation` đều chưa tồn tại).

Ba mode có pipeline riêng: `flow` (Mode A — Flow/muse2api, quota-aware), `code` (Mode B — HyperFrames), `gemini` (Mode C — Gemini API trực tiếp). Chúng dùng chung `pipeline_guard`, `production.resume/produce`, và `jobs` table.

## Goals / Non-Goals

**Goals:**

- Mỗi mode có lịch sản xuất riêng, bật/tắt độc lập, cấu hình được từ Settings và đọc được từ API.
- Scheduler thực sự tạo/resume tập khi đến lịch, không bị chặn bởi episode kẹt không hoạt động.
- Episode kẹt (non-terminal, không có job chạy, không chờ người duyệt) được tự phục hồi có kiểm soát và có backoff.
- Mọi quyết định của scheduler (chờ cổng gì, đã chạy gì, lỗi gì, episode nào) được lưu bền vững và hiển thị trên UI.
- Không tạo trùng tập khi restart hoặc tick lặp; không chạy 2 pipeline song song.
- Scheduled run đi tiếp tới publish (khi auto-publish bật) và lỗi publish không bị nuốt.

**Non-Goals:**

- Không thay đổi pipeline/agent/renderer của từng mode.
- Không thay đổi chu kỳ crawl/ingest story library, ranking, strategy.
- Không đổi `publish_hour_vn` hay logic lịch đăng YouTube (YouTube vẫn tự public theo `publishAt`).
- Không hợp nhất quota Mode A với Mode B/C; không chạy song song nhiều account Flow.
- Không sửa dữ liệu tập cũ bằng migration; recovery loop sẽ tự xử lý.

## Decisions

### 1. Cấu hình lịch theo mode trong `channel_manager.yaml`

Thêm khóa:

```yaml
production_schedules:
  flow:   { enabled: true,  cron_local: "0 9 * * *" }
  code:   { enabled: false, cron_local: "0 9 * * *" }
  gemini: { enabled: false, cron_local: "0 9 * * *" }
```

- `daily_publish_schedule` giữ nguyên vai trò cũ: bật/tắt auto-publish, `publish_hour_vn`, `timezone`.
- Tương thích ngược: nếu `production_schedules` vắng mặt, coi `flow = { enabled: daily_publish_schedule.enabled, cron_local: daily_publish_schedule.production_cron_local }`, `code`/`gemini` tắt. Khi Settings lưu lần đầu, ghi đầy đủ cả ba mode.
- Cron chỉ hỗ trợ dạng lịch hằng ngày `M H * * *` (5 trường, phút/giờ 0–59/0–23). Giá trị khác bị từ chối ở API settings và scheduler ghi gate `invalid_cron` thay vì đoán. Mutex/validate ở một hàm dùng chung API + scheduler.
- Timezone lấy từ `daily_publish_schedule.timezone` (mặc định `Asia/Ho_Chi_Minh`); không dùng giờ máy trực tiếp nữa. Workspace chưa có crate timezone (`chrono-tz` không có trong `Cargo.toml`) — thêm `chrono-tz` hoặc hỗ trợ tối thiểu các timezone đã cấu hình (`Asia/Ho_Chi_Minh` = UTC+7 cố định, không DST).
- `PUT /api/settings` hiện serialize lại toàn bộ YAML bằng `serde_yaml` nên thứ tự khóa/quote có thể đổi (xem diff `channel_manager.yaml` sau một lần lưu). "Giữ nguyên các khóa khác" nghĩa là giữ nguyên khóa/giá trị ngữ nghĩa, không bắt buộc giống từng byte.

**Alternative:** thêm 3 khóa rời `mode_a_cron`/`mode_b_cron`/`mode_c_cron`. Không chọn vì khó mở rộng, không có chỗ đặt enabled/validation cho từng mode.

### 2. Bảng `production_schedule_runs` là nguồn sự thật của scheduler

Migration additive:

```
production_schedule_runs(
  id TEXT PRIMARY KEY,
  project_id TEXT NOT NULL,
  mode TEXT NOT NULL,                 -- flow | code | gemini
  local_date TEXT NOT NULL,           -- YYYY-MM-DD theo timezone cấu hình
  trigger TEXT NOT NULL,              -- cron | manual
  status TEXT NOT NULL,               -- waiting | running | succeeded | failed | cancelled
  gate_code TEXT NOT NULL DEFAULT '', -- cổng/lý do đang chờ
  gate_detail TEXT NOT NULL DEFAULT '',
  gate_retry_at TEXT,                 -- NULL nếu chờ sự kiện, có giờ nếu backoff
  episode_id TEXT,
  action TEXT NOT NULL DEFAULT '',    -- create_episode | resume_episode
  attempts INTEGER NOT NULL DEFAULT 0,
  error TEXT NOT NULL DEFAULT '',
  started_at TEXT, finished_at TEXT,
  created_at TEXT NOT NULL, updated_at TEXT NOT NULL
)
UNIQUE(project_id, mode, local_date, trigger)  -- cron: tối đa 1 row/ngày/mode/project
```

- Cron tick tạo row `waiting` cho (project, mode, hôm nay, `cron`) nếu đến giờ và chưa có; nếu đã có row `succeeded`/`running` thì thôi; nếu `waiting`/`failed` thì cập nhật gate/attempts.
- Restart server đọc lại row hôm nay thay cho `last_run_day` in-memory ⇒ không chạy trùng và UI có dữ liệu ngay.
- `succeeded` nghĩa là pipeline đã được khởi chạy/resume thành công tới khi job nền nhận bàn giao (hoặc tới trạng thái terminal `awaiting_final_review`/`published`); UI đọc tiến độ thực từ episode/jobs. Nếu pipeline trả lỗi đồng bộ hoặc job nền của run kết thúc `failed`, row ghi `failed` + `error` và được phép thử lại (giới hạn cấu hình `max_attempts_per_day`, mặc định 3).
- Project mục tiêu resolve bằng `AppState::default_project_id()` → `preferred_project_id()` (ưu tiên project có tên chứa "Victor Kane", else project đầu theo `updated_at DESC`; DB trống thì tạo `Night Shift`) và ghi vào row. Scheduler hiện tại (`server.rs:366`) và `auto_produce_episode` đang dùng `list_projects().first()` — thay bằng `default_project_id()` để hai đường thống nhất; scheduler không lặng lẽ bỏ qua khi thiếu project.

### 3. Định nghĩa lại in-flight và cổng theo mode

Một episode được coi là **active in-flight** của mode `m` khi:

- `production_mode = m` (giá trị rỗng coi là `flow` như `mode_a_in_flight` hiện tại; Mode C ghi `gemini`, Mode B ghi `code`), status không terminal (`published`, `failed`, `blocked`, `completed`, `scheduled`, `awaiting_final_review`, `final_approved`, `discovered`), **và** ít nhất một điều kiện:
  - có job `running`/`queued` thuộc episode; hoặc
  - pipeline đang giữ `pipeline_guard` cho episode đó; hoặc
  - `blocked_reason` là `flow_quota_wait:*` (chờ quota, worker sẽ resume).

Episode non-terminal **không** active:
- `blocked_reason` là `manual_hold` / `manual_media_required` / `missing_scene_spec` (`MODE_B_SPEC_BLOCKED_REASON` của Mode B — thiếu scene spec, resume lại chỉ lỗi tiếp) → chờ người, không chặn, không resume tự động.
- status bắt đầu bằng `awaiting_*` (`awaiting_script_review`, `awaiting_asset_review`, `awaiting_final_review`) → chờ người duyệt, không chặn, không resume.
- còn lại (ví dụ `audio_ready`, `assets_ready`, `storyboarded`, `selected`) và không có job/guard → **stalled**: KHÔNG chặn việc tạo tập mới của mode, và được recovery loop xử lý (Quyết định 4).

Cổng của một run kiểm theo thứ tự, ghi `gate_code`/`gate_detail` của cổng đầu tiên chưa qua:

1. `kill_switch` — `get_kill_switch().active = true`.
2. `invalid_cron` — cron cấu hình không hợp lệ.
3. `pipeline_busy` — `pipeline_guard` đang bị giữ (mode khác hoặc worker khác đang chạy). Đây là chờ ngắn, retry tick sau.
4. `mode_in_flight` — có episode active in-flight của cùng mode (kèm id episode và trạng thái).
5. `discovering` → discover nguồn truyện; lỗi ghi `discover_failed` + error, `gate_retry_at = now + backoff`.
6. `starting` → tạo episode (hoặc resume episode stalled, Quyết định 4) rồi `spawn_pipeline_resume(..., approve_all=true)`.

Mode `flow` đang in-flight **chỉ** chặn run `flow`; không chặn `code`/`gemini`. Resource contention giữa các mode vẫn do `pipeline_guard` (một pipeline tại một thời điểm) bảo đảm, nên hai mode đến cùng giờ sẽ nối tiếp nhau thay vì chạy song song.

### 4. Recovery loop cho episode stalled

Thêm vòng lặp nền riêng (`NIGHTMARE_RECOVERY_WORKER_ENABLED` mặc định bật, tick mặc định 300 giây, cấu hình qua env; chạy qua `pipeline_guard.try_lock`):

- Tìm các episode non-terminal, không active in-flight, không chờ người (`manual_*`, `awaiting_*`), không phải `flow_quota_wait:*` (quota worker lo), không bị cooldown. Khi `resume` trả lỗi `PipelineError::Blocked` (ví dụ `missing_scene_spec` xuất hiện sau khi chạy), ghi activity và cooldown như lỗi thường, nhưng không đánh thức vòng lặp mỗi tick.
- Mỗi tick xử lý tối đa 1 episode (cũ nhất theo `updated_at`), gọi `production.resume(ep_id, approve_all=true)`.
- Ghi activity `recovery_worker` rõ đã resume episode nào hoặc lỗi gì; lỗi đặt cooldown tăng dần (mặc định 15 phút, gấp đôi tới tối đa 4 giờ) theo episode, lưu ở bộ nhớ như quota worker hiện có (giới hạn chấp nhận được, ghi rõ trong runbook).
- Khi scheduler đến lịch mà mode có stalled episode, scheduler vẫn ưu tiên để recovery loop resume các tập đó trước (hoặc gọi resume cùng logic/guard); scheduler MUST ghi `action=resume_episode` nếu nó tự resume stalled episode thay vì tạo mới. (Một hàm `next_scheduled_action` dùng chung cho scheduler/recovery để tránh hai nơi quyết định lệch nhau.)

Điều này xử lý trực tiếp 4 episode `flow` `audio_ready` đang kẹt mà không cần sửa DB tay, và ngăn tái diễn kiểu "một tập dở làm chết scheduler mãi mãi".

### 5. Lỗi không còn bị nuốt; bàn giao auto-publish

- Thay `if let Ok(story) = src.discover(...)` bằng khớp `Result`: lỗi ghi `gate_code=discover_failed`, `error` (đã scrub secret), activity cho project, tracing warn/error; backoff trong ngày (mặc định 10 phút, tối đa 3 lần thử/ngày, cấu hình được).
- `prod.produce(..., approve_all=true)` là đường duy nhất của run; nó gọi `start` + `resume` tới `final_approved` rồi tạo review final approved + `run_job("publish")` nếu `should_auto_publish` (có `NIGHTMARE_YOUTUBE_REFRESH_TOKEN`, env `NIGHTMARE_YOUTUBE_AUTO_PUBLISH` nếu set, else `daily_publish_schedule.enabled`, chưa có `youtube_publication.json`). Lỗi package/publish đã propagate qua `?` từ `resume`, nhưng `spawn_pipeline_resume` (`routes_core.rs:926`) hiện bỏ kết quả (chỉ ghi activity). Wrapper của run — cả cron lẫn run-now — MUST giữ handle/result của pipeline và cập nhật row `succeeded`/`failed` + `error` (đã scrub secret) khi pipeline kết thúc, thay vì để `final_approved` im lặng không lên lịch.
- Với Mode C spawn pipeline hiện có (nút bấm tay), giữ nguyên hành vi; scheduled run dùng `produce`/resume cùng path nên được hưởng auto-publish. Nếu `approve_all=true` mà pipeline dừng ở `awaiting_*`/`final_approved` không publish và không có lỗi, run vẫn `succeeded` nhưng UI hiển thị bước đang dừng và lý do (`missing package`, `auto-publish disabled`, `awaiting review`) để người vận hành biết.

### 6. API và UI quan sát

- `GET /api/settings`: thêm `production_schedules: {flow:{enabled,cron_local}, code:{...}, gemini:{...}}` + `publish_hour_vn`/`timezone` giữ nguyên. `PUT /api/settings` nhận cùng khóa, validate cron, ghi YAML giữ nguyên các khóa khác.
- `GET /api/schedule`: thêm khối `automation`:
  - `modes[]`: `mode`, `label` (Mode A/B/C), `enabled`, `cron_local`, `timezone`, `next_run_at` (tính từ cron + giờ hiện tại), `state` (`disabled|waiting|cooling_down|running|succeeded|failed`), `gate {code, detail, retry_at}`, `last_run` (tóm tắt row gần nhất: status, trigger, started/finished, episode_id/title, error), `active_run`, `current_episode {id, title, status, status_label, blocked_reason, progress {completed_jobs, total_steps, current_step, percent}, stage_timeline[]}`, `stalled_episodes[]` (id, title, status, updated_at). `stage_timeline` và `progress` chưa có sẵn trong API/code (chỉ có `jobs.progress`); tính mới ở server từ `episodes.status` + danh sách `jobs` của episode theo thứ tự bước của mode (`rewrite` → `storyboard` → `assets`/`image` → `audio` → `video` → `assemble` → `package`/`publish`), không cần bảng mới.
  - `recovery`: `{enabled, interval_seconds, last_scan_at, last_action, last_error}` giống watchdog.
- `POST /api/schedule/run` (body `{mode}`) → tạo run `trigger=manual`, đi qua cùng cổng/đường pipeline (không bypass kill switch/guard); trả về run/trạng thái cổng để UI thấy ngay. Từ chối mode không hợp lệ.
- UI `/schedule`: khối "Tự động sản xuất" phía trên 3 cột lịch đăng hiện có, mỗi mode một card: trạng thái lịch, giờ chạy kế tiếp, lần chạy gần nhất, cổng đang chờ/lý do, episode đang chạy kèm timeline các bước (đọc từ `stage_timeline`), danh sách tập kẹt, nút "Chạy ngay". Poll 30s theo U-3; loading/empty/error theo U-4; trạng thái có icon + chữ không chỉ màu (A11Y-2); timeline dùng `<ol>` (A11Y-5). Web hiện không có route chi tiết episode (`Route` chỉ có `/mode-a`, `/review`, …), nên link "xem episode" trỏ tới `/mode-a` hoặc `/review` (trang đang liệt kê episode), không thêm route mới.
- UI `/settings`: khối "Lịch sản xuất theo Mode" với 3 dòng (Mode A/B/C): checkbox bật, input cron, hiển thị timezone và giờ chạy kế tiếp; lưu qua PUT settings; lỗi validate hiện tại chỗ.

## Risks / Trade-offs

- [Recovery loop tự resume 4 tập cũ có thể gọi Flow/quota ngoài ý muốn] → tôn trọng kill switch, `pipeline_guard`, quota worker, cooldown tăng dần; chỉ resume 1 tập/tick; runbook ghi rõ cách tắt bằng env.
- [Một pipeline tại một thời điểm làm các mode đến cùng giờ phải chờ nhau] → đúng thiết kế tài nguyên (GPU 4GB, một Flow account); UI hiển thị gate `pipeline_busy` thay vì im lặng skip.
- [Row run theo ngày local + timezone đổi giữa chừng] → dùng timezone cấu hình tại thời điểm tạo row, ghi `local_date`; đổi timezone không tạo trùng quá 1 row/mode/ngày theo ngày đã ghi.
- [`UNIQUE(project_id, mode, local_date, trigger)` với trigger=manual cho phép nhiều run tay] → chấp nhận; manual run cũng qua guard/in-flight gate nên không tạo song song; UI giới hạn nút khi đang running.
- [Backoff/cooldown in-memory mất khi restart] → chấp nhận như quota worker hiện tại; row run bền vững vẫn đủ để UI/audit, ghi vào runbook.
- [Cron chỉ hỗ trợ `M H * * *`] → đủ cho nhu cầu 1 tập/ngày/mode; giá trị phức tạp bị từ chối rõ ràng thay vì hiểu sai.

## Migration Plan

1. Thêm bảng `production_schedule_runs` (additive, không đụng bảng cũ).
2. Thêm `production_schedules` vào YAML mặc định tương thích ngược; không cần migration dữ liệu.
3. Deploy server: scheduler mới chạy; recovery loop sẽ dần resume các episode kẹt (quan sát qua UI/activity).
4. Rollback: tắt `NIGHTMARE_RECOVERY_WORKER_ENABLED=0`, tắt từng mode trong `production_schedules`; bảng mới để lại vô hại.
