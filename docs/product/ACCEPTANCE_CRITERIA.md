# Nightmare Studio — Acceptance Criteria

**Status:** Draft for Product Owner review · 2026-12-13
**Quy tắc:** mỗi tiêu chí phải **kiểm chứng được** bằng command hoặc quan sát UI. Không tiêu chí nào chỉ nói "hoạt động tốt".

---

## A. Pipeline tự trị

| ID | Tiêu chí | Cách kiểm chứng |
|---|---|---|
| AC-A-01 | Bấm "Tạo tập mới" trên UI → episode được tạo và chạy, **không hiện modal nào chặn** | Click → quan sát UI không dừng ở modal |
| AC-A-02 | Episode đi từ `discovered` đến `published` không cần input con người | Theo dõi `episodes.status` trong DB trong suốt run |
| AC-A-03 | Không có transition bắt buộc qua bất kỳ `awaiting_*` state nào | `pytest` cho `app/domain.py` khẳng định không tồn tại `AWAITING_*` trong `_TRANSITIONS` bắt buộc |
| AC-A-04 | Kill switch: tắt → job mới không được enqueue | Tắt → `POST /api/episodes/{id}/jobs/rewrite` → 409/422 |
| AC-A-05 | Crash giữa chừng rồi restart → tiếp tục từ checkpoint, không render lại clip đã có | Kill process giữa `video` → restart → đếm file clip trước/sau |
| AC-A-06 | Mọi quyết định của Agent có `rationale` không rỗng | `SELECT count(*) FROM agent_decisions WHERE rationale=''` → 0 |

## B. Starting frame (sau D-57 — agent nộp qua MCP)

| ID | Tiêu chí | Cách kiểm chứng |
|---|---|---|
| AC-B-01 | Sau khi agent nộp hết ảnh, mỗi scene có đúng 1 dòng trong `starting_frames` | `SELECT scene_number, count(*) FROM starting_frames GROUP BY 1` → mọi count = 1, số dòng = số scene |
| AC-B-02 | Ảnh được **agent** nộp qua MCP `upsert_starting_frame`, studio **không** tự sinh ảnh | Trace: không có đường nào trong `app/` gọi provider sinh ảnh; mọi row `starting_frames` có `submitted_by='agent'` |
| AC-B-03 | `_run_video` đọc `starting_frames.path`, **không** đọc `scene.asset_path` | Grep `app/jobs.py` — không còn `scene.get("asset_path")` trong `_run_video` |
| AC-B-04 | Không có `approved` gate nào chặn job video | Chạy `video` với mọi frame status = `generated` → job chạy |
| AC-B-05 | Regenerate 1 frame giữ lịch sử | `regeneration_count` tăng, `metadata_json` chứa path cũ |
| AC-B-06 | Studio **từ chối** ảnh sai kích thước / sai scene / trùng hash, trả lý do rõ ràng cho agent | Nộp ảnh 512×512 cho scene không tồn tại → MCP trả lỗi có lý do; nộp lại ảnh đúng → OK |
| AC-B-07 | `provider`/`model` của ảnh agent nộp = `antigravity` / `nano-banana-3` | `SELECT DISTINCT provider, model FROM starting_frames` |
| AC-B-08 | **Không** có lệnh nào trong repo gọi `agy -p` / Antigravity CLI | Grep toàn repo cho `agy -p`, `antigravity` (trừ docs) → 0 hit trong code |
| AC-B-09 | Cùng một nguồn ảnh cho **cả hai mode** | Mode A và Mode B đều dùng `starting_frames` có `submitted_by='agent'`; không có provider ảnh riêng cho Mode B |

## C. Mode A

| ID | Tiêu chí | Cách kiểm chứng |
|---|---|---|
| AC-C-01 | Mode lưu cố định trên episode | `episodes.production_mode` không đổi sau khi set (chặn bằng trigger/constraint) |
| AC-C-02 | Hết credit → tập ở `blocked`, `blocked_reason='no_flow_credits'`, có log + cảnh báo UI | Giả lập `_is_quota_error` → quan sát status + log |
| AC-C-03 | Tập bị blocked **không** tự đổi mode, **không** tự restart | Sau khi blocked, `production_mode` giữ nguyên, không có job mới |
| AC-C-04 | `NIGHTMARE_VIDEO_CONCURRENCY` default = 1 | `grep` trong `app/jobs.py` → default `"1"` |
| AC-C-05 | Clip ≤ 10s | `ffprobe` mọi clip → duration ≤ 10.0 |

