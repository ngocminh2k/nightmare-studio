# Spec Delta

## Purpose

Quản lý pool ảnh nền theo từng bối cảnh, cung cấp ước lượng thời lượng cho LLM trước khi chọn/gọi nền và gán nền luân phiên theo vòng sao cho mỗi scene/đoạn có nền giữ 4,0–8,0 giây, không lặp một nền liên tục.

## ADDED Requirements

### Requirement: Scene and background duration stay within four to eight seconds

Mỗi scene SHALL giữ thời lượng trong khoảng 4,0–8,0 giây như `pace_scenes`. Mỗi scene SHALL được gán đúng một ảnh nền với thời lượng giữ nền bằng thời lượng scene đó, nằm trong 4,0–8,0 giây; MUST NOT kéo dài một ảnh nền qua nhiều scene liên tiếp hoặc cắt nền thành đoạn ngắn hơn 4,0 giây.

#### Scenario: one background held for the scene duration

- **WHEN** một scene có `target_duration_seconds` là 7,6 giây và pool của bối cảnh có ít nhất 2 ảnh nền
- **THEN** scene spec gán đúng một đoạn nền từ 0,0 đến 7,6 giây, thời lượng giữ nền 7,6 giây nằm trong [4,0; 8,0] và khác ảnh nền của scene liền trước

#### Scenario: long run of same environment never reuses one background continuously

- **WHEN** 41 scene liên tiếp cùng bối cảnh `prison cell` có thời lượng mỗi scene trong [4,0; 8,0] giây
- **THEN** mỗi scene có một nền riêng với thời lượng bằng thời lượng scene, cùng một ảnh nền MUST NOT xuất hiện ở hai scene liền kề, và thời gian giữ nền tối đa là thời lượng scene lớn nhất (không vượt 8,0 giây) thay vì 262,4 giây

#### Scenario: out-of-range scene or background duration is rejected

- **WHEN** một scene có thời lượng 3,5 giây hoặc 9,0 giây, hoặc đoạn nền có thời lượng ngoài [4,0; 8,0] giây
- **THEN** readiness gate MUST báo vi phạm thời lượng và không cho render

### Requirement: LLM receives estimated segment duration before background decisions

Trước khi LLM quyết định, mô tả hoặc gọi nền cho một đoạn, payload gửi LLM SHALL chứa `estimated_duration_seconds` của từng scene/đoạn (ước lượng từ lời kể theo công thức `pace_scenes`, kẹp trong 4,0–8,0 giây). Thời lượng cuối `target_duration_seconds` SHALL được truyền cho bước lập prompt nền; thay đổi lời kể phải cập nhật lại ước lượng, MUST NOT dùng giá trị rỗng hoặc mặc định 5 giây khi chưa tính.

#### Scenario: background planning payload includes duration estimate

- **WHEN** một scene có lời kể ước lượng 6,4 giây và hệ thống gọi LLM để mô tả/chọn nền
- **THEN** payload của bước nền và bản ghi plan của scene đó MUST chứa `estimated_duration_seconds` 6,4 (và `target_duration_seconds` khớp nếu đã có) để LLM biết đoạn kéo dài bao lâu

#### Scenario: narration change refreshes duration estimate

- **WHEN** lời kể của scene thay đổi làm ước lượng từ 4,5 giây thành 8,0 giây
- **THEN** payload LLM và bản ghi plan của scene MUST được cập nhật thành 8,0 giây, không dùng lại giá trị cũ 4,5 giây

### Requirement: Compatible background pool of at least three variants

Mỗi bối cảnh xuất hiện từ 2 scene trở lên trong tập SHALL có pool tối thiểu **3 ảnh nền** (`pool_size = 3`, đọc từ `config/rules/background_asset.yaml`) tương thích ngữ nghĩa với bối cảnh đó trước khi render. Nếu thiếu pool, readiness MUST fail với lỗi nêu rõ bối cảnh; MUST NOT render bằng ít hơn 3 ảnh nền cho chuỗi nhiều scene cùng bối cảnh.

