# Nightmare Studio — Product Requirements

**Status:** Draft for Product Owner review · 2026-12-13
**Baseline:** `docs/product/PRODUCT_DECISIONS.md`
**Traceability:** mọi requirement trỏ về D-xx (quyết định) hoặc R-xx (mâu thuẫn đã reconcile).

Ký hiệu ưu tiên: **Must** = bắt buộc cho v1 · **Should** = nên có trong v1 · **Later** = để sau.

---

## 1. Control plane

| ID | Yêu cầu | Prio | Ưu tiên | Accept |
|---|---|---|---|---|
| **R-CONTROL-01** | UI có một nút "Tạo tập mới" làm trigger duy nhất cho vòng sản xuất mới. Không yêu cầu user nhập URL hay nội dung. | Must | D-26 | Bấm nút → episode được tạo, chạy tự động, không hiện modal nào chặn |
| **R-CONTROL-02** | Agent tự chọn chủ đề từ: metrics kênh đã đăng + phân tích kênh đối thủ cùng chủ đề. Ghi lại nguồn bằng chứng. | Must | D-27, D-35, D-51 | Log `agent_decisions` chứa: chủ đề đề xuất, số liệu nội bộ, số liệu đối thủ, lý do chọn |
| **R-CONTROL-03** | Agent tự sinh thumbnail, title, description cho mỗi tập. | Must | D-28, D-51 | Episode có `thumbnail_path`, `title`, `description` điền tự động, không cần user nhập |
| **R-CONTROL-04** | Agent có runbook riêng, viết cho agent đọc (không viết cho người). | Must | D-29 | `docs/product/AGENT_RUNBOOK.md` + `docs/product/AGENT_STUDIO_CONTRACT.md` tồn tại, có: trạng thái hệ thống, quy trình, quy tắc, cách xử lý lỗi, cách học từ metrics, **danh sách MCP tool** |
| **R-CONTROL-05** | Kill switch toàn cục: dừng mọi pipeline, hủy job đang chạy, không publish. | Must | D-23 | Tắt → job mới không được enqueue; job đang chạy dừng ở checkpoint gần nhất |
| **R-CONTROL-06** | Cơ chế góp ý: user nhập text vào UI → Agent đọc, phân tích, tự quyết định mức độ ưu tiên và có ghi vào decision log. | Must | D-23, I-03 | Feedback được lưu, Agent sinh quyết định hành động tương ứng, hiển thị trong log |
| **R-CONTROL-07** | **UI hiển thị trạng thái agent**: đang chờ agent làm gì, hàng đợi `agent_tasks`, lần agent cuối hoạt động. | Must | I-14, I-19, D-59 | Monitor có khối "Agent" — số task đang chờ, task mới nhất, thời điểm agent hoạt động lần cuối |

## 2. Pipeline tự trị

> **Mô hình vòng 3 (D-51…D-58):** Antigravity agent là chủ thể. Agent viết lời, chia storyboard, sinh ảnh, sinh thumbnail/title/desc, phán đoán chất lượng. Studio thực thi: render video, TTS, mix, assemble, QC cơ học, publish, thu thập metrics. Giao tiếp **chỉ** qua MCP. Chi tiết: [`AGENT_STUDIO_CONTRACT.md`](AGENT_STUDIO_CONTRACT.md).

| ID | Yêu cầu | Prio | Ưu tiên | Accept |
|---|---|---|---|---|
| **R-PIPE-01** | Một lệnh tạo Episode chạy trọn pipeline: research → script → storyboard → starting frames → video → audio → music/SFX → assemble → thumbnail/title/desc → quality gate → lên lịch → publish. | Must | D-03, D-26 | Episode đi từ `discovered` đến `published` không cần input con người |
| **R-PIPE-02** | Không còn mandatory approval gate. Mọi `awaiting_*` state tự tiến. | Must | D-24, R-08 | `app/domain.py` không có transition bắt buộc qua `AWAITING_*`; `--approve-all` trở thành mặc định |
| **R-PIPE-03** | Mọi quyết định của Agent được ghi log có actor, lý do, và bằng chứng tham chiếu. | Must | D-24, D-23 | Bảng `agent_decisions`; UI hiển thị được "Agent đã làm gì và vì sao" |
| **R-PIPE-04** | Pipeline phải **resume được** sau crash/restart, không mất việc đã làm. | Must | D-03 | Restart → episode tiếp tục từ stage dở, không render lại clip đã có |
| **R-PIPE-05** | Mỗi stage có checkpoint + retry với backoff; lỗi không làm mất trạng thái đã đạt. | Must | R-03 | `failed` → retry được, `episodes.status` không tụt về trạng thái trước |
| **R-PIPE-06** | Chạy nền được (daemon/scheduler), không phụ thuộc terminal còn mở. | Must | D-36 | Lịch đăng được thực thi bởi service nền; kill/restart không mất lịch |
| **R-PIPE-07** | Có scheduler chạy theo lịch nội dung do Agent lập (D-36), tự khởi động pipeline khi đến lịch. | Must | D-36 | Lịch tồn tại trong DB, không mất khi restart |
| **R-PIPE-08** | **Target thời lượng tập: ~15 phút** (900 s). Giá trị nằm ở config, Agent điều chỉnh được. | Must | D-43 | Master render ra ≈ 15 phút (±10%) |
| **R-PIPE-09** | Số scene **không fixed** (D-12) — agent tự quyết định số scene từ thời lượng target ÷ scene length (~3–5s). | Must | D-12, D-43 | Tập 15 phút → ~180–300 scene, không có hằng số 48 hay 155 trong code |
| **R-PIPE-10** | **Studio KHÔNG chứa provider LLM viết lời.** Stage `rewrite`/`storyboard` cũ (gọi 9Router) bị bỏ; thay bằng MCP tool `save_script` / `save_storyboard` do agent gọi. | Must | D-52, I-15 | Grep `app/` → không còn call LLM trong pipeline; `app/jobs.py` không có stage rewrite/storyboard gọi 9Router |
| **R-PIPE-11** | **Studio KHÔNG chứa provider sinh ảnh sinh ảnh chính.** Ảnh luôn đến từ agent (D-56, D-58). | Must | D-52, D-58 | Trace: không có call image provider nào trong pipeline; mọi `starting_frames.provider='antigravity'`, `submitted_by='agent'` |
| **R-PIPE-12** | **Studio KHÔNG bao giờ gọi Antigravity CLI** (`agy -p` bị cấm, D-53). | Must | D-53 | Grep toàn repo → không có `agy` / `antigravity` subprocess call |
| **R-PIPE-13** | **Studio không gọi agent; agent không đụng DB trực tiếp.** Giao tiếp một chiều qua MCP. | Must | D-55 | Không có code path studio→agent; agent tool chỉ qua MCP |