## D. Mode B

| ID | Tiêu chí | Cách kiểm chứng |
|---|---|---|
| AC-D-01 | Chạy Mode B **không** gọi provider AI-video nào | Trace log: zero HTTP call tới Flow/Veo |
| AC-D-02 | Render tạo mp4 hợp lệ từ `spec.json` | `ffprobe` file output → codec + duration hợp lệ |
| AC-D-03 | Clip có **≥2 lớp chuyển động** + camera move | Kiểm tra spec: ≥2 layer có `motion` khác 0 **và** `camera.type` khác `none` |
| AC-D-04 | Output có dấu hiệu comic (panel border / ink linework / cel shading) | Kiểm tra template render có panel border layer + cel-shading params |
| AC-D-05 | **Không** phải slideshow/zoom | AC-D-03 + kiểm tra không có template nào chỉ có 1 layer + zoom |
| AC-D-06 | Mode B không dùng Flow credit | Chạy Mode B với flowkit tắt → vẫn ra video |
| AC-D-07 | **Template do agent tạo**, nằm trong `templates/mode_b/`; **studio giữ hợp đồng** (tên lớp + quy tắc compose + định nghĩa lỗi) | `templates/mode_b/` có template; `templates/mode_b/CONTRACT.md` mô tả 3 phần; template thiếu lớp bắt buộc → render fail |
| AC-D-08 | Style tokens đọc từ cùng nguồn với Mode A | `import` cùng module art-direction trong cả 2 mode |
| AC-D-09 | Mode B dùng **cùng nguồn ảnh** với Mode A: agent sinh & nộp MCP, studio chỉ lưu | `starting_frames.provider='antigravity'`, `model='nano-banana-3'`, `submitted_by='agent'` |
| AC-D-10 | Mode B **không** dùng cách làm ảnh procedural của claude-animation-skills | Grep repo: không có procedural character/texture generator cho Mode B |
| AC-D-11 | Mode B có budget model riêng, không tính bằng credit/giây | Monitor hiển thị 2 dòng ngân sách riêng biệt (credit Flow / quota ảnh) |

## D2. Ngân sách & QC

| ID | Tiêu chí | Cách kiểm chứng |
|---|---|---|
| AC-D2-01 | Tập có target **~15 phút** | `ffprobe` master → duration ≈ 900 s (±10%) |
| AC-D2-02 | Chi phí Mode A tính đúng **1 credit/giây** | Bảng chi phí tập = `duration_s × 1` (chưa tính ảnh) |
| AC-D2-03 | Tổng giây re-render **được đếm và ghi log** (30% là baseline, **không** phải ngưỡng chặn) | `SELECT sum(rerender_seconds)` tồn tại + log; vượt 0.30 × duration **vẫn tiếp tục chạy** |
| AC-D2-04 | Vượt 30% → **ghi log + tiếp tục** (KHÔNG `blocked`). `blocked` chỉ khi **hết credit Flow** | Giả lập QC trượt nặng → tập vẫn chạy tiếp + log có tổng giây và danh sách scene trượt |
| AC-D2-05 | QC trả về **danh sách scene trượt**, không chỉ điểm tổng | Kiểm tra output quality gate có mảng scene kèm điểm |
| AC-D2-06 | Re-render chỉ **các scene trượt**, không render lại cả tập | Đếm clip bị render lại == số scene trượt |
| AC-D2-07 | Ngưỡng QC đọc từ config, không hardcode | Grep: `8.0` không xuất hiện trong code logic quality gate |
| AC-D2-08 | Video dưới ngưỡng không publish mà không log lý do | `agent_decisions` có rationale giải thích |

## E. Domain & canon

