# Nightmare Studio — Product Decision Log

**Trạng thái:** Product Discovery → đặc tả (spec baseline, chờ Product Owner review).
**Chủ sản phẩm (Product Owner):** người dùng duy nhất.
**Cập nhật:** 2026-12-13 (snapshot repo `fix/flowkit-503-retry` @ `02695f2`).

## 0. Thứ tự ưu tiên nguồn sự thật

1. Quyết định mới nhất của Product Owner trong tài liệu này.
2. Quyết định mới hơn được Product Owner xác nhận trực tiếp.
3. Hành vi thực tế đã kiểm tra trong source code.
4. PRD/SRS/README/AGENTS.md (tài liệu cũ — kiểm tra còn hiệu lực không).

## 1. Quyết định đã xác nhận — nền tảng (D-01…D-22)

| # | Quyết định |
|---|---|
| D-01 | Nightmare Studio là phần mềm cá nhân sản xuất video kể chuyện kinh dị + hoạt hình kinh dị 2.5D comic. |
| D-02 | Chỉ một người dùng chính; không multi-user, không phân quyền vai trò. |
| D-03 | Người dùng kiểm soát định hướng/nhân vật/cấu hình; một lệnh tạo Episode phải chạy được toàn bộ quy trình. |
| D-04 | Một Project = một YouTube channel. |
| D-05 | Mỗi Project có lore, character line, narrative identity, continuity rules riêng; không trộn giữa các Project. |
| D-06 | Project chứa Episodes. Không bắt buộc có tầng Series/Season. |
| D-07 | Episode có thể độc lập hoặc thuộc story arc dài → anthology kết hợp long-running arcs. |
| D-08 | Mỗi Project có một protagonist cố định tồn tại xuyên mọi story. |
| D-09 | Narration luôn first-person POV. |
| D-10 | Visual là hybrid POV (POV / over-shoulder / portrait / wide / detail). |
| D-11 | Art direction: horror 2.5D dark comic-book, inked linework, painterly cel shading, chiaroscuro, volumetric haze. |
| D-12 | Scene duration ~3–5s, tính theo narration TTS thực tế. Scene count không fixed (không hardcode 48 hay 155). |
| D-13 | Không xây full in-app video editor; HyperFrames CLI là đủ. |
| D-14 | Audio cần: narration + nhiều giọng nhân vật + nhạc nền + SFX. |
| D-15 | Cần tự động publish lên YouTube. |
| D-16 | Cần thu thập metrics video đã đăng và dùng AI cải thiện các tập sau. |
| D-17 | Không cần mandatory manual approval gates trong luồng auto-production. |
| D-18 | Cần thư viện dùng chung trong Project: characters, environments, props. |
| D-19 | Mode A = Google Flow (khi đủ credit); Mode B = code-driven animation (khi thiếu/hết credit). |
| D-20 | Starting-frame-first áp dụng cho cả hai modes. |
| D-21 | Mode B lấy cảm hứng kỹ thuật từ claude-animation-skills nhưng không copy visual style. |
| D-22 | Kira AI lỗi thời — không dùng làm provider/fallback mới. |

## 2. Quyết định mới (vòng 1, 2026-12-13)

### 2.1 Định hướng tổng thể

