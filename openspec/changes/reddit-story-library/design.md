# Design

## Context

Theo `proposal.md` và ba spec của change, discovery hiện đang trả một `SourceStory` trực tiếp cho `production.start/auto_prepare`, còn SQLite chỉ có dữ liệu nguồn nằm trong `episodes`. Các adapter Reddit/ego-browser/Firecrawl đã có thể lấy bài nhưng chưa có lớp ingest nhiều candidate, checkpoint, phân loại hoặc ranking. Hệ thống đã có scheduler/job infrastructure và dữ liệu `channel_learnings`/YouTube metrics cần được dùng làm evidence, nhưng chưa có liên kết story với episode.

Ba production mode có pipeline riêng: `flow` (Mode A), `code` (Mode B) và `gemini` (Mode C). Story library là source-selection layer dùng chung trước các pipeline đó; change này không được làm cho scheduler, API hoặc UI chỉ biết một mode.

## Goals / Non-Goals

**Goals:**

- Tạo lớp story library độc lập với episode, nhưng có liên kết rõ ràng khi story được chọn.
- Biến discovery adapter thành nguồn candidate có thể chạy qua cùng một ingest contract.
- Bảo đảm selection nguyên tử, resume được và không mất story khi production fail.
- Cho phép REST/MCP/UI và scheduler dùng cùng một hàm chọn story, cùng ranking snapshot và cùng explanation.
- Cho phép tạo episode từ `story_id` cho `flow`, `code` và `gemini`, trong khi giữ nguyên pipeline xử lý riêng của từng mode.
- Giữ manual paste làm fallback tương thích, nhưng phân biệt `manual` với story ingest.

**Non-Goals:**

- Không thay đổi nguồn sự thật của `episodes.title/source_url/source_text` sau khi episode đã tạo.
- Không tự động viết lại nội dung Reddit hoặc tự động publish chỉ vì story đã crawl.
- Không thêm classifier/LLM provider mới trong change này; classifier là port có kết quả versioned, provider cụ thể có thể cắm sau.
- Không hợp nhất hoặc thay thế pipeline renderer/LLM của Mode A, B hoặc C.
- Không chạy đồng thời nhiều flowkit account, không thay đổi TTS/media/render contract.

## Decisions

### 1. Tách `stories` khỏi `episodes`, liên kết bằng `story_id` và history

Thêm bảng story/library và bảng selection/use history thay vì nhét candidate vào `episodes`. `episodes.story_id` nullable để tương thích tập cũ; `source_type` (`library`/`manual`/`legacy`) giúp UI và audit phân biệt nguồn. Khi tạo episode từ story, snapshot title/url/text vào episode như hiện tại để pipeline của bất kỳ mode nào resume không phụ thuộc việc story bị reclassify sau đó.

**Alternative:** dùng `episodes` làm inbox. Không chọn vì không biểu diễn được candidate chưa sản xuất, nhiều lần crawl, classification/ranking snapshot và retry sau production fail.

### 2. Ingest contract chung cho adapter

Giữ các adapter hiện có nhưng chuẩn hóa output thành candidate metadata + body + fetch evidence. Một ingest coordinator chịu canonical URL, hash, limits, upsert và error isolation. Adapter không tự quyết định `used`, không tự tạo episode và không tự chấm điểm.

**Alternative:** viết lại toàn bộ Reddit scraper. Không chọn vì ego-browser/Firecrawl/Camoufox có các môi trường khác nhau; cần tái dùng adapter và chỉ thay ranh giới trách nhiệm.

### 3. Checkpoint theo crawl run và candidate

Mỗi run có config snapshot, cursor/page checkpoint, counters và status. Mỗi candidate có attempt/error/next retry. Commit story candidate sau từng đơn vị xử lý; restart tiếp tục từ checkpoint và idempotent upsert theo canonical URL/hash.

**Alternative:** một transaction bao toàn bộ listing. Không chọn vì post bị rate-limit hoặc process crash sẽ làm mất cả lượt crawl và lock DB dài.

### 4. Classification là dữ liệu versioned, không phải cột keyword cứng

Lưu taxonomy version, classifier/source, confidence và raw evidence cùng kết quả genre/topic/tags. Rule eligibility có thể từ chối candidate thiếu nhãn, nhưng không hardcode từ khóa nội dung trong code; config/rules là nơi đặt policy nếu cần.

**Alternative:** chỉ lưu một chuỗi `category`. Không chọn vì không audit/reclassify được và không diễn đạt được confidence.