## 3. Mode A — Google Flow

| ID | Yêu cầu | Prio | Ưu tiên | Accept |
|---|---|---|---|---|
| **R-MODA-01** | Giữ nguyên `GoogleFlowKitMediaProvider` làm provider Mode A (FlowKit :8100, Chrome extension, Omni 1.1/1.2, cap 10s/clip). | Must | R-02 | Provider chạy được, 1 account tại một thời điểm |
| **R-MODA-02** | Account rotation giữ nguyên: quá tải traffic → dừng account đó, xoay sang account khác, có pacing để tránh xoay liên tục. | Must | R-09 | `rotate_to_next_account` + `NIGHTMARE_FLOWKIT_ACCOUNT_BLOCK_SECONDS` hoạt động, `VIDEO_CONCURRENCY=1` |
| **R-MODA-03** | Mode được chọn **một lần khi bắt đầu tập** và ghi vào episode. | Must | D-32 | `episodes.production_mode` có giá trị cố định cho vòng đờo tập |
| **R-MODA-04** | Hết credit → **dừng tập đó lại**, ghi log, báo cho user (UI + runbook). Không tự đổi mode, không tự restart. | Must | D-32 | Tập ở trạng thái `blocked_no_credit` + log + cảnh báo; user quyết định là chạy lại bằng Mode B hay đợi credit |
| **R-MOTA-05** | Kiểm tra credit **trước** khi bắt đầu tập để tránh làm 1/2 tập rồi mới dừng. | Should | D-32, D-43 | Preflight credit → nếu thiếu thì không bắt đầu, báo ngay |

## 4. Mode B — Code-Driven Animation

| ID | Yêu cầu | Prio | Ưu tiên | Accept |
|---|---|---|---|---|
| **R-MODB-01** | Mode B **không dùng AI sinh video**. Agent **sinh code** (spec) để studio render video. | Must | D-30 | Không có call provider AI-video trong Mode B |
| **R-MODB-02** | Pipeline kỹ thuật: `spec.json → template.html → HyperFrames → mp4`. HyperFrames CLI là render engine. **Agent tự tạo template** trong `templates/mode_b/` (versioned) — không dùng template của skill bên ngoài. | Must | D-13, D-30, D-73 | Render được mp4 1080p từ spec; template do agent tạo nằm trong `templates/mode_b/` |
| **R-MODB-03** | Mode B là **truyện tranh chuyển động**: panel layout, ink linework, painterly cel shading, chiaroscuro, haze — gần giống Mode A. | Must | D-31, D-21 | Output có panel + linework + cel shading, không phải slideshow/zoom |
| **R-MODB-04** | Cùng art-direction token set với Mode A (một nguồn chân lý duy nhất). | Must | D-31 | Prompt/style tokens đọc từ cùng một module |
| **R-MODB-05** | Mỗi scene Mode B có một starting frame, dùng làm nền tảng. | Must | D-20 | Mode B đọc `starting_frames.path`, không phải `scene.asset_path` |
| **R-MODB-06** | Mode B có chuyển động ở mức: camera (pan/zoom/dolly) + lớp chuyển động riêng (parallax, hair/coat/smoke, particle). | Should | D-31 | Clip có ≥2 lớp chuyển động, không chỉ zoom một ảnh |
| **R-MODB-07** | **Ảnh Mode B do agent sinh và nộp qua MCP** (`upsert_starting_frame`) — không phải studio gọi API ảnh. Cùng nguồn ảnh với Mode A (D-56, D-58). | Must | D-19, D-32, D-39, D-41, D-56 | `starting_frames.provider='antigravity'`, `submitted_by='agent'`; trace: zero HTTP call tới flowkit/flow.google.com ở bước ảnh |
| **R-MODB-08** | Mode B không dùng Kira AI. | Must | D-22 | Không tham chiếu `KiraAIMediaProvider` |
| **R-MODB-09** | Mode B **không** dùng cách làm ảnh của claude-animation-skills (procedural three.js/canvas) và **không dùng template của skill** đó. Ta chỉ mượn pipeline `spec → template → render`; template là **template mới do agent tạo cho dự án này**. | Must | D-21, D-40, D-73 | Không có procedural character/texture generator; không có template nào sao chép từ skill |
| **R-MODB-10** | Mode B có **budget model riêng**, không tính bằng credit/giây của Flow (Mode B không tốn credit video). | Must | I-06 | Hai budget tracker tách biệt theo mode, hiển thị riêng trên Monitor |

