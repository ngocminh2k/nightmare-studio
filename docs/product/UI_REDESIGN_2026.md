# Nightmare Studio — Kế hoạch làm lại UI (2026-12-31)

> Mockup tham chiếu (đủ 6 màn của 5 không gian):
> [1 · Tổng quan](../design/ui-redesign-mockup-1-overview.html) ·
> [2 · Tập chi tiết](../design/ui-redesign-mockup-2-episode.html) ·
> [3 · Tập (danh sách)](../design/ui-redesign-mockup-3-episodes.html) ·
> [4 · Lịch](../design/ui-redesign-mockup-4-schedule.html) ·
> [5 · Kênh](../design/ui-redesign-mockup-5-channel.html) ·
> [6 · Cài đặt](../design/ui-redesign-mockup-6-settings.html)
> (gộp: [1–2](../design/ui-redesign-mockup.html) · [3–6](../design/ui-redesign-mockup-3-6.html)).
> Dữ liệu trong mockup là **dữ liệu thật** lấy từ `/api/dashboard`, `/api/schedule`, `/api/episodes`,
> `/api/projects`, `/api/providers`, `/api/library`, `/api/analytics` ngày 31/12/2026.

## 1. Nguyên tắc

1. **Trả lời 3 câu hỏi ngay khi mở app:** cái gì đang chạy? cái gì cần tôi? chuyện gì tiếp theo?
2. **Channel-first, không mode-first.** Người vận hành nghĩ theo "tập", "lịch", "kênh". Mode A/B/C là
   một nhãn (chip màu) + một dòng cấu hình, không phải một màn hình riêng.
3. **Tiếng Việt trước, mã kỹ thuật sau.** Không hiện `gate_code`, `awaiting_final_review`,
   `llm_call_traces`… trên mặt tiền. Mã kỹ thuật chỉ nằm trong mục "Chi tiết kỹ thuật" (fold).
4. **Một trạng thái = một màu.** Đừng dùng màu trang trí; màu luôn có nghĩa (xem tokens).
5. **Không cần bấm duyệt giữa chừng.** Pipeline tự chạy; app chỉ nổi bật khi có việc cần người
   (duyệt cuối, duyệt ảnh) hoặc khi bị chặn (quota, lỗi).

## 2. Hướng thẩm mỹ — "Phòng chiếu lúc nửa đêm"

Editorial noir: nền mực ấm, chữ giấy, một điểm ember đỏ than, serif điện ảnh cho tiêu đề tập
phim, mono cho số liệu. Có texture hạt phim nhẹ, không gradient rực. Lấy cảm hứng từ poster phim
kinh dị + bảng điều khiển máy chiếu, không phải dashboard SaaS mặc định.

### Tokens

| Token | Giá trị | Dùng cho |
|---|---|---|
| `--ink` | `#0B0A0D` | nền chính |
| `--ink2` / `--ink3` / `--ink4` | `#121016` / `#19161F` / `#221E2B` | card, nổi tầng, nút |
| `--paper` | `#F2E9DC` | chữ chính (không dùng trắng tinh) |
| `--muted` / `--dim` | `#A39A92` / `#6F6861` | chữ phụ, nhãn mono |
| `--line` / `--line2` | `rgba(242,233,220,.09)` / `.18` | viền, đường chia |
| `--ember` / `--ember2` | `#E5563B` / `#F2795E` | hành động chính, tiến trình, Mode A (Flow) |
| `--gold` | `#E2A64C` | chờ đợi / cảnh báo, đăng YouTube |
| `--sage` | `#7FC08F` | xong / ổn |
| `--violet` | `#A98BE0` | Mode C (Gemini) |
| `--steel` | `#7FA9C9` | Mode B (Code) |

- **Display**: `Playfair Display` (italic cho từ nhấn trong tiêu đề) — tiêu đề tập phim, số KPI lớn.
- **UI**: `Be Vietnam Pro` — toàn bộ nhãn, nút, bảng.
- **Mono**: `JetBrains Mono` — scene, thời gian, ID, chip trạng thái.
- Texture: grain SVG noise opacity ~5% phủ toàn app; hai vùng glow rất nhẹ (ember góc trên phải,
  violet góc dưới trái).
