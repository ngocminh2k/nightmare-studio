# Nightmare Studio — Product Brief

**Status:** Draft for Product Owner review · 2026-12-13
**Baseline:** `docs/product/PRODUCT_DECISIONS.md` (D-01…D-58)
**Supersedes:** `docs/PRD.md`, `docs/SRS.md` (Release 1 baseline — lỗi thời), `AGENTS.md` (runbook thủ công — sẽ viết lại)

---

## 1. Nightmare Studio là gì

Một **hệ thống sản xuất video tự trị** cho một YouTube channel kinh dị. Người dùng bấm một nút; từ đó đến lúc video được đăng lên YouTube, không có bước duyệt thủ công nào.

Hệ thống tự: tìm chủ đề → viết truyện → chia scene → tạo starting frame → tạo video → tạo giọng đọc, nhạc, SFX → dựng video → sinh thumbnail/title/description → lên lịch đăng → đăng YouTube → thu thập metrics → tự điều chỉnh chiến lược cho các tập sau.

**Định hướng thống trị (D-23, D-51): AI Agent là bộ điều khiển *và* bộ não sáng tạo.** Agent chịu trách nhiệm điều khiển pipeline, phân tích dữ liệu, đề xuất và **tự áp dụng** thay đổi dựa trên bằng chứng. Con người chỉ quan sát và góp ý; chính Agent phân tích góp ý đó và hành động.

> **Mô hình sau vòng 3 (D-51…D-58):** **Antigravity agent** là chủ thể sáng tạo — nó viết lời, chia storyboard, **sinh ảnh**, sinh thumbnail/title/description và chấm điểm sáng tạo. **Nightmare Studio** là cơ chế thực thi — render video, TTS, mix, dựng, QC cơ khí, publish, thu thập metrics. Giao tiếp **chỉ qua MCP** (D-55). Studio **không** có LLM viết lời, **không** có provider sinh ảnh (D-52), và **không bao giờ** gọi `agy -p` (D-53).
Nightmare Studio **không phải** một video editor, **không phải** một prompt-to-video tool, và **không phải** một dashboard analytics. Nó là một *studio* — có bộ nhớ về nhân vật và thế giới, có quy trình sản xuất, có lịch đăng, và có vòng lặp học từ kết quả.

## 2. Vì sao hai production mode

Google Flow credit là nguồn lực có hạn, và khi hết credit thì toàn bộ đường sản xuất AI-video dừng. Để sản phẩm không chết theo credit, cần hai engine:

| | **Mode A — Google Flow** | **Mode B — Code-Driven** |
|---|---|---|
| Cơ chế | AI sinh video (image-to-video) | **Agent viết code** để sinh video theo template |
| Khi nào | Đủ credit | Hết / thiếu credit |
| Render | Google Flow qua FlowKit | `spec.json → template.html → HyperFrames → mp4` |
| Ảnh nền tảng | **Agent** sinh (Nano Banana 3) → nộp MCP | **Agent** sinh (Nano Banana 3) → nộp MCP (**giống hệt Mode A**, D-57) |
| Hình ảnh | AI-generated video clip | Truyện tranh chuyển động — panel, ink linework, cel shading, tầng chuyển động |
| Phụ thuộc | Google Flow credits (1 credit/giây) | Không credit Flow — chỉ quota ảnh Antigravity |
| Nguồn ảnh | **Studio gọi provider ảnh** (mặc định Google Flow; Flow chỉ là 1 option — D-70) | **Agent** (MCP `upsert_starting_frame`) — Nano Banana 3, **RGBA PNG nền trong suốt** (D-69) |
| Số ảnh/tập | ~1 ảnh mỗi scene | **bộ nhân vật + bộ nền tái dùng theo Project** (D-68, D-79) — **12 nhân vật có hồ sơ** + bộ nền, số nền đo sau tập đầu (D-80, D-81) |
| Runtime điều khiển | Antigravity (D-39) | Antigravity (D-39) |

Cả hai mode **phải cho ra video trông như cùng một thế giới** (D-31). Mode B không được trở thành slideshow zoom generic (D-21).

Cả hai mode đều **starting-frame-first** (D-20): mỗi scene có một ảnh nền tảng, ảnh đó là nguồn sự thật cho video.

> **Antigravity là runtime chính của hệ thống** (D-39, D-51) — agent điều khiển, quyết định chiến lược, **tự sinh ảnh** (Mode B), và là chủ thể sáng tạo. Studio không có provider ảnh riêng ngoài Google Flow (D-52, D-62) và không bao giờ gọi `agy -p` (D-53).

## 3. Ai dùng, dùng thế nào