## 5. Starting frame (chung hai mode)

> Vòng 3: starting frame **luôn do agent sinh và nộp qua MCP** (D-56, D-58). Studio không tự sinh ảnh nào.

| ID | Yêu cầu | Prio | Ưu tiên | Accept |
|---|---|---|---|---|
| **R-SF-01** | Mỗi scene có đúng một starting frame được lưu trong `starting_frames`, có path, prompt, provider, model, status, `submitted_by`, `submitted_at`. | Must | D-20, R-05, D-56 | Bảng `starting_frames` có dữ liệu thật, mỗi scene 1 dòng |
| **R-SF-02** | **Agent tự sinh starting frame cho mọi scene** và nộp qua MCP tool `upsert_starting_frame`. Không cần user upload, không cần approve. | Must | D-24, R-04, D-56 | Không có `INSERT` thủ công; mọi frame có `submitted_by='agent'` |
| **R-SF-03** | Starting frame là **input duy nhất** cho bước video (cả 2 mode). `scene.asset_path` không còn là nguồn video. | Must | R-05 | `_run_video` đọc `starting_frames.path` |
| **R-SF-04** | Tái tạo được từng starting frame riêng lẻ (Agent tự quyết định khi nào, ví dụ quality thấp) qua MCP. | Must | D-20, D-56 | Có MCP tool + lịch sử `regeneration_count` |
| **R-SF-05** | Có contact sheet để user xem lại toàn bộ starting frame của một tập (hậu kiểm). | Should | D-24, D-25 | Contact sheet HTML render được, đã có skeleton trong `app/cli.py` |
| **R-SF-06** | **Studio validate ảnh agent nộp** trước khi nhận: file tồn tại, kích thước hợp lệ, dpi, scene có tồn tại, không trùng hash với frame khác. | Must | I-16 | Ảnh lỗi → MCP trả lỗi kèm lý do, agent biết để sinh lại |
| **R-SF-07** | **Nguồn ảnh thống nhất cho cả hai mode** — Mode A và Mode B dùng cùng một ảnh agent nộp. | Must | D-57, D-58 | Không có `generate_image()` trong pipeline của bất kỳ mode nào |

## 6. Domain model & canon

| ID | Yêu cầu | Prio | Ưu tiên | Accept |
|---|---|---|---|---|
| **R-DOM-01** | Bảng `characters`: thuộc Project, có `is_protagonist`, mô tả ngoại hình/tính cách, reference images, voice profile. Mỗi Project có đúng 1 protagonist. | Must | D-33, D-18 | Truy vấn protagonist theo Project trả về 1 |
| **R-DOM-02** | Bảng `environments` và `props`: thuộc Project, tái sử dụng giữa các Episode. | Must | D-18 | Có CRUD + gán vào scene |
| **R-DOM-03** | Bảng `canon_entries`: timeline sự kiện, kiến thức nhân vật, quan hệ, bí ẩn chưa giải. Persist sau mỗi Episode, thuộc Project. | Must | D-34 | Sau khi tập hoàn tất, canon được ghi lại và đọc lại được cho tập sau |
| **R-DOM-04** | Agent đọc canon + bible khi viết script tập sau. | Must | D-34 | Prompt tạo script có chứa canon context |
| **R-DOM-05** | `episodes.storyboard_json` được tách: scene media path chuyển sang bảng riêng (`scenes`), JSON chỉ giữ dữ liệu kịch bản. | Should | R-08, §2.4 verify | Truy vấn scene không cần parse JSON blob |
| **R-DOM-06** | `episodes` có cột `production_mode`, `story_arc_id`, `published_at`, `youtube_video_id`. | Must | D-32, D-15 | Tập lưu được mode đã chọn + arc + thông tin publish |
| **R-DOM-07** | Có khái niệm `story_arc` (tùy chọn, không phải tầng bắt buộc): gom các Episode thuộc cùng một arc. | Should | D-07, D-06 | Episode có thể thuộc hoặc không thuộc arc |

## 7. Audio

| ID | Yêu cầu | Prio | Ưu tiên | Accept |
|---|---|---|---|---|
| **R-AUD-01** | Narration TTS tự động, giữ preset `mrkane` (num_step=32, guidance=2.0, en, speed=0.88) + warm DSP chain. | Must | Rule 4 AGENTS.md | Không đổi preset; audio không bao giờ fallback sang silence/pink noise |
| **R-AUD-02** | Nhiều giọng nhân vật: mỗi character có voice profile (voice id, speed, pitch), chọn theo `character_id` trong scene. | Must | D-14 | Scene có `character_id` → dùng đúng voice |
| **R-AUD-03** | Nhạc nền: Agent chọn track theo mood cảnh; có thư viện track trong Project. | Must | D-14 | Episode có music track đã mix |
| **R-AUD-04** | SFX: Agent chọn/gán SFX theo beat cảnh. | Must | D-14 | Scene có danh sách SFX đã áp |
| **R-AUD-05** | Mix audio theo EDL: narration + music + SFX, ducking, loudness chuẩn (−21.8 dB mean, −3 dB peak theo master hiện tại). | Must | D-14 | Master có các stem, loudness đạt chuẩn |
| **R-AUD-06** | Audio sync theo timeline scene (dùng `atempo` trong [1.0, 1.35], chia lại lời nếu cần). | Must | Bẫy đã biết | Không vượt giới hạn atempo; resegment tự động khi cần |

## 8. Output & publish

