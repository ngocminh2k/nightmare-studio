# Spec Delta

## Purpose

Tự động duy trì kho truyện bằng các lần crawl Reddit có lịch, có checkpoint/resume và cô lập lỗi từng candidate để một bài bị xóa hoặc rate-limit không làm mất cả lượt crawl.

## ADDED Requirements

### Requirement: Chạy crawl theo lịch và theo lệnh
Hệ thống SHALL hỗ trợ crawl theo lịch cấu hình và crawl thủ công; mỗi lần chạy có run id, source configuration, started/finished time, status và thống kê candidate.

#### Scenario: Lượt crawl theo lịch bắt đầu
- **WHEN** scheduler đến thời điểm crawl
- **THEN** hệ thống tạo crawl run, ghi cấu hình subreddit/time window và bắt đầu ingest mà không cần nhập title/source text

#### Scenario: Người dùng crawl thủ công
- **WHEN** người dùng yêu cầu crawl ngay với filter hợp lệ
- **THEN** hệ thống tạo run riêng, không làm mất hoặc reset checkpoint của run khác

### Requirement: Crawl nhiều candidate và checkpoint
Một crawl run SHALL xử lý nhiều candidate trong giới hạn cấu hình, lưu checkpoint sau từng candidate/page và có thể resume sau restart mà không cào lại candidate đã hoàn tất.

#### Scenario: Crawl bị restart
- **WHEN** worker bị dừng sau khi xử lý một phần listing
- **THEN** run tiếp tục từ checkpoint gần nhất, giữ các record đã ingest và không tạo duplicate

#### Scenario: Hết giới hạn lượt crawl
- **WHEN** run đạt page/candidate/rate budget cấu hình
- **THEN** run kết thúc với thống kê partial rõ ràng và giữ các candidate đã thu thập

### Requirement: Cô lập lỗi candidate và retry có backoff
Lỗi fetch/parse/classify của một candidate SHALL được lưu với error code, attempt và next retry time; worker MUST tiếp tục candidate khác và không retry vô hạn.

#### Scenario: Một bài bị rate-limit
- **WHEN** Reddit trả rate-limit cho một post
- **THEN** candidate được đánh dấu retryable với backoff, run tiếp tục các post khác và không đánh dấu toàn bộ run failed

#### Scenario: Candidate bị xóa hoặc body không đọc được
- **WHEN** post không còn tồn tại hoặc không có nội dung hợp lệ sau policy retry
- **THEN** candidate ghi terminal failure/excluded reason và run vẫn hoàn thành với failed count

### Requirement: Kiểm soát duplicate và content safety
Crawl SHALL canonicalize URL, kiểm tra hash, giới hạn kích thước/nội dung theo cấu hình và không lưu candidate không phù hợp rule nguồn; dữ liệu crawl phải được lưu như untrusted text.

#### Scenario: URL canonical khác nhau
- **WHEN** cùng một Reddit post xuất hiện với query/slug khác
- **THEN** canonicalizer quy về một identity và không tạo story duplicate

#### Scenario: Nội dung vượt giới hạn
- **WHEN** body vượt giới hạn kích thước hoặc không đạt rule tối thiểu
- **THEN** hệ thống không đưa vào eligible, ghi rejection reason và tiếp tục crawl

### Requirement: Kích hoạt classify và rank sau ingest
Khi candidate đã crawl đầy đủ, hệ thống SHALL enqueue classify/rank theo trạng thái; lỗi downstream không được làm mất story đã lưu.

#### Scenario: Ingest hoàn tất
- **WHEN** story body và metadata đã được lưu thành công
- **THEN** story chuyển sang trạng thái chờ classify/rank và có thể được xử lý lại độc lập

#### Scenario: Classifier hoặc ranking service unavailable
- **WHEN** bước downstream không chạy được
- **THEN** story vẫn giữ nội dung/trạng thái crawled cùng error evidence và được retry ở run sau
