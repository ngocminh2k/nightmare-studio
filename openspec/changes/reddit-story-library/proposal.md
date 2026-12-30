# Proposal

## Why

Hệ thống hiện chỉ có adapter discovery chọn một truyện Reddit chưa dùng rồi đưa thẳng vào một episode; chưa có kho truyện bền vững để cào nhiều truyện, phân loại, xếp hạng, tái sử dụng và theo dõi vòng đời. Vì vậy luồng tạo tập thủ công vẫn bắt người vận hành điền `title` và `source_text`, trái với mục tiêu sản xuất không cần nhập nguồn bằng tay và làm mất giá trị của dữ liệu metrics YouTube đã thu thập.

## What Changes

- Thêm capability kho truyện nguồn (`story library`) lưu từng truyện Reddit đã phát hiện/cào, nội dung chuẩn hóa, URL canonical, hash chống trùng, subreddit, thời điểm crawl và trạng thái vòng đời.
- Thêm crawler job chạy theo lịch, có thể resume, ghi lỗi từng candidate và không làm hỏng kho khi một bài bị xóa/rate-limit.
- Thêm phân loại dữ liệu cho truyện: thể loại, chủ đề, tag và độ tin cậy/nguồn của phân loại; cho phép cập nhật lại khi taxonomy hoặc model thay đổi.
- Thêm scoring/ranking truyện kết hợp tín hiệu nguồn (điểm Reddit, độ mới, độ dài, trạng thái đã dùng) với `channel_learnings`/YouTube metrics; lưu lý do và phiên bản scoring để giải thích thứ hạng.
- Thêm API/UI xem, lọc, tìm kiếm, loại trừ, đánh dấu đã chọn/đã dùng và chọn một truyện cụ thể cho episode.
- Khi đến lịch hoặc người dùng bấm tạo tập tự động, hệ thống chọn truyện đủ điều kiện từ kho theo ranking; nếu không có truyện phù hợp thì ghi lý do và không tạo episode rỗng.
- **BREAKING**: Luồng tạo episode của cả Mode A (`flow`), Mode B (`code`) và Mode C (`gemini`) sẽ nhận `story_id` từ kho làm đầu vào chuẩn và tự điền title/source URL/source text; form dán title/nội dung chỉ còn là fallback thủ công rõ ràng, không phải luồng mặc định.
- Story selection là hạ tầng dùng chung; mỗi production mode vẫn giữ pipeline renderer/LLM riêng và chỉ thay đổi cách nhận source input.
- Giữ các discovery adapter hiện tại như nguồn ingest; không coi việc adapter trả về một `SourceStory` là đã hoàn thành tính năng kho truyện.

## Capabilities

### New Capabilities

- `story-library`: Kho truyện nguồn với ingest, lưu trữ, phân loại, lifecycle, filtering và lựa chọn truyện cho mọi production mode.
- `story-ranking`: Xếp hạng truyện có giải thích, kết hợp tín hiệu Reddit và bài học/metrics từ YouTube.
- `story-ingestion-scheduler`: Crawler Reddit chạy theo lịch, retry/resume, deduplication và ghi nhận lỗi theo candidate.

### Modified Capabilities

- Không có spec hiện hữu dưới `openspec/specs/`; các yêu cầu product hiện nằm trong `docs/product/` và sẽ được thay thế/triển khai dần bởi các capability mới này.

## Impact

- SQLite schema/repository: bảng story library, crawl runs, classifications, ranking snapshots, selection/use history và liên kết `episodes.story_id` cho mọi mode.
- `app/discovery.py`, `app/ego_browser_discovery.py`, `app/firecrawl_discovery.py`: đổi vai trò thành adapter ingest trả candidate/metadata cho crawler.
- Scheduler/worker: job crawl, classify, rank, retention và auto-selection, không hardcode Mode A.
- REST/MCP/UI: endpoint quản lý kho, chọn story khi tạo episode cho `flow`/`code`/`gemini`, filter/sort và trạng thái crawler.
- Analytics/YouTube learning: đọc `channel_learnings`, metrics retention/CTR/watch-time đã lưu; không tự bịa điểm nếu thiếu evidence.
- Tests, migration, runbook và tài liệu product; không thay đổi pipeline riêng, preset TTS, provider media hoặc quy tắc render của từng mode.