| ID | Yêu cầu | Prio | Ưu tiên | Accept |
|---|---|---|---|---|
| **R-OUT-01** | Render **đúng 2 format**: **16:9 dài (bản chính)** + **9:16 short**. Không format thứ 3 ở v1. | Must | D-37, D-47 | Episode có 2 file render: 16/9 và 9/16 |
| **R-OUT-02** | **9:16 là hậu kỳ cắt từ clip 16:9 có sẵn** — không phải pipeline riêng, không tốn thêm credit video. **Lời riêng do agent viết** cho bản dọc (hook mạnh hơn, nhịp hợp dọc). | Must | D-47, I-07, D-72 | Trace: bước 9:16 chỉ đọc clip 16:9, zero call provider video; episode có 2 bản lời (16:9 + 9:16) |
| **R-OUT-03** | Agent **tự bật/tắt format** dựa trên chỉ số format đó. **16:9 là bản chính — luôn bật.** Chỉ 9:16 là có thể bị tắt. | Must | D-37, D-47, I-10 | `agent_decisions` type=`format_toggle`; không có quyết định tắt 16:9 |
| **R-OUT-04** | Publish YouTube tự động theo lịch do Agent lập. OAuth do user cấp một lần. | Must | D-15, D-36 | Upload thật qua YouTube Data API; `published_at` + `youtube_video_id` được ghi |
| **R-OUT-05** | Upload metadata đầy đủ: title, description, tags, thumbnail, playlist, privacy, category, scheduled publish time. | Must | D-15, D-28 | Video lên YouTube với đủ metadata |
| **R-OUT-06** | Subtitle/caption (`.srt`) sinh tự động từ narration + timing. | Must | D-13 | File .srt đi kèm upload |
| **R-OUT-07** | Lưu master + clip theo scene + audio stems + package archive. | Should | D-43 | Thư mục output có master, clips/, stems/, archive |
| **R-OUT-08** | Publish bị chặn nếu quality gate < 8.0 — Agent tự quyết định re-render (trong hạn 30%) hay hạ tạp, nhưng không publish video dưới ngưỡng mà không log lý do. | Must | Rule 6 AGENTS.md, D-45, D-46 | Log quyết định luôn tồn tại |

## 9. Analytics & learning loop

| ID | Yêu cầu | Prio | Ưu tiên | Accept |
|---|---|---|---|---|
| **R-ANL-01** | Thu thập metrics YouTube định kỳ sau publish: impressions, CTR, average view duration, retention curve, watch time, subs gained. | Must | D-16 | Bảng `video_metrics` có dữ liệu thật cho video đã đăng |
| **R-ANL-02** | **Phân tích kênh đối thủ** cùng chủ đề qua **Firecrawl** (đã có sẵn `app/firecrawl_discovery.py`). YouTube Data API **deferred** — chưa có key, không chặn v1. | Must | D-27, D-42 | Bảng `competitor_channels` + `competitor_metrics` có dữ liệu, nguồn ghi rõ `source='firecrawl'` |
| **R-ANL-03** | Agent tự điều chỉnh chiến lược **tự do**: chủ đề, cadence, cách mở đầu, độ dài, pacing, cấu trúc tập. | Must | D-35 | `agent_decisions` ghi: thay đổi gì, dựa trên bằng chứng nào, kỳ vọng tác động gì |
| **R-ANL-04** | Bằng chứng phải đủ mạnh mới đổi chiến lược lớn: yêu cầu ≥N tập hoặc tín hiệu nhất quán, không hành động từ 1 video. | Must | D-35, I-02 | Quyết định thay đổi có trường `evidence_strength`; 1 video không đủ đổi chiến lược lớn |
| **R-ANL-05 | Agent **không** được sửa bản sắc kênh (lore, protagonist, art direction). Chỉ chiến lược. | Must | D-05, D-11 | Không có đường ghi từ Agent vào các trường bible |
| **R-ANL-06** | User nhận báo cáo định kỳ: Agent đã đổi gì, vì sao, kết quả thế nào. | Should | D-23, D-25 | Báo cáo trong UI + log |

## 10. UI

| ID | Yêu cầu | Prio | Ưu tiên | Accept |
|---|---|---|---|---|
| **R-UI-01** | **Next.js là UI duy nhất.** Xoá `app/static/`, `dashboard/pool-monitor.html`, route legacy. | Must | D-38, R-07 | `app/static/` không còn; FastAPI không serve UI nữa |
| **R-UI-02** | Màn **Control**: nút "Tạo tập mới", lịch đăng, kill switch, trạng thái provider, ngân sách. | Must | D-26, D-36 | Có 1 màn hình, đủ 5 nhóm thông tin |
| **R-UI-03** | Màn **Monitor** (kiểu archify): tiến trình realtime, stage hiện tại, tiến độ từng scene, credit đã tốn, lỗi, log agent. | Must | D-25 | Cập nhật realtime (polling/SSE), hiển thị "đang chạy đến đâu" |
| **R-UI-04** | Màn **Review** (hậu kiểm): xem tập đã xong, log quyết định của Agent, gửi góp ý. | Must | D-24, I-03 | Chọn được episode, đọc decision log, gửi feedback |
| **R-UI-05** | Màn **Channel Bible**: lore, protagonist, characters, environments, props, voice profiles, art direction — chỉnh được bởi user. | Must | D-05, D-18, D-33 | CRUD đầy đủ |
| **R-UI-06** | Màn **Library**: assets dùng chung của Project. | Should | D-18 | Xem/tải/tái sử dụng |
| **R-UI-07** | Màn **Schedule**: lịch đăng, đã đăng, kế hoạch nội dung tương lai do Agent lập. | Must | D-36 | Lịch đọc/ghi được |
| **R-UI-08** | Màn **Analytics**: metrics nội bộ + đối thủ, quyết định Agent đã áp dụng. | Should | D-16 | Hiển thị metrics + decision log |
| **R-UI-09** | UI nói rõ khi nào Agent **đã tự quyết định** thay người dùng. | Must | D-23, D-24 | Mọi quyết định hiển thị actor + lý do |
| **R-UI-10** | Xoá `dashboard/pool-monitor.html` (gọi endpoint không tồn tại) hoặc nối vào API thật. | Must | R-07 | Không còn fetch `/api/pool-status` |