| ID | Tiêu chí | Cách kiểm chứng |
|---|---|---|
| AC-E-01 | Mỗi Project có đúng 1 protagonist | `SELECT count(*) FROM characters WHERE project_id=? AND is_protagonist=1` → 1 |
| AC-E-02 | Tạo protagonist thứ 2 → bị từ chối | Constraint → IntegrityError |
| AC-E-03 | Sau khi tập `published`, canon được ghi | `canon_entries` có `visibility='canon'` và `effective_from_episode` = tập đó |
| AC-E-04 | Canon có đủ 4 loại: timeline, character_knowledge, relationship, unresolved_mystery | `SELECT DISTINCT kind` → đủ 4 |
| AC-E-05 | Prompt tạo script tập sau **chứa** canon context | Kiểm tra message LLM có chứa nội dung canon |
| AC-E-06 | Dữ liệu cũ không mất | So sánh row count `episodes`/`projects` trước–sau migration |

## F. Audio

| ID | Tiêu chí | Cách kiểm chứng |
|---|---|---|
| AC-F-01 | Preset `mrkane` giữ nguyên | `num_step=32`, `guidance_scale=2.0`, `language=en`, `speed=0.88` trong `.env` + code |
| AC-F-02 | Audio lỗi → job fail, **không** tạo master im lặng | Giả lập TTS fail → job `failed`, không có file master |
| AC-F-03 | `atempo` nằm trong [1.0, 1.35] | Grep/`assert` trong script sync |
| AC-F-04 | Master có cả narration + music + SFX | File `stems/` có ≥3 loại |
| AC-F-05 | Loudness chuẩn | `ffmpeg -af ebur128` → mean ≈ −21.8 dB, peak ≤ −3.0 dB |
| AC-F-06 | Character khác protagonist dùng voice khác | Scene có `character_id` → voice id khác protagonist |

## G. Output & publish

| ID | Tiêu chí | Cách kiểm chứng |
|---|---|---|
| AC-G-01 | **Đúng 2 format** render (16:9 + 9:16) | `ffprobe` tỉ lệ: 16/9 và 9/16; không có file format thứ 3 |
| AC-G-02 | Quyết định bật/tắt format được ghi lại | `agent_decisions` type=`format_toggle` + rationale |
| AC-G-03 | **9:16 là hậu kỳ cắt từ clip 16:9** — không gọi provider video lần 2 — **và có narration riêng do agent viết** | Trace bước render 9:16: zero call provider video; episode có 2 bản lời riêng biệt |
| AC-G-04 | **16:9 không bao giờ bị tắt** | Không tồn tại `format_toggle` tắt 16:9 |
| AC-G-05 | Upload thật lên YouTube, `youtube_video_id` được ghi | Kiểm tra video trên channel + DB |
| AC-G-06 | Metadata đầy đủ trên YouTube (title, desc, tags, thumbnail, playlist, privacy) | Kiểm tra trang watch của video |
| AC-G-07 | File `.srt` tồn tại và khớp timing narration | So sánh timestamp SRT với `audios` |

## H. Analytics loop

| ID | Tiêu chí | Cách kiểm chứng |
|---|---|---|
| AC-H-01 | `video_metrics` có dữ liệu thật sau publish + 7 ngày | Row count > 0, `fetched_at` hợp lệ |
| AC-H-02 | `competitor_channels` + `competitor_metrics` có dữ liệu, nguồn `firecrawl` | Row count > 0, `source='firecrawl'` |
| AC-H-03 | `evidence_strength='weak'` **không** kích hoạt hành động | Giả lập 1 video → `applied=0` |
| AC-H-04 | ≥3 video mới cho phép đổi chiến lược nhỏ | 3 video cùng mẫu → `applied=1`, `evidence_strength='moderate'` |
| AC-H-05 | Agent **không** ghi được vào `lore`/`art_direction` | Thử ghi qua agent action → bị chặn ở tầng repository |
| AC-H-06 | Feedback của user được Agent xử lý và ghi log | Gửi feedback → `agent_decisions` mới liên quan |
| AC-H-07 | Dữ liệu đối thủ từ Firecrawl **không** được coi là `strong` evidence | Quyết định dựa trên nguồn firecrawl → `evidence_strength ≤ 'moderate'` |

## I. UI

