# Spec Delta

## Purpose

Cung cấp một kho truyện nguồn bền vững để hệ thống lưu, tra cứu, phân loại, tái sử dụng và liên kết truyện với episode thay vì chỉ chọn một truyện rồi bỏ thẳng vào pipeline.

## ADDED Requirements

### Requirement: Lưu story candidate chuẩn hóa
Hệ thống SHALL lưu mỗi story candidate với URL canonical, title, nội dung chuẩn hóa, content hash, nguồn/subreddit, thời điểm phát hiện, thời điểm cào đầy đủ và lifecycle status.

#### Scenario: Lưu candidate mới
- **WHEN** crawler nhận một Reddit post hợp lệ chưa có trong kho
- **THEN** kho tạo một story record có canonical URL và content hash, đồng thời giữ trạng thái `discovered` hoặc `crawled` theo mức dữ liệu đã nhận

#### Scenario: Candidate trùng
- **WHEN** crawler nhận lại cùng post qua URL khác hoặc cùng content hash
- **THEN** hệ thống không tạo bản ghi truyện thứ hai và liên kết lần phát hiện vào record hiện có

### Requirement: Quản lý lifecycle story
Story SHALL có lifecycle phân biệt `discovered`, `crawled`, `classified`, `eligible`, `selected`, `in_production`, `used`, `excluded` và `failed`; chuyển trạng thái phải giữ lý do và timestamp.

#### Scenario: Chọn story nhưng pipeline chưa chạy xong
- **WHEN** một story được gắn vào episode của bất kỳ production mode nào nhưng episode chưa hoàn tất
- **THEN** story ở trạng thái `in_production` và không bị ẩn khỏi lịch sử/resume

#### Scenario: Episode thất bại trước khi dùng story
- **WHEN** pipeline `flow`, `code` hoặc `gemini` dừng hoặc fail trước khi story được dùng thành công
- **THEN** hệ thống ghi failure reason và cho phép story quay lại trạng thái eligible theo policy retry, không xóa nội dung

### Requirement: Phân loại story có nguồn và phiên bản
Hệ thống SHALL lưu genre, topic và tags cùng classifier/source, confidence và taxonomy version; record thiếu phân loại không được giả định là đã phân loại.

#### Scenario: Phân loại thành công
- **WHEN** classifier trả về kết quả hợp lệ
- **THEN** story lưu nhãn, confidence, nguồn phân loại và phiên bản taxonomy để có thể tái lập

#### Scenario: Phân loại lỗi hoặc confidence thấp
- **WHEN** classifier lỗi hoặc confidence dưới ngưỡng cấu hình
- **THEN** story vẫn được giữ trong kho, có trạng thái phân loại cần xử lý và không bị gán nhãn chắc chắn

### Requirement: Tra cứu và lọc kho truyện
Hệ thống SHALL cho phép đọc danh sách story theo project/nguồn/lifecycle/genre/topic/tag/thời gian và tìm kiếm title hoặc nội dung; kết quả SHALL trả ranking hiện tại cùng lý do loại trừ nếu story không eligible.

#### Scenario: Người dùng mở kho truyện
- **WHEN** người dùng yêu cầu danh sách story eligible cho một production mode
- **THEN** hệ thống trả các story đủ điều kiện theo thứ tự ranking, có title, preview, nhãn, score, source URL và trạng thái

#### Scenario: Lọc theo chủ đề
- **WHEN** người dùng lọc topic `haunted-house`
- **THEN** chỉ story có topic tương ứng và không bị excluded/used theo filter được trả về

### Requirement: Tạo episode từ story_id
API tạo episode SHALL chấp nhận `story_id` làm đầu vào chuẩn cho `flow`, `code` và `gemini`; hệ thống MUST tự điền title, source URL và source text từ story record, kiểm tra quyền/project và ghi liên kết story-episode.

#### Scenario: Tạo Mode A từ kho
- **WHEN** người dùng chọn một story eligible và bấm tạo episode với `production_mode=flow`
- **THEN** episode được tạo với title/source lấy từ kho mà không yêu cầu nhập lại title hoặc source text và tiếp tục vào pipeline Mode A

#### Scenario: Tạo Mode B từ kho
- **WHEN** người dùng chọn một story eligible và bấm tạo episode với `production_mode=code`
- **THEN** episode được tạo với title/source lấy từ kho mà không yêu cầu nhập lại title hoặc source text và tiếp tục vào pipeline Mode B

#### Scenario: Tạo Mode C từ kho
- **WHEN** người dùng chọn một story eligible và bấm tạo episode với `production_mode=gemini`
- **THEN** episode được tạo với title/source lấy từ kho mà không yêu cầu nhập lại title hoặc source text và tiếp tục vào pipeline Mode C

#### Scenario: story_id không hợp lệ
- **WHEN** request tham chiếu story không tồn tại, khác project, excluded hoặc đang bị khóa bởi episode khác
- **THEN** request bị từ chối với lỗi có lý do và không tạo episode

### Requirement: Giữ fallback nhập thủ công có nhãn
Hệ thống SHALL vẫn cho phép tạo episode bằng title/source text do người vận hành cung cấp cho mỗi production mode, nhưng phải đánh dấu nguồn là manual và không coi record đó là story trong kho nếu chưa qua ingest.

#### Scenario: Người dùng chọn dán thủ công
- **WHEN** người dùng chọn explicit manual fallback, chọn một trong `flow`, `code` hoặc `gemini`, và gửi title cùng source text
- **THEN** episode được tạo với source type `manual`, không bắt buộc story_id và UI hiển thị rõ đây không phải story đã crawl