## 11. Agent runtime

| ID | Yêu cầu | Prio | Ưu tiên | Accept |
|---|---|---|---|---|
| **R-AGT-01** | Agent có vòng lặp: quan sát → phân tích → đề xuất → áp dụng → đo → ghi log. | Must | D-23, D-51 | Log đủ 6 bước cho mỗi quyết định |
| **R-AGT-02** | **MCP là giao diện DUY NHẤT** giữa agent và studio (`app/mcp_server.py`, :8200). Studio không gọi agent; agent không đụng DB trực tiếp. | Must | D-49, D-55 | Tool contract có version, không đổi chữ ký giữa các lần iterate |
| **R-AGT-03** | Agent **được sửa source code** (`app/`, `scripts/`, `web/`) — nhưng **chiến lược phải nằm ở config**, không hardcode trong code. Ranh giới đầy đủ tại `PRODUCT_DECISIONS.md` §2.10. | Must | D-48 | Mọi hằng số chiến lược nằm ở config; Agent đổi chiến lược chỉ cần sửa config, không sửa code |
| **R-AGT-04** | Mọi hành động của Agent đều audit được: ai, lúc nào, làm gì, dựa trên bằng chứng nào, tốn bao nhiêu. | Must | D-23, D-24 | Bảng `agent_decisions` + `agent_actions` |
| **R-AGT-05** | Lớp config trung gian cho chiến lược: `config/strategy.yaml` (mặc định) + bảng `project_strategy` theo Project. **Đây là chỗ duy nhất** Agent được ghi chiến lược. `.env` chỉ chứa hạ tầng (model id, port, key), không chứa chiến lược nội dung. | Must | D-48, I-11 | Ghi `project_strategy` → đọc lại được sau restart; `.env` không chứa giá trị chiến lược |
| **R-AGT-06** | Khi Agent sửa code: bắt buộc branch riêng + test xanh + `agent_decisions` ghi lý do/evidence/diff-hash trước khi coi là "đã áp dụng". | Must | D-48, I-11 | Sửa code mà `pytest` đỏ → không được áp dụng, log ghi `applied=0` |
| **R-AGT-07** | MCP server chạy được **headless**, không phụ thuộc terminal của user. | Must | I-09 | Kill terminal → agent vẫn tiếp tục được |
| **R-AGT-08** | **Studio có bảng `agent_tasks`** — hàng đời việc chờ agent (thiếu ảnh, chờ QC, chờ đổi chiến lược). Agent đọc qua MCP tool `list_pending_tasks`. | Must | I-14, I-19, D-59 | Agent mở phiên thấy đủ việc cần làm, không phải tự hỏi studio |
| **R-AGT-11** | **Routine của agent chạy bằng `/schedule` (cron 5-field) trong phiên LOCAL Antigravity** — surface local kết nối được MCP studio `http://127.0.0.1:8200/mcp` (Streamable HTTP). **Không** dùng `/automation` (cloud Remote Agents) cho tác vụ cần studio local. | Must | D-59, I-19 | Cron đã cấu hình trong phiên local; routine gọi được MCP; **không** có automation cloud trỏ `127.0.0.1:8200` |
| **R-AGT-09** | **Studio tự thu thập metrics + lưu**; agent đọc qua `get_metrics` để ra quyết định. | Must | D-51, D-55 | `video_metrics` có dữ liệu, agent đọc được qua MCP |
| **R-AGT-10** | **QC tách đôi:** agent phán đoán phần **sáng tạo** (hình, nhịp, kịch bản) qua `submit_qc_verdict` theo **rubric**; studio kiểm tra phần **cơ học** và ghi log. **AGENT là người quyết cuối cùng** — điểm studio là dữ liệu đầu vào, không phải quyền phủ quyết. | Must | I-16, D-65, D-75 | Verdict của agent + rubric đã duyệt tồn tại; studio không chặn vì lý do sáng tạo |

## 11b. Ngân sách & QC

| ID | Yêu cầu | Prio | Ưu tiên | Accept |
|---|---|---|---|---|
| **R-BUD-01** | Đơn giá Mode A: **1 credit / giây video**. Target sản phẩm **~15 phút** → ~900 credit/tập (chưa tính ảnh). | Must | D-43, D-44 | Bảng chi phí mỗi tập khớp công thức `duration_s × 1` |
| **R-BUD-02** | **30% là mức BÌNH THƯỜNG (baseline) để so sánh — KHÔNG phải ngưỡng chặn.** Tính theo **giây**, không theo số clip. Vượt 30% → **ghi log + tiếp tục làm tiếp**, không dừng. Mục đích: thu thập dữ liệu lỗi để cải thiện hướng dẫn prompt. | Must | D-45, D-66 | Tổng giây re-render được đếm + ghi log; vượt 0.30 × duration **vẫn tiếp tục** |
| **R-BUD-03** | **QC tự động** phải tồn tại: phát hiện trượt và kích hoạt re-render có chọn lọc (theo danh sách scene trượt), không phải render lại cả tập. **Agent đánh dấu scene trượt** (có vision); **studio đếm** tổng thời lượng re-render. | Must | D-46, I-08, D-67 | QC trả về **danh sách scene trượt**; re-render chỉ các scene đó; studio giữ bộ đếm |
| **R-BUD-04** | Ngưỡng QC hiện tại **8.0/10** (blind 5 dimension, `app/quality_gate.py`) được giữ làm mặc định, giá trị nằm ở config để Agent điều chỉnh được. | Must | D-46, D-48 | `quality_gate.threshold` đọc từ config, không hardcode |
| **R-BUD-05** | **Hai budget model tách biệt** theo mode: Mode A tính credit/giây; Mode B tính quota ảnh Antigravity. Không gộp chung một đơn vị. | Must | I-06 | Monitor hiển thị 2 dòng ngân sách riêng |
| **R-BUD-06** | Không có ngân sách cụ thể do PO đặt; **ngân sách do Antigravity/Agent quyết định theo chiến lược**. Vẫn **chặn trước** khi hết **credit Flow** (tài nguyên thật). **30% re-render KHÔNG chặn nữa** (D-66) — chỉ ghi log. | Must | D-43, I-05, D-66 | Hết credit Flow → tập `blocked` + log; vượt 30% re-render → log, **vẫn chạy tiếp** |

