# Nightmare Studio — UI/UX Specification

**Status:** Draft for Product Owner review · 2026-12-13
**Nền tảng:** Next.js 16 + React 19 (đã có trong repo, `web/`). Không đổi framework.
**Quyết định:** Next.js là UI duy nhất (D-38). Xoá `app/static/`, `dashboard/pool-monitor.html`.

---

## 1. Nguyên tắc thiết kế

1. **Agent là chủ nhân.** Mọi màn hình phải nói rõ *Agent đang làm gì, vì sao, và kết quả ra sao*. Không có màn hình nào để user bấm "duyệt" giữa chừng.
2. **Không giấu con số.** Credit, thời gian, số scene, chi phí — luôn hiện.
3. **Một màn hình = một việc.** Đừng nhồi Control + Monitor + Review vào một trang (đó là lỗi của `ProductionDesk.tsx` hiện tại: 343 dòng, một route).
4. **Hậu kiểm, không chặn.** Màn hình review tồn tại để *xem lại và góp ý*, không phải để mở khoá.
5. **Nhìn thấy vòng lặp học.** Quyết định của Agent phải hiển thị được với rationale + evidence.

## 2. Sơ đồ route

```
/                      → Control (trang chủ)
/monitor               → tiến trình realtime
/review                → hậu kiểm + góp ý
/bible                 → Channel Bible (lore, nhân vật, môi trường, props, voice, art direction)
/library               → thư viện asset dùng chung
/schedule              → lịch đăng (tới hạn / đã đăng / kế hoạch)
/analytics             → metrics nội bộ + đối thủ + quyết định đã áp dụng
/settings              → provider, credit, OAuth YouTube, kill switch, cap
```

## 3. Control (`/`)

```
┌──────────────────────────────────────────────────────────────┐
│ Nightmare Studio            [● Hệ thống hoạt động]  [Cài đặt]│
├──────────────────────────────────────────────────────────────┤
│                                                                │
│   ┌────────────────────────────────────────────────────┐      │
│   │  TẠO TẬP MỚI                                    │      │
│   │  Agent sẽ tự chọn chủ đề, viết, dựng và đăng.  │      │
│   │  (bạn có thể dừng bất cứ lúc nào)                │      │
│   │                                    [ ▶ Bắt đầu ] │      │
│   └────────────────────────────────────────────────────┘      │
│                                                                │
│   Đang chạy          │  Tới hạn          │  Đã đăng 30 ngày  │
│   ┌──────────────┐    │  ┌──────────────┐  │  4 video         │
│   │ Tập 192      │    │  │ Chủ đề X     │  │  CTR TB 6.2%     │
│   │ scene 87/155 │    │  │ 2 ngày nữa   │  │  Retention 3s    │
│   │ credit 12/40 │    │  └──────────────┘  │  TB 41%          │
│   └──────────────┘    │                    └─────────────────┘
│                                                                │
│   Cảnh báo: Tập 188 bị chặn — hết Google Flow credit         │
│   [Xem lại] [Chạy lại bằng Mode B]                            │
└──────────────────────────────────────────────────────────────┘
```

**Yêu cầu:**
- Nút "Tạo tập mới" là trigger duy nhất (R-CONTROL-01). Không modal nhập URL.
- Card "Đang chạy" click → `/monitor`.
- Card "Tới hạn" click → `/schedule`.
- Cảnh báo hết credit → 2 hành động rõ ràng (chờ / đổi mode).
- Khung "Đã đăng 30 ngày" là số liệu tổng hợp từ metrics — cho thấy vòng lặp đang chạy.

## 4. Monitor (`/monitor`) — kiểu archify

> Tham khảo: https://github.com/tt-a1i/archify — tạo artifact có preview, kiểm tra chất lượng trước khi thay thế bản cũ, và hiển thị diagnostics máy đọc được. Ta mượn **cảm giác "nhìn thấy tiến trình + biết chỗ nào hỏng"**, không mượn cơ chế JSON-IR của họ.

