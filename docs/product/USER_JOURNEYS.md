# Nightmare Studio — User Journeys

**Status:** Draft for Product Owner review · 2026-12-13

Hành trình được viết từ góc nhìn người dùng (một người, chủ kênh). Agent là người thực hiện phần lớn công việc.

---

## J-1. Tạo tập mới (hành trình chính)

| Bước | Người | Hệ thống |
|---|---|---|
| 1 | Mở Control, bấm **"Tạo tập mới"** | — |
| 2 | — | Agent đọc chiến lược + canon + metrics + đối thủ → chọn chủ đề → ghi log quyết định |
| 3 | — | Agent nghiên cứu source (Reddit) hoặc tự viết |
| 4 | — | Agent viết lời (ngôi thứ nhất) → tự chấm → viết lại nếu cần |
| 5 | — | Agent chia scene (3–5s) → sinh starting frame → sinh clip |
| 6 | — | Agent tạo narration + chọn giọng + chọn music + gán SFX → mix → dựng master (+ short nếu bật) |
| 7 | — | Agent tạo thumbnail/title/description/subtitle → quality gate |
| 8 | — | Agent xếp lịch publish |
| 9 | — | Agent upload YouTube → ghi canon |
| 10 | — | Agent thu thập metrics theo lịch → học → điều chỉnh chiến lược |

**Điểm chạm của người dùng:** chỉ bước 1. Có thể bước 1 + (nếu muốn xem tức thì) theo dõi ở Monitor.

**Cảm nhận mong đợi:** "Tôi bấm một nút, đi làm việc khác, quay lại thì video đã lên kênh."

---

## J-2. Theo dõi tiến trình (Monitor)

| Bước | Người | Hệ thống |
|---|---|---|
| 1 | Mở Monitor | Hiển thị tập đang chạy, stage hiện tại, tiến độ từng scene |
| 2 | Xem credit đã tốn, lỗi nếu có | Cập nhật realtime |
| 3 | Thấy "blocked — hết Flow credit" | Hiển thị lựa chọn: chờ credit / chạy lại bằng Mode B |
| 4 | Xem log Agent quyết định gì | Hiển thị rationale + evidence |

**Điểm chạm:** bước 3 là điểm người dùng **phải** can thiệp — nhưng vì lý do tài nguyên, không vì nội dung.

---

## J-3. Xem lại tập đã xong + góp ý (Review)

| Bước | Người | Hệ thống |
|---|---|---|
| 1 | Chọn tập đã đăng | Hiện video, thumbnail, title, description |
| 2 | Đọc log Agent: đã quyết định gì, dựa trên bằng chứng nào | Hiển thị rationale + evidence + `evidence_strength` |
| 3 | Gõ góp ý ("tập 3 mở đầu hơi chậm") | Lưu vào `feedback` |
| 4 | — | Agent đọc feedback, phân tích, quyết định mức độ ưu tiên, hành động nếu đủ bằng chứng, ghi log |

**Cảm nhận mong đợi:** góp ý của tôi không bị bỏ qua, nhưng cũng không phải lệnh — AI tự quyết định mức độ ưu tiên dựa trên bằng chứng.

---

## J-4. Quản lý kênh (Channel Bible)

| Bước | Người | Hệ thống |
|---|---|---|
| 1 | Sửa lore, narrative identity, continuity rules | Đây là **bản sắc** — Agent không được chạm vào |
| 2 | Thêm/sửa character (ngoài protagonist) | Ảnh tham chiếu, mô tả, voice profile |
| 3 | Thêm environment, prop | Tái sử dụng giữa các tập |
| 4 | Chỉnh art direction (style tokens) | Áp cho cả Mode A và Mode B |
| 5 | Đặt protagonist | Đúng 1 per Project |

**Cảm nhận mong đợi:** đây là chỗ duy nhất tôi "sở hữu" — AI làm việc, tôi định nghĩa thế giới.

---

## J-5. Đối mặt giới hạn tài nguyên

| Bước | Người | Hệ thống |
|---|---|---|
| 1 | Agent báo "hết Flow credit" | Tập dừng ở `blocked`, `blocked_reason='no_flow_credits'` |
| 2 | Chọn: chờ credit / chạy lại bằng Mode B | Mode B khởi động pipeline không cần Flow (ảnh do Antigravity sinh) |
| 3 | Hoặc: tăng cap / mua credit | Chốt chặn tài nguyên được nới |

**Điểm chạm:** đây là hành trình **duy nhất** người dùng phải ra quyết định trong vòng sản xuất. Chấp nhận được, vì nó là quyết định về tiền và thời gian, không phải về nội dung.

