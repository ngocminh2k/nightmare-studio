# Spec Delta

## Purpose

Đảm bảo ảnh nền tái dùng từ thư viện chỉ được gán khi nhãn và ngữ cảnh khớp chính xác, đồng thời lưu vết nguồn gốc để phát hiện và ngăn ảnh của bối cảnh khác xuất hiện dưới nhãn sai.

## ADDED Requirements

### Requirement: Exact canonical label match for reused backgrounds

Hệ thống SHALL chỉ tái dùng ảnh nền từ thư viện khi nhãn chuẩn của nền đích khớp hoàn toàn với nhãn chuẩn (hoặc alias tường minh) của entry thư viện. Việc so khớp MUST bỏ tiền tố `bg_NN_`, dấu, hoa/thường và chuẩn hoá số ít/số nhiều đơn giản (ví dụ `cells` → `cell`).

#### Scenario: prison cell does not match inside car

- **WHEN** nền đích có nhãn `bg_01_prison_cell` và thư viện chỉ có entry `bg_04_inside_car`
- **THEN** hệ thống MUST NOT tái dùng `bg_04_inside_car` và phải coi như không tìm thấy nền khớp an toàn để chuyển sang sinh ảnh mới

#### Scenario: singular and plural background labels unify

- **WHEN** nền đích có nhãn `bg_05_prison_cells` và thư viện có entry `bg_01_prison_cell`
- **THEN** hai nhãn được coi là cùng canonical label `prison cell` và được phép tái dùng ảnh nền đúng bối cảnh

#### Scenario: exact canonical label is allowed to reuse

- **WHEN** nền đích có canonical label `inside car` và thư viện có entry `bg_04_inside_car` với canonical label `inside car`
- **THEN** hệ thống được phép tái dùng ảnh `bg_04_inside_car` theo đúng alias/nhãn chuẩn

### Requirement: No hint or generic-token matching for library lookup

Tra thư viện nền SHALL chỉ dùng nhãn chuẩn của nền đích (và alias tường minh nếu có). Hệ thống MUST NOT dùng `hint`, `visual_description`, `narration` hay bất kỳ từ chung đơn lẻ nào như `inside`, `room`, `prison`, `roof`, `corridor`, `tunnel` làm căn cứ tái dùng.

#### Scenario: visual description word inside does not trigger reuse

- **WHEN** hint của nền `prison cell` chứa mô tả "Inside a cramped flooded prison cell" và không có entry thư viện khớp canonical label
- **THEN** hệ thống MUST NOT chọn `bg_04_inside_car` hay bất kỳ ảnh nào khác chỉ vì từ `inside`

#### Scenario: ambiguous library candidates fail closed

- **WHEN** có nhiều ảnh thư viện khác nhau cùng khớp canonical label nhưng chưa có alias tường minh để chọn
- **THEN** hệ thống MUST NOT chọn ngẫu nhiên hoặc theo thứ tự thư viện; lookup trả về không khớp an toàn để sinh ảnh mới hoặc báo lỗi cần alias

### Requirement: Safe generation fallback when library has no match

Khi không có entry thư viện khớp an toàn, hệ thống SHALL sinh ảnh nền mới qua provider ảnh đã cấu hình (Gemini 1K) với prompt đúng bối cảnh. Nếu sinh ảnh thất bại, hệ thống SHALL dừng stage với lỗi rõ ràng và MUST NOT gán thay ảnh nền khác bối cảnh hoặc để trống nền.

#### Scenario: no library match generates a new background

- **WHEN** nhãn `prison cell` không có entry thư viện khớp canonical label
- **THEN** hệ thống tạo ảnh nền mới từ Gemini 1K và lưu metadata nguồn là ảnh sinh mới

#### Scenario: generation failure stops the asset stage

- **WHEN** provider ảnh trả lỗi khi sinh ảnh nền không có trong thư viện
- **THEN** stage assets MUST fail với lỗi nêu nhãn nền và nguyên nhân, không tái dùng ảnh thư viện khác bối cảnh

### Requirement: Provenance and semantic audit of background assets

Mỗi ảnh nền được dùng trong tập SHALL lưu canonical label, nguồn (`library` hoặc `gemini`), asset key và thời lượng sử dụng; hệ thống SHALL có audit phát hiện hai canonical label khác nhau dùng chung một file ảnh hoặc nhãn đích không khớp ngữ nghĩa với entry thư viện nguồn.

#### Scenario: audit flags prison cell mapped to inside car image

- **WHEN** audit kiểm tra tập `d5da485c` có `bg_01_prison_cell` trỏ tới `library_path` của `bg_04_inside_car.png`
- **THEN** báo cáo audit MUST đánh dấu vi phạm mapping nhãn–ảnh và nêu rõ entry thư viện nguồn

#### Scenario: audit flags duplicate file shared by different canonical labels

- **WHEN** hai nhãn canonical khác nhau như `flooded tunnel` và `prison tunnel` cùng trỏ tới một file ảnh mà không có alias tường minh
- **THEN** báo cáo audit MUST đánh dấu vi phạm dùng chung ảnh và liệt kê các nhãn bị ảnh hưởng