```
┌──────────────────────────────────────────────────────────────┐
│ Tập 192 — "Something in the Well"      Mode: Flow   ● chạy  │
├──────────────────────────────────────────────────────────────┤
│  ● Nghiên cứu ─ ● Viết lời ─ ● Chia scene ─ ◉ Starting frame │
│    ─ ○ Video ─ ○ Audio ─ ○ Mix ─ ○ Dựng ─ ○ QC ─ ○ Publish   │
├──────────────────────────────────────────────────────────────┤
│  Starting frames        87 / 225        ████████░░░░░  39%   │
│  ├ scene 88  ✓ agent/antigravity nano-banana-3             │
│  ├ scene 89  ⏳ chờ agent nộp ảnh…                         │
│  ├ scene 90  ✗ agent từ chối: sai kích thước — nộp lại    │
│  └ …                                                        │
├──────────────────────────────────────────────────────────────┤
│  Mode A — credit:  412 / ~900  (ước 900)   Thời gian: 6 phút │
│  Quota ảnh Antigravity (Mode B): 12 / 60                     │
│  Quota ảnh Flow (Mode A): 41 / ~225                          │
│  Re-render QC:  0s / 270s  (30% tập)                       │
├──────────────────────────────────────────────────────────────┤
│  Agent (Antigravity)                              ● offline  │
│  ├ Trạng thái: ngoại tuyến — studio tự chạy tiếp             │
│  ├ Việc chờ agent: 2  (đọc metrics · rà soát chiến lược)     │
│  └ Hoạt động gần nhất: 10:43 — regenerate scene 90           │
│  Log agent                                                ▾ │
│  10:42  Chọn chủ đề "well" — 3 kênh đối thủ có view cao,  │
│         1 chưa làm. Evidence: moderate.                      │
│  10:43  Regenerate scene 90 — chất lượng thấp (evidence:…)  │
└──────────────────────────────────────────────────────────────┘
```

**Yêu cầu:**
- Cập nhật realtime: polling 5s là đủ (không cần WebSocket).
- Mỗi scene: trạng thái, provider/model, số lần retry, lỗi.
- **Hai dòng ngân sách tách biệt** (R-BUD-05, I-06): "credit Mode A" và "quota ảnh" — **không gộp chung một đơn vị, không hiển thị chung một con số**. Dòng "quota ảnh" **tách theo mode** (D-62): Mode A hiện quota ảnh **Flow**, Mode B hiện quota ảnh **Antigravity** — **không** gộp chung (I-17 đã hủy); khi cạn, UI hiện "chờ quota hồi — sẽ làm tiếp" chứ không phải "lỗi" (D-60). Mode B không tốn credit Flow nên không có dòng credit cho Mode B — hiển thị mờ thay vì ẩn hẳn.
- **Quota ảnh TÁCH THEO MODE** (D-62): Mode A — quota ảnh **Flow** (Nano Banana, theo Google account); Mode B — quota ảnh **Antigravity** — nhưng số ảnh Mode B **rất ít** (bộ nhân vật 12 + bộ nền tái dùng theo Project, D-79/D-80), **không** nhân theo số scene. Dòng UI hiển thị **đúng loại theo mode**, không gộp.
- **Khối Agent** (D-55, R-AGT-08): trạng thái online/offline, số việc đang chờ trong `agent_tasks`, hoạt động gần nhất. Khi agent offline, studio vẫn chạy tiếp và publish theo lịch — UI phải nói rõ điều này để user không tưởng tập kẹt.
- **Vai trò agent** (D-88, R-AGT-13): khối Agent hiển thị **vai trò nào đang chạy** (Orchestrator / Narrator / Director / Artist / QC / Publisher) và task nào thuộc vai trò nào — vì mỗi vai trò là 1 phiên riêng. Trạng thái "online" = có ít nhất 1 vai trò đang chạy.
- **Trí nhớ nhân vật** (D-83…D-86, R-DOM-04): thêm một mục trong màn Bible cho **digest từng nhân vật** — mỗi mục hiển thị **gặp gì / vì sao / kết quả / ở đâu** (tập + scene). Mục `current` hiển thị thường; `superseded` thu gọn sau (tra lại khi cần). Đây là thứ PO nhìn để kiểm tra "nhân vật có nhớ không".
- Scene chưa có ảnh hiển thị **"chờ agent nộp ảnh"** (Mode B) hoặc **"chờ studio render ảnh"** (Mode A) (D-52, D-62).
- **Vượt 30% re-render → hiển thị CẢNH BÁO NHẸ, KHÔNG PHẢI LỖI** (D-66): UI ghi "đang vượt ngưỡng 30% để thu thập dữ liệu" chứ không chặn. Tập vẫn chạy tiếp.
- Dòng **re-render QC**: đã dùng / hạn mức 30% thời lượng tập.
- Log agent: cột bên phải, timestamp, collapsible.
- Lỗi hiển thị **nguyên nhân + hành động đang chọn** ("sẽ retry 2/3"), không chỉ "failed".

## 5. Review (`/review`)