## 12. Vận hành

| ID | Yêu cầu | Prio | Ưu tiên | Accept |
|---|---|---|---|---|
| **R-OPS-01** | Không fallback sang pink noise/silence. Audio lỗi → job fail loud. | Must | Rule 1 AGENTS.md | Giữ nguyên hành vi `app/audio.py` |
| **R-OPS-02** | `NIGHTMARE_VIDEO_CONCURRENCY=1` — một Flow account tại một thời điểm. | Must | R-09, AGENTS.md §6 | Default code đổi từ 2 → 1 |
| **R-OPS-03** | Clip cap 10s. Không nâng lên 15s khi UI có lựa chọn đó. | Must | Rule 7 AGENTS.md | Giữ `MAX_VIDEO_DURATION_S = 10` |
| **R-OPS-04** | FFmpeg concat dùng đường dẫn absolute POSIX. | Must | Bẫy đã biết | Giữ `path.resolve().as_posix()` |
| **R-OPS-05** | Không commit `.env`, `data/`, `*.db`, outputs, media render. | Must | Rule 2 AGENTS.md | `.gitignore` giữ nguyên |
| **R-OPS-06** | Không commit trực tiếp lên `main` — branch + PR. | Must | Rule 3 AGENTS.md | Giữ `GIT_WORKFLOW.md` |
| **R-OPS-07** | Test suite xanh, coverage ≥ 80%. | Must | AGENTS.md §7 | `pytest -q` pass, `coverage` ≥ 80 |

---


### Vòng 6 — thêm mới (D-65…D-79)

| ID | Yêu cầu | Prio | Ưu tiên | Accept |
|---|---|---|---|---|
| **R-QC-01** | **Rubric chấm sáng tạo** tồn tại và được PO duyệt. Bản chuẩn nằm ở **`docs/product/agents/qc.md`** (vì QC là vai trò duy nhất dùng nó — D-92), version trong Git. Rubric là **điều kiện tiên quyết** để agent quyết QC. | Must | D-65, D-75, D-92 | `agents/qc.md` có mục rubric + dấu hiệu PO duyệt |
| **R-QC-02** | **Agent là người quyết QC cuối cùng.** Điểm 5 dimension của studio là dữ liệu đầu vào, **không** phải quyền phủ quyết. | Must | D-65 | Verdict của agent là verdict cuối; studio không chặn vì lý do sáng tạo |
| **R-BUD-07** | **30% re-render là baseline, không phải ngưỡng chặn.** Vượt → ghi log + tiếp tục. Studio giữ bộ đếm tổng giây re-render và log kèm lý do. | Must | D-66, D-67 | Vượt 30% mà tập **vẫn chạy tiếp**; log có tổng giây + danh sách scene trượt |
| **R-SF-08** | **Mode B: ảnh là NGUYÊN LIỆU, không phải ảnh khung hình.** Dùng bộ nhân vật + bộ nền **tái dùng theo Project** (D-79) — số ảnh **không** nhân với số scene. | Must | D-68, D-79 | Episode Mode B tham chiếu ≤ N ảnh từ bộ Project, không phải 1 ảnh/scene |
| **R-SF-09** | **Ảnh Mode B là RGBA PNG nền trong suốt thật** (Nano Banana 3 `gemini-nano-banana-3`, `v1beta`, `response_format.background` = `image`, `mime_type` = `image/png`). Không cần tách nền thủ công. | Must | D-69 | Ảnh trong `starting_frames` có alpha channel; mode màu = RGBA |
| **R-SF-10** | **FlowKit chỉ là 1 option.** Studio gọi provider ảnh/video qua interface (`configured_media_provider()`); không hard-code Flow. | Must | D-70 | `app/media.py` không có `if flowkit` rải rác ngoài factory; thêm provider mới = 1 entry trong factory |
| **R-AGT-11b** | **Lớp config trung gian**: `config/strategy.yaml` (mặc định toàn cục, trong Git) + bảng `project_strategy` (ghi đè theo Project). Thứ tự đọc: YAML trước, DB đè sau. | Must | D-71 | File YAML tồn tại + bảng `project_strategy` tồn tại; giá trị Project đè giá trị YAML |
| **R-OUT-04** | **9:16 short có narration riêng do agent viết** — không cắt lại lời 16:9, không chỉ hình + nhạc. | Must | D-72 | Episode có 2 bản lời riêng biệt (16:9 + 9:16) |
| **R-MODB-10** | **Agent tự tạo template Mode B** trong `templates/mode_b/` (version trong Git), **không** dùng template của skill bên ngoài. | Must | D-73 | Mọi template Mode B nằm trong `templates/mode_b/`; không có template sao chép từ skill |
| **R-MODB-11** | **Studio giữ hợp đồng template**: (a) tên lớp cố định `background` / `character` / `foreground`; (b) quy tắc compose (thứ tự, ai chuyển động); (c) định nghĩa lỗi khi thiếu lớp. | Must | D-76 | Có `templates/mode_b/CONTRACT.md` mô tả 3 phần trên; template thiếu lớp bắt buộc → render fail rõ ràng |
| **R-ANL-02b** | **Tiêu chí chọn template Mode B = retention YouTube thật.** Khi chưa có API → dùng QC nội bộ để sàng lọc, **không kết luận** cái nào tốt hơn. | Must | D-74, D-78 | Có đường đọc retention; khi thiếu credential thì log nói rõ "chưa đủ dữ liệu retention" |
| **R-AGT-12** | **YouTube Data API**: code đọc metrics + OAuth flow đã dựng sẵn; credential do PO cấp sau. | Must | D-78 | `NIGHTMARE_YOUTUBE_CLIENT_ID` / `_SECRET` được đọc; thiếu → log yêu cầu credential, không crash |