| ID | Tiêu chí | Cách kiểm chứng |
|---|---|---|
| AC-I-01 | `app/static/` không còn tồn tại; FastAPI không serve UI | `ls app/static` → không có; `/` → 404 hoặc redirect |
| AC-I-02 | `dashboard/pool-monitor.html` bị xoá hoặc nối API thật | Không còn fetch `/api/pool-status` |
| AC-I-03 | Màn Monitor hiển thị stage hiện tại và cập nhật realtime | Quan sát không cần reload |
| AC-I-04 | Màn Review hiển thị decision log + rationale + evidence | Click 1 decision → thấy rationale |
| AC-I-05 | Màn Channel Bible CRUD được character/environment/prop | Thêm/xoá → DB đổi |
| AC-I-06 | UI hiện rõ khi Agent tự quyết định | Mỗi quyết định có nhãn actor + lý do |

## I2. Agent runtime & config

| ID | Tiêu chí | Cách kiểm chứng |
|---|---|---|
| AC-I2-01 | MCP là tool surface **duy nhất**; studio không bao giờ gọi agent (D-55) | Trace agent action → log `tool='mcp'`; grep `app/` cho lời gọi tới Antigravity → 0 hit |
| AC-I2-02 | MCP tool contract **không đổi chữ ký** theo lần iterate | Snapshot tool schema trước/sau một vòng thay đổi → giống nhau |
| AC-I2-03 | MCP server chạy **headless** — studio vẫn chạy khi agent offline | Tắt terminal → job vẫn chạy; publish theo lịch vẫn chạy |
| AC-I2-04 | **Mọi hằng số chiến lược nằm ở config**, không hardcode trong code | Grep `app/` cho các giá trị chiến lược (target duration, cadence, ngưỡng QC, format bật/tắt) → không có hằng số |
| AC-I2-05 | Lớp config trung gian tồn tại: `config/strategy.yaml` + bảng `project_strategy` | File tồn tại; `project_strategy` có row đọc lại được sau restart |
| AC-I2-06 | `.env` chỉ chứa hạ tầng (model id, port, key), **không** chứa chiến lược nội dung | Grep `.env` cho giá trị chiến lược → không có |
| AC-I2-07 | Agent sửa code → branch riêng + `pytest` xanh + `agent_decisions` ghi diff-hash | Sửa code → thấy branch, test xanh, log có diff hash |
| AC-I2-08 | Sửa code làm test đỏ → **không được áp dụng**, log `applied=0` | Cố tình làm test đỏ → quyết định bị ghi `applied=0` |
| AC-I2-09 | Agent đổi chiến lược chỉ cần sửa config, **không** sửa code | Đổi target duration → diff chỉ nằm ở config, `git diff --stat` không đụng `app/` |

## I3. Agent là bộ não sáng tạo (D-51…D-58)

| ID | Tiêu chí | Cách kiểm chứng |
|---|---|---|
| AC-I3-01 | **Không có LLM viết lời nào trong studio** | Grep `app/` cho `9router` / `rewrite` gọi LLM → không còn đường viết lời; lời chỉ vào qua `save_script` |
| AC-I3-02 | Studio **không có provider ảnh** | Grep `app/media.py` cho provider sinh ảnh còn được gọi trong pipeline → 0 hit ở stage `frames` |
| AC-I3-03 | `agy -p` **bị cấm** — studio không bao giờ shell out tới Antigravity CLI | Grep toàn repo (trừ `docs/`) cho `agy -p` → 0 hit |
| AC-I3-04 | Agent nộp script → studio không ghi đè, không tự sửa | Nộp script → `episodes.script` khớp byte-for-byte với nội dung nộp |
| AC-I3-05 | QC tách hai lớp: **vai trò QC** chấm sáng tạo (theo rubric đã duyệt ở `docs/product/agents/qc.md`), **studio** chấm cơ học. **QC quyết cuối** | `submit_qc_verdict` (QC) + `quality_reports` (studio) là hai nguồn khác nhau; rubric tồn tại trong `agents/qc.md`; studio không phủ quyết vì lý do sáng tạo |
| AC-I3-06 | Studio ghi `agent_tasks` khi cần agent xử lý; agent đọc được hàng đợi | Ghi task → `SELECT * FROM agent_tasks WHERE status='pending'` → agent thấy và `claim` được |
| AC-I3-07 | Studio **không** tự sinh ảnh thay khi agent chưa nộp | Thiếu ảnh 1 scene → scene `pending`, tập `blocked` với `blocked_reason`, **không** có row `starting_frames` sinh bởi studio |
| AC-I3-08 | Hết quota ảnh ⇒ tập **resume được**, không fail vĩnh viễn (D-60) | Đặt tập `blocked` (`image_quota_exceeded`) → quota hồi → `resume` chạy tiếp từ scene đầu tiên thiếu ảnh; **không** tạo row `starting_frames` mới |
| AC-I3-09 | Routine của agent chạy qua `/schedule` **local**, không dùng `/automation` cloud (D-59) | Cấu hình cron của Antigravity chỉ trỏ tới phiên local; grep cấu hình → không có automation cloud trỏ tới `127.0.0.1:8200` |

