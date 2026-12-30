# Tasks

## 1. Schema và repository

- [x] 1.1 Thiết kế và chạy migration additive cho `stories`, `story_crawl_runs`, `story_crawl_candidates`, `story_classifications`, `story_ranking_snapshots/features`, `story_selections`, cùng `episodes.story_id/source_type`; xác minh DB cũ mở được và episode cũ không bị đổi dữ liệu.
- [x] 1.2 Thêm repository model/CRUD cho story candidate, canonical URL/content hash, lifecycle transition, classification và selection history; viết unit tests cho duplicate, lifecycle và project ownership.
- [x] 1.3 Thêm repository truy vấn/filter/phân trang story theo status, genre, topic, tag, thời gian và text; xác minh query trả ranking/exclusion metadata đúng contract.

## 2. Ingest và crawl scheduler

- [x] 2.1 Chuẩn hóa adapter Reddit/ego-browser/Firecrawl thành ingest candidate contract có metadata và evidence; viết adapter contract tests bằng fixture, không gọi mạng thật.
- [x] 2.2 Implement ingest coordinator canonicalize URL, deduplicate hash, giới hạn nội dung và upsert idempotent; xác minh cùng post qua URL khác chỉ có một story record.
- [x] 2.3 Implement crawl run/checkpoint/candidate attempt với retry backoff, terminal error và resume; viết tests cho crash giữa listing, rate-limit một post và post bị xóa.
- [x] 2.4 Nối crawl job vào scheduler và manual trigger, có run status/counters/log; cập nhật runbook với lệnh dry-run và xác minh scheduler chỉ ingest/classify/rank, không tự tạo episode nếu chưa qua selection.

## 3. Classification và ranking

- [x] 3.1 Thêm classifier port/result schema lưu genre/topic/tags, source, confidence và taxonomy version; viết tests cho success, low confidence và classifier failure.
- [x] 3.2 Implement feature extraction từ Reddit metadata, lifecycle và `channel_learnings`/YouTube metrics; viết tests chứng minh evidence reference, missing signal và không hardcode keyword nội dung.
- [x] 3.3 Implement versioned ranking snapshot với breakdown, missing evidence, confidence và exclusion reasons; xác minh cùng fixture cho ra score tái lập và snapshot cũ bất biến.
- [x] 3.4 Implement atomic/idempotent `select_next_story` với filters, `production_mode` (`flow`/`code`/`gemini`), trigger, actor, rationale và reservation; viết concurrency tests chứng minh hai worker không nhận cùng story và không lẫn reservation giữa các mode.

## 4. API, MCP và UI kho truyện

- [x] 4.1 Thêm REST endpoints cho crawl runs, story list/detail/filter/classify/rank/explanation và explicit selection; viết API tests cho success, ownership, production mode và lỗi no-eligible.
- [x] 4.2 Thêm MCP tools tương ứng cho agent đọc kho, xem ranking evidence và chọn story; xác minh tool schema/error không cho agent bypass selection contract và hỗ trợ cả ba mode.
- [x] 4.3 Thêm màn hình story library: search/filter genre/topic/status, score breakdown, source URL, exclusion reason, crawl state và action chọn story cho `flow`/`code`/`gemini`; viết UI/API test cho các trạng thái empty/loading/error.
- [x] 4.4 Cập nhật product/runbook/API docs mô tả story lifecycle, classification evidence, ranking explanation và thao tác crawl thủ công; xác minh route/command trong tài liệu khớp implementation.

## 5. Tích hợp tạo episode và các production mode

- [x] 5.1 Mở rộng create-episode request cho mọi mode để nhận `story_id`, tự snapshot title/source URL/source text và lưu `source_type=library`; viết tests từ story eligible đến episode cho `flow`, `code` và `gemini`.
- [x] 5.2 Sửa UI tạo episode của Mode A/`flow`, Mode B/`code` và Mode C/`gemini`: mặc định chọn story từ kho, không bắt nhập title/source text; giữ modal manual paste explicit và hiển thị nhãn `manual`; viết E2E cho cả story path và manual fallback của từng mode.
- [x] 5.3 Nối scheduler production vào selection service tại thời điểm tạo tập, truyền `production_mode`, ghi actor/trigger/rationale và giải phóng reservation nếu tạo episode thất bại; viết integration tests cho scheduled/manual selection ở cả ba mode.
- [x] 5.4 Kiểm tra tương thích các client cũ và các mode A/B/C: request manual hiện tại vẫn chạy, episode từ story giữ đúng mode, renderer/LLM pipeline riêng không đọc nhầm story reservation; chạy test API hiện hữu và migration regression.

## 6. Integration verification

- [x] 6.1 Chạy test suite liên quan story/repository/scheduler/API/UI và xác minh coverage cho các nhánh duplicate, retry, classification missing, ranking evidence, atomic selection và cross-mode isolation.
- [x] 6.2 Chạy dry-run crawl + rank trên DB fixture và xác minh báo cáo deliverable gồm số candidate, số eligible, top story, lý do xếp hạng, mode strategy và không tạo episode ngoài ý muốn.
- [x] 6.3 Chạy release/E2E smoke với các luồng `crawl -> classify -> rank -> chọn -> tạo flow episode`, `... -> tạo code episode` và `... -> tạo gemini episode`; lưu bằng chứng vào `docs/testing/`.