**Biến thể mới (vòng 2):**
| Tình huống | Hệ thống làm gì |
|---|---|
| Hết quota ảnh — **tách theo mode** (D-62) | Mode B (Antigravity): `blocked` + `image_quota_exceeded`, **chờ quota hồi rồi làm tiếp** (D-60). Mode A (Flow): `blocked` + `no_flow_credits` / lỗi quota ảnh Flow — **dùng account khác qua rotation**, không chờ nếu còn account |
| Agent không nộp đủ ảnh (quota hết, session đóng, lỗi) | Scene `pending`, tập `blocked` — studio **không** tự sinh ảnh thay (D-57); UI hiện "chờ agent nộp ảnh"; resume được khi quota hồi (D-60) |
| Agent offline khi tới giờ publish | Studio vẫn upload theo lịch (I-13) — UI hiện "Agent offline" nhưng tập vẫn chạy |
| Cần agent xử lý việc (đọc metrics, rà soát chiến lược) mà agent chưa mở session | Việc nằm trong hàng đợi `agent_tasks`; routine `/schedule` cron của phiên Antigravity **local** đọc và xử lý khi phiên còn sống (D-59) — nếu không còn phiên thì chờ phiên sau |
| QC trượt nặng, re-render vượt 30% | **Không dừng** — log + tiếp tục (D-66). Chỉ `blocked` khi hết credit Flow. User xem cảnh báo nhẹ trên UI |

---

## J-6. Học từ kết quả (Agent tự làm)

| Bước | Người | Hệ thống |
|---|---|---|
| 1 | — | T+7: metrics sơ bộ |
| 2 | — | T+28: metrics ổn định → so cohort |
| 3 | — | Đủ bằng chứng → đề xuất thay đổi → áp dụng → ghi log |
| 4 | Mở Analytics xem | Thấy metric + quyết định đã áp dụng |

**Cảm nhận mong đợi:** kênh tự tiến hoá. Tôi không phải lên lịch post thủ công nữa.

---

## J-7. Lịch đăng

| Bước | Người | Hệ thống |
|---|---|---|
| 1 | Mở Schedule | Thấy lịch tới hạn, đã đăng, kế hoạch tương lai do Agent lập |
| 2 | Đọc rationale của Agent cho mỗi lịch | "Chủ đề X vì 3 kênh đối thủ có view cao nhưng 1 kênh chưa làm" |
| 3 | (Tùy chọn) Sửa lịch | Được phép — đây là lịch, không phải nội dung |

**Cảm nhận mong đợi:** lịch do AI lập, tôi có thể can thiệp nếu muốn, nhưng mặc định thì AI tự lo.

---

## Ma trận: ai làm gì

| Công việc | Người | Agent | Tự động |
|---|---|---|---|
| Bấm "Tạo tập mới" | ✅ | | |
| Chọn chủ đề | | ✅ | ✅ |
| Nghiên cứu / viết lời | | ✅ | ✅ |
| Chia scene | | ✅ | ✅ |
| Sinh starting frame | | ✅ | ✅ |
| Render video | | ✅ | ✅ |
| Narration + music + SFX | | ✅ | ✅ |
| Dựng master + short | | ✅ | ✅ |
| Thumbnail + title + description | | ✅ | ✅ |
| Quality gate | | ✅ | ✅ |
| Xếp lịch publish | | ✅ | ✅ |
| Upload YouTube | | ✅ | ✅ |
| Thu thập metrics | | ✅ | ✅ |
| Điều chỉnh chiến lược | | ✅ | ✅ |
| Ghi canon | | ✅ | ✅ |
| **Sửa bản sắc kênh** | ✅ | ❌ | |
| **Đặt protagonist** | ✅ | ❌ | |
| **Quyết định khi hết credit** | ✅ | ❌ | |
| **Đặt/tăng cap tài nguyên** | ✅ | ❌ | |
| **Góp ý về tập đã đăng** | ✅ | | |

---

## Lỗi thường gặp và cách hệ thống xử lý

| Người dùng nghĩ | Thực tế | Hệ thống làm gì |
|---|---|---|
| "AI làm hỏng bản sắc kênh của tôi" | AI không được ghi vào lore/art direction/protag | Chặn ở tầng repository |
| "Sao video dài hơn dự kiến" | Scene count phụ thuộc độ dài narration thực tế | Ghi `estimated_scene_count` + `estimated_duration` lúc lên kế hoạch để user thấy trước |
| "AI đổi chiến lược sau 1 video viral" | Cần ≥3 video | `evidence_strength='weak'` → `applied=0`, log nói rõ chưa đủ bằng chứng |
| "Sao tự nhiên dừng giữa chừng" | Hết credit, hết quota ảnh, hoặc vượt cap (kể cả cap re-render 30%) | `blocked` + `blocked_reason` rõ ràng + báo nguyên nhân |
| "Tập này dài hơn 15 phút" | Scene count phụ thuộc độ dài narration thực tế | `target_duration` nằm ở config, Agent tự điều chỉnh; hiển thị ước lượng lúc lên kế hoạch |
| "Có short 9:16 không?" | Luôn có nếu format đang bật | Cắt từ clip 16:9 có sẵn — không tốn thêm credit; Agent tự tắt nếu metric kém |
| "Mất công render lại" | Crash/restart | Resume từ checkpoint, không render lại clip đã có |
| "Tại sao không có nhạc nền" | Music/SFX chưa implement (0 hit) | Đã ghi vào requirement R-AUD-03/04 |