## I4. Vòng 7 — trí nhớ nhân vật, 6 vai trò, HyperFrames (D-80…D-95)

| ID | Tiêu chí | Cách kiểm chứng |
|---|---|---|
| **AC-I4-01** | **Digest nhân vật tồn tại** và ghi đủ **4 trường**: `event` / `cause` / `outcome` / `where` | Nộp entry thiếu 1 trong 4 trường ⇒ bị reject với lý do nêu đúng trường thiếu; nộp đủ 4 ⇒ thành công |
| **AC-I4-02** | **Không có "trí nhớ ma"** — mỗi digest entry truy được về ≥1 canon entry | `source_episode_ids` hoặc `source_scene_numbers` rỗng ⇒ reject (I-14) |
| **AC-I4-03** | **Digest 2 tầng**: `current` (đọc mặc định) + `superseded` (tra lại) | Ghi entry thay thế entry cũ → entry cũ `superseded`, entry mới `current`; `get_character_digest` mặc định **không** trả entry `superseded` |
| **AC-I4-04** | **Tra lại được đúng chỗ** | `get_digest_entry_history(episode_id, scene_numbers)` trả về entry `superseded` tương ứng |
| **AC-I4-05** | **Agent viết tập sau dựa trên digest, không đọc toàn bộ canon** | Prompt vai trò Narrator **không** chứa lệnh đọc toàn bộ `canon_entries`; có `get_character_digest` trong tool surface |
| **AC-I4-06** | **12 nhân vật có hồ sơ** per Project + đúng 1 phản diện chính | Tạo Project mới → `is_protagonist=1` đúng 1 dòng; `is_primary_antagonist=1` đúng 1 dòng; thêm dòng thứ 2 ⇒ UNIQUE constraint chặn (I-16) |
| **AC-I4-07** | **Có 6 file vai trò** | `docs/product/agents/` chứa `narrator.md`, `director.md`, `artist.md`, `qc.md`, `publisher.md` (+ vai trò Orchestrator ở `AGENT_RUNBOOK.md`) |
| **AC-I4-08** | **Chỉ Orchestrator đọc metrics / đổi chiến lược** | `update_strategy` và `get_metrics` từ vai trò khác ⇒ từ chối hoặc log từ chối; vai trò khác không ghi được `project_strategy` |
| **AC-I4-09** | **Chỉ QC quyết pass/fail** | `submit_qc_verdict` từ vai trò khác ⇒ bị từ chối |
| **AC-I4-10** | **QC trượt → về vai trò có lỗi**, không về Orchestrator | Verdict có `failing_scenes[].route_to` ∈ {`narrator`, `director`, `artist`}; không có giá trị `orchestrator` |
| **AC-I4-11** | **Không vai trò nào tự giao việc cho vai trò khác** | Không có tool MCP nào gọi/khởi tạo agent khác; vai trò chỉ `claim_task` / `submit_task` |
| **AC-I4-12** | **Template Mode B: thiếu lớp bắt buộc ⇒ fail rõ ràng** | Template thiếu `background` ⇒ lỗi nêu "background"; thiếu `character` ⇒ lỗi nêu "character"; thiếu `data-composition-id` ⇒ lỗi nêu rõ trường; thiếu `z-index` ⇒ lỗi nêu rõ lớp |
| **AC-I4-13** | **Template Mode B đủ 4 điều kiện ⇒ render thành công** | `hyperframes render` ra mp4 không lỗi; file mp4 tồn tại, > 0 byte |
| **AC-I4-14** | **Thứ tự vẽ do `z-index`, không phải `data-track-index`** | Template đảo thứ tự `data-track-index` nhưng giữ `z-index` ⇒ render giữ nguyên thứ tự lớp; đổi `z-index` ⇒ thứ tự đổi (D-94) |
| **AC-I4-15** | **HyperFrames CLI sẵn sàng** | `hyperframes doctor` → tất cả check bắt buộc ✓; `hyperframes --version` khớp version đã chốt (D-93) |