```
┌──────────────────────────────────────────────────────────────┐
│ Tập 189 — "Whistling III"          published  12/11/2026     │
├──────────────────────────────────────────────────────────────┤
│  [Video]   [Thumbnail]   [Title]   [Description]   [Tags]   │
├──────────────────────────────────────────────────────────────┤
│  QUYẾT ĐỊNH CỦA AGENT                                        │
│  ┌────────────────────────────────────────────────────────┐  │
│  │ Đổi chiến lược: thêm cold open 2s                     │  │
│  │ Evidence: moderate                                     │  │
│  │ retention 3s 3 tập gần nhất = 41% vs TB 55%;           │  │
│  │ cohort có cold open (n=4) = 62%                        │  │
│  │ → Đã áp dụng từ tập 190                               │  │
│  └────────────────────────────────────────────────────────┘  │
│  ┌────────────────────────────────────────────────────────┐  │
│  │ Bật format 9:16                                       │  │
│  │ Evidence: strong — short của 2 tập có AVD cao hơn     │  │
│  │ 40% so với 16:9                                       │  │
│  └────────────────────────────────────────────────────────┘  │
├──────────────────────────────────────────────────────────────┤
│  GÓP Ý CỦA BẠN                                              │
│  [ textarea ]                        [ Gửi cho Agent ]      │
│  "Tập 3 mở đầu hơi chậm"                                     │
├──────────────────────────────────────────────────────────────┤
│  PHẢN HỒI CỦA AGENT                                          │
│  "Đã ghi nhận. 4 tập gần nhất có retention 3s dưới TB —     │
│   cold open sẽ được thử ở tập tới, cần 3 tập để xác nhận." │
└──────────────────────────────────────────────────────────────┘
```

**Yêu cầu:** 3 khối — (1) sản phẩm, (2) quyết định của Agent kèm bằng chứng, (3) vòng tròn góp ý ↔ phản hồi.
Mọi quyết định hiển thị `actor` + `evidence_strength` (R-UI-09).

## 6. Channel Bible (`/bible`)

4 tab:

| Tab | Nội dung | Agent được sửa? |
|---|---|---|
| Thế giới | lore, narrative identity, continuity rules | ❌ |
| Nhân vật | protagonist (1, cố định) + nhân vật khác: ngoại hình, tính cách, ảnh tham chiếu, voice profile | ❌ |
| Thế giới vật thể | environments, props: mô tả, ảnh tham chiểu | ❌ |
| Art direction | style tokens: palette, lighting, grain, lineweight, cel shading, panel style | ❌ |

**Ghi chú:** art direction tokens ở đây là **nguồn chân lý duy nhất** cho cả Mode A và Mode B (R-MODB-04). UI phải cho user sửa được và phải cho thấy giá trị này đi vào prompt ở đâu (preview prompt).

## 7. Schedule (`/schedule`)

- Khối **"Tự động sản xuất"** phía trên 3 cột lịch đăng: mỗi Mode (`flow` Mode A Flow, `code` Mode B
  HyperFrames, `gemini` Mode C Gemini) một card — trạng thái lịch (Đã tắt lịch / Đang chờ / Chờ hạ
  nhiệt / Đang chạy / Thành công / Thất bại, badge có text + tone), cron + timezone, giờ chạy kế
  tiếp, cổng đang chờ kèm lý do/thời điểm thử lại, lần chạy gần nhất (trigger Theo lịch/Chạy ngay,
  episode, lỗi), episode đang chạy kèm tiến độ + timeline các bước (`<ol>`, A11Y-5) và link xem
  episode (`/mode-a` hoặc `/review`), danh sách tập bị kẹt, nút **"Chạy ngay"** (`POST
  /api/schedule/run`, disable/loading khi gửi hoặc mode đang chạy, báo lỗi cổng nếu bị chặn). Dòng
  trạng thái recovery worker (bật/tắt, quét gần nhất, thao tác/lỗi gần nhất) dưới các card.
  Dữ liệu đọc từ `GET /api/schedule` khối `automation`, tự poll 30s (U-3), có loading/empty/error
  và ẩn dữ liệu cũ khi fetch lỗi (U-4).
- 3 cột: **Tới hạn** / **Đã đăng** / **Kế hoạch tương lai**.
- Mỗi lịch có: ngày, chủ đề, format, rationale của Agent.
- Cho phép user sửa ngày / đổi format / bỏ lịch (đây là quyền can thiệp ở cấp lịch, không phải duyệt nội dung).

## 8. Analytics (`/analytics`)

- 4 khối: **Metrics nội bộ** (biểu đồ theo thời gian) · **Retention curve** (so cohort) · **Đối thủ** (bảng view theo chủ đề) · **Quyết định đã áp dụng** (timeline).
- Biểu đồ: ưu tiên SVG tay hoặc thư viện chart **đã có** trong `web/` — **không thêm dependency mới** cho một dashboard cá nhân.

## 9. Settings (`/settings`)