| # | Quyết định |
|---|---|
| **D-23** | **Sản phẩm là một hệ thống tự trị do AI Agent điều khiển.** Agent chịu trách nhiệm điều khiển pipeline, phân tích dữ liệu, đề xuất và **tự áp dụng** thay đổi dựa trên bằng chứng. Con người chỉ quan sát và góp ý; chính Agent phân tích góp ý đó và hành động. |
| **D-24** | Người dùng **không phải** người duyệt. Không có approval gate chặn luồng. Mọi bước được auto-approve bởi Agent, nhưng vẫn ghi log đầy đủ để Agent tự phân tích luồng khi có bug, và để người dùng xem lại sau. |
| **D-25** | Có màn hình theo dõi tiến trình realtime (kiểu **archify** — https://github.com/tt-a1i/archify) cho biết hệ thống đang chạy đến đâu. |

### 2.2 Sản xuất và nguồn nội dung

| # | Quyết định |
|---|---|
| **D-26** | Trigger chính: nút **"Tạo tập mới"** trên UI. Hệ thống tự lên Reddit tìm chuyện, tự làm toàn bộ, tự ra video. Không có bước "cho tôi URL". |
| **D-27** | Nguồn chủ đề: **AI tự đề xuất** dựa trên (a) metrics các tập đã đăng của chính kênh, và (b) **phân tích cả các kênh đối thủ** cùng chủ đề. |
| **D-28** | Thumbnail, title, description do Agent tự sinh. Người dùng không làm thủ công. |
| **D-29** | Agent có **runbook riêng** được viết riêng (agent-readable operating manual). |

### 2.3 Hai production mode

| # | Quyết định |
|---|---|
| **D-30** | **Mode B không dùng AI sinh video.** Mode B = Agent **viết code** để sinh ra video theo template. (Mẫu tham khảo kỹ thuật: claude-animation-skills — `spec.json → template.html → HyperFrames → mp4`.) |
| **D-31** | Mục tiêu hình ảnh Mode B: **truyện tranh chuyển động** (moving comic pages) — panel layout, ink linework, cel shading, chuyển động tầng — phải **gần giống Mode A**. Không được thành slideshow/zoom generic. **↺ Vòng 6 (D-77): cách thực thi đổi — không ép token style, mà đo retention thật rồi dùng template hiệu quả.** |
| **D-32** | Hết Google Flow credit → **dừng tập đó lại và báo lại cho người dùng**. Không tự đổi mode giữa chừng, không tự restart. Mode được chọn **một lần khi bắt đầu tập**. |

### 2.4 Domain & continuity

| # | Quyết định |
|---|---|
| **D-33** | Mỗi Project có **protagonist riêng**. |
| **D-34** | Canon đầy đủ, persist sau mỗi Episode: **timeline sự kiện + kiến thức của nhân vật + quan hệ + bí ẩn chưa giải**. |

### 2.5 Analytics, publish, output

| # | Quyết định |
|---|---|
| **D-35** | Agent **tự do thay đổi** chiến lược (chủ đề, cadence, cách viết, cấu trúc tập) dựa trên bằng chứng metrics. Không cần người duyệt. |
| **D-36** | Publish theo **lịch kế hoạch nội dung** do Agent tự lập và tự quản lý. Không có người bấm publish. |
| **D-37** | Làm **nhiều định dạng** (formats) để thu hút tối đa người xem. Agent **tự bật/tắt** từng format dựa trên chỉ số của format đó. |
| **D-38** | **Next.js là UI duy nhất.** Xoá legacy `app/static/`. |

### 2.6 Quyết định mới (vòng 2, 2026-12-13)

#### 2.6.1 Nguồn ảnh Mode B & runtime

| # | Quyết định |
|---|---|
| **D-39** | **Antigravity là runtime chính của hệ thống** (quyết định chiến lược, điều phối agent). Antigravity có **image generation sẵn trong gói** (Nano Banana 3) — **không dùng credit Google Flow**. Mode B sinh starting frame bằng **Nano Banana 3 của Antigravity**. |
| **D-40** | **claude-animation-skills không phải nguồn ảnh.** Đã đọc repo: skill `zach-d-films` sinh hình **hoàn toàn bằng code three.js/canvas** (procedural characters, textures vẽ trên canvas) — không dùng model ảnh AI, không có luồng import ảnh. Ta chỉ mượn **kỹ thuật** `spec.json → template.html → HyperFrames → mp4` (D-21, D-30), **không** mượn cách làm ảnh. |
| **D-41** | Mode B **không** phụ thuộc Google Flow ở bất kỳ bước nào: không cần Flow credit, không cần FlowKit, không cần browser automation. Chi phí Mode B = Antigravity image quota + compute local. |
| **D-58** | **Nguồn ảnh thống nhất cho CẢ HAI mode = agent** (D-56). Ảnh do studio tự sinh qua `GoogleFlowKitMediaProvider.generate_image()` **không còn là nguồn ảnh chính** của Mode A. Flow giữ đúng một vai trò: **image-to-video**. **↺ Vòng 5 (D-62): đảo chiều cho MODE A — Flow lại sinh ảnh. D-58 giữ nguyên cho Mode B (D-63).** |

#### 2.6.2 Dữ liệu đối thủ

| # | Quyết định |
|---|---|
| **D-42** | **Firecrawl là nguồn dữ liệu đối thủ** (đã có sẵn `app/firecrawl_discovery.py`). **YouTube Data API deferred** — cần setup/key chưa có, không phải blocker của v1. |

#### 2.6.3 Ngân sách & QC

| # | Quyết định |
|---|---|
| **D-43** | **Không có ngân sách cụ thể.** Chiến lược do Antigravity quyết định. Mục tiêu sản phẩm: **video dài ~15 phút**. |
| **D-44** | **Đơn giá: 1 credit / giây video.** Với target 15 phút = 900 s → **~900 credit/tập** (chưa tính ảnh). |
| **D-45** | **Cho phép render lại tối đa 30% video khi QC trượt.** 900 s × 30% = **~270 s credit dự phòng/tập** → trần ~1170 credit/tập. Tính theo **thời lượng**, không theo số clip. Vượt hạn mức → tập `blocked`, **báo user** (không tự quyết nới). **↺ Vòng 6 (D-66): phần "vượt → blocked" ĐÃ BỎ — 30% giờ là baseline để so sánh, vượt thì log + tiếp tục.** |
| **D-46** | **Cơ chế QC tự động chưa tồn tại.** Hiện chỉ có heuristic blind trong `app/quality_gate.py` (5 dimension, ngưỡng 8.0) — chưa tự động phát hiện trượt để kích hoạt re-render. **Việc xây QC tự động là một hạng mục bắt buộc**, không phải "nice to have". |

#### 2.6.4 Định dạng

| # | Quyết định |
|---|---|
| **D-47** | **Đúng 2 format:** **16:9 dài (bản chính)** + **9:16 short (cắt từ clip có sẵn)**. Không thêm 1:1 hay bản 3–5 phút ở v1. 9:16 là **hậu kỳ cắt từ 16:9**, không phải pipeline riêng. |

#### 2.6.5 Quyền của Agent & tool surface

| # | Quyết định |
|---|---|
| **D-48** | **Agent ĐƯỢC sửa source code** (`app/`, `scripts/`, `web/`) — nhưng **chiến lược video phải nằm ở config**, không hardcode trong code. Xem ranh giới config-vs-code tại §2.10. |
| **D-49** | **MCP là tool surface chính** (`app/mcp_server.py`, :8200). API nội bộ được phép dùng như đường phụ, nhưng Agent mặc định dùng MCP để không phải đọc log rác. MCP phải là **interface ổn định** — tool contract không đổi chữ ký theo lần iterate. |
| **D-50** | 5 file đang sửa chưa commit (`app/cli.py`, `app/jobs.py`, `app/media.py`, `app/production.py`, `app/repository.py`): **để nguyên, không đụng** cho tới khi PO giao nhiệm vụ implement cụ thể. Không rollback, không commit, không xoá. |

### 2.7 Quyết định mới (vòng 3, 2026-12-13)

#### 2.7.1 Đảo chiều mô hình thực thi

| # | Quyết định |
|---|---|
| **D-51** | **Antigravity là agent điều khiển chính của toàn hệ thống — là "bộ não sáng tạo".** Agent tự viết lời, tự chia storyboard, tự sinh ảnh, tự tạo thumbnail/title/description, tự phán đoán chất lượng, tự điều chỉnh chiến lược. |
| **D-52** | **Studio KHÔNG chứa provider sinh ảnh và KHÔNG chứa provider LLM viết lời.** Ảnh do agent tự sinh (Nano Banana 3 trong gói Antigravity) rồi **nộp** vào studio. Lời do agent viết rồi **nộp** vào studio. 9Router (và có thể OpenAI API về sau) **không phải** nguồn lời của hệ thống. | **↺ Vòng 5 (D-62): cách đọc này chỉ áp dụng cho MODE B — Mode A dùng ảnh Google Flow.**
| **D-53** | **`agy -p "prompt"` bị cấm.** Studio không bao giờ shell out sang Antigravity CLI, không theo bất kỳ đường nào. Tương tác agent ↔ studio **chỉ** qua MCP. |
| **D-54** | **Chia đôi trách nhiệm — Agent = sáng tạo, Studio = thực thi + trạng thái.** Xem bảng chi tiết tại `AGENT_STUDIO_CONTRACT.md` §2. |
| **D-55** | **MCP là giao diện DUY NHẤT giữa agent và studio** (nâng cấp D-49). Contract tool ổn định, có version. Studio **không** gọi agent; agent **không** đọc log rác, không đụng DB trực tiếp. |
| **D-56** | **Bàn giao ảnh:** agent sinh PNG → nộp qua MCP tool `upsert_starting_frame` → studio ghi `starting_frames` với `provider='antigravity'`, `model='nano-banana-3'`, `submitted_by='agent'`, `submitted_at`. Studio **chỉ dùng** ảnh agent nộp, không tự sinh ảnh nào. |

#### 2.7.2 Hệ quả trực tiếp

| # | Quyết định |
|---|---|
| **D-57** | **Bỏ hẳn ảnh do Flow sinh.** `GoogleFlowKitMediaProvider.generate_image()` không còn là nguồn ảnh chính của Mode A. Flow giữ đúng một vai trò: **image-to-video**. Nguồn ảnh **thống nhất** cho cả hai mode = agent (D-56). → đảm bảo visual universe nhất quán hơn, và bỏ được 1 provider. Chi tiết + rủi ro: `AGENT_STUDIO_CONTRACT.md` §6. | **↺ Vòng 5 (D-62): đã đảo chiều cho MODE A — Flow lại sinh ảnh. D-57 giữ nguyên cho Mode B (D-63).**

#### 2.7.3 Quyết định vòng 4 — lịch chạy agent, hết quota ảnh, hình thức nộp ảnh

| # | Quyết định |
|---|---|
| **D-59** | **Antigravity CÓ hệ thống routine — dùng `/schedule` (cron) trong phiên LOCAL làm nền.** PO trả lời OQ-15: *"antigravity có hệ thống routine"*. Đã kiểm chứng tài liệu Antigravity (2026-12-13): `/schedule` hỗ trợ timer một lần và **cron 5-field** lặp lại, chạy nền trong **chính conversation hiện tại** (có `MaxIterations`, `IsDaemon`). **Các surface LOCAL (App / CLI / IDE extension) kết nối được MCP HTTP chạy local** — `http://127.0.0.1:8200/mcp` (Streamable HTTP); config ở `~/.gemini/config/mcp_config.json` (global) hoặc `<workspace>/.agents/mcp_config.json` (workspace). ⇒ **Mọi routine cần chạm studio dùng `/schedule` local** (đọc metrics, rà soát chiến lược, xử lý `agent_tasks`). **`/automation` (cloud "Remote Agents") KHÔNG dùng** cho việc cần studio local: nó chạy trong môi trường cloud của Google, không có đường cloud→local tới server bind `127.0.0.1`, automation mới mặc định **paused**, và mọi hành động cần approval ở chế độ unattended bị **auto-deny** (`Deny > Ask > Allow`). |
| **D-60** | **KHÔNG có provider ảnh dự phòng. Hết quota ảnh → tập `blocked` với `blocked_reason='image_quota_exceeded'`, chờ quota hồi rồi làm tiếp.** PO trả lời OQ-16: *"antigravity đợi qouta hồi rồi làm tiếp"*. ⇒ `blocked` là trạng thái **TẠM THỜI, resume được** — không phải fail vĩnh viễn. Scene chưa có ảnh = `pending` (không phải `failed`). Studio không tự sinh ảnh thay bằng provider nào (D-52, D-58). |
| **D-61** | **Agent nộp ảnh qua MCP bằng BYTES** (base64) — không gửi path, không gửi prompt để studio gọi API ảnh. PO trả lời OQ-17: *"Gửi bytes"*. ⇒ Studio không cần biết API ảnh của agent, không cần quyền đọc filesystem của agent. |

#### 2.7.4 Quyết định vòng 5 — nguồn ảnh Mode A + flowkit cập nhật

| # | Quyết định |
|---|---|
| **D-62** | **MODE A: TOÀN BỘ ẢNH ĐI QUA GOOGLE FLOW.** PO chốt (vòng 5): *"mode A là toàn bộ ảnh đi qua google flow"*. ⇒ **Nguồn ảnh KHÔNG còn thống nhất 2 mode** — nó **tách theo mode**: Mode A sinh ảnh trong studio (Flow image API, pool quota Google account riêng); Mode B sinh ảnh ở agent (Nano Banana 3 của Antigravity) rồi nộp qua MCP. **Đây là đảo chiều trực tiếp của D-57.** |
| **D-63** | **D-57 vẫn giữ cho MODE B.** Mode B (code-driven animation) giữ nguyên: agent sinh ảnh → nộp bytes qua MCP (D-56, D-61). ⇒ **OQ-18 được chốt theo lựa chọn (c)-biến-thể**: *theo mode*, không phải *theo tập*. Không cần cờ `image_source` per-episode — mode đã quyết định sẵn nguồn ảnh. |
| **D-64** | **Flowkit là hạ tầng của Mode A, đã cập nhật lên upstream `v1.3.1`.** Xem §2.14. Hệ quả cho budget model: **Mode A có 2 loại hao tài nguyên** — quota ảnh Flow (Nano Banana, theo Google account) + credit video Flow (1 credit/giây). Mode B chỉ hao quota ảnh Antigravity. |
| **D-65** | **QC: AGENT là người quyết định cuối cùng.** PO: *"agent quyết . phải xây rubric trước"*. Trước khi agent quyết được, phải **có rubric** (bộ tiêu chí chấm sáng tạo viết ra, không phải heuristic mơ hồ). Studio chấm phần cơ hế (5 dimension, ngưỡng 8.0/10) là **dữ liệu đầu vào** cho agent, không phải quyền phủ quyết. |
| **D-66** | **VƯỢT 30% RE-RENDER VẪN LÀM TIẾP.** PO: *"vượt 30% vẫn tiếp tục làm . để thu thập dữ liệu vì sao bị chấm hỏng"*. ⇒ **30% KHÔNG còn là ngưỡng chặn** — nó là **mức bình thường (baseline)** để so sánh. Vượt 30% → **ghi log + tiếp tục**, không dừng. Mục đích: thu thập dữ liệu lỗi để cải thiện hướng dẫn prompt, giảm tỉ lệ vượt ở các tập sau. |
| **D-67** | **AGENT đánh dấu scene trượt, STUDIO đếm.** Agent có vision → xem clip → đánh dấu scene lỗi qua MCP. Studio giữ bộ đếm tổng thời lượng re-render, ghi log, và **không** tự chặn. (Code hiện chưa có cơ chế tracking re-render — `app/repository.py` không có bảng/cột đếm lượt render.) |
| **D-68** | **MODE B: ẢNH LÀ NGUYÊN LIỆU, KHÔNG PHẢI KHUNG HÌNH.** PO: *"mode B chúng ta có ảnh được sinh bởi agent trong antigravity . và ảnh đó là ảnh nguyên liệu để diễn ra 1 tập"*. ⇒ **KHÔNG cần 225 ảnh khung hình/tập**. Mode B dùng **bộ nhân vật + bộ nền tái dùng**, ghép bằng code thành từng scene. ⇒ **OQ-09 (quota ảnh Antigravity) giảm mạnh** — chỉ còn số ảnh của bộ nhân vật + bộ nền, không nhân với số scene. |
| **D-69** | **ẢNH MODE B SINH RA CÓ NỀN TRONG SUỐT THẬT.** Agent dùng **Nano Banana 3** (`gemini-nano-banana-3`, API `v1beta`) với `response_format.background` kiểu `image` + `mime_type` là `image/png` → **RGBA PNG thật**. Đã verify qua tài liệu Google AI Studio: Nano Banana 3 hỗ trợ `background`: `transparent` / `opaque` / `auto`, **object segmentation** (tách vật thể ra PNG trong suốt, giữ chi tiết viền tóc/lông/kính), và **layer decomposition** (tách 3–6 lớp: Layer 0 = nền đã inpaint, Layers 1..N = từng nhân vật trên nền trong suốt). ⇒ **Không cần tách nền thủ công, không cần rembg, không cần chromakey.** Lưu ý kỹ thuật: cảnh báo prompt tránh nói "checkerboard"/"white background"/"solid background" (tạo viền rác); khi tính bounds coi `alpha < 16` là rỗng. |
| **D-70** | **FLOWKIT KHÔNG PHẢI ĐƯỜNG DUY NHẤT.** PO: *"flow kit chỉ là 1 option"*. `app/media.py` đã có sẵn 6 mode qua `configured_media_provider()`: `flowkit`, `canvas_cdp`, `google_flow_cdp`, `kira_api`, `google_veo`, `not_configured`. ⇒ Mọi quyết định về ảnh/video Mode A phải được viết theo dạng **"studio gọi provider ảnh qua interface"**, không hard-code Flow. Flow là provider **mặc định** vì đã cấu hình, không phải provider **duy nhất**. (Lưu ý: `kira_api` đã bị loại theo D-22 — Kira AI lỗi thời.) |
| **D-71** | **CÓ LỚP CONFIG TRUNG GIAN: `config/strategy.yaml` + bảng `project_strategy`.** PO đồng ý. `config/strategy.yaml` = mặc định toàn cục, version trong Git (rollback bằng Git). Bảng `project_strategy` trong SQLite = ghi đè theo từng Project. Thứ tự đọc: **YAML trước, DB đè sau**. (Repo hiện **chưa có** `config/` và **chưa có** bảng `project_strategy` — cần tạo.) |
| **D-72** | **9:16 SHORT CÓ NARRATION RIÊNG DO AGENT VIẾT.** Không cắt lại lời bản 16:9, không chỉ hình + nhạc. Agent viết lời riêng cho bản dọc (hook phải mạnh hơn, nhịp hợp dọc). ⇒ Tốn thêm 1 lượt viết cho mỗi tập, cần cửa duyệt riêng trong pipeline. |
| **D-73** | **MODE B: AGENT TỰ TẠO TEMPLATE MỚI, STUDIO GIỮ HỢP ĐỒNG.** PO: *"agent sinh trong lúc làm và test cái template đấy . và nhiều template khác . cái nào có phản hồi tốt hơn thì dùng . nhưng tôi không muốn dùng template trong cái skill tôi đưa vì tôi muốn sáng tạo ra 1 template mới phù hợp với dự án này"*. ⇒ (a) **KHÔNG dùng template của claude-animation-skills** — chỉ mượn kỹ thuật `spec` → `template` → `render`, tự tạo template riêng cho dự án này (D-40, D-21 giữ nguyên); (b) template lưu ở **`templates/mode_b/`**, version trong Git; (c) **studio giữ HỢP ĐỒNG** (schema `spec.json`, tên layer, quy tắc compose, bộ test chung) để mọi template tương thích và so sánh được — agent tự do viết *phần trình bày*. |
| **D-74** | **TIÊU CHÍ CHỌN TEMPLATE = RETENTION YOUTUBE THẬT.** PO: *"chỉ đo bằng retention YouTube thật"*. Trong lúc **chưa có YouTube Data API** (OQ-02 deferred) → agent vẫn sinh nhiều template và **test sàng lọc bằng quality gate của studio** (điểm QC, visual variety, prompt quality) để loại cái hỏng, nhưng **chưa kết luận cái nào tốt hơn** cho tới khi có retention thật. |
| **D-75** | **RUBRIC: AGENT ĐỀ XUẤT, PO DUYỆT MỘT LẦN.** PO chọn phương án này cho OQ-19. ⇒ Agent viết bộ tiêu chí chấm sáng tạo (kèm cách chấm) → PO duyệt **một lần** → rubric nằm trong `docs/product/AGENT_RUNBOOK.md`, version trong Git. Sau đó agent tự chấm theo rubric mỗi tập, **không cần PO can thiệp**. Rubric là **điều kiện tiên quyết** — chưa có rubric thì agent chưa có quyền quyết QC (D-65). **✅ PO ĐÃ DUYỆT 2026-12-14** — bản chuẩn ở `docs/product/agents/qc.md` §4 (vị trí chuẩn hoá theo D-92), bản máy đọc ở `app/qc_rubric.py`. Điều kiện tiên quyết D-65 **đã thỏa** ⇒ vai trò QC có quyền quyết pass/fail sáng tạo. |
| **D-76** | **STUDIO GIỮ "TÊN LỚP + QUY TẮC COMPOSE + LỖI"** cho template Mode B. PO chọn mức ràng buộc này cho OQ-20. ⇒ Hợp đồng gồm: (a) **tên lớp** cố định (`background`, `character`, `foreground`); (b) **quy tắc compose** (lớp nào trước/sau, ai được chuyển động); (c) **định nghĩa lỗi** khi thiếu lớp. Agent tự do viết phần trình bày, transition, camera move, hiệu ứng bên trong khung này. ⇒ **Không** đặt schema `spec.json` đầy đủ (sẽ giới hạn agent, mâu thuẫn D-73). |
| **D-77** | **VISUAL UNIVERSE: GIỮ BẰNG THỰC NGHIỆM, KHÔNG ÉP TOKEN.** PO trả lời OQ-21: *"vì test nhiều và tìm ra cái hiệu quả và dùng"*. ⇒ **KHÔNG** áp lớp style chung bắt buộc, **KHÔNG** đặt gate so sánh ảnh tham chiếu. Thay vào đó: agent tạo nhiều template → test → đo retention thật (D-74) → **cái nào hiệu quả thì dùng**. D-31 (Mode B phải gần giống Mode A, không slideshow generic) được xử lý **bằng đo lường thực nghiệm**, không bằng ràng buộc code. ⇒ Rủi ro được chấp nhận có chủ đích: có thể mất visual universe nếu agent tạo template lệch style. |
| **D-78** | **YOUTUBE API: TÔI DỰNG CODE, PO CẤP KEY SAU.** PO chọn phương án này cho OQ-22. ⇒ Tôi dựng sẵn phần đọc metrics + OAuth flow (chỗ đã có sẵn: `NIGHTMARE_YOUTUBE_CLIENT_ID` / `_SECRET` trong `app/providers.py:75-76`), PO cấp credential sau. **Chưa tốn tiền lúc này.** ⇒ D-74 (tiêu chí chọn template) bị **chặn** cho tới khi có credential — trong lúc đó agent vẫn test sàng lọc bằng QC nội bộ. |
| **D-79** | **BỘ NHÂN VẬT + BỘ NỀN MODE B TÁI DÙNG THEO PROJECT.** PO chọn phương án này cho OQ-23. ⇒ Bám D-05 (protagonist cố định, không AI đổi ngoại hình). Sinh 1 lần cho mỗi Project, dùng lại cho mọi tập của Project đó. Gợi ý số lượng (chưa chốt, xem OQ-24): 1 protagonist + 2–3 nhân vật phụ + 3–5 nền. ⇒ quota ảnh Antigravity cho Mode B **gần như không phụ thuộc số scene**. |

### 2.7.x Quyết định mới (vòng 7, 2026-12-14)

#### 2.7.x.1 Thế giới nhân vật & trí nhớ xuyên tập

| # | Quyết định |
|---|---|
| **D-80** | **THẾ GIỚI MODE B: 1 PROTAGONIST + 1 PHẢN DIỆN CHÍNH + 10 NHÂN VẬT PHỤ.** PO trả lời OQ-24: *"1 thế giới xoay quanh 1 nhân vật chính và 1 phản diện chính + 10 nhân vật phụ cùng mối quan hệ giữa họ"*. ⇒ **Đóng OQ-24.** Bộ ảnh Mode B = **12 nhân vật** (1 + 1 + 10) + **bộ nền tái dùng**. Đây là bộ **nhân vật có hồ sơ**, không phải bộ ảnh trang trí — mỗi nhân vật có quan hệ, kiến thức, trạng thái. Bám D-05 (protagonist cố định). Bộ nền: **số chưa chốt** (D-81). |
| **D-81** | **BỘ NỀN MODE B: SỐ CHƯA CHỐT — ĐO SAU TẬP ĐẦU.** OQ-24 đóng một nửa: PO chốt con số nhân vật (D-80) nhưng **không** chốt con số nền. ⇒ Gợi ý 3–5 nền, nhưng **để agent đề xuất theo nhu cầu truyện** rồi chốt sau tập Mode B đầu. Vì bộ nền tái dùng theo Project (D-79) nên con số này **không nhân theo số scene** — rẻ, không chặn. |
| **D-82** | **MỖI NHÂN VẬT CÓ HỒ SƠ RIÊNG, LƯU VÀ NẠP LẠI QUA CÁC TẬP.** PO: *"agent viết truyện phải nạp và lưu lại các trải nghiệm của nhân vật chính và phản diện chính + các nhân vật khác thông qua các tập . không thể để tập a nhân vật chính đã gặp 1 vụ xong tập B thì lại không nhớ ra vụ đó nữa"*. ⇒ **Đây là lỗi thiết kế đã được gọi tên, không phải đề xuất.** Vấn đề gốc: `canon_entries` (DOMAIN_MODEL §2.16) là **append-only theo tập** — đọc hết để viết tập sau sẽ **vỡ context** sau vài tập. ⇒ Tách **2 loại trí nhớ**: (a) **canon theo tập** (hồ sơ có thứ tự, giữ để truy vết); (b) **digest nhân vật** (trạng thái hiện tại của từng nhân vật, **thay thế** chứ không cộng thêm). Xem D-83, D-84. |
| **D-83** | **DIGEST NHÂN VẬT — NGUỒN SỰ THẬT KHI VIẾT TẬP MỚI.** Mỗi nhân vật có **một** digest: trạng thái hiện tại, kiến thức, quan hệ, bí ẳn liên quan, chỗ bị tổn thương, vật phẩm đang giữ. Agent đọc digest (nhỏ, cập nhật mỗi tập) thay vì đọc toàn bộ canon (lớn, append-only). ⇒ **Agent viết tập B dựa trên digest đã cập nhật sau tập A** ⇒ không thể "quên" chuyện đã xảy ra, vì trạng thái đó nằm trong digest chứ không nằm trong lịch sử. Cơ chế: `CharacterDigestEntry` (DOMAIN_MODEL §2.23). |
| **D-84** | **MỖI MỤC DIGEST GHI 4 THÀNH PHẦN — "GẶP GÌ · VÌ SAO GẶP · KẾT QUẢ RA SAO · Ở ĐÂU".** PO: *"người sẽ đi tìm và đọc xem nó đã gặp chuyện gì trước đây . agent có thể làm theo kiểu là note ra đoạn nào ở đâu gặp gì ngắn gọn để sau tìm lại đúng chỗ đó . kiểu viết ra gặp gì , vì sao gặp và kết quả ra sao"*. ⇒ Mỗi entry ghi: (a) **`event`** — đã gặp chuyện gì (ngắn gọn, 1–2 câu); (b) **`cause`** — vì sao xảy ra (động cơ / hoàn cảnh); (c) **`outcome`** — kết quả ra sao (còn nguyên / đã đổi / đã chết / chưa giải); (d) **`where`** — ở đâu: `episode_id` + `scene_numbers` + con trỏ về canon entry. ⇒ **Đọc digest = đọc 4 trường này**, không phải đọc lại cả tập. Đây là **bản chất của trí nhớ nhân vật** — giống cách người viết ghi chú: *"tao gặp X ở chương 3, vì lý do Y, nên Z"*. |
| **D-85** | **DIGEST CÓ 2 TẦNG: ENTRY `current` (đọc) + ENTRY `superseded` (tra lại).** Vì D-84 ghi kèm "ở đâu", entry cũ vẫn **cần giữ** để sau này tra lại đúng chỗ (PO: *"để sau tìm lại đúng chỗ đó"*). Nhưng đọc hết entry của 12 nhân vật × N tập thì vỡ context — đúng lỗi gốc (D-82). ⇒ `status`: mỗi tập, entry có trạng thái đổi thì entry cũ → `superseded`, entry mới → `current`. **Đọc mặc định chỉ `current`** (nhỏ, gọn). **Tra lại chi tiết** (khi cần viết hồi tố / callback) → đọc `superseded` theo `episode_id`/`scene_numbers`. ⇒ Cả hai nhu cầu đều phục vụ, context vẫn nhỏ. |
| **D-86** | **DIGEST ĐƯỢC VIẾT LẠI TỪ CANON, KHÔNG TỰ THÊM.** Sau mỗi tập `published`: agent sinh canon entries (append-only) **và** viết digest entries. Digest là **hình chiếu** của canon, không phải nguồn độc lập ⇒ không thể mâu thuẫn với canon. Điểm kiểm: mỗi digest entry phải truy được về ≥1 canon entry (`source_episode_ids` + `source_scene_numbers`). ⇒ Không có "trí nhớ ma" — thứ gì không có trong canon thì không được xuất hiện trong digest. |


#### 2.7.x.2 Multi-agent — tách agent

| # | Quyết định |
|---|---|
| **D-87** | **CHIA AGENT THEO VAI TRÒ, KHÔNG THEO GIAI ĐOẠN.** PO: *"runbook đang làm thì nó bị sao nhỉ ? 1 agent làm quá nhiều việc . chia thành nhiều agent mỗi agent load 1 việc sẽ tốt hơn"*. ⇒ **Đúng, runbook hiện tại gộp 8 vai trò vào 1 cửa sổ** (`AGENT_RUNBOOK.md` §1): chủ đề · viết lời · storyboard · sinh ảnh · thumbnail/title/desc · phán đoán chất lượng · điều khiển pipeline · đọc metrics đổi chiến lược. 8 context khác nhau gộp chung → vừa tốn token vừa đẻ nhiễu chéo. ⇒ Chia thành **6 vai trò**, mỗi vai trò **1 context riêng**, chuyển sản phẩm qua **MCP** (D-55) — **không** truyền context qua chat. Xem D-88. |
| **D-88** | **6 VAI TRÒ AGENT.** (1) **Orchestrator** — chọn chủ đề, điều phối, quyết định cuối, đọc metrics đổi chiến lược. (2) **Narrator** — viết lời, đọc digest nhân vật (D-83) + canon liên quan. (3) **Director** — chia storyboard, gán `shot_type`/`beat`/`mood`, dựng prompt ảnh. (4) **Artist** — sinh ảnh (Nano Banana 3, RGBA PNG) + bộ nhân vật/nền của Project (D-80). (5) **QC** — chấm sáng tạo theo rubric (D-75), đánh dấu scene trượt. (6) **Publisher** — thumbnail/title/desc/tags, đóng gói, lên lịch. ⇒ **Ranh giới bất di bất dịch:** chỉ Orchestrator được đọc metrics và đổi chiến lược; chỉ QC được quyết pass/fail sáng tạo; **không vai trò nào tự ý đổi lore/protagonist/art_direction** (I-5). Mỗi vai trò **load đúng 1 loại việc** → context nhỏ, chất lượng cao hơn. |
| **D-89** | **MỖI VAI TRÒ LÀ 1 AGENT CHẠY ĐỘC LẬP, GIAO TIẾP QUA MCP.** Không phải 1 agent gọi sub-agent (vẫn chung context). Mỗi vai trò là **một phiên agent riêng** với prompt riêng, đọc trạng thái qua MCP, ghi kết quả qua MCP. ⇒ Cùng cơ chế `agent_tasks` (D-55/R-AGT-08) mà runbook đã mô tả: studio ghi task → vai trò tương ứng `claim` → làm → nộp kết quả → studio ghi. ⇒ Đây là **cơ chế sẵn có**, không phải hạ tầng mới. |
| **D-90** | **CHUỖI VAI TRÒ = WORKFLOW CỐ ĐỊNH, KHÔNG PHẢI MẾ XÓC.** Luồng: Orchestrator → Narrator → Director → Artist → (render) → QC → Publisher. Mỗi vai trò nhận **input từ vai trò trước** (qua MCP), **không** đọc trực tiếp output của vai trò khác. ⇒ **Hai điều kiện thoát vòng lặp:** (a) QC trượt → **về lại vai trò có lỗi** (Narrator nếu lỗi lời, Director nếu lỗi storyboard, Artist nếu lỗi ảnh) — **không** về lại Orchestrator; (b) tổng re-render vượt 30% → **ghi log + tiếp tục** (D-66). ⇒ **Vòng lặp học chiến lược** (đọc metrics) thuộc **Orchestrator**, chạy ở **chu kỳ riêng**, không nằm trong chuỗi sản xuất. |
| **D-91** | **KHÔNG CÓ VAI TRÒ NÀO TỰ GIAO VIỆC CHO NHAU.** Agent **không** gọi agent (giữ đúng D-55: studio không gọi agent, và theo cùng nguyên tắc — agent không gọi agent). Điều phối **thuộc Orchestrator** (vai trò duy nhất được quyền khởi tạo vai trò khác) **và** thuộc `agent_tasks` (studio đẩy việc vào hàng đợi, vai trò tự `claim`). ⇒ Không phát sinh "agent gọi agent" ẩn, không phát sinh chi phí token không kiểm soát. |
| **D-92** | **MỖI VAI TRÒ CÓ PROMPT RIÊNG, LƯU TRONG REPO.** Tách `AGENT_RUNBOOK.md` thành: (a) `AGENT_RUNBOOK.md` — **Orchestrator** + nguyên tắc chung + chuỗi vai trò; (b) `docs/product/agents/<role>.md` — **prompt riêng cho từng vai trò** (Narrator, Director, Artist, QC, Publisher). Mỗi file mô tả: vai trò, input nhận qua MCP, output nộp qua MCP, cấm làm gì, tiêu chí tự chấm. ⇒ Ranh giới "không sửa source, không đụng DB, không đọc log rác" (D-55) áp dụng cho **mọi** vai trò. **Rubric QC: bản chuẩn nằm ở `docs/product/agents/qc.md`** (vì QC là vai trò duy nhất dùng nó) — `AGENT_RUNBOOK.md` chỉ **trỏ tới**, không chép lại (tránh 2 nơi lệch nhau). *(Làm rõ D-75: "nằm trong `AGENT_RUNBOOK.md`" được hiểu là "nằm trong bộ tài liệu runbook của repo, version trong Git" — vị trí chuẩn hoá là file của vai trò QC.)* |

#### 2.7.x.3 HyperFrames — xác nhận contract thật

| # | Quyết định |
|---|---|
| **D-93** | **HYPERFRAMES CLI ĐÃ CÀI, CONTRACT ĐÃ XÁC MINH BẰNG CHẠY THẬT.** PO: *"(a) Cài HyperFrames cli như thiết kế gốc , cho vào path"*. ⇒ Đã làm: `npm install -g hyperframes` → **v0.10.41** (`heygen-com/hyperframes`, github.com/heygen-com/hyperframes). Đã vào PATH (`C:\Users\minhd\AppData\Roaming\npm\hyperframes.ps1`). `hyperframes doctor` → ✓ Node v24.20.0 · ✓ FFmpeg 9.0.1 · ✓ Chrome headless-shell · ✓ 4 check bắt buộc pass. Smoke test thật: `init --example blank` → `render` → **mp4 27.6 KB ra đúng**; `check` pass. ⇒ **Đóng điều kiện "HyperFrames CLI cài + xác nhận contract"** (AC-D-02). |
| **D-94** | **CONTRACT HYPERFRAMES THẬT — "LỚP" CỦA TA KHÔNG PHẢI "LAYER" CỦA HYPERFRAMES.** Đọc `dist/docs/data-attributes.md` + `compositions.md` của package: composition = **file HTML** có `data-composition-id` (**bắt buộc**), `data-width`, `data-height`, `data-start`, `data-duration`; element media dùng `data-media-start` / `data-volume` / `data-fade-in` / `data-fade-out`; lồng nhau bằng `data-composition-src`; biến bằng `data-composition-variables` (mảng khai báo) + `data-variable-values` (object override) + `window.__hyperframes.getVariables()`. **`data-track-index` chỉ để hiển thị — runtime KHÔNG đọc, KHÔNG quyết định thứ tự vẽ** (phải dùng CSS `z-index`). ⇒ **"Lớp" của hợp đồng Mode B (D-76) = phần tử HTML có `data-start`/`data-duration` + `z-index` tăng dần**, không phải khái niệm layer sẵn có của HyperFrames. Contract của ta là **lớp trên HyperFrames**, không phải HyperFrames. |
| **D-95** | **TRƯỜNG BẮT BUỘC vs TUỲ CHỌN TRONG HỢP ĐỒNG TEMPLATE (đóng OQ-25).** Dựa trên contract thật (D-94) + D-76: **Bắt buộc** — (a) `background` (lớp nền, luôn có) · (b) `character` (≥1 lớp nhân vật; template chỉ có nền thì không phải template tập) · (c) mỗi lớp: `data-start` + `data-duration` + `z-index` · (d) `data-composition-id` + `data-width` + `data-height` trên composition gốc. **Tuỳ chọn** — `foreground` (lớp che phía trước) · `camera` (camera move) · `transition` · `motion` (chuyển động từng lớp) · `fx` · `audio` (`data-volume`/`data-fade-*`) · `variables`. ⇒ **Studio validate đúng 4 điều kiện bắt buộc + thiếu lớp → fail rõ ràng** (D-76 c). |

### 2.8 Hệ quả suy ra vòng 3 (inference — cần PO xác nhận khi review)

| # | Suy ra | Nguồn |
|---|---|---|
| **I-13** | **Publish tự động không cần agent online.** Agent chuẩn bị trọn gói publish (title, description, thumbnail, thời điểm lên lịch) tại thời điểm sáng tạo; studio thực thi upload đúng giờ. ⇒ D-36 (lịch đăng tự động) vẫn giữ được trong mô hình mới. | D-54, D-55 |
| **I-14** | **Vòng lặp học (metrics → đổi chiến lược → tập sau) CẦN agent online.** Đây là **rủi ro lớn nhất** của mô hình mới: nếu agent chỉ sống trong một phiên Antigravity tương tác, thì "AI tự điều chỉnh" (D-35) không tự chạy được. → Đã chốt ở D-59 (giới hạn: routine bám phiên local). | D-23, D-35, D-51 |
| **I-15** | **Stage `rewrite`/`storyboard` cũ trong `app/jobs.py` (gọi 9Router) thành code chết.** Thay bằng MCP tool `save_script` / `save_storyboard` do agent gọi. Bảng `jobs` giữ lại **chỉ các stage cơ học**: video, audio, mix, assemble, publish. | D-52, D-53 |
| **I-16** | **QC tách đôi.** Agent phán đoán phần **sáng tạo** (hình, nhịp, kịch bản, chất lượng câu chuyện) — nó có vision và hiểu ý đồ. Heuristic blind của studio (`app/quality_gate.py`) chỉ kiểm tra phần **cơ học** (độ dài, loudness, clip ≤10s, file tồn tại, tỉ lệ đúng). Hạn mức re-render 30% áp cho phần agent đánh dấu trượt. | D-46, D-51 |
| **I-17** | ~~Do ảnh thống nhất do agent sinh, quota ảnh là hạn mức chung của cả hai mode~~ → **ĐÃ HỦY Ở VÒNG 5 (D-62)**: ảnh **tách theo mode**. Mode A dùng quota ảnh **Flow** (Nano Banana, theo Google account) + credit video Flow; Mode B dùng quota ảnh **Antigravity** (~225 ảnh/tập). ⇒ **Không còn hạn mức ảnh chung**; OQ-09 chỉ còn liên quan **Mode B**. | D-56, D-57, **D-62** |
| **I-18** | **OQ-15 đã chốt theo hướng H2, có xác minh.** Antigravity **có** cơ chế trigger: `/schedule` cron trong phiên **local** (D-59). Studio ghi việc vào hàng đợi `agent_tasks`; routine cron đọc và xử lý. Hệ quả **phải nói thẳng với PO**: "AI tự cải thiện" (D-35) **đã lên lịch** (cron) nhưng **vẫn bám phiên** — không chạy lúc 2h sáng nếu không còn phiên Antigravity local. H1 (agent tự thức dậy độc lập phiên) **không khả thi** với  cloud (không chạm được studio local) ⇒ coi như đã loại trừ. H3 (chỉ áp dụng ngưỡng, không suy luận) giữ được phần publish/QC tự động nhưng mất khả năng đổi chiến lược. | D-51, D-55, D-59, I-14 |
| **I-19** | **Sự phân đôi local/cloud của Antigravity là ràng buộc kiến trúc, không phải chi tiết phụ.** `/schedule` (cron) chạy **trong phiên local** ⇒ gọi được MCP studio local ⇒ vòng học tự động chạy được *khi còn phiên local mở* — và đã **lên lịch**, không cần user thao tác tay. `/automation` chạy **trong cloud** ⇒ không chạm được studio local ⇒ **không** dùng cho bất kỳ routine nào cần studio. Hệ quả thẳng cho PO: *"AI tự cải thiện"* vẫn **bám phiên**, nhưng chỉ cần giữ một phiên Antigravity local sống — không cần người dùng thao tác. | D-59, I-14 |

### 2.9 Ảnh hưởng tới các quyết định cũ

| Quyết định cũ | Ảnh hưởng |
|---|---|
| **D-30** (Mode B = agent viết code) | **Giữ, nhưng đọc lại:** giờ "agent" ở đây chính là Antigravity — nó vừa viết lời vừa viết `spec.json`. Studio chỉ render. |
| **D-39** (Mode B lấy ảnh từ Nano Banana 3 của Antigravity) | **Giữ, nhưng cơ chế đổi:** không phải studio gọi API ảnh — mà **agent tự sinh rồi nộp vào**. Xem D-56. |
| **D-49** (MCP là tool surface chính) | **Nâng lên D-55**: MCP giờ là *giao diện duy nhất*, không chỉ là "chính". |
| **D-53 về `agy -p`** | Chặn đường gọi CLI từ studio. Nhưng **không** chặn việc dùng Antigravity như một ứng dụng mà agent điều khiển tương tác. |

### 2.10 Ranh giới config vs code (trả lời câu hỏi con của OQ-05)

> Câu hỏi của PO: *"nếu là đổi chiến lược video thì có cần đổi không? nó thuộc config hay gì?"*

**Trả lời: phần lớn chiến lược video KHÔNG cần đổi code — nó là giá trị config.**

Quy tắc phân loại (áp dụng khi Agent muốn đổi chiến lược):

| Loại thay đổi | Nơi đặt | Ai ghi | Ví dụ |
|---|---|---|---|
| **Giá trị** — có thể diễn đạt bằng một con số/enum | **config** (`.env` + `config/strategy.yaml` + bảng `project_strategy` trong DB) | Agent tự ghi, log + rollback được | pacing, target duration, model id, QC threshold, format bật/tắt, cadence publish, trọng số chủ đề, prompt template |
| **Hành vi** — cần logic mới | **code** | Agent sửa, nhưng bắt buộc: commit trên branch + test xanh + decision log | provider mới, thuật toán mix mới, template Mode B mới, cơ chế QC tự động |

**Quy tắc vận hành (đề xuất, suy ra từ D-48):**
1. Nếu một thay đổi chiến lược có thể thành **một dòng config** → nó **phải** là config. Không được nhét số vào code.
2. Agent sửa code được, nhưng mọi lần sửa phải để lại: branch riêng, test xanh, `agent_decisions` ghi lý do + evidence.
3. Có một **lớp trung gian bắt buộc**: `config/strategy.yaml` (chưa tồn tại) + bảng `project_strategy` — đây là chỗ **duy nhất** Agent được phép ghi chiến lược theo Project. `.env` chỉ để hạ tầng (model id, port, key), không để chiến lược nội dung.
4. Code chỉ đọc config; **không** có hằng số chiến lược nằm trong code để Agent "tự chỉnh" được.

> **Ghi chú:** mục 3 là **inference** (chưa có trong handoff, PO chưa trả lời trực tiếp). Cần PO xác nhận khi review.

### 2.11 Hệ quả suy ra (inference — cần PO xác nhận khi review)

| # | Suy ra | Nguồn |
|---|---|---|
| **I-01** | Không còn khái niệm "user approves" trong workflow. `reviews` chuyển thành log có actor (`agent` / `user`), và mọi `awaiting_*` state trở thành state tự tiến. | D-24 |
| **I-02** | Vẫn cần **kill switch + budget cap** (giới hạn credit/ngân sách mỗi tập, giới hạn số publish/tuần). Đây là chốt chặn an toàn, không phải approval gate. | D-35, D-36 tự động + tiền thật |
| **I-03** | "Góp ý qua phân tích của AI agent" ⇒ cần kênh feedback văn bản từ người dùng vào Agent, Agent tự quyết định mức độ ưu tiên. | D-23 |
| **I-04** | ~~Mode B cần nguồn ảnh **không phải Google Flow**~~ → **đã chốt**: Nano Banana 3 của Antigravity (D-39). | D-19, D-30, D-39 |

### 2.12 Hệ quả suy ra vòng 2 (inference — cần PO xác nhận khi review)

| # | Suy ra | Nguồn |
|---|---|---|
| **I-05** | Trần credit/tập = target_duration × (1 + 30%) × 1 credit/s ≈ **~1170 credit** cho tập 15 phút. Nên lưu `budget_cap` theo Project và **chặn trước** khi vượt. **↺ Vòng 6 (D-66): con số 30% trong trần này là dự phòng tính toán, KHÔNG phải ngưỡng chặn re-render.** | D-43…D-45 |
| **I-06** | "1 credit/giây" là **đơn giá Mode A (Google Flow)**. Mode B không tốn credit/giây này → **ngân sách Mode B tính bằng quota ảnh Antigravity**, khác đơn vị. Cần 2 budget model tách biệt. | D-41, D-44 |
| **I-07** | Vì 9:16 là hậu kỳ cắt từ clip 16:9 → **không tốn thêm credit video**, chỉ tốn compute reframe. Nên "30% re-render" tính trên 16:9 là đủ. | D-47, D-45 |
| **I-08** | Re-render 30% phải **có cơ chế chọn cảnh**: để đạt 30% mà không vượt, cần quality gate trả về **danh sách scene trượt** (số thứ tự ưu tiên), không chỉ điểm tổng. `app/quality_gate.py` hiện trả điểm 5 dimension — cần mở rộng thành per-scene. | D-45, D-46 |
| **I-09** | Antigravity là runtime chính ⇒ **MCP server phải chạy được headless** (không phụ thuộc terminal của user) để Agent tiếp tục làm việc khi user đóng máy. | D-39, D-49 |
| **I-10** | "Agent tự quyết định bật/tắt format" (D-37) giờ có phạm vi hẹp: chỉ 2 format, và bật/tắt **9:16** là hành vi được phép; 16:9 là bản chính, **luôn bật**. | D-47 |
| **I-11** | Vì Agent được sửa code (D-48), cần **cơ chế bảo vệ**: agent_decisions ghi diff hash + branch; `pytest` phải chạy trước khi coi là "đã áp dụng". Không có cơ chế này thì Agent tự phá hệ thống. | D-48, D-23 |
| **I-12** | 9Router (LLM) hiện chạy ngoài repo (port 20128). Nếu Antigravity đóng vai trò LLM-orchestrator, cần chốt **LLM nào viết lời**: 9Router hay model của Antigravity. Chưa có bằng chứng Antigravity có API tương đương cho pipeline hiện tại. | D-39 |

### 2.13 Trả lời trực tiếp câu hỏi của PO về quota ảnh & mode "toàn bộ media bằng Google Flow"

> **PO hỏi (vòng 4):** *"Quota ảnh giờ là hạn mức CHUNG của cả 2 mode? có mode là tạo hoàn toàn media bằng google flow mà ???"*

**Trả lời (verified):**

1. **Đúng, quota ảnh Antigravity là hạn mức CHUNG của cả 2 mode** — vì sau D-57 cả Mode A lẫn Mode B đều lấy ảnh từ agent. Hết quota ảnh ⇒ **dừng cả tập** (D-60). Đây là điểm PO cảm nhận đúng.
2. **Nhưng có MỘT pool quota ảnh thứ hai, tách biệt: ảnh do Google Flow sinh.** FlowKit có endpoint `POST /api/flow/generate-image` (model `NANO_BANANA_PRO` / `NANO_BANANA_2` / `NANO_BANANA_2_LITE` / `BELUGA`, `count` 1–4, có reference image để giữ nhất quán nhân vật). Studio đã có sẵn provider gọi nó: `GoogleFlowKitMediaProvider.generate_image()` (`app/media.py:1877`). Pool quota này **theo Google account** và có **account rotation** — **không** dùng quota ảnh Antigravity, cũng **không** dùng credit video Flow (1 credit/giây).
3. ⇒ **Có, một mode "toàn bộ media bằng Google Flow" tồn tại trong code** — đó chính là đường ảnh của Mode A **trước D-57** (Flow sinh cả ảnh lẫn video). D-57 đã **bỏ** nó khỏi đặc tả (để 1 nguồn ảnh duy nhất, 1 visual universe), nhưng **code chưa xoá**.
4. **Đã chốt ở vòng 5 (OQ-18 → D-62/D-63):** PO chọn **"mode A là toàn bộ ảnh đi qua Google Flow"** ⇒ nhánh "Flow sinh ảnh" **được mở lại**, nhưng **gắn theo mode**, không phải theo tập. Bảng so sánh (lịch sử, vòng 4):

| Lựa chọn | Nội dung | Đánh đổi |
|---|---|---|
| **(a) Giữ D-57 thuần** | Ảnh **chỉ** từ agent. | 1 look, 1 pipeline, đơn giản nhất. **Không có đường vòng** khi quota ảnh agent cạn — tập chờ (D-60). |
| **(b) `image_source` theo tập** | `episodes.image_source ∈ {agent, flow}` — giá trị **config**, chọn lúc mở tập, **sau đó không đổi** (giống `production_mode`). Mặc định `agent`. | Có đường vòng dùng pool quota Flow khi quota agent cạn. Đổi: ảnh Flow (Nano Banana 2/BELUGA) **khác look** ảnh Nano Banana 3 của agent → phải chấp nhận 2 look trong cùng kênh, hoặc áp look-lock (dùng cùng model cho cả 2 nhánh). |
| **(c) Mode thứ 3 `flow-media`** | Ảnh + video đều do Flow sinh (đường cũ). | Đơn giản về mặt code (tái dùng nguyên đường cũ), nhưng phá D-57 và làm nguồn ảnh **không** còn thống nhất → Mode B mất ảnh dự phòng. |

> **Kết luận (vòng 5):** PO chọn hướng **(c)** — *mode thứ 3 / tách theo mode* — nhưng gọn hơn: **không thêm mode mới**, chỉ **đảo nguồn ảnh của Mode A** về Flow. Mode B giữ nguyên D-56/D-57/D-61. Hệ quả trực tiếp: **quota ảnh KHÔNG còn chung** (I-17 hủy), **Mode A có 2 pool quota** (ảnh Flow + credit video), **Mode B có 1 pool** (ảnh Antigravity).

**Điểm cần PO biết:** đây là quyết định *sản phẩm*, không phải *kỹ thuật* — nó quyết định có bao nhiêu "look" trên kênh và tập có kẹt được khi hết quota ảnh hay không.

### 2.14 Flowkit — cập nhật lên upstream (vòng 5, 2026-12-13)

> PO: *"flowkit giờ đã rất lỗi thời . phải cập nhật"*. Đã cập nhật `F:\truyen_ma\flowkit` lên upstream.

**Trạng thái trước:** local `main` = `d16a466` (PR #85 Omni 1.2 Flash, do PO tự merge từ `pr-85-tmp`). Upstream `origin/main` = `0ff5b5e`.

**Sau khi update:** local `main` = `7d4f1bc` (merge upstream). Kiểm tra tương thích: nội dung PR #85 **đã được upstream merge** (`ced08d3` → `origin/main`) nên không mất gì.

**Đã có gì mới (so với bản studio đang chạy):**

| Hạng mục | Trạng thái |
|---|---|
| Phiên bản | `v1.3.1` (`agent/main.py:124`) — transport `batchexecute` thay cho REST đã bị xoá (PR #49, −1043 dòng) |
| **Omni 1.2 Flash** | `macaron_cookie_{t2v,i2v,i2v_fl,r2v}_<N>s[_360p]`, **3–15s** bất kỳ giây nào — `omni_version="1.2"` trên cùng endpoint. T2V + first+last capture live 2026-11-06; i2v/r2v theo naming 1.1, đã verify bằng generation thật |
| **Multi-tab / multi-account routing** (PR #85) | Extension tự chọn tab Flow có `project_id` khớp request; tab `/u/<n>/` được prefix `/u/<n>` để không rơi về account mặc định |
| Image models | `BELUGA` (Nano Banana 2.1), `HARBOR_SEAL` (Nano Banana 2 Lite), `GEM_PIX_2`; `NANO_BANANA_2` → `BELUGA`. `NARWHAL` (Banana 2) **trả `[5]` NOT_FOUND** từ đầu tháng 10/2026 |
| Image aspect | `1`=vuông 1024² · `2`=9:16 768×1376 · `3`=16:9 1376×768 (đo từ JPEG header) |
| **Chưa port** | 4K/1080p upscale (**không có fallback**) · Veo r2v · Veo start+end chaining → tất cả fail loud bằng `UNSUPPORTED_ON_BATCH_API` |
| Credits | `GET /api/flow/credits` → `client.get_credits()` trên batch path **trả tier cấu hình sẵn, KHÔNG phải credit thật** ⇒ không dùng làm budget model |

**Tác động lên studio (đặc tả, chưa sửa code):**

| # | Vấn đề | Ảnh hưởng |
|---|---|---|
| 1 | Studio gọi `POST /api/flow/media-url` — **route này KHÔNG tồn tại** trong flowkit (`agent/api/flow.py` không có; chỉ có `GET /api/ext/media-url` ở `agent/main.py:356`, gated bởi `_DEBUG`) | Chỉ là **fallback** khi `generate-image` không trả url inline. Đường chính (`read_images` đọc signed CDN url từ payload) vẫn chạy ⇒ **không gãy**, nhưng nhánh fallback sẽ 404 nếu Flow không trả url inline |
| 2 | `NIGHTMARE_FLOWKIT_OMNI_VERSION=1.2` trong `.env` | Giờ **có tác dụng thật** (trước đó bị flowkit bỏ qua). Cần xác nhận account đã có Omni 1.2 trong UI |
| 3 | Multi-account routing của extension (PR #85) | Extension **tự chọn tab theo `project_id`** ⇒ cơ chế `rotate_to_next_account()` của studio (đổi `NIGHTMARE_FLOWKIT_PROJECT`) **tương thích hơn trước**, không còn tranh chấp session. Nhưng: studio đang gửi `project_id` theo từng request, extension khớp tab theo project đó ⇒ **phải mở tab Flow đúng project của account active**, nếu không sẽ rơi về tab đầu tiên (account sai) |
| 4 | `/api/flow/media-url` fallback + `_DEBUG` gate | Nếu flowkit bật `_DEBUG`, `GET /api/ext/media-url` sẽ trả `{url}` — studio có thể đổi fallback sang route này, **hoặc** bỏ hẳn fallback và bắt buộc `urls` inline |
| 5 | Cap 10s của studio vs Omni 1.2 cho phép 15s | **Giữ cap 10s** (AGENTS.md §4.7 — dự án cố ý không nâng). `omni_version=1.2` không thay đổi quy tắc này |
| 6 | `/api/flow/credits` không trả credit thật | Budget model của Mode A **không** dựa vào credits endpoint; phải dựa vào **giới hạn hành vi** (hết credit → `no_flow_credits`) + đếm `duration_s` đã tiêu |

**Test flowkit sau update:** `519 passed, 9 errors` — 9 lỗi là **thiếu dev-dependency `pytest-mock`** (fixture `mocker` không có), **không** liên quan merge. Cần `pip install pytest-mock` trong môi trường dev flowkit để xanh hoàn toàn.

### 2.15 Quyết định vòng 8 — kiến trúc nền tảng v2 (2026-12-14)

> **Nguồn:** PO duyệt toàn bộ đề xuất trong [`PLATFORM_ARCHITECTURE.md`](PLATFORM_ARCHITECTURE.md) và
> [`TTS_PROVIDER_SPEC.md`](TTS_PROVIDER_SPEC.md). PO trả lời: *"theo đề xuất. 10 là làm full như p6"*
> — tức mọi đề xuất được chấp nhận **trừ câu 10 (UI)**: UI làm **đủ 8 route như P6**, không thu về 3 màn.
>
> Nguyên nhân gốc của cả vòng này (PO): *"tôi không muốn kiến trúc kiểu code chặn 1 từ khoá nhất định"*
> và *"tts thì làm theo dạng provider API có thể cắm bất kỳ endpoint nào được không?"*.

#### 2.15.1 Luật nội dung phải là dữ liệu, không phải code

| # | Quyết định |
|---|---|
| **D-96** | **RULES-AS-DATA — KHÔNG MỘT TỪ KHOÁ NỘI DUNG NÀO TRONG CODE.** Mọi danh sách từ, regex, ngưỡng nội dung sống trong `config/rules/*.yaml` + `config/prompt/*.yaml`; code chỉ là **evaluator** (`RuleSet.load` / `evaluate` / `decide`). Mỗi luật có `id`, `severity` (`block`/`warn`/`log`), `scope`, `enabled`, `rationale`, `expires_at`. Sửa luật **không cần deploy code**; mọi vi phạm ghi bảng `rule_findings` (id luật + bằng chứng) để trả lời "vì sao bị chặn" bằng dữ liệu. **Port đủ 6 luật đang nằm trong code:** `app/validation.py:59` (victor/investigator), `:63-64` (costume), `:77-109` (29 từ cinema), `app/nanobanana_prompt_rules.py:143` (`_BEAT_KEYWORDS`), `app/systemone.py:41` (`_words`), `app/quality_gate.py:23` (`PASS_THRESHOLD`). |
| **D-97** | **RANH GIỚI INVARIANT vs POLICY.** Không phải mọi thứ đều thành config: **invariant vẫn là code** — clip ≤ 10s (AGENTS §4.7) · composition thiếu lớp `background`/`character` (D-95) · audio rỗng/silence · file không tồn tại · FK/DB constraint · `starting_frames` phải có row trước khi render. Quy tắc phân xử: *"nếu đổi giá trị đó mà hệ thống có thể sinh sản phẩm hỏng mà không ai biết"* ⇒ invariant (code); *"chỉ khác về thẩm mỹ/chất lượng"* ⇒ policy (config). Mục đích: spec không tự phá chính nó. |
| **D-98** | **`MOTION-001` HẠ XUỐNG `warn`.** Motion prompt thiếu từ chỉ chuyển động camera (danh sách 29 từ ở `app/validation.py:77-105`) **không còn fail cứng** — chỉ cảnh báo + ghi `rule_findings`. Lý do: clip vẫn ra, lỗi là thẩm mỹ; `block` hiện tại chặn storyboard vô ích. Danh sách từ chuyển vào `config/rules/motion_prompt.yaml`. |
| **D-99** | **`CHAR-001` GIỮ `block`, DANH SÁCH TRONG YAML.** Prompt có `victor`/`investigator` vẫn **bắt buộc** có `reference image` + 1 trong `coat`/`fur collar`/`vest`/`ring` (giữ mức chặn hiện tại) — nhưng danh sách từ nằm trong `config/rules/character_prompt.yaml` để tạo nhân vật khác không phải sửa code. `MOTION-002` (max 5000 ký tự, PO nâng từ 650 ngày 2026-12-30) giữ `block` vì đó là giới hạn API của Flow. |
| **D-100** | **AGENT CHỈ ĐƯỢC THÊM LUẬT `warn`/`log`.** Muốn thêm luật `severity: block` phải **PO duyệt**. Lý do: D-48 cho Agent sửa code, nhưng để Agent tự khoá đường sản xuất của chính nó là rủi ro không cần thiết. |

#### 2.15.2 Provider phải cắm được bằng khai báo

| # | Quyết định |
|---|---|
| **D-101** | **PROVIDER REGISTRY KHAI BÁO — `config/providers.yaml`.** Code chỉ có **3 adapter kind**: `openai_compatible` · `http_json` (JSON pointer + `submit`/`poll` cho dịch vụ bất đồng bộ) · `command` (CLI, tham số dạng argv có placeholder, không nối chuỗi shell). Thêm nhà cung cấp thứ N = **thêm block YAML**, không viết class. `limits.concurrency`/`rps`/`cooldown`/`cost` nằm trong registry, thay các hằng rải rác (`1800`, `5s`). **`fallback` mặc định RỖNG** — hết provider ⇒ lỗi/`blocked`, không tự nhảy sang nhà khác (khớp AGENTS §4.1, D-60). `nightmare providers verify <id>` chạy 1 request thật, lưu evidence `docs/testing/`. |
| **D-102** | **BỎ MẶC ĐỊNH SINH MEDIA GIẢ.** `NIGHTMARE_AUDIO_MODE` hiện mặc định `"deterministic"` (`app/audio.py:52`) và `DeterministicAudioProvider` sinh **pink noise** (`anoisesrc=c=pink`, `app/audio.py:300`) ⇒ thiếu một dòng `.env` là cả tập ra nhiễu mà **không có lỗi nào nổi lên**. Nay: **không còn giá trị mặc định** — thiếu cấu hình ⇒ lỗi tường minh lúc load. Class deterministic **giữ lại cho test**, chỉ chạy khi `NIGHTMARE_ALLOW_SYNTHETIC_MEDIA=1`, và loader từ chối khai báo nó làm provider chính. |
| **D-103** | **TTS LÀ PROVIDER CẮM ĐƯỢC — `config/tts.yaml`.** Bất kỳ endpoint nào (OpenAI-compatible, REST riêng trả base64/url, CLI local) cắm được bằng khai báo. Knob riêng của nhà cung cấp (`num_step`, `guidance_scale`, `language`) nằm ở `extra_body` của adapter, **không** nằm trong settings chung. Giọng (`voice_id`) là khái niệm **của config** = (adapter + params + dsp + limits) — code không chứa chuỗi `"mrkane"`. **v2: một giọng/tập**; nhiều giọng trong cùng tập (D-14) để **P3** (R-AUD-01) — kiến trúc `voices:` đã sẵn sàng. |
| **D-104** | **THAM SỐ TTS NẰM TRONG CONFIG, GIÁ TRỊ GIỮ NGUYÊN.** `max_words_per_request: 26` cho `mrkane` (đo trên GPU 4GB) · nghỉ 5s giữa request · DSP chain `warm_broadcast_v1` = chuỗi ffmpeg chép nguyên từ `scripts/regenerate-mrkane-warm-voiceover.py` (AGENTS §4.4: giá trị **không đổi**, chỉ chuyển chỗ khai báo) · cache `data/tts-cache/` (không commit, key = hash(text)+voice+params). Chunking cắt ở ranh giới câu, **không** cắt giữa từ. Audio rỗng/silence/implausible-duration ⇒ **lỗi ngay**, không đi tiếp. |

#### 2.15.3 Song song nhiều tập, stack, UI

| # | Quyết định |
|---|---|
| **D-105** | **SONG SONG THEO *TÀI NGUYÊN*, KHÔNG THEO *TẬP*.** Episode là **state machine trong DB**, không phải process. Job có **lease** (`claimed_by`/`lease_until`/`attempts`/`priority`/`resource`/`dedupe_key`) thêm vào bảng `jobs`; claim bằng `UPDATE … WHERE status='queued'` (atomic) ⇒ thay `_EPISODE_WRITE_LOCKS` (`app/main.py:27` — lock trong process, vô dụng khi nhiều process). Giới hạn tài nguyên khai báo ở `config/resources.yaml`: `flow.render=1` (1 Google account) · `flow.image=1` (chung lease với `flow.render`) · `tts.gpu=1` (4GB VRAM) · `code.render=2` · `ffmpeg.mix=2` · `sqlite.write=1` · `publish=1`. **Fairness:** một job `flow.render` chỉ giữ **20 clip** rồi nhả (batch), tránh một tập giữ tài nguyên 900 clip. SQLite: **WAL + `busy_timeout` + 1 writer task**. Kill switch check trước mỗi job. Bỏ `NIGHTMARE_VIDEO_CONCURRENCY` khỏi vai trò quyết định (config quyết; env chỉ để override khi debug). ⇒ 3 tập chạy cùng lúc được ở các stage khác tài nguyên; stage cùng tài nguyên xếp hàng FIFO. |
| **D-106** | **STACK: PYTHON CHO v2, RUST GIỮ LÀM CỘT MỐC (KHÔNG PORT BÂY GIỜ).** Nghẽn thật nằm ngoài code (1 Google account · GPU 4GB · 1 flowkit · SQLite 1 writer); `F:\truyen_ma\flowkit` là **179 file Python** (CDP + `batchexecute`) — port là dự án riêng, và D-70 đã chốt flowkit chỉ là 1 option. Chỉ port Rust khi đạt **cả 3**: (a) ≥10 tập chạy ổn định trên Python; (b) cần đóng gói 1 binary cho máy khác; (c) scheduler Python thành điểm đau thật. Thành phần port trước nếu có: **orchestrator + rules engine + MCP + repository**; **không bao giờ** port flowkit. Điều kiện bắt buộc để port được về sau: ranh giới sạch — mọi thứ vào/ra orchestrator qua HTTP/MCP + SQLite, **không import chéo in-process**. |
| **D-107** | **UI: LÀM ĐỦ 8 ROUTE NHƯ P6** (PO: *"10 là làm full như p6"*) — `/` Control · `/monitor` · `/review` · `/bible` · `/library` · `/schedule` · `/analytics` · `/settings` (đúng [`UI_UX_SPEC.md` §2](UI_UX_SPEC.md)). **Không** thu về 3 màn. Realtime dùng **SSE** đọc từ `job_events` (không WebSocket). UI **không chứa luật**: không hardcode ngưỡng/format, đọc hết từ API. UI không có nút duyệt nội dung (D-23/D-24) — chỉ quan sát + góp ý. |

> **Ghi chú vòng 8:** ba quyết định thay đổi hành vi có chủ đích — D-98 (motion prompt không còn fail cứng),
> D-102 (thiếu cấu hình audio = lỗi, không còn pink noise), D-105 (concurrency do config quyết, không do
> `.env`). Các giá trị giọng/QC/10s-clip **không đổi** (D-99, D-104, AGENTS §4).

### 2.16 Quyết định vòng 8b — sinh ra khi implement (2026-12-14)

> **Nguồn:** các quyết định dưới đây **không mở thêm câu hỏi cho PO** — chúng là hệ quả kỹ thuật
> bắt buộc của D-96…D-107, hoặc sửa lỗi mà implement phát hiện. Mỗi mục đều có bằng chứng
> (file:line) trong báo cáo bàn giao.

| # | Quyết định |
|---|---|
| **D-108** | **KILL SWITCH PHẢI NẰM TRONG DB, KHÔNG CHỈ TRONG BỘ NHỚ.** `Scheduler.kill()` trước chỉ đặt biến trong process ⇒ UI bấm "dừng" ở tiến trình FastAPI mà worker ở process khác vẫn chạy. Nay trạng thái kill nằm ở bảng `control_flags` (`set_kill_switch()` / `get_kill_switch()` trong `app/repository.py`), `Scheduler.is_killed()` đọc cả DB lẫn biến môi trường lẫn `project_strategy.kill_switch`. API mới: `GET/POST /api/kill`. Kill switch dừng ở **ranh giới job** (job đang chạy chạy nốt, job kế tiếp không chạy). |
| **D-109** | **7 MEDIA MODE CŨ KHAI BÁO Ở `config/providers.yaml`, KHÔNG PHẢI MAP PYTHON.** `MEDIA_MODE_CLASSES` trong `app/platform/registry.py` chuyển thành block `media_modes:` trong YAML (`kind: media_class` + `class:` + `capabilities:` + `reason:`). Map Python chỉ còn làm fallback cho config cũ. Không provider nào bị xoá: `flowkit` vẫn là một option trong nhiều (D-70), `kira_api` vẫn còn dù đã retired (D-22). Test `test_media_modes_are_declared_in_the_config_not_in_python` chốt: mode phải có trong config. |
| **D-110** | **`ConfigError` KẾ THỪA `ValueError`.** `app/platform/config_loader.py` — hợp đồng cũ của `configured_media_provider()` là "setting không dùng được ⇒ `ValueError`"; giữ nguyên để không phá code gọi cũ. |
| **D-111** | **HẰNG SỐ MODULE ĐỌC TỪ CONFIG PHẢI LÀ `str` THẬT, KHÔNG PHẢI `str` SUBCLASS.** `NANOBANANA_IMAGE_RULES` / `_STYLE_LOCK` / `_NEGATIVE_PROMPT` / `VICTOR_KANE_CHARACTER_SPEC` dùng cơ chế `__getattr__` module (PEP 562) để import vẫn ra `str` thật. Biến thể `str` subclass với buffer rỗng **hỏng serialize**: `json.dumps` đọc buffer thô, không gọi `__str__` ⇒ `negative_prompt` lưu vào DB thành **chuỗi rỗng**. Lưu ý: `__getattr__` module **không** dùng cho global lookup trong function body — code trong module phải gọi helper (`_character_spec()`…) chứ không dùng tên hằng. |
| **D-112** | **TÀI NGUYÊN KHÔNG ĐƯỢC SUY TỪ TÊN — KHAI BÁO TƯỜNG MINH.** `app/systemone.py` không còn chuỗi `"action"`/`"dread"`/`"portrait"`/`"detail"`; nó đọc **bảng quyết định** trong `config/prompt/pacing_keywords.yaml` (`decisions:`) qua `PacingKeywordsConfig.decide()`. Cùng nguyên tắc cho câu bổ sung prompt: `reference_clause` / `costume_clause` nằm trong `config/prompt/character_identity.yaml`. |
| **D-113** | **BỘ CHỐNG SILENCE PHẢI ĐỌC ĐÚNG ĐỊNH DẠNG `ffmpeg astats`.** `astats` ghi mỗi dòng kèm tiền tố `[Parsed_astats_0 @ 0x...]` và báo silence là `-inf` (không phải float). Bộ phát hiện cũ **chạy nhưng không bắt được gì** ⇒ file im lặng lọt qua. Nay: bóc tiền tố, map `-inf` → `-inf`, và file silence là **lỗi cứng**; file đích chỉ được ghi **sau** khi verify (verify fail ⇒ xoá file, không để lại audio hỏng). Đây là chốt chặn trực tiếp cho lỗi "master im lặng" của AGENTS §4.1. |
| **D-114** | **`providers verify` CÓ CHẾ ĐỘ `--health`.** Provider nhiều operation (flowkit khai báo **một path cho mỗi operation**: `generate-image`, `generate-video`, `check-status`, `upload-image-file`) không có endpoint "chính" để gọi ⇒ verify gọi base_url trần thì 404, dù provider hoàn toàn ổn. Nay `--health` probe `health.path` khai báo trong `config/providers.yaml`: **không sinh media, không tốn credit**, trả `ok/status/elapsed_ms` + bằng chứng JSON. Mặc định (không `--health`) vẫn sinh media thật — bằng chứng mạnh hơn nhưng tốn credit. |
| **D-115** | **LICENSE `k2-fsa/OmniVoice` PHẢI ACCEPT TRƯỚC KHI SINH GIỌNG.** Lần chạy đầu trả **HTTP 403 `model_licence_required`**. Đây là chốt của OmniVoice server, **không** phải lỗi code studio. Accept qua `POST /models/licenses/accept` với `repo_id` + `fingerprint` (đọc từ `GET /models/licenses/acceptance/{repo_id}`). Ghi vào `AGENTS.md` vì lỗi 403 này gặp lại mỗi khi cài lại máy. |

> **Hệ quả tài chính của D-102:** `DeterministicAudioProvider` **giữ lại cho test** nhưng chỉ chạy khi
> `NIGHTMARE_ALLOW_SYNTHETIC_MEDIA=1`; loader **từ chối** nó làm primary/fallback. Thiếu cấu hình ⇒
> `ConfigError` nêu file cần sửa, **không** phát ra tiếng nhiễu.

### 2.17 Quyết định vòng 9 — Mode B renderer + MCP handoff (2026-12-14)

> **Nguồn:** các quyết định kỹ thuật sinh ra khi implement M1 (`app/mode_b.py`), M2 (`app/mcp_agent_tools.py` + `scene_specs`), và M3 (`app/jobs.py` / `app/production.py` / `app/platform/scheduler.py`). Không mở câu hỏi chặn cho PO.

| # | Quyết định |
|---|---|
| **D-116** | **HYPERFRAMES v0.10.41 YÊU CẦU `-c` NẰM TRONG `DIR` (`cwd=comp_path.parent`).** Smoke test thật xác minh `hyperframes render -c <comp>` từ chối composition nằm ngoài thư mục dự án (`cwd`). `app/mode_b.py::render_clip()` ghi `<stem>.composition.html` vào `assets_root` (khi có) hoặc `output_path.parent` và chạy CLI với `cwd=comp_path.parent` để đường dẫn ảnh tương đối `./assets/...` nạp được offline không cần CDN. |
| **D-117** | **`episodes.blocked_reason` LƯU TRONG SQLITE NHƯNG ẨN KHI RỖNG.** Cột `blocked_reason TEXT NOT NULL DEFAULT ''` persist trạng thái block có thể resume (ví dụ `missing_scene_spec`, `starting_frame_unavailable`, `image_quota_exceeded`) qua restart, đồng thời `StudioRepository._episode_row()` bỏ key `"blocked_reason"` khi rỗng để giữ tương thích 100% với caller/test kỳ vọng `"blocked_reason" not in episode` khi tập không bị chặn. |
| **D-118** | **MCP PURE-STATE TOOL KHÔNG KHỞI TẠO PROVIDER FLOW/TTS.** `app/mcp_agent_tools.py` nhận thẳng `StudioRepository` thay vì gọi `_deps()` (khởi tạo `JobRunner` + `configured_audio_provider`/`configured_media_provider`). Nhờ đó agent nộp script/storyboard/PNG/spec và đọc context/digest/tasks bình thường cả khi máy không bật FlowKit hay TTS (đặc biệt trong Mode B). |
| **D-119** | **GIỮ TEMPLATE PILOT ĐẦU TIÊN LÀM `light_novel_style`.** PO chốt (2026-12-14): giữ bản template đầu tiên (nhân vật RGBA + nền 2.5D + parallax sương mù + camera push-in) làm một template chính thức tại `templates/mode_b/light_novel_style.html` để so sánh retention với các template khác (D-73, D-74). |
| **D-120** | **MODE B ACTION-BEAT + MOUTH-FLAP (KHÔNG CẦN PHONEME LIP-SYNC).** PO chốt (2026-12-14): ở cảnh nói chuyện, nhân vật chỉ cần **mở/đóng miệng theo nhịp nói + chớp mắt + cử động tay nhẹ**, không bắt buộc khớp khẩu hình từng âm vị; ở cảnh hành động (ví dụ *bàn tay đâm xuyên cánh cửa, giật phăng nó ra, mảnh gỗ bay khắp nơi*), dùng **sprite hành động/đạo cụ RGBA riêng kết hợp diễn hoạt vật lý & rung chấn camera** trong template HyperFrames thay vì chỉ trượt 1 tấm ảnh nhân vật. |
| **D-121** | **VICTOR KANE NGÔI THỨ NHẤT + LUỒNG TƯ DUY 6 BƯỚC BẮT BUỘC.** PO chấn chỉnh (2026-12-14): khi chuyển thể truyện Reddit sang *The Victor Kane Chronicles*, **bắt buộc viết lại toàn bộ theo ngôi thứ nhất ("I") và luồng tư duy điều tra 6 bước của chính Victor Kane** (nguồn gốc `app/jobs.py:build_legacy_narrative_prompt` & `docs/product/agents/narrator.md` D-13; chuẩn hoá tại `config/prompt/narrator_victor_kane.yaml`): (1) contrarian thesis, (2) động cơ chuyên nghiệp & hoài nghi, (3) dị thường vật lý chính xác lặp lại, (4) điều tra kiểm soát + thẩm vấn nhân chứng, (5) leo thang đối đầu hệ thống/thực thể, (6) coda điềm tĩnh giữ đòn bẩy. **Cấm** kể lại bài Reddit ở ngôi thứ ba kiểu người dẫn chuyện đọc tóm tắt hồ sơ. |
| **D-122** | **MODE B VISUAL v2 — STORY-FIRST, ĐA DẠNG NỀN & NHẤT QUÁN KHẨU HÌNH.** PO chấn chỉnh sau tập Mode B 16 phút đầu tiên (2026-12-14): (1) **Đa dạng nền & góc máy đúng vũ trụ truyện** (tối thiểu 12 góc nền cho bản ngắn, ≥18 góc nền cho tập 15 phút; không lặp cùng 1 nền quá 2 cảnh liên tiếp; cấm mượn nền lệch thời đại); (2) **Nhất quán khẩu hình 100%** — hễ nhân vật lộ mặt trong cảnh nói/đối thoại thì **luôn** chạy bộ 3 frame `closed/open/blink` (`talking_character_v1` / `action_dialogue_duel`), không bao giờ xen cảnh cùng nhân vật đó đứng im ngậm miệng; (3) **Hình khớp trực tiếp hành động của câu chuyện** — ưu tiên template hành động/POV (`action_pov_open`, `action_flashlight_sweep`, `action_note_reveal`, `action_door_pounding`, `action_phone_screen`, `action_dialogue_duel`, `action_prop_insert`) thay vì slideshow đứng yên. |
| **D-123** | **MODE B ARTICULATED 2D LIMB RIGGING (CỬ ĐỘNG CHÂN TAY THẬT).** PO yêu cầu nâng cấp thêm cử động chân tay cho nhân vật (2026-12-14). Mỗi nhân vật chính/phản diện Mode B được tách thành **bộ khớp 6–8 lớp RGBA cùng hệ tọa độ (`864×1152`)** (`torso`, `head_closed/open/blink`, `arm_left`, `arm_right`, `leg_left`, `leg_right`) và diễn hoạt bằng khớp phân cấp CSS `transform-origin` tại vai/hông/cổ trong 2 template chính thức: `templates/mode_b/character_rigged_acting.html` (nói chuyện + chớp mắt + gật đầu + vung 2 tay cử chỉ) và `templates/mode_b/character_rigged_walk.html` (bước chân phối cảnh trước/sau + vung tay + nhún thân theo nhịp bước). |

| **D-124** | **THÊM AGENT CHỈ ĐẠO DIỄN XUẤT (`acting_director`) VÀ POLICY `acting_direction.yaml`.** PO chốt sau khi duyệt demo cử động chân tay (2026-12-14): (1) **Không lạm dụng rig và không gắn dáng `walk` cứng cho nhân vật người** — nhân vật người chỉ cử động nhẹ (mouth-flap, chớp mắt, gật đầu, giơ tay nhẹ); (2) **Hành động phải phục vụ nội dung mà lời không tả hết** (ví dụ cầm đèn pin soi thẳng vào mặt con quái vật ⇒ phải vẽ tạo hình nhân vật cầm đúng đèn pin và chỉ điều khiển đúng khớp tay/tia sáng đó); (3) **Ma / quái vật / thực thể kinh dị mới là nơi tận dụng rig nhiều & xoay vặn phi tự nhiên** để tạo độ rợn. Chính thức thêm vai trò `AgentRole.ACTING_DIRECTOR` (`acting_director`) vào chuỗi `Director -> ActingDirector -> Artist` (`app/agent_roles.py`), policy khai báo tại `config/prompt/acting_direction.yaml`, validator `app/acting_direction.py`, 2 tool MCP `save_acting_direction`/`get_acting_direction`, và tài liệu vai trò `docs/product/agents/acting_director.md`. |

### 2.18 Quyết định vòng 10 — Mode C: code + LLM gọi Gemini API trực tiếp (2026-12-17)

> **Nguồn:** PO yêu cầu (2026-12-17): *"thế thì làm mode C đi . nó lấy nguyên luồng hoạt động của mode B nhưng được cụ thể hóa như bạn nói . bản thân nó tự gọi gemini api không phải openrouter . đảm bảo về sau tôi xem được ở mode C nó gửi gì cho llm và llm trả về gì . tức là mode C thay phần làm việc của AI Agent bằng code + llm . nếu được thì trình bày bằng repo archify nó trực quan và thân thiện với con người"*. Thiết kế đầy đủ: [`MODE_C_ARCHITECTURE.md`](MODE_C_ARCHITECTURE.md). **Chưa sửa một dòng code nào** — vòng này thuần đặc tả, chưa gọi API, chưa tốn credit.
>
> **Verified fact (đọc tại `ea032ab`):** `http_json` chỉ diễn đạt được **đúng 1 json_pointer + 1 encoding** (`app/platform/adapters/http_json.py:115-157`) ⇒ không biểu diễn nổi envelope Gemini (nested array `steps[].content[].data` cho ảnh; JSON-string trong `candidates[0].content.parts[0].text` cho text — cần parse 2 lần). Auth header tuỳ chỉnh đã có sẵn (`app/platform/adapters/base.py:105-126`). HTTP client stdlib đã có (`app/platform/adapters/base.py:151-172`). Bảng `assets` có DDL nhưng **0 writer** (`app/repository.py:109-120`). `configured_llm_provider` chỉ nhận `router`/`mock` (`app/providers.py:203-208`). `_run_mode_b_video` nhảy `VIDEO_READY → AWAITING_FINAL_REVIEW`, **bỏ qua `assemble`** (`app/jobs.py:1116-1121`). `stage_resource()` chỉ branch `video` (`app/platform/scheduler.py:125-133`). `EpisodeInput` không có `production_mode` (`app/main.py:304-308`); `default_production_mode` giới hạn `{flow, code}` (`app/main.py:1497-1498`).
>
> **Verified fact (rủi ro chặn):** 3 key Gemini tìm thấy trên máy đều trả **403 `PERMISSION_DENIED`** với Generative Language API ⇒ cần key AI Studio/Vertex riêng, không dùng lại key cũ.

| # | Quyết định |
|---|---|
| **D-129** | **MODE C LÀ ĐƯỜNG THỨ BA TỰ TRỊ, KHÔNG PHẢI "MODE B + THÊM PROVIDER ẢNH".** Mode B giữ nguyên 100% (agent vẫn là vai trò viết, vẽ; studio vẫn không có LLM viết lời — D-52). Mode C là đường sản xuất **thứ ba**, trong đó **code của studio tự gọi LLM**, thay thế phần viết/dựng của AI Agent. Mode C **không** phá Mode A/B; cả ba cùng tồn tại trên cùng DB. |
| **D-130** | **MODE C GỌI GEMINI API TRỰC TIẾP — KHÔNG QUA OPENROUTER/9ROUTER.** HTTP thật tới `generativelanguage.googleapis.com`. 2 hợp đồng: **text** = `POST /v1beta/models/{model}:generateContent?key=…` (body có `systemInstruction` + `generationConfig.responseSchema`; response ở `candidates[0].content.parts[0].text` là **chuỗi JSON** cần parse 2 lần); **image** = `POST /v1beta/interactions` (header `x-goog-api-key`, body `response_format:{type:"image",mime_type:"image/png",aspect_ratio,image_size}`; bytes ở `steps[]→content[]→type=="model_output"→data` base64). |
| **D-131** | **CẦN ADAPTER KIND `gemini` MỚI** trong `config/providers.yaml` (thêm vào `ADAPTER_KINDS` tại `app/platform/config_loader.py:36`). Lý do: `http_json` giả định 1 pointer + 1 encoding (xem verified fact ở trên) ⇒ không biểu diễn nổi 2 envelope trên. Adapter mới chỉ cần 2 method (`generate_text`, `generate_image`), dùng lại `http_post_json` + `build_auth_headers` sẵn có. **Không** thêm dependency (`requests`/`httpx`) — stdlib `urllib.request` như `app/media.py` đang làm. |
| **D-132** | **CHUỖI 8 BƯỚC CỐ ĐỊNH:** ① `extract_beats` → ② `write_script` → ③ `build_storyboard` → ④ `direct_acting` → ⑤ `make_art_set` (ảnh) → ⑥ `make_scene_specs` → ⑦ `render_clips` (không gọi LLM) → ⑧ `assemble`. 6 bước đầu gọi LLM, 2 bước cuối là render. **Mỗi bước = 1 hàm code ghi 1 artifact + 1 trace**; prompt là **dữ liệu** trong `config/prompt/*.yaml` + `config/rules/*.yaml` (D-96), không nhét từ khoá trong code. |
| **D-133** | **1 HÀM GỌI DUY NHẤT PHỤC VỤ 4 BƯỚC TEXT.** Bước ②③ và ④⑥ đều là "text + JSON schema" ⇒ dùng chung `generate_json(messages, schema)`; chỉ khác `systemInstruction` + `responseSchema` + prompt file. Bước ⑤ dùng `generate_image`. Thêm `generate_json` vào protocol `LLMProvider` (`app/providers.py`) **kèm default implementation** để không phá `DeterministicLLMProvider`/provider cũ. |
| **D-134** | **MINH BẠCH BẮT BUỘC — BẢNG `llm_call_traces`.** Mỗi lời gọi Gemini ghi 1 dòng: `step`, `provider`, `model`, `modality` (`text`/`image`), `request_json` (payload **gửi đi**, gồm systemInstruction + schema), `response_json` (payload **nhận về**, raw chưa parse), `parsed_json`, `error`, `duration_ms`. PO xem được qua endpoint đọc + panel trên web dashboard. Secret phải mask (`mask_secrets`) trước khi hiển thị. **Đây là yêu cầu số 3 của PO — không phải tuỳ chọn.** |
| **D-135** | **LỖI GEMINI KHÔNG FALLBACK IM LẶNG, KHÔNG RETRY LIÊN TỤC.** 429 quota / 403 ⇒ ghi `error` + `blocked_reason` vào trace, dừng bước, **resume được** (không `failed`) — đúng tinh thần D-60 (Mode B: hết quota ảnh ⇒ `blocked`, chờ hồi rồi làm tiếp). |
| **D-136** | **MODE C PHẢI CHẠY `assemble` TƯỜNG MINH.** Mode B hiện bỏ qua bước này (`app/jobs.py:1116-1121` nhảy thẳng `VIDEO_READY → AWAITING_FINAL_REVIEW`). Mode C chạy đủ 8 bước ⇒ `edit_decision_list.json` + `final_no_voiceover.mp4` phải được sinh ra thật. `READY_STAGES["video_ready"] = ("assemble",)` (`app/platform/scheduler.py:65`) đã sẵn sàng. |
| **D-137** | **BẢNG MỚI CẦN THÊM:** `llm_call_traces` (D-134), `assets` (**writer** còn thiếu — `upsert_asset`), `acting_directions` (**chưa tồn tại** — bước ④ cần chỗ lưu). Mode C cũng phải ghi `characters.image_asset_id` cho bộ nhân vật. |
| **D-138** | **TÀI NGUYÊN `gemini.api` — CONCURRENCY 1, COOLDOWN 2s.** Khai báo trong `config/resources.yaml` (D-105) + `stage_resource()` (`app/platform/scheduler.py:125-133`) phải có nhánh thứ ba cho mode `gemini`. Không chạy song song 2 Google account (AGENTS §4.5) — nguyên tắc tương tự cho Gemini. |
| **D-139** | **THỨ TỰ TRIỂN KHAI M1 → M6 (M2 trước M1):** **M1** seam adapter `gemini` · **M2** bảng `llm_call_traces` + API đọc + panel web (**làm trước** để PO xem được ngay từ bước đầu, đúng yêu cầu minh bạch) · **M3** 6 bước text ①②③④⑥ · **M4** bước ảnh ⑤ · **M5** render ⑦⑧ · **M6** chuẩn hoá `PRODUCTION_MODES` / `EpisodeInput` / Settings / web / MCP / doc. M2 trước M1 vì M2 không phụ thuộc adapter mới ⇒ **PO xem được payload sớm nhất có thể**. |
| **D-140** | **MODE C DỪNG Ở `awaiting_final_review`, KHÔNG TỰ PUBLISH.** PO duyệt tay (nhất quán D-65/D-75: agent đề xuất, PO phê duyệt). `_run_publish` hiện chỉ đánh dấu `PUBLISHED`; QC rubric (`app/qc_rubric.py`) chưa được `save_qc_verdict` gọi ⇒ không để Mode C tự publish khi rubric chưa nối. |
| **D-141** | **`TWO_MODE_ARCHITECTURE.md:46` TRỞ THÀNH STALE.** Dòng đó khẳng định chỉ có 2 mode và 1 `if mode == "flow"/"code"` là đủ (lý do YAGNI) ⇒ phải reconcile trong PR khi triển khai Mode C. Tài liệu chuẩn cho Mode C: [`MODE_C_ARCHITECTURE.md`](MODE_C_ARCHITECTURE.md). |
| **D-142** | **TÊN MODE TRONG DB/UI = `gemini`.** Khớp tên model, khác rõ `flow` (Mode A) / `code` (Mode B). Cần cập nhật `PRODUCTION_MODES` (`app/repository.py:20`), `app/main.py:1497-1498`, `web/src/lib/types.ts:378`, `web/src/components/SettingsView.tsx:96-102`. |
| **D-143** | **MODE C CHIA 2 ĐƯỜNG: TEXT ĐI QUA 9ROUTER, ẢNH ĐI THẲNG GEMINI.** PO (2026-12-17): *"llm sẽ dùng llm từ 9router"*. Bổ sung cho D-130 (chỉ áp dụng phần **ảnh** — Gemini direct không qua OpenRouter). Cụ thể: bước ①②③④⑧ (text) ⇒ provider `router_text` (9Router, OpenAI-compatible); bước ⑤ (ảnh) ⇒ provider `gemini` (thẳng `generativelanguage.googleapis.com`). **Lý do:** text rẻ, 9Router có nhiều model để đổi; ảnh thì chỉ Gemini mới sinh được. 9Router là chat-completion ⇒ **không** có `responseSchema`, nên JSON theo schema được **ép bằng prompt** rồi parse + kiểm tra shape; Gemini thì ép bằng `response_format.schema` (chắc chắn hơn) ⇒ giữ làm đường dự phòng. 9Router là hạ tầng ngoài (thiếu credential / upstream chết) ⇒ có retry + model dự phòng, và nếu cả hai hỏng thì lùi Gemini, **ghi rõ vào trace** để PO thấy. |
| **D-144** | **GEMINI ĐI QUA INTERACTIONS API (`/v1beta/interactions`), `generateContent` LÀ ĐƯỜNG DỰ PHÒNG.** PO (2026-12-17): *"làm thêm đường gọi từ api gemini platform của google . tự kiếm docs công khai mà xem nhé"*. Đã đối chiếu docs công khai (aistudio.google.com/docs, 2026-12-17): Interactions API là đường **khuyến nghị**, dùng cho **cả** text lẫn ảnh; header `Api-Revision: 2026-05-20` là bắt buộc; body text = `{model, input}` (+ `response_format: {type:"text", mime_type:"application/json", schema}` cho structured output); body ảnh = `{model, input, response_format: {type:"image", background, mime_type, aspect_ratio, image_size}}`; response = `steps[] → model_output → content[] → text|image`. `background:"transparent"` ⇒ PNG RGBA. Envelope `generateContent` (`candidates[0].content.parts[0].text`) khác hẳn ⇒ code đọc **riêng** từng envelope, **không** đoán. |
| **D-145** | **HƯỚNG DẪN VIẾT GỐC CỦA KÊNH THAY THẾ HƯỚNG DẪN VIẾT CŨ.** PO (2026-12-17) cung cấp tài liệu gốc của kênh (4 khối prompt, 36.568 ký tự) — **chưa từng có trong repo**. Nhân vật thật là **The Narcissistic Manipulator**: art dealer thao túng, kể chuyện như *Performance of Superiority* để kéo khán giả đồng lòng với logic lạnh rồi gây sốc. Cấu trúc **5 phần** (Hook ≤150 từ → Bridge → Twist → Escalation → Ironic Lesson), **5 kỹ thuật** (Forensic Dwell · Explicit Internal Analysis · Narrated Tactical Awareness · Deconstructed Dialogue · Explicit Emotional Anchors), luật **AI-Proofing**, độ dài **8.000–10.000 ký tự**. Bản cũ `narrator_victor_kane.yaml` mô tả **một nhân vật khác** (thám tử lý trí) ⇒ **thay toàn bộ**. **Phân tầng (PO chốt):** guide = **cấp độ phần mềm**; `project.brand_bible` = **cùng nhân vật**, nhưng nói nhiều hơn về *quan hệ giữa các nhân vật* và *tác dụng từng vật phẩm*. **Chuẩn 15 phút giữ nguyên** (D-43) — độ dài một chương không quyết định số chương. |
| **D-146** | **MODE C CHIA SCENE / CHỌN NỀN BẰNG CODE, KHÔNG ĐỂ LLM TỰ QUYẾT.** Đo thật 2026-12-17: để LLM tự chia, nó trả **24 scene cho 856 từ** ⇒ master **5,7 phút** (chênh chuẩn 15). Tập Mode B đã publish: **136 scene / 2.889 từ / 19,3 phút** — nhờ chia bằng code (`jobs._segment_script_sentences`, 16 từ/scene) và **gom cụm nền** (20 nền cho 136 scene, nền top đầu dùng 15 lần). Mode C nay: **②** dùng guide gốc + yêu cầu độ dài **ngay từ đầu** (không dùng vòng mở rộng — PO chốt), trả **prose**; **③** chia scene bằng code, LLM chỉ trang trí; **⑤** gom cụm nền theo `environment` (≤20 nền). |

### 2.19 Quyết định vòng 11 — hợp đồng "khoá asset" của Mode C (2026-12-18)

> **Nguồn:** PO (2026-12-17/18) chốt 5 điểm: *"1 đồng ý / 2 xóa luôn . 3 prompt ảnh từ giờ đều là nanobanana . kể cả mode a cũng cùng 1 lý thuyêt. chỉ khác provider"* (D-150/D-151) · *"Sinh nhiều biến thể mỗi nhân vật (đi / đứng / ngồi) — tốn ảnh hơn nhưng khớp scene hơn"* → sau đó chốt lại: **1 ảnh/nhân vật, tư thế do code chọn** · *"Bỏ trần của số nền luôn"* · *"Rubric chấm lại bài đã viết cũng theo project luôn"* · *"prompt ảnh từ giờ đều là nanobanana"* · **và** (2026-12-18) chốt 4 quyết định kiến trúc: **code chọn asset** ở bước ⑥ · **khoá asset ASCII không dấu, 1 nguồn duy nhất** · **1 template cho cả tập** · **giữ 2 loại ảnh** (nền + nhân vật).
>
> **Verified fact (đọc từ `llm_call_traces` của tập `8c9eff4a`, 2026-12-17):** bước ⑥ **hỏng** với `ModeCAssetError: scene spec thiếu layer bắt buộc ['character']`. Trace cho thấy 3 triệu chứng nhưng **một** nguyên nhân gốc — *code và LLM không có hợp đồng về "khoá asset"*:
> 1. Trace ghi `Asset có sẵn: - chưa có` dù DB có 25 row ⇒ `scene_asset_key()` giữ dấu (`background_bg_01_hầm`) còn `asset_filename()` dùng `ascii_slug()` (`background_bg_01_ham.png`) ⇒ **khoá trong DB ≠ tên file trên đĩa** (7/25 asset có dấu).
> 2. LLM trả **mô tả văn xuôi** thay vì khoá (`"background": "Toàn cảnh rừng Appalachia xanh thẫm…"`) ⇒ 9Router không có `responseSchema` ⇒ schema chỉ ép **bằng prompt**, mà prompt ⑥ không nhắc gì về khoá.
> 3. `scene["subject"]` rỗng **0/96** scene ⇒ `_scene_lines()` chỉ gửi `number: narration` ⇒ LLM không được yêu cầu viết ⇒ không gán được ảnh nhân vật.
>
> **Đối chiếu Mode B đã publish** (`d9baaf30`, 136 scene / 20 nền): Mode B **không** dính vì **code** tự gán asset — `bg_06_keeper_desk.png` dùng 15 lần, không LLM nào chọn sai.

| # | Quyết định |
|---|---|
| **D-147** | **KHÔNG CÓ NEGATIVE PROMPT.** Nano Banana **không có** field negative prompt; Google ghi rõ *"use positive framing: describe what you want, not what you don't want (e.g. 'empty street' instead of 'no cars')"*. Viết "no text / no watermark" vào prompt ⇒ model vẫn **ĐỌC THẤY** các từ đó ⇒ dễ ra ảnh có watermark hoặc bị kéo về photorealistic. ⇒ Mọi ràng buộc "tránh" được diễn đạt bằng **positive framing** (mô tả trạng thái mong muốn). Xoá `negative_prompt` khỏi `config/prompt/image_rules.yaml` + `ImageRulesConfig` + `app/jobs.py` + `export_csv.py`. |
| **D-148** | **THƯ VIỆN ẢNH DÙNG CHUNG THEO PROJECT** (`app/asset_library.py`): ảnh nền/nhân vật sinh **một lần**, đặt tên **rõ ràng, không dấu** (`data/assets/library/<project_id>/<kind>/<slug>.png`) ⇒ tập sau tái dùng, hình ảnh nhất quán xuyên tập. Tên file là **khoá** mà AI đọc ⇒ phải ASCII không dấu. |
| **D-149** | **ART DIRECTION + LUẬT THEO PROJECT, KHÔNG PHẢI TẦNG PHẦN MỀM.** `project_strategy.strategy_json.art_direction` (override theo từng khoá: `style_lock` / `character_spec` / `image_rules`) + fallback về `config/prompt/image_rules.yaml`. Luật kiểm tra vẫn là **data** ở `config/rules/*.yaml` (`severity` + `rationale`) — code chỉ là evaluator (D-96). Bối cảnh đầu nhân vật lấy từ **chỉ đạo diễn xuất** (bước ④), không phải từ bible. |
| **D-150** | **(đã mô tả ở D-147 — giữ nguyên) Nano Banana dùng **positive framing**; không negative prompt.** |
| **D-151** | **MỘT LÝ THUYẾT PROMPT ẢNH CHO TOÀN HỆ THỐNG — NANO BANANA.** Đường Flow (Mode A) và Gemini direct (Mode C) dùng **cùng** hàm `build_asset_image_prompt()` + cùng nguồn luật (`config/prompt/image_rules.yaml`), **chỉ khác provider**. Câu STYLE LOCK chèn cuối prompt giữ nguyên ở cả hai đường ⇒ nhất quán phong cách xuyên tập. Bước ⑤ của Mode C chia **2 lời gọi LLM** (nền / nhân vật) vì cách viết prompt khác nhau (nền = bối cảnh liền mạch; nhân vật = ngoại hình + **tình trạng lúc này**). Prompt **validate** trước khi gửi ⇒ sai luật thì chặn, **không đốt credit**. |
| **D-152** | **1 NGUỒN KHOÁ ASSET DUY NHẤT — ASCII KHÔNG DẤU.** `scene_asset_key()` **phải** dùng `ascii_slug()` ⇒ **khoá = tên file bỏ extension = khoá thư viện ảnh**. Trước đó có 2 công thức cùng tồn tại (một giữ dấu, một không) ⇒ khoá DB ≠ tên file ⇒ bước ⑥ join rỗng. `scripts/migrate-mode-c-asset-keys.py` migrate dữ liệu cũ (idempotent, có `--dry-run`). Bước ③ `subject` + `environment` là **bắt buộc** (schema `required` + prompt) vì bước ⑥ cần chúng để gán nền + nhân vật; LLM bỏ trống ⇒ **code suy ra** (`infer_subject` / `infer_environment`). |
| **D-153** | **BƯỚC ⑥: CODE CHỌN ASSET, LLM CHỈ TRANG TRÍ.** `build_scene_assets()` gán nền theo **cụm nền** (giống Mode B: 20 nền / 136 scene, nền top dùng 15 lần) và nhân vật theo `scene["subject"]`; scene không có nhân vật ⇒ **không** gán layer `character` (template 2.5D chấp nhận). LLM vẫn được hỏi để chọn **layer phụ** (`character_open`/`character_blink`…) nhưng khoá trả về **phải có thật** trong `asset_paths` — sai thì bỏ; `assets` cuối cùng do **code ghi đè**; `duration_seconds` do **code** quyết định. ⇒ **LLM không thể làm hỏng tập**. Kèm 2 quyết định phụ của PO: **1 template cho cả tập** (`comic_scene_v2.html` — vì `comic_parallax_v1` dùng `object-fit:cover` khiến ảnh nhân vật nền trong suốt phủ kín khung) và **1 ảnh/nhân vật** (tư thế đa dạng do code chọn qua biến CSS + motion, không cần 1 ảnh riêng mỗi tư thế). |

| **D-154** | **MỘT LỜI GỌI LLM KHÔNG ĐỦ CHO CẢ TẬP — CHIA LÔ + SỬA TIMEOUT.** Đo thật 2026-12-18 (tập `61e1ec78`, 86 scene): bước ③ trả `finish_reason: "stop"` sau **24/86 scene** ⇒ 62 scene không có mô tả hình ⇒ ra nền trống; bước ④ fail vì `active_joints` rỗng. **Không** phải trần token của 9Router — đo trực tiếp: `max_tokens: 500` ⇒ `finish_reason: "length"`; `max_tokens: 50000` ⇒ `finish_reason: "stop"`, 8.586 token ⇒ **không** ai chạm trần. Nguyên nhân thật: `timeout_s: 120` khiến `minh` (**combo**) **timeout** ở prompt lớn ⇒ lùi sang `laguna-xs-2.1` — model đó **tự dừng** / tối ưu hoá đáp lại ⇒ JSON hỏng. ⇒ Sửa: (1) **chia lô 20 scene/lô** cho bước ③ và ④ (`STORYBOARD_BATCH_SIZE`) · (2) `timeout_s: 120 → 300` · (3) **`max_tokens: 50000` tường minh** trong `config/providers.yaml` (trước đó **không** set ⇒ phụ thuộc mặc định 9Router) · (4) `default_joints` cho rig `purposeful_prop_action` · (5) scene LLM **không** trả về ở bước ④ ⇒ code điền chỉ đạo tối thiểu (validate của `acting_direction` **không** bắt được scene *thiếu*) · (6) JSON hỏng ⇒ **retry** (PO 2026-12-18: **`minh` là model DUY NHẤT — không có model dự phòng**; đổi model là không được vì giọng trong tập phải nhất quán). Ngoài ra: **"bỏ trần số nền" ≠ "không gom"** — 40/96 scene không có `environment` ⇒ mỗi scene một cụm ⇒ **50 nền**; sửa: scene không biết nơi chốn ⇒ gom vào cụm của scene **liền trước** ⇒ 10 cụm. |
| **D-155** | **GIỮ TIẾN ĐỘ TỪNG LÔ — 1 LỜI GỌI TIMEOUT KHÔNG MẤT CẢ TẬP.** Đo thật 2026-12-18: bước ③ chia 6 lô; lô 4 timeout (685s) ⇒ job fail ⇒ **mất 8 phút lời gọi** vì không lưu được 3 lô đã xong. Sửa: `build_storyboard(on_progress=…)` lưu scene sau **mỗi** lô ⇒ lần `resume()` chỉ làm lô **còn thiếu**. Kèm D-135: lỗi provider ⇒ `blocked_reason` cho tập + `resume()` **dừng** (không crash) + xoá block cũ khi provider sống lại. |
| **D-156** | **MODE A FLOW-FIRST + QUOTA-AWARE NHIỀU NGÀY (PO 2026-12-30).** Mode A ưu tiên Google Flow cho ảnh + video; mỗi tài khoản Flow ~50 credits free/ngày. **Video không bao giờ fallback** sang ảnh/zoompan/muse/manual khi Flow hết quota hoặc throttle: giữ artifact đã render, đặt `blocked_reason='flow_quota_wait:video:<until_epoch>'` (từ `ProviderError.retry_at` / `min(credits_reset_at)+margin` / fallback wait 1800s, throttle 120s) và quota worker tự `resume()` khi đến hạn. **Ảnh opaque được phép fallback `muse-image-2.0`** (PO Q1: *"tạo ảnh thì có thể fall back nhưng mà video thì không"*); ảnh transparent vẫn cấm. Không tạo `manual_tasks` oan cho scene quota. Daily scheduler chạy bù trong ngày + không tạo tập mới khi còn episode Mode A in-flight (trừ `manual_hold`/`manual_media_required`); `auto_produce_episode` tôn trọng `default_production_mode`; giữ 720p mặc định, clip ≤10s, Mode B/C không đổi. Spec: [`MODE_A_FLOW_QUOTA_SPEC.md`](MODE_A_FLOW_QUOTA_SPEC.md). |

| ID | Câu hỏi mở (không chặn M1/M2) | Gợi ý mặc định |
|---|---|---|
| **OQ-26** | Bộ ảnh Project để ở `data/assets/` hay `data/outputs/<id>/assets/`? | `data/assets/project/<project_id>/` (tái dùng qua tập — D-79) |
| **OQ-27** | Có cache ảnh theo `prompt_hash` không? | **Có** — tiết kiệm tiền, đúng D-79 |
| **OQ-28** | Cho Mode C chạy **song song** Mode A/B trên cùng DB không? | Có, nhưng `gemini.api` concurrency = 1 ⇒ FIFO |
| **OQ-29** | Model text nào cho bước viết lời? | Chốt khi có key (cần đo chất lượng + chi phí) |
| **OQ-30** | Ảnh sinh cho nhân vật có dùng lại **bộ nhân vật đã có** của Mode B không? | Có — Mode C đọc `characters.image_asset_id` sẵn có trước khi sinh mới |


## 3. Verified repo snapshot (2026-12-13)

### 3.1 Git
- Branch `fix/flowkit-503-retry`, HEAD `02695f2`.
- 5 file đang sửa (chưa commit): `app/cli.py` (+300), `app/jobs.py` (+31), `app/media.py` (+81), `app/production.py` (+21), `app/repository.py` (+66).
- 56 untracked file (55 probe/debug script cũ + `docs/product/`) — phần lớn là probe/debug script. **Không xóa.**

### 3.2 Backend
- FastAPI + SQLite (`data/studio.db`), Python ≥3.11, `app/` 18 module.
- 26 API route trong `app/main.py`; CLI `app/cli.py` có `produce|queue|status|rate|find|sf-status|sf-approve|sf-reject|sf-contact-sheet`; MCP server `app/mcp_server.py` (:8200) làm tool surface cho agent.
- **Không có** scheduler/daemon, không có hàng đợi persist, không có YouTube client thật (chỉ placeholder credential `app/providers.py:48-49,75-76`).

### 3.3 Data model (đọc trực tiếp từ `studio.db`)
Bảng: `projects`, `episodes`, `reviews`, `jobs`, `job_events`, `episode_events`, `assets` (0 row), `providers` (0 row), `starting_frames` (0 row).
- `episodes.storyboard_json` chứa toàn bộ scene (narration, shot, prompt, motion_prompt, asset_path, video_path, audio_path, duration).
- Không có bảng `characters`, `locations`, `props`, `canon`, `publications`, `metrics`, `schedules`, `agent_decisions`, `feedback`.
- `projects.brand_bible` là 1 cột TEXT — nơi duy nhất chứa channel identity.

### 3.4 Dữ liệu vận hành thật
| Episode | Status | Scene |
|---|---|---|
| The Whistling Well of Blackwood Hall | final_approved | 9 |
| Something visited me during a power outage | completed | 345 |
| Whistling - Ep 1793696869 | final_approved | 6 |
| Whistling - Ep 1793720004 | final_approved | 12 |
| Whistling - Ep 1793799524 | final_approved | 155 |
| I talk in my sleep… | audio_ready | 173 |

Jobs: video 4 completed / 13 failed / 20 running → video là stage lỗi nhiều nhất.

### 3.5 Media providers (`app/media.py`)
`MediaNotConfiguredProvider`(:68, fail-closed) · `DeterministicMediaProvider`(:473) · `CanvasCDPMediaProvider`(:494) · `GoogleFlowCDPMediaProvider`(:666) · `KiraAIMediaProvider`(:1062, legacy) · `GoogleVeoMediaProvider`(:1264) · **`GoogleFlowKitMediaProvider`(:1446)** — đang chạy thật (`.env: NIGHTMARE_MEDIA_MODE=flowkit`), có account rotation, cooldown, character media id, Omni 1.1/1.2, cap clip 10s.

### 3.6 Frontend
- `web/` Next.js 16 + React 19, dev :3001, proxy `/api/*` → FastAPI :8000. `web/src/app/page.tsx` = 3 dòng → **một route duy nhất** `/`. `ProductionDesk.tsx` = 343 dòng = gần như toàn bộ UI.
- Legacy `app/static/{index.html,app.js,styles.css}` (66+83+2 dòng) vẫn được serve → **xoá** (D-38).
- `dashboard/pool-monitor.html` gọi `GET /api/pool-status` — endpoint không tồn tại → dead, xoá.

### 3.7 Zero-hit trong toàn repo
`HyperFrames` · music/SFX (trong `app/`) · YouTube upload/analytics thật · characters/locations/props tables · canon/memory · code-driven animation engine · competitor analysis · thumbnail/title/description generation.

### 3.8 Verify sâu bằng codebase-memory (Tier 2, 2026-12-13) — các kết luận quan trọng cho vòng 4

| Kiểm tra | Kết quả |
|---|---|
| `generate_starting_frame()` (`app/media.py:261`) | **Code chết** — 0 inbound `CALLS`, 0 `CALL_REFERENCE`. Đúng như D-52/D-58 dự báo (studio không tự sinh ảnh) ⇒ có thể xoá khi implement, **nhưng chưa xoá** (PO chưa cho phép). |
| `are_all_starting_frames_approved()` | 2 caller: `app/jobs.py::_run_video`, `app/production.py::resume`. |
| `upsert_starting_frame` | Chỉ tồn tại trong **docs**, **0 hit** trong code ⇒ 14 tool agent↔studio trong `AGENT_STUDIO_CONTRACT.md` chưa có trong code. |
| Bảng `starting_frames` | **0 row**; thiếu cột `submitted_by` / `submitted_at` mà D-56 giả định. |
| `INSERT INTO starting_frames` | **0 hit** trong `app/` ⇒ `approved` vĩnh viễn `False` ⇒ `_run_video` gate approval đang chặn pipeline. |
| `_run_video` (`app/jobs.py:854`) | Vẫn đọc `scene["asset_path"]`, **không** đọc `starting_frames.path`. |
| `app/mcp_server.py` | Tool catalogue chỉ có **6** tool (`find_story`, `queue_story`, `produce_episode`, `episode_status`, `rate_episode`, `regenerate_scenes`) — chưa có tool nào của contract mới. |
| `GoogleFlowKitMediaProvider.generate_image()` (`app/media.py:1877`) | **Còn hoạt động**: `POST {flowkit}/api/flow/generate-image` (model `NANO_BANANA_PRO` / `NANO_BANANA_2` / `NANO_BANANA_2_LITE` / `BELUGA`, `count` 1–4, có `character_media_ids` cho reference image). Có auto-rotate account khi dính quota error. ⇒ nhánh "Flow sinh ảnh" của OQ-18 **không cần viết lại từ đầu**. |
| FlowKit `get_credits()` | Trên batchexecute path **trả về tier cấu hình sẵn, không phải credit thật** ⇒ không dùng được làm "credit còn bao nhiêu" trong budget model. |
| `NIGHTMARE_VIDEO_CONCURRENCY` | Default `"2"` (`app/jobs.py:839`) — AGENTS.md yêu cầu giữ **1**. |
| `check_index_coverage` | `app/mcp_server.py`, `app/main.py`, `app/jobs.py`, `app/production.py` → `metadata_match`, `content_verified: true`; mọi `unresolved_calls` đều là operator method (`__getitem__`, `__truediv__`…) — nhiễu, không phải thiếu call edge thật. `app/domain.py` → `no_recorded_issue`. |

## 4. Mâu thuẫn đã reconcile

| # | Mâu thuẫn | Bản chốt |
|---|---|---|
| R-01 | PRD/SRS ~48 scene + manual upload vs AGENTS.md 155 scene + FlowKit | Cả hai cũ. D-12: scene count không fixed (DB thật: 6/9/12/155/173/345). PRD/SRS = baseline Release 1 đã lỗi thời → **thay bằng** `docs/product/*`. AGENTS.md = runbook vận hành hiện tại, mô tả quy trình thủ công → trái D-24, sẽ viết lại. |
| R-02 | Audit cũ nói không có `GoogleFlowKitMediaProvider` | **Sai** — tồn tại `app/media.py:1446` và là provider đang chạy. |
| R-03 | Video có bị block bởi starting-frame approval không? | **Có** (`app/jobs.py:827-835`, `app/production.py:79`) — nhưng là code **chưa commit**, và trái D-24. Sẽ bỏ gate. |
| R-04 | Starting frame có hoạt động không? | **Chưa bao giờ.** `generate_starting_frame()` (`app/media.py:261`) không caller; không có `INSERT INTO starting_frames`; bảng 0 row ⇒ `are_all_starting_frames_approved()` luôn `False` ⇒ **auto-pipeline hiện dừng ở `audio_ready`, không bao giờ chạy job video**. |
| R-05 | Starting frame vs scene image | `_run_video` đọc `scene["asset_path"]` (ảnh upload), **không** đọc `starting_frames.path`. Hai cấu trúc song song chưa gắn. |
| R-06 | HyperFrames CLI | Chưa cài, 0 hit. D-13 giữ định hướng; giờ **còn là render engine chính của Mode B** (D-30). |
| R-07 | Legacy UI vs Next.js | D-38: Next.js duy nhất, xoá legacy + `dashboard/pool-monitor.html`. |
| R-08 | Mandatory approval gates | Code có 3 gate bắt buộc (`app/domain.py`) — trái D-24 → sẽ chuyển thành auto-advance + log. |
| R-09 | `NIGHTMARE_VIDEO_CONCURRENCY` | Code default `2` (`app/jobs.py:838`), AGENTS.md yêu cầu `1`, `.env` đang để `1`. Nguồn lỗi throttle. |

## 5. Câu hỏi còn mở

### 5.1 Đã đóng (vòng 2)

| ID | Câu hỏi | Kết luận | Quyết định |
|---|---|---|---|
| OQ-01 | Mode B lấy starting frame/ảnh minh họa từ đâu khi không có Google Flow credit? | **Nano Banana 3 của Antigravity** (không dùng credit Flow). claude-animation-skills không phải nguồn ảnh — nó vẽ procedural bằng three.js/canvas. | D-39, D-40, D-41 |
| OQ-02 | Nguồn dữ liệu phân tích đối thủ? | **Firecrawl** (đã có sẵn). YouTube Data API deferred (chưa có key). | D-42 |
| OQ-03 | Ngân sách / cap? | **Không có ngân sách cụ thể** — chiến lược do Antigravity quyết định. Target **~15 phút**, **1 credit/giây**, **re-render 30% là baseline** (không chặn — D-66). QC tự động **chưa tồn tại** → phải xây. | D-43…D-46, I-05, I-06, I-08 |
| OQ-04 | "Nhiều định dạng" gồm gì? | **16:9 dài (chính) + 9:16 short** (hậu kỳ cắt từ clip có sẵn). Không format thứ 3. | D-47, I-07, I-10 |
| OQ-05 | Agent có tự sửa source không? Chiến lược video thuộc config hay code? | **Được sửa source**, nhưng **chiến lược thuộc config**. Ranh giới config-vs-code tại §2.10. | D-48, I-11 |
| OQ-06 | Tool surface của Agent? | **MCP là chính** ở vòng 2 → **nâng lên "giao diện DUY NHẤT"** ở vòng 3 (D-55). | D-49 → D-55, I-09 |

### 5.2 Đóng trong vòng 3

| ID | Câu hỏi | Kết luận | Quyết định |
|---|---|---|---|
| OQ-07 | LLM nào viết lời? | **Không có LLM nào trong studio.** Chính Antigravity agent viết lời. 9Router không phải nguồn lời. Có thể sau này là OpenAI API — nhưng là *agent* dùng, không phải studio tự gọi. | D-51, D-52 |
| OQ-08 | Antigravity sinh ảnh gọi được từ Python không? | **`agy -p` bị cấm.** Studio không bao giờ gọi Antigravity CLI. Agent tự sinh ảnh rồi **nộp** qua MCP. | D-53, D-56 |

### 5.3 Còn mở

**Không còn câu hỏi chặn implement.** OQ-24 và OQ-25 đã đóng ở vòng 7 (D-80, D-95).

| ID | Câu hỏi | Blocking | Gợi ý |
|---|---|---|---|
| ~~OQ-24~~ | ~~Số nhân vật / số nền trong bộ Mode B~~ | — | **Đã đóng:** nhân vật = 1 + 1 + 10 (D-80). **Số nền còn để ngỏ** — đo sau tập đầu (D-81), không chặn vì bộ nền tái dùng (D-79). |
| ~~OQ-25~~ | ~~Trường bắt buộc / tuỳ chọn trong contract template~~ | — | **Đã đóng:** bắt buộc = `background` + `character` + (`data-start`/`data-duration`/`z-index` mỗi lớp) + (`data-composition-id`/`data-width`/`data-height`); tuỳ chọn = `foreground`/`camera`/`transition`/`motion`/`fx`/`audio`/`variables` (D-95). |

**Điều kiện chặn implement còn lại (không phải OQ):**

| Điều kiện | Ai làm | Trạng thái |
|---|---|---|
| **YouTube Data API credential** | PO cấp key (D-78) | **Code đang dựng** (vòng 8) — đọc metrics + OAuth, dùng stdlib, không cần thêm dependency. Credential PO đang chuẩn bị ⇒ không chặn code. Chặn D-74 (tiêu chí chọn template), AC-G-05/06 |
| ~~**Rubric QC**~~ | Agent đề xuất → **PO duyệt** (D-75) | **ĐÃ ĐƯỢC PO DUYỆT 2026-12-14.** Bản chuẩn: `docs/product/agents/qc.md` §4 + bản máy đọc `app/qc_rubric.py`. **Không còn chặn** R-QC-01, AC-I3-05 |
| **Bộ test chung cho contract template** | Dev, sau khi có rubric + vai trò | Chặn AC-D-02 (giờ đã xác minh bằng smoke test HyperFrames — D-93) |

> **HyperFrames CLI: ĐÃ CÀI + XÁC MINH** (D-93) — v0.10.41, `hyperframes doctor` pass, render mp4 thật thành công. **Không còn là điều kiện chặn.**


### 5.3b Đóng trong vòng 6

| ID | Câu hỏi | Kết luận | Quyết định |
|---|---|---|---|
| OQ-09 | Quota ảnh Antigravity cho Mode B? | **Không còn là vấn đề ở mức 225 ảnh/tập** — Mode B dùng **bộ nhân vật + bộ nền tái dùng** (D-68), ảnh có nền trong suốt thật (D-69). Số ảnh/tập giảm mạnh. Vẫn cần đo quota thực tế khi chạy tập Mode B đầu tiên. | D-68, D-69 |
| OQ-10 | QC tự động: ai quyết định cuối? | **Agent quyết** — nhưng **phải xây rubric trước**. Studio chấm 5 dimension là dữ liệu đầu vào, không phải quyền phủ quyết. Rubric: agent đề xuất → PO duyệt 1 lần → nằm trong `AGENT_RUNBOOK.md`. | D-65, D-75 |
| OQ-11 | Re-render 30%: ai đánh dấu scene trượt? | **Agent đánh dấu** (có vision), **studio đếm**. **30% không còn chặn** — vượt thì log + tiếp tục để thu thập dữ liệu. | D-66, D-67 |
| OQ-12 | Có lớp config trung gian? | **Có** — `config/strategy.yaml` + bảng `project_strategy`. YAML trước, DB đè sau. | D-71 |
| OQ-13 | 9:16 short có narration riêng? | **Có — agent viết lời riêng** cho bản dọc. | D-72 |
| OQ-14 | Template Mode B: studio giữ hay agent sinh? | **Agent tự tạo template mới cho dự án này** (không dùng template trong skill), lưu `templates/mode_b/` versioned; **studio giữ hợp đồng** (tên lớp + quy tắc compose + định nghĩa lỗi). Tiêu chí chọn = retention YouTube thật. | D-73, D-74, D-76, D-77 |
| OQ-19 | Rubric chấm sáng tạo: ai viết? | **Agent đề xuất, PO duyệt 1 lần**, rubric nằm trong `AGENT_RUNBOOK.md` versioned. | D-75 |
| OQ-20 | Hợp đồng template Mode B ràng buộc tới đâu? | **Tên lớp + quy tắc compose + định nghĩa lỗi.** Không đặt schema đầy đủ. | D-76 |
| OQ-21 | Visual universe khi agent tự tạo template? | **Xử lý bằng thực nghiệm**: test nhiều → đo retention → dùng cái hiệu quả. Không ép token style, không gate ảnh tham chiếu. | D-77 |
| OQ-22 | YouTube Data API? | **Tôi dựng code, PO cấp key sau.** Chặn D-74 cho tới khi có credential. | D-78 |
| OQ-23 | Bộ nhân vật + bộ nền Mode B: tái dùng hay sinh mới? | **Tái dùng theo Project** (bám D-05 protagonist cố định). | D-79 |

### 5.3c Đóng trong vòng 7

| ID | Câu hỏi | Kết luận | Quyết định |
|---|---|---|---|
| OQ-24 | Số nhân vật / số nền trong bộ Mode B | **Nhân vật: 1 protagonist + 1 phản diện chính + 10 nhân vật phụ** (= 12, có hồ sơ & quan hệ). **Số nền: chưa chốt** — đo sau tập đầu, không chặn (bộ nền tái dùng theo Project). | D-80, D-81 |
| OQ-25 | Trường bắt buộc / tuỳ chọn trong contract template | **Bắt buộc:** `background` + `character` + mỗi lớp có `data-start`/`data-duration`/`z-index` + composition gốc có `data-composition-id`/`data-width`/`data-height`. **Tuỳ chọn:** `foreground`/`camera`/`transition`/`motion`/`fx`/`audio`/`variables`. | D-94, D-95 |
| — | Trí nhớ nhân vật xuyên tập | **Tách 2 loại:** canon theo tập (append-only) + **digest nhân vật** (trạng thái hiện tại, thay thế). Agent viết tập sau dựa trên digest ⇒ không thể "quên". Digest là hình chiếu của canon, không phải nguồn độc lập. Mỗi mục ghi **gặp gì / vì sao / kết quả / ở đâu**. | D-82…D-86 |
| — | Runbook gộp quá nhiều việc | **Đúng — chia 6 vai trò**, mỗi vai trò 1 context riêng, giao tiếp qua MCP, không agent-gọi-agent. | D-87…D-92 |
| — | HyperFrames CLI | **Đã cài + xác minh bằng chạy thật** (v0.10.41, render mp4 27.6 KB). Contract thật đã đọc từ `dist/docs/`. | D-93, D-94 |
| — | Rubric QC (PO duyệt) | **PO ĐÃ DUYỆT 2026-12-14** — 5 trục, mốc neo 10/7/4/0, Evidence Rule, định tuyến về vai trò có lỗi. Bản chuẩn `docs/product/agents/qc.md` §4; bản máy đọc `app/qc_rubric.py`. Điều kiện tiên quyết D-65 đã thỏa. | D-75, D-92 |


### 5.3d Mở trong vòng 10 (Mode C — không chặn M1/M2)

| ID | Câu hỏi | Gợi ý mặc định | Blocking |
|---|---|---|---|
| **OQ-26** | Bộ ảnh Project lưu ở `data/assets/` hay `data/outputs/<id>/assets/`? | `data/assets/project/<project_id>/` (tái dùng qua tập — D-79) | M4 — **code xong**, chờ PO chốt để đổi đường dẫn |
| **OQ-27** | Có cache ảnh theo `prompt_hash` không? | **Có** — tiết kiệm tiền, đúng D-79 | M4 — **code xong**, chờ PO chốt |
| **OQ-28** | Cho Mode C chạy song song Mode A/B trên cùng DB không? | Có, nhưng `gemini.api` concurrency = 1 ⇒ FIFO (D-138) | M6 — **đã xong** (`gemini.api` concurrency 1, cooldown 2s) |
| **OQ-29** | Model text nào cho bước viết lời? | Chốt khi có key (đo chất lượng + chi phí) | M3 — **đã xong**, model đọc từ config (`NIGHTMARE_GEMINI_TEXT_MODEL`) |
| **OQ-30** | Ảnh nhân vật có tái dùng bộ nhân vật đã có của Mode B không? | Có — đọc `characters.image_asset_id` sẵn có trước khi sinh mới | M4 — **đã xong** (`_link_character_art` ghi `image_asset_id`) |

> **Điều kiện chặn duy nhất của Mode C:** `GEMINI_API_KEY` **cần bật cho Generative Language API** (3 key cũ trên máy đều 403 `PERMISSION_DENIED`). Key **không** commit; đặt trong `.env`. Chưa có key ⇒ M1 (seam adapter) và M2 (bảng trace + API + panel web) vẫn làm được, chưa gọi API.
>
> **Cập nhật 2026-12-17:** key đã có (xác thực OK) nhưng project AI Studio **hết credit trước** (HTTP 402 `RESOURCE_EXHAUSTED`) ⇒ mọi bước cần credit đều dừng ở `blocked_reason` và **resume được** sau khi nạp tiền (D-135). Xem [`MODE_C_ARCHITECTURE.md`](MODE_C_ARCHITECTURE.md) §13.4.

### 5.4 Đóng trong vòng 4

| ID | Câu hỏi | Kết luận | Quyết định |
|---|---|---|---|
| OQ-15 | Agent sống trong phiên Antigravity tương tác, hay chạy tự động? | **Antigravity CÓ hệ thống routine.** Dùng `/schedule` (cron 5-field) trong phiên **LOCAL** — chạm được MCP studio local (`http://127.0.0.1:8200/mcp`). `/automation` (cloud Remote Agents) **không** chạm được studio local ⇒ không dùng. ⇒ Vòng học tự động chạy **khi còn phiên local mở** (đã lên lịch, không cần user thao tác). | D-59, I-19 |
| OQ-16 | Studio có nên tự tạo ảnh dự phòng không? | **Không.** Hết quota ảnh → `blocked` + `blocked_reason='image_quota_exceeded'` → **đợi quota hồi rồi làm tiếp** (resume được; scene chưa có ảnh = `pending`, không `failed`). | D-60 |
| OQ-17 | Agent nộp ảnh bằng bytes hay prompt + path? | **Bytes (base64)**. | D-61 |

### 5.5 Đóng trong vòng 5

| ID | Câu hỏi | Kết luận | Quyết định |
|---|---|---|---|
| OQ-18 | Nguồn ảnh: agent-only hay có nhánh Flow? | **Tách theo mode.** Mode A: **toàn bộ ảnh đi qua Google Flow**. Mode B: agent sinh rồi nộp bytes qua MCP. ⇒ Quota ảnh **không còn chung**. | D-62, D-63 |
| — | Flowkit lỗi thời | Đã cập nhật `F:\truyen_ma\flowkit` lên upstream `v1.3.1` (`7d4f1bc`). Omni 1.2 Flash + multi-account routing. Test: 519 pass, 9 error do thiếu `pytest-mock`. | D-64 |

## 6. Change log

- **2026-12-18 (o)** — **Vòng 11: sửa hợp đồng "khoá asset" của Mode C sau khi chạy thật hỏng (D-147…D-154).** PO chốt 5 điểm về prompt ảnh (*"prompt ảnh từ giờ đều là nanobanana . kể cả mode a cũng cùng 1 lý thuyêt . chỉ khác provider"* ⇒ **D-151**; *"xóa luôn"* negative prompt ⇒ **D-150**) + art direction theo project (**D-149**) + thư viện ảnh dùng chung (**D-148**) + bỏ trần số nền. Sau đó PO chốt 4 quyết định kiến trúc: **code chọn asset** ở bước ⑥ (**D-153**) · **khoá asset ASCII không dấu, 1 nguồn** (**D-152**) · **1 template cho cả tập** · **1 ảnh/nhân vật**.
  · **Nguyên nhân gốc** (đọc `llm_call_traces` của tập `8c9eff4a`): bước ⑥ hỏng *"scene spec thiếu layer bắt buộc ['character']"*. **3 triệu chứng, 1 nguyên nhân** — *code và LLM không có hợp đồng về khoá asset*: (1) `scene_asset_key()` giữ dấu còn `asset_filename()` không ⇒ **khoá DB ≠ tên file trên đĩa** ⇒ join rỗng ⇒ trace ghi "Asset có sẵn: - chưa có"; (2) 9Router không có `responseSchema` ⇒ schema chỉ ép **bằng prompt**, mà prompt ⑥ không nhắc khoá ⇒ LLM trả **mô tả văn xuôi**; (3) `_scene_lines()` chỉ gửi lời kể ⇒ `scene["subject"]` rỗng **0/96** ⇒ không gán được nhân vật. Mode B đã publish không dính vì **code** tự gán (`bg_06_keeper_desk.png` dùng 15 lần / 136 scene).
  · **Đã làm:** `scene_asset_key()` → `ascii_slug()` (1 nguồn khoá) + `asset_key_map()` mới · `build_scene_assets()` — code gán nền theo cụm + nhân vật theo `subject`, scene không có nhân vật ⇒ không gán layer `character` · `make_scene_specs()` — LLM chỉ chọn **layer phụ**, khoá phải có thật, code ghi đè `assets`, `duration_seconds` do code quyết định ⇒ **không còn class lỗi "thiếu layer"** · `infer_subject()` — code suy ra nhân vật khi LLM bỏ trống · schema + prompt ③ bắt buộc `subject` + `environment` · bước ⑤ **1 ảnh/nhân vật**, chỉ sinh nhân vật **có mặt** · template → `comic_scene_v2.html` (`comic_parallax_v1` dùng `object-fit:cover` ⇒ ảnh nhân vật nền trong suốt phủ kín khung) · code luôn gán `char_height`/`char_align`/`char_opacity` (thiếu ⇒ placeholder sót ⇒ HyperFrames fail) · `scripts/migrate-mode-c-asset-keys.py` (idempotent, `--dry-run`) — **đã chạy: 7 asset + 7 file đổi tên; 25/25 khoá trỏ tới file tồn tại**.
  · **Vòng 11b — lần chạy thứ ba (`61e1ec78`) lộ 2 lỗi nữa, đều là giới hạn LLM (D-154):** bước ③ chỉ nhận **24/86** scene (`finish_reason: "stop"`) ⇒ 62 scene không có mô tả hình; bước ④ fail vì `active_joints` rỗng. **Đo thay vì đoán:** `max_tokens: 500` ⇒ `finish_reason: length`; `max_tokens: 50000` ⇒ `stop` + 8.586 token ⇒ **9Router KHÔNG có trần 500**. Nguyên nhân thật: `timeout_s: 120` ⇒ `minh` timeout ở prompt lớn ⇒ lùi `laguna-xs-2.1` (model này **tự dừng**). **Sửa:** chia lô **20 scene/lô** cho bước ③ + ④ · `timeout_s: 120 → 300` · **`max_tokens: 50000` tường minh** trong `config/providers.yaml` (trước đó **không** set ⇒ phụ thuộc mặc định 9Router) · `default_joints` cho rig `purposeful_prop_action` · scene LLM không trả về ở bước ④ ⇒ code điền chỉ đạo tối thiểu (validate của `acting_direction` **không** bắt được scene *thiếu*) · JSON hỏng ⇒ **retry** (PO: `minh` là model DUY NHẤT — không có model dự phòng). Ngoài ra: **"bỏ trần số nền" ≠ "không gom"** — 40/96 scene không biết nơi chốn ⇒ mỗi scene một cụm ⇒ **50 nền**; sửa: gom vào cụm của scene **liền trước** ⇒ **10 cụm**.
  · **Vòng 11d — lần chạy thứ tư (`b35a69a3`): lưu tiến độ từng lô (D-155).** Bước ③ chia 6 lô; lô 4 timeout (685s) ⇒ job fail ⇒ **mất 8 phút** vì 3 lô đã xong không được lưu. Sửa: `on_progress` lưu scene sau mỗi lô ⇒ lần `resume()` chỉ làm lô còn thiếu. Kèm: lỗi provider ⇒ `blocked_reason` + `resume()` **dừng** (không crash) + xoá block cũ khi provider sống lại (D-135).
  · **Vòng 11c — lần chạy thứ tư (`b35a69a3`) lộ 2 lỗi "dữ liệu" nữa:** (1) `environment` LLM viết **quá dài** ("vách đá vôi trong đường hầm bỏ hoang, Appalachia") ⇒ mỗi scene một nền ⇒ **92 nền / 102 scene** ⇒ sửa **prompt ③**: `environment` là **TÊN NƠI CHỐN 1-3 từ**, mô tả chi tiết nằm ở `visual_description`; (2) LLM viết `subject` = **"Người kể"/"T."/"Narrator, T."** — không phải tên trong roster ⇒ `make_art_set` sẽ sinh ảnh cho 18 "nhân vật" bịa ra (tốn credit) và bước ⑥ **không** gán được nhân vật ⇒ sửa: **roster là nguồn chân lý**, `subject` của LLM được map về roster bằng `infer_subject` (áp cho cả bước ⑤ và ⑥).
  · **Test** — `tests/test_mode_c.py` +21 test (khoá không dấu = tên file · `asset_key_map` · `build_scene_assets` theo cụm/nhân vật/khoá ma · `infer_subject` khớp theo từ · chia lô ③ + ④ · `default_joints` · scene bị bỏ sót · gom cụm nền · template ghim · prompt nền có mô tả thật · thử model khác khi JSON hỏng) + 3 test viết lại (LLM trả prose ⇒ **không raise**). Toàn suite xanh, lint sạch.
- **2026-12-13 (a)** — Tạo log, nạp D-01…D-22 từ handoff, verify repo, reconcile R-01…R-09, mở 12 câu hỏi.
- **2026-12-13 (b)** — Nhận trả lời vòng 1. Thêm D-23…D-38, I-01…I-04. Chốt hướng "agent tự trị". Viết bộ đặc tả `docs/product/`.
- **2026-12-13 (c)** — Nhận trả lời vòng 2. Thêm D-39…D-50, I-05…I-12. **Đóng OQ-01…OQ-06.** Bổ sung §2.10 (ranh giới config-vs-code). Mở OQ-07…OQ-14. Cập nhật toàn bộ bộ đặc tả.
- **2026-12-13 (d)** — Nhận trả lời vòng 3: **đảo chiều mô hình thực thi**. Thêm D-51…I-17 (I-13…I-17), §2.7 (vòng 3), §2.9 (ảnh hưởng quyết định cũ). **Đóng OQ-07, OQ-08.** Mở OQ-15…OQ-17. Tạo `AGENT_STUDIO_CONTRACT.md`. Cập nhật `PRODUCT_REQUIREMENTS`, `TWO_MODE_ARCHITECTURE`, `PRODUCTION_WORKFLOW`, `DOMAIN_MODEL`, `ACCEPTANCE_CRITERIA`, `AGENT_RUNBOOK`, `PRODUCT_BRIEF`, `README`.
- **2026-12-13 (e)** — Nhận trả lời vòng 4. Thêm **D-59** (Antigravity routine = `/schedule` local; `/automation` cloud không chạm được studio local), **D-60** (không provider ảnh dự phòng; hết quota ⇒ `blocked` chờ hồi rồi resume), **D-61** (nộp ảnh bằng bytes), **I-19**. **Đóng OQ-15, OQ-16, OQ-17.** Thêm **§2.13** trả lời trực tiếp câu hỏi của PO về quota ảnh chung & mode "toàn bộ media bằng Google Flow" ⇒ mở **OQ-18** (3 lựa chọn a/b/c). Verify repo bằng codebase-memory (Tier 2).
- **2026-12-13 (f)** — **Vòng 5: PO chốt Mode A = toàn bộ ảnh đi qua Google Flow.** Thêm **D-62** (nguồn ảnh tách theo mode — **đảo chiều D-57**), **D-63** (Mode B giữ nguyên D-56/D-57/D-61), **D-64** (flowkit đã update v1.3.1). Thêm **§2.14** (chi tiết update flowkit + 6 tác động lên studio). **Đóng OQ-18.** **Hủy I-17** (quota ảnh không còn chung). Cập nhật `TWO_MODE_ARCHITECTURE`, `PRODUCT_REQUIREMENTS`, `ACCEPTANCE_CRITERIA`, `DOMAIN_MODEL`, `AGENT_STUDIO_CONTRACT`, `PRODUCTION_WORKFLOW`, `README`, `PRODUCT_BRIEF`, `ANALYTICS_LEARNING_LOOP`.
- **2026-12-13 (g)** — **Vòng 6: đóng 6 câu hỏi còn mở + mở 5 câu mới.** Thêm **D-65…D-79**: QC do **agent quyết theo rubric** (D-65, D-75) · **30% re-render chỉ là baseline, vượt thì log + tiếp tục** (D-66) · agent đánh dấu scene trượt, studio đếm (D-67) · **Mode B: ảnh là nguyên liệu, dùng bộ nhân vật + bộ nền tái dùng theo Project** (D-68, D-79) · **Nano Banana 3 có nền trong suốt thật (RGBA PNG)** — verify qua tài liệu Google AI Studio (D-69) · **FlowKit chỉ là 1 option** (D-70) · **có lớp config `config/strategy.yaml` + bảng `project_strategy`** (D-71) · **9:16 có narration riêng** (D-72) · **agent tự tạo template Mode B**, studio giữ hợp đồng (D-73, D-76) · **tiêu chí chọn template = retention YouTube thật** (D-74, D-78) · **visual universe xử lý bằng thực nghiệm** (D-77). **Đóng OQ-09…OQ-14.** **Mở OQ-19…OQ-23.** Thêm 12 requirement mới (`R-QC-*`, `R-BUD-07`, `R-SF-08…10`, `R-AGT-11b`, `R-AGT-12`, `R-OUT-04`, `R-MODB-10/11`, `R-ANL-02b`). Cập nhật `TWO_MODE_ARCHITECTURE`, `AGENT_STUDIO_CONTRACT`, `PRODUCT_REQUIREMENTS`, `ACCEPTANCE_CRITERIA`, `DOMAIN_MODEL`, `PRODUCTION_WORKFLOW`, `ANALYTICS_LEARNING_LOOP`, `UI_UX_SPEC`, `AGENT_RUNBOOK`, `PRODUCT_BRIEF`, `README`.
- **2026-12-14 (h)** — **Vòng 8: kiến trúc nền tảng v2 (D-96…D-107).** PO: *"không muốn kiến trúc kiểu code chặn 1 từ khoá nhất định"* + *"tts làm theo dạng provider API cắm bất kỳ endpoint nào"*. Chốt: **rules-as-data** — bỏ 6 danh sách từ/ngưỡng khỏi code, đưa vào `config/rules/*.yaml` + `config/prompt/*.yaml`, có `severity`/`rationale`/`expires_at` (D-96) · **ranh giới invariant vs policy** để spec không tự phá chính nó (D-97) · `MOTION-001` → `warn` (D-98), `CHAR-001` giữ `block` nhưng dữ liệu trong YAML (D-99), Agent chỉ thêm luật `warn`/`log` (D-100) · **provider registry khai báo** 3 adapter kind + `fallback` rỗng (D-101) · **bỏ mặc định `deterministic`/pink noise** (D-102) · **TTS cắm endpoint bất kỳ**, một giọng/tập ở v2 (D-103), tham số/DSP/cache trong config (D-104) · **song song theo tài nguyên** với job lease + `config/resources.yaml` (D-105) · **Python cho v2, Rust chỉ là cột mốc** (D-106) · **UI làm đủ 8 route như P6** (D-107 — PO không đồng ý thu về 3 màn). Tạo mới [`PLATFORM_ARCHITECTURE.md`](PLATFORM_ARCHITECTURE.md) + [`TTS_PROVIDER_SPEC.md`](TTS_PROVIDER_SPEC.md). **Chưa sửa một dòng code nào** — vòng này thuần đặc tả.
- **2026-12-15 (i)** — **Agent #8 `channel_manager` (D-125) & Reusable Horror BGM Auto-Ducking (D-126).** Thêm vai trò thứ 8 `channel_manager` giữa `qc` và `publisher` (+ vòng hậu kiểm 12h/24h/48h sau `publisher`) với luật dữ liệu tại `config/prompt/channel_manager.yaml` (đối chiếu `@mrnightmare` & `@LetsReadPodcast`, phản biện thumbnail thực tế/bố cục Trái→Phải, giám sát 12h/24h/48h qua YouTube Data/Analytics API và lưu `channel_learnings`) + thêm tầng nhạc nền kinh dị tái dùng (`app/bgm.py`, `data/assets/music/`, `scripts/apply_horror_bgm.py`) hỗ trợ file tạo từ Google Flow Music với sidechain auto-ducking dưới giọng `mrkane` và `-c:v copy`.
- **2026-12-15 (j)** — **Retention-Curve → Scene Drop-Off → Strategy Auto-Feedback (D-127) & Dynamic Novel Action Synthesis (D-128).** (1) `monitor_youtube_checkpoints.py` + `app/channel_manager.py` kéo trực tiếp biểu đồ `audienceWatchRatio` theo `elapsedVideoTimeRatio` từ YouTube Analytics API, map các điểm tụt view mạnh nhất ngược vào đúng Scene trong `timeline.json` (lời thoại, beat, template, nền) và tự đẩy chỉ thị sửa cách viết/dựng cho `narrator` / `director` / `acting_director` vào `project_strategy` (`update_strategy`) cho tập sau. (2) `app/mode_b.py` + MCP (`list_mode_b_templates`, `register_action_template`) + `acting_director.md` / `artist.md` cho phép agent tự vẽ sprite + tự tạo `templates/mode_b/action_<slug>.html` mới được kiểm tra hợp đồng & vision mỗi khi truyện có hành động mới, chạy động qua `build_dynamic_scene_spec` không cần `if/else` cứng.
- **2026-12-17 (l)** — **Vòng 10 (tiếp): Mode C ĐÃ HIỆN THỰC — code vào repo, test xanh.** Sau khi thiết kế (mục (k) ở trên) đã được duyệt, PO yêu cầu: *"thế thì làm mode C đi"*. Kết quả: **6 nhánh code song song, file-disjoint**, tất cả đã merge vào branch `feat/mode-c-gemini-direct`:
  · **Adapter** `app/platform/adapters/gemini.py` — kind `gemini` mới (2 hợp đồng: `generateContent` text JSON theo schema + `interactions` ảnh base64), dùng lại `http_post_json` + `build_auth_headers`, **không** thêm dependency (D-131).
  · **Thân 8 bước** `app/mode_c.py` (schema + `GeminiBridge` + loader prompt) + `app/mode_c_pipeline.py` (8 hàm bước). Prompt nằm ở `config/prompt/mode_c.yaml` — **luật là dữ liệu** (D-96, D-132).
  · **`GeminiBridge`** — 1 hàm `generate_json()` phục vụ 4 bước text (D-133); **mọi** lời gọi ghi 1 dòng `llm_call_traces` (request + response raw + parsed + lỗi + thời gian) (D-134).
  · **Tích hợp pipeline** `app/jobs.py` — `_run_mode_c_rewrite` / `_storyboard` / `_assets` / `_video` / `_assemble`, bám **cùng máy trạng thái** với Mode A/B nên `resume()` sau khi bị block là tiếp tục được. `_mode_c_guard` biến lỗi quota/schema/thiếu-asset thành block **resume được** — không fallback im lặng (D-135). `app/production.py` chạy `assemble` **tường minh** cho Mode C (D-136).
  · **Minh bạch cho PO** — `GET /api/episodes/{id}/llm-calls` (secret mask bằng `mask_secrets` + redact `?key=` trong cột `error`) + panel **"LLM Trace"** trên web (Monitor): mỗi dòng mở rộng để xem *gửi gì* / *nhận về gì* (D-134).
  · **Chuẩn hoá** — `PRODUCTION_MODES += "gemini"` · `EpisodeInput.production_mode` · `default_production_mode` nhận `gemini` · MCP `create_episode` enum 3 mode · `config/providers.yaml` provider `gemini` · `config/resources.yaml` resource `gemini.api` (concurrency 1, cooldown 2s — D-138) · `stage_resource()` có nhánh thứ 3 (D-142).
  · **Doc** — `MODE_C_ARCHITECTURE.md` §13 (bản đồ code thật + phần còn thiếu) · `TWO_MODE_ARCHITECTURE.md` reconcile 3 mode (D-141).
  · **Test** — `tests/test_mode_c.py` (40 test: adapter · bridge · từng bước · tích hợp trọn đường, có provider cấm để chứng minh Mode C **không** chạm Google Flow) + `tests/test_mode_c_api.py` (17 test). **Toàn suite: 1300 test xanh.**
  · **Sửa 2 lỗi có sẵn** phát hiện khi làm: (1) `GET /api/settings` đọc `default_production_mode` sai tầng nesting ⇒ mode đã lưu bị báo sai; (2) PUT settings trộn metadata của row vào `strategy_json`.
  · **⛔ Blocker vận hành:** key Gemini đã xác thực nhưng project AI Studio **hết credit trước** (HTTP 402 `RESOURCE_EXHAUSTED`) ⇒ **chưa chạy được lời gọi thật nào**. Code sẵn sàng; nạp credit là chạy. Chi tiết: `MODE_C_ARCHITECTURE.md` §13.4.
- **2026-12-17 (n)** — **Vòng 10 (tiếp): HƯỚNG DẪN VIẾT GỐC + SỬA 4 LỖI THIẾT KẾ LỘ RA KHI CHẠY TẬP THẬT (D-145, D-146).** PO cung cấp **hướng dẫn viết gốc của kênh** (4 khối prompt, 36.568 ký tự) — **chưa từng có trong repo**. Nhân vật thật là **The Narcissistic Manipulator** (art dealer thao túng), *khác* bản `narrator_victor_kane.yaml` cũ (thám tử lý trí). PO chốt: guide = **cấp độ phần mềm**; `brand_bible` = cùng nhân vật nhưng nói nhiều hơn về *quan hệ giữa các nhân vật* + *tác dụng từng vật phẩm*; **chuẩn 15 phút giữ nguyên**. Đã: lưu guide vào `config/prompt/victor_kane_authoring_guide.md` · sửa `narrator_victor_kane.yaml` theo guide (5 phần + 5 kỹ thuật + AI-Proofing + 8–10k ký tự) · thêm `app/authoring_guide.py` loader.
  · **Sửa ②** dùng guide gốc, yêu cầu độ dài **ngay từ đầu** (PO: không dùng vòng mở rộng), trả **prose** (không JSON) ⇒ đo thật: **10.500 ký tự / 1.747 từ** (trước: 856 từ).
  · **Sửa ③** chia scene **bằng code** (`_segment_script_sentences`) ⇒ **102 scene / 17,1 từ mỗi scene** (Mode B: 21,2).
  · **Sửa ⑤** gom cụm nền theo `environment` ⇒ **20 nền cho 102 scene** (đúng D-122) ⇒ **25 ảnh/tập** (Mode B: 39).
  · **Sửa ④** chuẩn hoá enum/joints/motivation do 9Router bịa (không có `responseSchema`) ⇒ không còn fail 3–5 phút/lần.
  · **Thời lượng** dùng công thức Mode B (`pace_scenes`) + ngân sách 15 phút (D-43) ⇒ **12,1 phút**.
  · **Toàn suite xanh**, lint sạch.
- **2026-12-17 (m)** — **Vòng 10 (tiếp): Mode C đi 2 đường — TEXT qua 9Router, ẢNH thẳng Gemini (D-143, D-144).** PO: *"gọi thử lại gemini đi . lệnh rẻ để check thôi . làm thêm đường gọi từ api gemini platfrom của google . tự kiếm docs công khai mà xem nhé . llm sẽ dùng llm từ 9router"*. Đã làm:
  · **Đọc docs công khai Google** (aistudio.google.com/docs, 2026-12-17) ⇒ xác nhận hợp đồng thiết kế đúng: Interactions API (`POST /v1beta/interactions`, header `Api-Revision: 2026-05-20`) là đường **khuyến nghị**, dùng cho **cả** text lẫn ảnh; ảnh trả `steps[]→model_output→content[]→image→data` (base64); `background:"transparent"` ⇒ PNG RGBA. Đã thêm đường này làm **chính** cho Gemini (D-144), `generateContent` giữ làm đường dự phòng (fallback **chỉ** khi server báo path/model không có — lỗi 400/429/402 thì nổi lên, không che).
  · **Gemini có credit trở lại** (trước đó 402 `RESOURCE_EXHAUSTED`) — `GET /v1beta/models` trả 200, 73 model v1beta. Lưu ý: `gemini-2.5-flash-lite` và `gemini-3.8-flash-lite` trả **404** (không còn dùng được / không có cho v1beta) ⇒ model mặc định của studio là `gemini-3.8-flash`.
  · **Adapter `router_text` MỚI** (`app/platform/adapters/router_text.py`) — LLM text qua 9Router (OpenAI-compatible). 9Router **không** có `responseSchema` ⇒ JSON theo schema được **ép bằng prompt** rồi parse + kiểm tra shape; có retry (2 lần, delay 5s) + model dự phòng; timeout 120s (đo thật: timeout 600s × 3 retry làm 1 lời gọi mất **31 phút**).
  · **Mode C chia đôi** (`app/mode_c.py`): bước ①②③④⑧ (text) ⇒ 9Router; bước ⑤ (ảnh) ⇒ Gemini thẳng. Cả hai đều ghi trace giống nhau ⇒ PO vẫn xem được "gửi gì / nhận về gì" (D-134). Nếu 9Router hỏng hẳn ⇒ lùi Gemini và **ghi `FALLBACK:` vào cột `error`** để PO thấy.
  · **Model 9router = `minh`** (lựa chọn của PO). Đo thật 2026-12-17: `minh` 5.2s · `nvidia/poolside/laguna-xs-2.1` 2.4s (dự phòng) · `nvidia/minimaxai/minimax-m3.1-flash` 26.7s. `minh` từng trả 503 (upstream `deepseek-v4.1-flash-free` chết) ⇒ đó là lý do cần retry + dự phòng.
  · **Đã chạy thật** 3 bước đầu Mode C qua 9Router (nguồn truyện 3 câu): `extract_beats` (3.7s) → `write_script` (9.2s) → `build_storyboard` (28.4s) ⇒ **10 scene** có `shot_type` + `target_duration_seconds`. Tổng 41s. Chưa gọi sinh **ảnh** (bước tốn tiền nhất) — chờ PO duyệt.
  · **Test** — thêm 10 test cho `router_text` + 2 test cho bridge 2 đường. Toàn suite **xanh**.
- **2026-12-17 (k)** — **Vòng 10: Mode C — code + LLM gọi Gemini API trực tiếp (D-129…D-142).** PO: *"nó lấy nguyên luồng hoạt động của mode B nhưng được cụ thể hóa . bản thân nó tự gọi gemini api không phải openrouter . đảm bảo về sau tôi xem được ở mode C nó gửi gì cho llm và llm trả về gì . tức là mode C thay phần làm việc của AI Agent bằng code + llm"*. Chốt: Mode C là **đường thứ ba tự trị** (D-129) · gọi thẳng `generativelanguage.googleapis.com`, **không** qua 9router (D-130) · cần **adapter kind `gemini` mới** vì `http_json` chỉ 1 pointer + 1 encoding (D-131) · **8 bước cố định**, 6 bước LLM + 2 bước render (D-132) · **1 hàm `generate_json` phục vụ 4 bước text** (D-133) · **bảng `llm_call_traces` là bắt buộc** — PO xem được payload gửi/response nhận (D-134) · lỗi Gemini ⇒ `blocked` + resume, **không** fallback im lặng (D-135) · Mode C chạy `assemble` tường minh (D-136) · 3 bảng mới/thiếu writer: `llm_call_traces`, `assets`, `acting_directions` (D-137) · tài nguyên `gemini.api` concurrency 1 (D-138) · thứ tự M1…M6 với **M2 (trace + panel web) trước M1** (D-139) · dừng ở `awaiting_final_review`, **không** tự publish (D-140) · `TWO_MODE_ARCHITECTURE.md:46` thành stale (D-141) · tên mode = `gemini` (D-142). **Mở OQ-26…OQ-30** (§5.3d) — không chặn M1/M2. Tạo [`MODE_C_ARCHITECTURE.md`](MODE_C_ARCHITECTURE.md) + artifact archify `.archify/workflow-mode-c-20261217-063721/mode-c.html` (26 source reference verified tại `ea032ab`). **Chưa sửa một dòng code nào; chưa gọi API; chưa tốn credit.**
- **2026-12-30** — **Mode A flow-first + quota-aware nhiều ngày (D-156).** PO chốt Q1 *"tạo ảnh thì có thể fall back nhưng mà video thì không"*; áp dụng đề xuất cho Q2–Q5 (wait ảnh/video 1800s, throttle 120s, margin 60s, giữ 720p, không tự gọi `/admin/flow/credits`, `manual_hold`/`manual_media_required` không chặn daily scheduler, giữ auto-publish). Viết spec [`MODE_A_FLOW_QUOTA_SPEC.md`](MODE_A_FLOW_QUOTA_SPEC.md) (APPROVED) — triển khai TDD: `ProviderError.retry_at`, `flow-video` quota-aware theo credits/`credits_reset_at` (~50 credits/tài khoản/ngày), `flow-image` fallback muse cho opaque + `retry_at`, `quota_wait` (`flow_quota_wait:<image|video>:<until>`), pipeline không tạo manual task cho quota, quota worker + pipeline guard + daily scheduler due-retry/in-flight, UI format blocked_reason thân thiện; dọn tập `666382b2` (3 manual task oan scene 97–99 + review final stale) để Flow render nốt.
- **2026-12-30 (b)** — **PO dừng code, chỉ hoàn thiện tài liệu spec (không đổi quyết định D-156).** Bổ sung vào `MODE_A_FLOW_QUOTA_SPEC.md`: §0 thuật ngữ/hợp đồng dữ liệu sentinel, làm rõ chọn profile/retry/429/pinned/fallback ảnh, `pipeline_guard` non-blocking, quota worker/scheduler/UI format, bảng env, ước tính quota, AC-23…AC-31 + ma trận test, rollout ghi rõ **chưa chạy** (không đụng DB/strategy/`.env`, chưa cleanup `666382b2`), rủi ro và §9.1 làm rõ bổ sung. Test quota mới chưa viết; code WIP trong working tree không phải bản phát hành cho tới khi PO mở lại.