## J. Vận hành

| ID | Tiêu chí | Cách kiểm chứng |
|---|---|---|
| AC-J-01 | `pytest -q` xanh | Exit 0 |
| AC-J-02 | Coverage ≥ 80% | `coverage report` → total ≥ 80 |
| AC-J-03 | `npm run type-check` + `npm run lint` sạch trong `web/` | Exit 0 |
| AC-J-04 | `npm test` (vitest) xanh | Exit 0 |
| AC-J-05 | `.env`, `data/`, `*.db`, outputs không được commit | `git status` sạch về các path này |
| AC-J-06 | Không commit trực tiếp lên `main` | Branch + PR theo `GIT_WORKFLOW.md` |
| AC-J-07 | Không xoá file untracked của user | `git status` vẫn liệt kê các file đó (trừ file đã được PO cho phép xoá) |

## K. Định nghĩa "xong"

Một phiên bản được coi là **v1 hoàn chỉnh** khi:
1. AC-A-01…A-06 xanh (pipeline tự trị, kill switch, resume).
2. AC-B-01…B-09 xanh (starting frame do agent nộp qua MCP, không gate).
3. AC-C-01…C-05 xanh (Mode A vận hành, dừng khi hết credit).
4. AC-D-01…D-11 xanh (Mode B ra video comic chuyển động, ảnh từ agent, không cần credit Flow).
5. AC-D2-01…D2-08 xanh (tập ~15 phút, 1 credit/s, re-render ≤30%, QC tự động trả danh sách scene trượt).
6. AC-E-01…E-06 xanh (domain + canon).
7. AC-F, AC-G xanh (audio đủ 3 lớp, 2 format, publish thật).
8. AC-H-01…H-07 xanh (metrics + đối thủ qua Firecrawl + bằng chứng).
9. AC-I, AC-I2, AC-I3, AC-J xanh (UI, agent runtime/config, agent là bộ não sáng tạo, vận hành).
10. **Không có** mandatory approval gate nào trong đường đi chính.

---

## L. Điều kiện tiên quyết

### L1. Đã chốt — không còn là điều kiện

| OQ | Kết luận | Ảnh hưởng requirement nào |
|---|---|---|
| ~~OQ-01~~ | Nano Banana 3 của Antigravity — nguồn ảnh **Mode B** (agent nộp qua MCP). Mode A dùng provider ảnh của studio (D-62) | R-MODB-07, R-SF-07 → AC-B-07, AC-I3-02 |
| ~~OQ-02~~ | Firecrawl | R-ANL-02 → AC-H-02 |
| ~~OQ-03~~ | 15 phút / 1 credit-s / 30% re-render | R-BUD-01…06 → AC-D2-* |
| ~~OQ-04~~ | 16:9 + 9:16 | R-OUT-01 → AC-G-01 |
| ~~OQ-05~~ | Agent được sửa code, chiến lược ở config | R-AGT-03, R-AGT-05 → AC-I2-04…06 |
| ~~OQ-06~~ | **MCP là giao diện duy nhất** | R-AGT-02 → AC-I2-01 |
| ~~OQ-07~~ | **Không có LLM nào viết lời trong studio — agent tự viết** | R-PIPE-10 → AC-I3-01, AC-I3-04 |
| ~~OQ-08~~ | **Đã đóng theo hướng khác:** `agy -p` bị cấm (D-53); studio không gọi provider ảnh (D-52) | R-MODB-07, R-PIPE-12 → AC-B-08, AC-I3-02, AC-I3-03 |
| ~~OQ-15~~ | **Antigravity CÓ routine** — `/schedule` cron trong phiên **local** (chạm được MCP studio local); `/automation` cloud **không** chạm được studio local | R-AGT-08 → AC-I3-09 |
| ~~OQ-16~~ | **Không** provider ảnh dự phòng. Hết quota ⇒ `blocked` chờ quota hồi rồi **làm tiếp** (resume được) | R-SF-07 → AC-I3-07, AC-I3-08 |
| ~~OQ-17~~ | Agent nộp ảnh bằng **bytes** | R-SF-06 → AC-B-06 |
| ~~OQ-24~~ | **Đóng (vòng 7):** nhân vật = 1 protagonist + 1 phản diện chính + 10 nhân vật phụ (12, có hồ sơ & quan hệ). **Số nền để ngỏ** — đo sau tập đầu, không chặn | R-CHR-01, R-SF-11 → AC-I4-06 |
| ~~OQ-25~~ | **Đóng (vòng 7):** bắt buộc = `background` + `character` + (`data-start`/`data-duration`/`z-index` mỗi lớp) + (`data-composition-id`/`data-width`/`data-height`); tuỳ chọn = `foreground`/`camera`/`transition`/`motion`/`fx`/`audio`/`variables` | R-MODB-12 → AC-I4-12…14 |
| **HyperFrames CLI** | **Đóng (vòng 7):** đã cài v0.10.41, `doctor` pass, render mp4 thật thành công. Contract thật đã đọc từ `dist/docs/` | R-MODB-13 → AC-I4-15 |