- Radius: card 16px, chip 999px, nút 10px, frame ảnh 8px. Không dùng chung 1 radius cho mọi thứ.

## 3. Cấu trúc thông tin mới

10 route hiện tại → **5 không gian** + 1 trang chi tiết:

| Mới | Route | Gộp từ | Nội dung |
|---|---|---|---|
| **Tổng quan** | `/` | Control + phần đầu Monitor | Hero "đang sản xuất", "Cần bạn xử lý", "Nhịp hôm nay", 4 KPI, "Tập gần đây" |
| **Tập** | `/episodes`, `/episodes/:id` | Studio, Mode A, Monitor, Review, một phần Control | Danh sách + lọc theo mode/trạng thái; chi tiết tập với tabs: Tổng quan · Storyboard · Ảnh · Video · Giọng đọc · QC/Review |
| **Lịch** | `/schedule` | Schedule | Lịch sản xuất 3 mode, cadence đăng, hàng đợi chờ đăng/đã đăng, "Chạy ngay" |
| **Kênh** | `/channel` (tabs `?tab=bible\|library\|analytics`) | Bible, Library, Analytics | Lore/nhân vật/art direction · thư viện asset · metrics + learnings + watchdog |
| **Cài đặt** | `/settings` | Settings | Provider, OAuth YouTube, ngân sách, kill switch, **Nâng cao** (Agent Runtime ACP / log kỹ thuật) |

Alias route cũ (`/studio`, `/mode-a`, `/monitor`, `/review`, `/bible`, `/library`, `/analytics`) →
redirect về route mới để bookmark cũ không chết.

Điều hướng trên cùng: logo + 5 tab (pill) + chip "Hệ thống ổn" (đỏ khi API lỗi). Không sidebar.
Bàn phím: `g` rồi `o/e/s/c/,` để nhảy nhanh (tuỳ chọn Phase 5); `Ctrl+K` mở palette tập/action.

## 4. Thành phần chính (component)

1. **TopBar** — logo mắt ember (dùng chung `assets/icons/app.ico`), brand 2 dòng, 5 tab, trạng thái.
2. **StageSpine** — 7 bước: Viết lời · Storyboard · Ảnh · Audio · Video · Dựng final · Đóng gói.
   Trạng thái: `done` (ember, check) · `active` (ring pulse) · `blocked` (gold, "!") · `pending` (viền mờ).
   Mỗi bước có sub-label ngắn (số từ, số scene, 111/225…). Scroll ngang trên màn hẹp.
3. **HeroProduction** — tập đang chạy: chip mode + trạng thái, tiêu đề serif lớn, % hoàn tất cỡ lớn,
   spine, meta (scene, thời gian, chi phí, lý do chặn), dải 5 frame gần nhất, 3 nút (Mở buồng sản xuất /
   Xem lịch / Dừng). Nếu không có tập nào chạy: thay bằng CTA "Bắt đầu sản xuất" + lịch kế tiếp.
4. **AttentionList** — tối đa 3–4 việc cần người, suy từ `/api/dashboard.status_counts` +
   `/api/schedule`: chờ duyệt cuối, chờ duyệt ảnh, sẵn sàng đóng gói, đang bị chặn.
5. **RhythmCard** — ruler 24h (00–24) với marker giờ sản xuất (09:00) + giờ đăng (17:00) + "bây giờ";
   dưới là 3 dòng bật/tắt Mode A/B/C kèm thời gian còn lại tới lần chạy kế tiếp.
6. **KpiTile** — 4 ô: Trong studio, Đang sản xuất, Chờ duyệt cuối, Chi phí tích luỹ.
7. **EpisodeTable** — tiêu đề (2 dòng: tên + id·mode), chip mode, chip trạng thái tiếng Việt,
   thanh tiến độ + %, ngày. Hàng click mở chi tiết.