### 5. Ranking snapshot và feature provider

Tách feature extraction khỏi scorer. Feature provider đọc Reddit metadata, story lifecycle và `channel_learnings`/YouTube metrics; scorer trả score + breakdown + missing evidence + version. Snapshot bất biến giúp UI giải thích và regression test.

Khi không có matching YouTube evidence, scorer dùng fallback cấu hình và gắn cờ missing; không gán giá trị “học từ YouTube” giả.

**Alternative:** tính score động khi query. Không chọn vì kết quả thay đổi không audit được và khó tái lập selection.

### 6. Một selection service cho mọi production mode

`select_next_story` nhận project, filters/strategy, trigger, actor và production mode (`flow`, `code`, hoặc `gemini`); transaction kiểm tra eligible rồi ghi reservation/selection trước khi tạo episode. Endpoint UI, scheduler và các API tạo tay gọi cùng service. Tạo episode thành công ghi `story_id`; lỗi tạo episode giải phóng reservation theo policy, còn story vẫn giữ lịch sử.

Selection không chọn renderer, model hay pipeline step của mode. Nó chỉ cấp source snapshot; sau đó episode đi vào pipeline riêng của mode đã yêu cầu.

**Alternative:** UI, scheduler và từng mode tự `SELECT ... ORDER BY score`. Không chọn vì race condition, logic lệch nhau và không có rationale thống nhất.

### 7. Tương thích API tạo episode

Bổ sung request path `story_id` cho mọi production mode và để `title/source_text` optional khi có story_id. Manual path phải khai báo rõ `source_type=manual` hoặc dùng endpoint/modal fallback hiện tại. Không tự động lấy story trong endpoint generic nếu caller chưa yêu cầu, để tránh thay đổi bất ngờ cho các client cũ.

### 8. Scheduler job và retention

Thêm các job độc lập: crawl, classify, rank và retention/cleanup. Crawl theo lịch không xóa story đã dùng; cleanup chỉ xử lý raw fetch/error artifact theo policy, giữ metadata và source evidence cần audit. Scheduler production gọi selection tại thời điểm tạo tập với mode được cấu hình, không pre-consume hàng loạt story.

## Risks / Trade-offs

- [Reddit thay đổi DOM hoặc rate-limit] → giữ nhiều adapter, error isolation, backoff và health evidence; không đánh dấu cả run failed vì một post.
- [Kho tăng nhanh làm query/ranking chậm] → index canonical URL/hash/status/topic, phân trang và snapshot ranking theo run.
- [YouTube metrics sparse hoặc lệch topic] → lưu evidence reference/confidence và fallback có cờ missing; không dùng score như sự thật tuyệt đối.
- [Story bị chọn đồng thời cho các mode khác nhau] → unique reservation/selection constraint trong transaction và test race/idempotency theo project + story.
- [Migration DB hiện tại] → migration additive; tập cũ có `story_id=NULL`, source type legacy; rollback không xóa snapshot episode.
- [Nội dung Reddit không đáng tin] → coi text là untrusted data, escape khi hiển thị, giới hạn kích thước và không thực thi markup/URL từ body.
- [Một mode vô tình đọc nhầm reservation của mode khác] → selection/episode contract mang `production_mode`, test cross-mode và không cho renderer truy cập reservation thô.

## Migration Plan

1. Tạo migration additive cho stories, crawl_runs/candidates, classifications, ranking_snapshots/features, story_selections và cột nullable `episodes.story_id/source_type`.
2. Backfill các episode có `source_url/source_text` thành record legacy tùy chọn, không tự gán là Reddit-crawled nếu thiếu evidence.
3. Nối adapter hiện tại vào ingest coordinator; bật manual crawl trước, sau khi có evidence mới bật lịch mặc định.
4. Thêm API/MCP/UI story library và tạo episode từ story cho cả `flow`, `code`, `gemini`; giữ manual paste route cho client cũ.
5. Bật ranking/scheduler sau khi có test fixture metrics và crawl evidence; chạy dry-run không tạo episode để kiểm tra score và mode selection.
6. Rollback: tắt scheduler/crawl feature flag và quay về adapter/manual flow; giữ dữ liệu story và snapshot để không mất audit.

## Open Questions

- Không có câu hỏi nào cần PO quyết định để bắt đầu implementation; subreddit/time window/retention và mode mặc định có thể là cấu hình mặc định và điều chỉnh sau bằng config.