### Vòng 7 — thêm mới (D-80…D-95)

| ID | Yêu cầu | Prio | Ưu tiên | Accept |
|---|---|---|---|---|
| **R-DOM-04** | **Trí nhớ nhân vật xuyên tập: 2 tầng.** `canon_entries` (append-only, audit trail) + **`character_digest_entries`** (trạng thái hiện tại, replace). Mỗi digest entry ghi **4 trường bắt buộc**: `event` (gặp gì) · `cause` (vì sao gặp) · `outcome` (kết quả ra sao) · `where` (ở đâu: `episode_id` + `scene_numbers` + con trỏ canon). Trạng thái `current` \| `superseded`. | Must | D-82…D-86, I-14…I-18 | `character_digest_entries` tồn tại; entry thiếu 1 trong 4 trường ⇒ reject; mỗi entry có `source_episode_ids` + `source_scene_numbers` không rỗng; đọc mặc định lọc `status='current'` |
| **R-DOM-05** | **Agent viết tập sau dựa trên digest, KHÔNG đọc toàn bộ canon.** MCP có `get_character_digest` (đọc `current`) và `get_digest_entry_history` (tra lại `superseded` theo `episode_id`/`scene_numbers`). | Must | D-82, D-83, D-85 | Prompt ghi tập mới **không** chứa lệnh đọc toàn bộ canon; có tool đọc digest |
| **R-CHR-01** | **Thế giới Mode B: 12 nhân vật có hồ sơ** per Project — 1 protagonist + 1 phản diện chính + 10 nhân vật phụ, **có quan hệ với nhau**. Ràng buộc: đúng 1 `is_protagonist` + đúng 1 `is_primary_antagonist` per Project. | Must | D-80, I-1, I-16 | `characters` có cột `is_primary_antagonist`; UNIQUE index theo Project cho cả 2 |
| **R-SF-11** | **Số nền Mode B chưa chốt** — đo sau tập Mode B đầu; agent đề xuất theo nhu cầu truyện. Bộ nền tái dùng theo Project nên con số này **không nhân theo số scene**. | Should | D-81 | Có ghi nhận số nền đã dùng cho Project; không có cap cứng |
| **R-AGT-13** | **Tách agent theo VAI TRÒ (6 vai trò):** Orchestrator · Narrator · Director · Artist · QC · Publisher. Mỗi vai trò là **một phiên agent riêng**, context riêng, prompt riêng (`docs/product/agents/<role>.md`), giao tiếp qua MCP `agent_tasks`. | Must | D-87…D-92 | Có 6 file trong `docs/product/agents/`; `agent_tasks` có cột vai trò và lọc theo vai trò |
| **R-AGT-14** | **Ba ranh giới bất di bất dịch:** (a) chỉ Orchestrator đọc metrics và đổi chiến lược; (b) chỉ QC quyết pass/fail sáng tạo; (c) không vai trò nào đổi `lore`/`narrative_identity`/`art_direction`/`protagonist`. | Must | D-88, I-5 | `update_strategy` / `get_metrics` chỉ Orchestrator; `submit_qc_verdict` chỉ QC |
| **R-AGT-15** | **Chuỗi vai trò cố định:** Orchestrator → Narrator → Director → Artist → (render) → QC → Publisher. QC trượt → **về vai trò có lỗi** (không về Orchestrator). Re-render >30% → log + tiếp tục. Vòng học chiến lược chạy ở **chu kỳ riêng**. | Must | D-90 | `route_to` trong verdict QC ∈ {narrator, director, artist}; không có đường về orchestrator |
| **R-AGT-16** | **Không vai trò nào tự giao việc cho vai trò khác.** Kênh điều phối duy nhất: Orchestrator + `agent_tasks`. Không có "agent gọi agent". | Must | D-91 | Không có tool MCP nào gọi agent khác; vai trò chỉ `claim_task` / `submit_task` |
| **R-MODB-12** | **Hợp đồng template Mode B — 4 điều kiện BẮT BUỘC:** (a) lớp `background`; (b) lớp `character` ≥1; (c) mỗi lớp có `data-start` + `data-duration` + `z-index` tăng dần; (d) composition gốc có `data-composition-id` + `data-width` + `data-height`. **Tuỳ chọn:** `foreground`/`camera`/`transition`/`motion`/`fx`/`audio`/`variables`. Studio validate và **fail rõ ràng** khi thiếu. | Must | D-76, D-94, D-95 | Template thiếu 1 trong 4 điều kiện ⇒ render fail với thông báo chỉ rõ lớp nào thiếu; template đủ 4 ⇒ render thành công |
| **R-MODB-13** | **HyperFrames CLI là hạ tầng bắt buộc của Mode B** — đã cài (v0.10.41) và xác minh bằng chạy thật. Thứ tự vẽ do **CSS `z-index`**, **không** phải `data-track-index` (runtime không đọc). | Must | D-93, D-94 | `hyperframes doctor` pass; render mp4 thành công; template dùng `z-index` để xếp lớp |