8. **EpisodeDetail** — crumbs + tiêu đề serif + chips + CTA (Duyệt & phát hành / Tạo lại video / Dừng);
   tabs: Tổng quan (spine + Storyboard quanh scene hiện tại), Storyboard (grid scene + narration),
   Ảnh, Video, Giọng đọc, QC. Cột phải: "Chỉ số" + "Nhật ký".
9. **SceneCard** — frame 16:9 (thumbnail thật khi có), số scene, thời lượng, narration italic,
   chip ảnh/video.
10. **ReviewPanel** — chuyển từ `/review`: giữ nút chấp nhận/từ chối, phím tắt `A`/`R`, thanh tiến độ
    duyệt "7/10", nhảy scene bằng mũi tên.

### Từ điển trạng thái (API → UI)

| API status | Hiển thị |
|---|---|
| `discovered` | Mới nhận · chưa viết |
| `script_ready` | Đã có lời |
| `assets_ready` / `assets_approved` / `awaiting_asset_review` | Chờ ảnh · Ảnh xong · Chờ duyệt ảnh |
| `audio_ready` | Audio xong (kèm lý do chặn nếu có: "Chờ quota video") |
| `awaiting_final_review` | Chờ bạn duyệt cuối |
| `final_approved` / `completed` | Sẵn sàng đóng gói / Sẵn sàng đăng |
| `published` | Đã đăng |
| `blocked_reason` chứa `flow_quota_wait` | Chip gold "Chờ quota Google Flow · thử lại sau N phút" |

## 5. Pipeline triển khai (Yew WASM — `crates/studio-web`)

| Phase | Việc | Ước lượng |
|---|---|---|
| **P0 — Nền** | Viết lại `styles/globals.css` bằng tokens mới; `AppShell` mới (TopBar, 5 tab); route aliases; bộ component `Chip`, `Btn`, `Card`, `PageHead`, `Tabs`, `EmptyState`. | 1 buổi |
| **P1 — Tổng quan** | API tổng hợp 1 call (hoặc gộp client `dashboard` + `schedule`): `HeroProduction`, `AttentionList`, `RhythmCard`, `KpiTile`, `EpisodeTable`. | 1–2 buổi |
| **P2 — Tập** | `/episodes` (lọc + tìm kiếm) và `/episodes/:id` (tabs), `StageSpine`, `SceneCard`, gộp `Review` vào tab QC; giữ nguyên hành vi duyệt/upload. | 2–3 buổi |
| **P3 — Lịch** | `/schedule` theo bố cục mới: 3 mode card + ruler, cột "Chờ đăng / Đã đăng / Sẵn sàng", nút "Chạy ngay", sửa cron. | 1–2 buổi |
| **P4 — Kênh + Cài đặt** | `/channel` 3 tab (Bible, Library, Analytics); `/settings` gọn theo nhóm, "Nâng cao" chứa Agent Runtime/log. | 1–2 buổi |
| **P5 — Hoàn thiện** | Empty/loading/error state đẹp, responsive 360–1440, a11y (focus, contrast), `A`/`R` duyệt, `Ctrl+K`, e2e smoke. | 1 buổi |

Trước khi viết code: mở mockup, chốt màu/font; mọi thay đổi API (nếu thiếu) thêm vào `routes_views.rs`
và test integration sẵn có.

## 6. Việc bỏ hẳn (không mang sang)

- Màn `/studio` "Agent Runtime" trên thanh nav → chuyển vào **Cài đặt › Nâng cao**.
- `/mode-a` route riêng → thành nút "Tạo tập Mode A" (bộ lọc mode trong trang Tập).
- Chuỗi `D-127`, `D-128`, `MODE_A_FLOW_QUOTA_SPEC`, `llm_call_traces` trên mặt tiền.
- 3 định dạng thẻ `episode-cards` khác nhau cho cùng danh sách tập → 1 **EpisodeTable** dùng chung.

## 7. Tiêu chí nghiệm thu