Một người (D-02). Người dùng là chủ sở hữu kênh, không phải người vận hành dây chuyền.

Họ **không** làm: viết truyện, chọn chủ đề, duyệt frame, làm thumbnail, viết title, viết description, bấm publish, xem lại từng scene.

Họ **làm**: định nghĩa kênh (lore, nhân vật, phong cách kể), và góp ý khi thấy điều gì chưa ổn.

Giao diện cần **8 route** (D-107), trong đó **3 màn chính**:
1. **Control** — nút "Tạo tập mới", lịch đăng, trạng thái hệ thống, kill switch.
2. **Monitor** — tiến trình realtime kiểu archify: đang làm gì, ở bước nào, đã tốn bao nhiêu credit, lỗi gì.
3. **Review (hậu kiểm)** — xem lại tập đã xong, đọc log Agent đã quyết định gì và vì sao, gửi góp ý.

5 route còn lại (danh sách đầy đủ: [`UI_UX_SPEC.md` §2](UI_UX_SPEC.md)): **Channel Bible** (`/bible`) ·
**Library** (`/library`) · **Schedule** (`/schedule`) · **Analytics** (`/analytics`) · **Settings** (`/settings`).
Route nào chưa có dữ liệu thật thì hiển thị rỗng tường minh, không mock số.

## 4. Sản phẩm định hướng

- **Một lệnh → một video đã đăng.** Không có bước người.
- **Tự cải thiện.** Agent học từ metrics các tập đã đăng và tự điều chỉnh (D-35).
- **Biết đối thủ.** AI phân tích các kênh cùng chủ đề để tìm khoảng trống (D-27).
- **Bền vững khi hết credit.** Mode B giữ sản xuất chạy.
- **Một thế giới nhất quán.** Canon đầy đủ: timeline, kiến thức nhân vật, quan hệ, bí ẩn chưa giải (D-34).

## 5. Chốt chặn an toàn (không phải approval gate)

D-23/D-35 trao quyền rộng cho Agent. Vì vậy cần chốt chặn *vận hành*, không phải chốt duyệt nội dung:

| Chốt chặn | Giá trị |
|---|---|
| Cap credit Flow mỗi tập | **~900 credit** (tập 15 phút × 1 credit/giây) — D-44 |
| Cap re-render do QC | **30% thời lượng tập** — D-45 |
| Cap quota ảnh Antigravity | Theo tài khoản Antigravity |
| Cap số tập publish mỗi tuần | Đọc từ config (PO chưa chốt giá trị) |
| Kill switch toàn cục | bật sẵn, tắt khi có bất thường |
| Ngân sách AI (LLM/TTS) mỗi tập | Đọc từ config (PO chưa chốt giá trị) |
| Không publish nếu quality gate < 8.0 | bật (có sẵn `app/quality_gate.py`, ngưỡng ở config) |
| Không tắt format 16:9 | bật (bản chính luôn bật) |

Những chốt chặn này là *giới hạn tài nguyên*, không phải *duyệt nội dung* — Agent vẫn tự quyết định nội dung.

**Hai budget model tách biệt (I-06):** Mode A tính bằng credit/giây; Mode B tính bằng quota ảnh Antigravity. Không gộp chung một đơn vị, không hiển thị chung một con số.

**Nhưng quota ảnh KHÔNG còn dùng chung** (I-17 **đã hủy** ở vòng 5, D-62): ảnh **tách theo mode** ⇒ Mode A hao quota ảnh **Flow** + credit video Flow; Mode B hao quota ảnh **Antigravity**. Hết quota ảnh ở mode nào thì **chỉ mode đó** dừng, mode kia chạy tiếp.

> **Vòng 6 (D-65…D-79):** QC do **agent quyết** theo **rubric** (30% re-render chỉ là baseline, không chặn) · Mode B: ảnh là **nguyên liệu** — bộ nhân vật + bộ nền tái dùng, sinh bằng Nano Banana 3 với **nền trong suốt thật** · **agent tự tạo template Mode B** trong `templates/mode_b/`, studio giữ hợp đồng · **FlowKit chỉ là 1 option** trong `configured_media_provider()`
>
> **Vòng 7 (D-80…D-95):** **thế giới có trí nhớ** — mỗi Project có **12 nhân vật có hồ sơ** (1 protagonist + 1 phản diện chính + 10 nhân vật phụ, có quan hệ với nhau) · **trí nhớ xuyên tập** 2 tầng: canon (audit) + **digest nhân vật** (gặp gì / vì sao / kết quả / ở đâu) ⇒ tập sau không "quên" tập trước · **6 vai trò agent** thay vì 1 agent làm hết · **HyperFrames CLI đã cài + xác minh bằng chạy thật** (v0.10.41), contract lớp = `data-start`/`data-duration` + CSS `z-index` (không phải `data-track-index`)
>
> **Vòng 5 (D-62):** pool ảnh Flow **đã mở cho Mode A** — `POST /api/flow/generate-image`, model Nano Banana 2.1 / `BELUGA`, pool quota **riêng**, theo Google account, có account rotation. **OQ-18 đã đóng.**

