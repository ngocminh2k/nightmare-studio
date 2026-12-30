# Spec Delta

## Purpose

Xếp hạng story eligible theo một scoring versioned, minh bạch và có thể tái lập, để hệ thống chọn truyện phù hợp với chiến lược kênh thay vì chỉ chọn bài mới nhất hoặc điểm Reddit cao nhất.

## ADDED Requirements

### Requirement: Tạo ranking snapshot có phiên bản
Mỗi lần xếp hạng SHALL lưu score, rank, thời điểm, scoring version và các feature đầu vào; cùng một snapshot phải có thể giải thích lại mà không phụ thuộc trạng thái dữ liệu hiện tại.

#### Scenario: Xếp hạng kho truyện
- **WHEN** ranking job chạy trên các story eligible
- **THEN** mỗi story nhận score/rank và snapshot chứa đủ feature, version và timestamp

#### Scenario: Dữ liệu feature thay đổi
- **WHEN** YouTube metrics hoặc Reddit score được cập nhật
- **THEN** hệ thống tạo snapshot mới và không ghi đè bằng chứng của snapshot cũ

### Requirement: Kết hợp tín hiệu Reddit và bài học YouTube
Scoring SHALL kết hợp các tín hiệu đã có bằng chứng như độ mới, điểm/engagement nguồn, độ dài, lịch sử sử dụng, genre/topic và `channel_learnings`/YouTube metrics phù hợp; feature thiếu dữ liệu MUST được đánh dấu missing thay vì tự đặt thành thành công.

#### Scenario: Có bài học cùng topic
- **WHEN** channel_learnings có retention/CTR/watch-time evidence cho topic hoặc genre của story
- **THEN** ranking dùng tín hiệu đó theo trọng số cấu hình và lưu evidence reference trong snapshot

#### Scenario: Không có bài học phù hợp
- **WHEN** không có YouTube evidence đủ gần với genre/topic của story
- **THEN** ranking dùng fallback feature đã cấu hình, đánh dấu `youtube_signal_missing` và không tuyên bố score được học từ YouTube

### Requirement: Giải thích score và loại trừ
Hệ thống SHALL trả breakdown score, evidence references, confidence và các rule khiến story bị hạ điểm hoặc không eligible.

#### Scenario: Người dùng xem vì sao story đứng đầu
- **WHEN** UI hoặc agent yêu cầu ranking explanation
- **THEN** response liệt kê contribution của từng feature, evidence và scoring version

#### Scenario: Story bị loại
- **WHEN** story bị excluded do duplicate, đã dùng, thiếu nội dung hoặc vi phạm rule
- **THEN** story không được chọn và response ghi exclusion reason riêng, không chỉ trả score bằng không

### Requirement: Chọn story theo ranking một cách idempotent
Selection SHALL khóa story đủ điều kiện trong một thao tác nguyên tử, ghi actor/trigger/rationale và không trả cùng story cho hai episode đồng thời.

#### Scenario: Scheduler chọn tự động
- **WHEN** lịch sản xuất đến hạn và không có story đang bị khóa
- **THEN** hệ thống chọn story eligible có ranking cao nhất theo filter chiến lược, ghi trigger `scheduled` và trả story_id

#### Scenario: Hai yêu cầu chọn đồng thời
- **WHEN** hai worker cùng yêu cầu story tiếp theo
- **THEN** chỉ một yêu cầu nhận story đó; yêu cầu còn lại nhận story kế tiếp hoặc lỗi no-eligible, không tạo liên kết trùng