- Mở `/` dưới 1 giây là thấy: đang chạy gì (hoặc nút bắt đầu), việc cần làm, lịch kế tiếp.
- Mọi nhãn trên màn hình chính là tiếng Việt đọc được; không lộ tên bảng DB.
- Mỗi màu có đúng 1 nghĩa (ember = chạy/hành động, gold = chờ, sage = xong, violet/steel = mode).
- Bàn phím: Tab tới mọi nút; `A`/`R` trong Review; focus ring ember rõ ràng.
- 360px và 1440px không vỡ layout; spine cuộn ngang trên màn hẹp.
- Toàn bộ chức năng cũ vẫn gọi được (dựng tập, duyệt, chạy job, sửa cron, OAuth, kill switch).


## 8. Trạng thái triển khai (2026-12-31)

P0–P5 đã xong trên nhánh `feat/auto-production-scheduler`. Giao diện noir thay thế toàn bộ thanh
điều hướng cũ; giao diện legacy vẫn biên dịch và mở được.

| Màn | Route | File | Ghi chú |
|---|---|---|---|
| Tổng quan | `/` | `views/overview.rs` | Hero tiến trình, việc cần xử lý, nhịp hôm nay, KPI, tập gần đây |
| Tập | `/episodes` | `views/episodes.rs` | Tìm kiếm, lọc trạng thái/mode, phân trang; nút "＋ Tập mới" mở `/mode-a` |
| Tập chi tiết | `/episodes/:id` | `views/episode_detail.rs` | 6 tab: Tổng quan · Storyboard · Ảnh · Video · Giọng đọc · QC |
| Lịch | `/schedule` | `views/schedule_noir.rs` | Mode A/B/C, nhịp đăng, sửa cron, chờ đăng/sẵn sàng/đã đăng |
| Kênh | `/channel` | `views/channel.rs` | Tab `?tab=bible` / `library` / `analytics` (mặc định `bible`) |
| Cài đặt | `/settings` | `views/settings_noir.rs` | Tab `?tab=nguon` / `youtube` / `ngansach` / `nangcao` |
| Khung chung | — | `components/app_shell.rs`, `styles/noir.css` | TopBar + Ctrl+K, palette, skip link, focus ring |
| Nguyên thuỷ UI | — | `components/ui/noir.rs` | `status_display` (từ điển trạng thái §4), `StatusChip`, `PageHead`, `EmptyNote`, `LoadingNote`, `ErrorNote` |

### Chuyển hướng route cũ (client-side, `routes::redirect_for`)

- `/review` → `/episodes`
- `/bible` → `/channel?tab=bible`
- `/library` → `/channel?tab=library`
- `/analytics` → `/channel?tab=analytics`
- `/studio`, `/monitor`, `/mode-a` **không chuyển hướng** — giữ nguyên màn legacy để còn đủ chức năng
  (liên kết từ Cài đặt › Nâng cao và nút "＋ Tập mới" ở Tập).

### Giới hạn cố ý (ceiling)

- **Ctrl+K chỉ là palette tối giản**: 5 màn hình + tối đa 6 tập gần đây từ `/api/control`, lọc theo
  tiêu đề/gợi ý (không bỏ dấu tiếng Việt — gõ đúng dấu hoặc tiếng Anh trong tiêu đề). Không có
  điều hướng phím mũi tên; Enter mở kết quả đầu tiên, Esc đóng. Nâng cấp khi cần: thêm lệnh hành động
  (dừng pipeline, chạy mode) và fuzzy match có bỏ dấu.
- **Sức khoẻ service trong Cài đặt là "đã cấu hình" (đọc env), không probe live** — muốn probe thật
  thì thêm endpoint health tổng hợp ở `studio-server`.
- **Màn legacy** (`/studio`, `/monitor`, `/mode-a`) vẫn dùng CSS/cấu trúc cũ, không áp dụng đầy đủ
  tiêu chuẩn a11y/noir của P5.
- **Nhãn trạng thái** đi qua `noir::status_display`; giá trị API lạ hiển thị "Chưa rõ" thay vì lộ
  mã snake_case/tiếng Anh. Một số chuỗi kỹ thuật tự do từ server (log, `detail` của bucket, thông
  báo lỗi) vẫn hiển thị nguyên văn.