#### Scenario: environment with multiple scenes requires three backgrounds

- **WHEN** bối cảnh `prison cell` xuất hiện 77 scene nhưng pool chỉ có 1 hoặc 2 ảnh nền
- **THEN** readiness gate MUST fail, nêu rõ thiếu biến thể nền cho `prison cell` (cần 3) và không bắt đầu render video

#### Scenario: single-scene environment may use one background

- **WHEN** một bối cảnh chỉ xuất hiện đúng 1 scene và có 1 ảnh nền khớp canonical label
- **THEN** pool 1 ảnh cho bối cảnh đó được chấp nhận vì không có nguy cơ lặp liên tiếp

### Requirement: Cyclic background rotation without adjacent repetition

Với mỗi bối cảnh có pool từ 2 ảnh, hệ thống SHALL gán nền theo vòng round-robin xác định trước (ví dụ A→B→C→A với pool 3). Cùng một ảnh nền MUST NOT được gán cho hai scene liền kề nhau; một ảnh chỉ được dùng lại sau khi các ảnh khác trong pool đã được dùng hết một vòng.

#### Scenario: pool of three cycles round-robin

- **WHEN** bối cảnh có pool [A, B, C] (pool_size = 3) và có 7 scene liên tiếp cần nền
- **THEN** chuỗi nền theo scene MUST là một chu kỳ round-robin liên tục (A, B, C, A, B, C, A) với mọi vị trí kề nhau khác ảnh

#### Scenario: pool of two alternates

- **WHEN** bối cảnh có pool [A, B] và có 4 scene liên tiếp cần nền
- **THEN** chuỗi nền MUST luân phiên A, B, A, B (hoặc bắt đầu từ B) và không có hai scene liền kề dùng cùng ảnh

### Requirement: Environment semantic integrity for every assignment

Mọi nền được gán SHALL thuộc pool của đúng canonical environment của scene đó (hoặc alias tường minh); MUST NOT dùng ảnh thuộc bối cảnh khác. Báo cáo kiểm tra SHALL liệt kê bối cảnh, pool, chuỗi nền theo scene và thời lượng giữ nền để đối chiếu.

#### Scenario: assignment from another environment is rejected

- **WHEN** scene có environment `prison cell` nhưng lịch nền gán asset thuộc pool `inside car`
- **THEN** readiness gate MUST báo lỗi sai bối cảnh và không cho render

#### Scenario: readiness report lists rotation and hold durations

- **WHEN** một tập hợp lệ vượt qua readiness gate
- **THEN** báo cáo kiểm tra MUST ghi từng scene với environment, background asset key, bắt đầu/kết thúc, thời lượng giữ nền và vị trí trong chu kỳ pool

### Requirement: Deterministic resumable background plan stored in scene spec

Lịch gán nền (scene number, background asset key, start/end seconds, duration, pool cycle index) SHALL được lưu trong scene spec của tập và tạo tất định từ storyboard cùng pool. Resume MUST giữ nguyên lịch đã lưu cho scene đã có; nếu pool hoặc storyboard thay đổi, lịch liên quan SHALL được tính lại và đánh dấu clip cần render lại.

#### Scenario: resume keeps saved background plan unchanged

- **WHEN** pipeline resume trên tập đã có scene spec và pool không đổi
- **THEN** lịch nền đã lưu MUST được giữ nguyên, không gán lại và không đánh dấu render lại clip không liên quan

#### Scenario: changed pool invalidates affected plans and clips

- **WHEN** pool của một bối cảnh được bổ sung hoặc thay đổi ảnh nền
- **THEN** lịch nền của các scene thuộc bối cảnh đó MUST được tính lại và các clip bị ảnh hưởng MUST được đánh dấu cần render lại