### L2. Vẫn còn (chặn implement)

| Điều kiện | Ảnh hưởng requirement nào |
|---|---|
| ~~OQ-09~~ — **đã đóng**: Mode B dùng bộ nhân vật + bộ nền tái dùng theo Project (D-68, D-79) | R-MODB-07, R-BUD-05 |
| ~~OQ-18~~ — nguồn ảnh: **đã đóng** — tách theo mode (D-62/D-63): Mode A ảnh qua Flow, Mode B ảnh từ agent | R-SF-07, R-MODB-07 → AC-B-09, AC-D-09 |
| ~~OQ-10~~ — **đã đóng**: agent quyết cuối, theo rubric đã duyệt; studio chấm cơ học là dữ liệu đầu vào | R-BUD-03 → AC-D2-05, AC-D2-06 |
| ~~OQ-11~~ — **đã đóng**: agent đánh dấu, studio đếm; vượt 30% → log + tiếp tục | R-BUD-02 → AC-D2-03, AC-D2-04 |
| ~~OQ-12~~ — **đã đóng**: có lớp config `config/strategy.yaml` + bảng `project_strategy` (D-71) | R-AGT-05 → AC-I2-05, AC-I2-06 |
| ~~OQ-13~~ — **đã đóng**: có narration riêng do agent viết | R-OUT-02 → AC-G-03 |
| ~~OQ-14~~ — **đã đóng**: agent tự tạo template trong `templates/mode_b/`; studio giữ hợp đồng | R-MODB-02, R-MODB-07 |
| **YouTube OAuth client** (PO cấp credential — D-78) | R-OUT-04, R-ANL-02b → AC-G-05, AC-H-03 |
| ~~**Rubric QC**~~ (agent đề xuất → **PO đã duyệt 2026-12-14** — D-75) | ~~R-QC-01 → AC-I3-05, AC-I4-01~~ — **đã đóng** |

> **Điều kiện chặn implement còn lại chỉ 1, và không chặn việc bắt đầu code:**
> 1. **YouTube credential** — do PO cấp. Code đọc metrics + OAuth **đang dựng** (vòng 8), chỗ đọc env đã có sẵn ở `app/providers.py:75-76`. Chặn AC-G-05/06 và tiêu chí chọn template Mode B.
>
> **Rubric QC: ĐÃ ĐƯỢC PO DUYỆT** (2026-12-14) — bản chuẩn ở `docs/product/agents/qc.md` §4, bản máy đọc ở `app/qc_rubric.py`. Không còn chặn AC-I3-05.
>
> Ngoài cái đó: `agent_tasks`, `characters`, `canon_entries`, `character_digest_entries`, `quality_reports`, `project_strategy` **đều chưa tồn tại trong DB** — đó là **việc code** (đang dựng), không phải điều kiện chặn do PO.