| Nhóm | Nội dung |
|---|---|
| Provider | TTS (VoiceStudio), Media (Mode A / Mode B), trạng thái configured. **Không có provider ảnh riêng** — Mode A dùng Google Flow, Mode B ảnh do agent nộp qua MCP (D-52, D-62) |
| Google Flow | Danh sách account, credit, account đang active, nút đổi account |
| YouTube | Trạng thái OAuth, kênh đang liên kết, nút reconnect |
| **Chiến lược** (D-48, R-AGT-05) | Target thời lượng tập (~15 phút) · cadence publish · ngưỡng QC (8.0) · format bật/tắt (16:9 luôn bật) · pacing · prompt template hook/ending. **Đây là nơi duy nhất Agent được ghi chiến lược** — mọi thay đổi ở đây phải ghi `agent_decisions` (rationale + evidence) |
| **Lịch sản xuất theo Mode** | 3 dòng Mode A (`flow`) / Mode B (`code`) / Mode C (`gemini`): checkbox bật/tắt, input cron `M H * * *` (validate tại chỗ, lưu qua `PUT /api/settings`), hiển thị timezone + giờ chạy kế tiếp. Giá trị đọc từ config/API, không hardcode (U-9). Lưu bằng nút "Lưu cấu hình" của trang |
| Ngân sách | Cap credit Flow/tập (~900) · **re-render 30% — baseline để so sánh, KHÔNG chặn** (D-66) · cap quota ảnh **Flow** (Mode A) · cap quota ảnh **Antigravity** (Mode B) · cap publish/tuần · cap chi phí AI/tập. Giá trị đọc từ config |
| An toàn | **Kill switch**, giới hạn ưu tiên evidence |
| Hệ thống | Đường dẫn output, DB, log level |

## 10. Quy tắc kỹ thuật UI

| # | Quy tắc |
|---|---|
| U-1 | Không dùng state tự quản lý rời rạc cho dữ liệu server — dùng 1 hook fetch + refresh (pattern sẵn có trong `ProductionDesk.tsx`) |
| U-2 | Mọi màn hình dài phải có phân trang hoặc virtualize — ~225 scene × card không được render hết một lúc |
| U-3 | Poll 5s cho Monitor, 30s cho Control/Schedule, không poll Analytics (fetch khi mở) |
| U-4 | Loading / empty / error states cho từng khối dữ liệu, không để trắng |
| U-5 | Không thêm UI library mới — dùng CSS module hiện có trong `web/src/app` |
| U-6 | Mọi màu sắc trạng thái đi qua 1 token set (kế thừa `styles` hiện có) — tránh trạng thái chỉ phân biệt bằng màu |
| U-7 | Keyboard: `Esc` đóng modal, `/` focus search, `m` toggle monitor |
| U-8 | `npm run type-check`, `npm run lint`, `npm test` phải xanh trước khi merge |
| U-9 | Mọi giá trị chiến lược hiển thị ở Settings phải **đọc từ config**, không hardcode trong component — để Agent đổi được và để diff config là bằng chứng (AC-I2-04, AC-I2-09) |
| U-10 | UI **không** được hiển thị nút "sinh ảnh" / "gọi provider ảnh" thủ công — studio không có provider ảnh riêng ngoài Flow (D-52, D-57, D-62) |
| U-11 | Khối Agent phải phân biệt rõ **3 nguồn lực**: studio đang làm gì · agent đang làm gì · việc đang chờ ai (R-CONTROL-07) |

## 11. Migration UI

| Hiện tại | Sau |
|---|---|
| `web/src/app/page.tsx` (1 route, 3 dòng) | 8 route theo §2 |
| `ProductionDesk.tsx` 343 dòng | Tách thành: `ControlPanel`, `MonitorView`, `ReviewView`, `BibleView`, `ScheduleView`, `AnalyticsView`, `SettingsView` + shared components |
| `app/static/` | Xoá |
| `dashboard/pool-monitor.html` | Xoá (endpoint không tồn tại) |
| FastAPI serve `/` | FastAPI chỉ serve API; `web/` là UI duy nhất |

## 12. Accessibility

| # | Yêu cầu |
|---|---|
| A11Y-1 | Tương phản ≥ 4.5:1 cho text thường |
| A11Y-2 | Trạng thái không chỉ dựa vào màu (dùng icon + text) |
| A11Y-3 | Modal có `role="dialog"`, `aria-modal`, focus trap, `Esc` đóng (đã có sẵn trong `Modal` hiện tại — giữ) |
| A11Y-4 | Mọi icon-button có `aria-label` (đã có sẵn — giữ) |
| A11Y-5 | Timeline tiến trình dùng `<ol>` với trạng thái, không chỉ thanh phần trăm |
| A11Y-6 | Live region cho log agent (`aria-live="polite"`) |