## 5b. Sản phẩm định hướng — con số chốt

| Chỉ số | Giá trị |
|---|---|
| Thời lượng tập | **~15 phút** (D-43) — giá trị ở config, Agent điều chỉnh được |
| Đơn giá video Mode A | **1 credit / giây** (D-44) |
| Chi phí Mode A / tập | ~900 credit (chưa tính ảnh) |
| Hạn mức re-render QC | **30%** thời lượng tập ≈ 270 s ≈ 270 credit (D-45) |
| Format | **16:9 (chính) + 9:16 (short, cắt từ clip có sẵn)** (D-47) |
| Số scene / tập | **không fixed** — ~180–300 scene cho tập 15 phút (D-12, scene 3–5s) |
| Chi phí ảnh (chung hai mode) | ~$6–10 / tập (Nano Banana 3 1K, $0.0336/ảnh × ~200 ảnh) |
| QC tự động | **chưa tồn tại** — phải xây (D-46) |

## 6. Ranh giới (không làm)

- Không multi-user, không auth, không phân quyền.
- Không timeline editor trong app (D-13) — HyperFrames CLI lo.
- Không dùng Kira AI (D-22).
- Không trộn clip Mode A và Mode B trong cùng một tập.
- Không dùng hơn 2 format (chỉ 16:9 + 9:16, D-47).
- Không dùng cách làm ảnh procedural của claude-animation-skills (D-40, R-MODB-09).
- Không tự thay đổi bản sắc kênh (lore, protagonist, art direction) — Agent chỉ được điều chỉnh *chiến lược*, không được viết lại *bản sắc*.
- **Agent ĐƯỢC sửa source code** (D-48) — nhưng chiến lược phải nằm ở config, không hardcode (xem `PRODUCT_DECISIONS.md` §2.10).
- **Không có provider ảnh riêng trong studio** (D-52, D-62) và **không gọi `agy -p`** (D-53) — Mode A dùng ảnh từ Google Flow (studio gọi Flow trực tiếp); Mode B ảnh luôn do agent nộp qua MCP.

## 7. Rủi ro đã biết

| Rủi ro | Giảm thiểu |
|---|---|
| Agent tự đổi chiến lược → mất bản sắc kênh | Ràng buộc style/bible ở cấp Project, Agent không được sửa |
| Overfit vào một video viral | Chốt chặn ngân sách + yêu cầu bằng chứng nhiều tập trước khi đổi chiến lược lớn |
| Mode B lệch hình ảnh so với Mode A | Shared art-direction tokens + cùng starting-frame pipeline |
| YouTube policy vi phạm (spam/clickbait) | Rate limit publish + quality gate + blacklist phrase cho retention |
| Credit hết giữa tập | Dừng tập, báo lại (D-32) — không để lỡ nhịp |
| Chống thất bại của Google Flow traffic block | Hiện đã có rotation logic (`app/media.py`) — giữ |
| ~~Antigravity không có API sinh ảnh được tài liệu hoá~~ (OQ-08 **đã đóng**) | Đã đóng theo hướng khác: `agy -p` bị cấm (D-53); studio không có provider ảnh riêng ngoài Flow (D-52, D-62); Mode B agent tự sinh rồi nộp MCP (D-51, D-57) |
| **Quota ảnh Antigravity không đủ ~200 ảnh/tập** (OQ-09) | Đo quota thật; hết quota ⇒ dừng cả tập, báo user (không có credit Flow để bù) |
| **Agent offline ⇒ vòng học tự động không chạy** (I-14, I-19, D-59) | Routine `/schedule` cron trong phiên **local** Antigravity (chạm được MCP studio local) + hàng đợi `agent_tasks` cho phiên sau. Vẫn bám phiên — đây là rủi ro lớn nhất của mô hình mới |
| **QC tự động chưa tồn tại** (D-46) → 30% re-render không kích hoạt được | R-BUD-03 là Must, phải xây trước khi cần re-render |
| **Dữ liệu đối thủ từ Firecrawl kém chính xác** (D-42) | Ghi `source` + `fetched_at`; không coi là `strong` evidence |
| **Agent sửa code phá hệ thống** (D-48) | Lớp config trung gian + branch/test/diff-hash bắt buộc |