## 13. Yêu cầu còn để ngỏ (phụ thuộc OQ)

| ID | Câu hỏi | Requirement bị chặn | Trạng thái |
|---|---|---|---|
| ~~OQ-01~~ | ~~Nguồn ảnh Mode B~~ | R-MODB-07 | **Đã đóng** — D-39 |
| ~~OQ-02~~ | ~~Nguồn dữ liệu đối thủ~~ | R-ANL-02 | **Đã đóng** — D-42 |
| ~~OQ-03~~ | ~~Ngân sách / cap~~ | R-OUT-07, R-MOTA-05, R-BUD-* | **Đã đóng** — D-43…D-46 |
| ~~OQ-04~~ | ~~Danh sách format~~ | R-OUT-01…03 | **Đã đóng** — D-47 |
| ~~OQ-05~~ | ~~Agent có tự sửa source không~~ | R-AGT-03 | **Đã đóng** — D-48 |
| ~~OQ-06~~ | ~~Tool surface của Agent~~ | R-AGT-02 | **Đã đóng** — D-49 |
| ~~OQ-07~~ | ~~LLM nào viết lời~~ | — | **Đã đóng** — D-52: không có LLM nào trong studio, chính agent viết lời |
| ~~OQ-08~~ | ~~Antigravity sinh ảnh gọi từ Python thế nào~~ | — | **Đã đóng** — D-53, D-56: `agy -p` bị cấm; agent tự sinh ảnh rồi nộp qua MCP |
| ~~OQ-15~~ | ~~Agent chạy tự động hay chỉ khi user mở phiên?~~ | R-AGT-08, R-ANL-03, R-ANL-06 | **Đã đóng** — D-59, I-19: `/schedule` cron trong phiên **local**; `/automation` cloud không chạm được studio local |
| ~~OQ-16~~ | ~~Studio có tự tạo ảnh dự phòng?~~ | R-SF-02, R-SF-06, R-SF-07 | **Đã đóng** — D-60: không; hết quota ⇒ `blocked` chờ hồi rồi resume |
| ~~OQ-17~~ | ~~Agent nộp ảnh bằng bytes hay prompt?~~ | R-SF-01, R-SF-02 | **Đã đóng** — D-61: bytes |
| ~~OQ-18~~ | ~~Nguồn ảnh: giữ agent-only hay mở nhánh Flow sinh ảnh?~~ | R-SF-07, R-MODB-07 | **Đã đóng** — D-62/D-63: **tách theo mode**; Mode A ảnh qua Flow, Mode B ảnh từ agent |
| ~~OQ-09~~ | **Đã đóng:** Mode B dùng bộ nhân vật + bộ nền tái dùng theo Project — số ảnh không nhân với số scene | R-MODB-07, R-BUD-05 | **Đã đóng** — D-68, D-69, D-79 |
| ~~OQ-10~~ | **Đã đóng:** agent quyết cuối theo rubric đã duyệt; studio chấm cơ học là dữ liệu đầu vào | R-BUD-03, R-AGT-10 | **Đã đóng** — D-65, D-75 |
| ~~OQ-11~~ | **Đã đóng:** agent đánh dấu scene trượt, studio đếm; vượt 30% → log + tiếp tục | R-BUD-02, R-BUD-03 | D-66, D-67 |
| ~~OQ-12~~ | **Đã đóng:** có lớp config `config/strategy.yaml` + bảng `project_strategy` (YAML trước, DB đè sau) | R-AGT-05 | **Đã đóng** — D-71 |
| ~~OQ-13~~ | **Đã đóng:** có narration riêng do agent viết | R-OUT-02 | D-72 |
| ~~OQ-14~~ | **Đã đóng:** agent tự tạo template trong `templates/mode_b/`; studio giữ hợp đồng (tên lớp + compose + lỗi) | R-MODB-02, R-MODB-07 | D-73, D-76 |
| ~~OQ-24~~ | **Đã đóng:** nhân vật = 1 protagonist + 1 phản diện chính + 10 nhân vật phụ (12, có hồ sơ & quan hệ). **Số nền để ngỏ** — đo sau tập đầu, không chặn | R-CHR-01, R-SF-11 | D-80, D-81 |
| ~~OQ-25~~ | **Đã đóng:** bắt buộc = `background` + `character` + (`data-start`/`data-duration`/`z-index` mỗi lớp) + (`data-composition-id`/`data-width`/`data-height`); tuỳ chọn = `foreground`/`camera`/`transition`/`motion`/`fx`/`audio`/`variables` | R-MODB-12 | D-94, D-95 |
| — | **Trí nhớ nhân vật xuyên tập** (chưa có OQ — do PO nêu) | R-DOM-04, R-DOM-05 | D-82…D-86 |
| — | **Runbook gộp quá nhiều việc** (chưa có OQ — do PO nêu) | R-AGT-13…R-AGT-16 | D-87…D-92 |
| — | **HyperFrames CLI** (chưa có OQ — do PO nêu) | R-MODB-13 | D-93, D-94 |
