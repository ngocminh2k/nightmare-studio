# Discovery bằng ego-browser (profile "Ngọc Minh")

Mục tiêu: cho nút 1-click **▶ Tạo video bằng Mode C** (và `POST /api/episodes/auto-produce`) có
một đường lấy truyện nữa khi `RedditSourceProvider` bị Reddit chặn (trả trang *"Welcome to Reddit"*
thay vì danh sách bài → `No uncrawled r/nosleep story with extractable text was found`).

Đường mới **dùng đúng ego-browser**: `EgoBrowserSourceProvider` chạy `ego-browser nodejs`
(CLI của ego lite đang cài trên máy), tạo task space bằng profile Chrome **"Ngọc Minh"**
(`Profile 1`, default), mở `https://old.reddit.com/r/nosleep/top/?sort=top&t=month`, lọc bài,
mở bài để lấy toàn văn, in kết quả dạng base64 JSON rồi đóng task space (`task.finish({ keep: [] })`).
Không dùng Playwright/Camoufox/HTTP trực tiếp tới Reddit trong đường này.

## Luồng

```
POST /api/episodes/mode-c (không body)
  └─ FallbackSourceProvider([
        EgoBrowserSourceProvider(),    # đường chính: ego-browser nodejs + profile "Ngọc Minh"
        RedditSourceProvider(),        # HTTP cũ — chỉ còn là fallback
     ])
       ├─ profiles()                         → tìm profile "Ngọc Minh" → profileId
       ├─ createTaskSpace(name, {profileId}) → task space riêng (tên có timestamp + random)
       ├─ page.goto(old.reddit.com/r/nosleep/top/?sort=top&t=month)
       ├─ page.evaluate(...)                 → lấy div.thing (title, href, score, stickied, promoted, domain)
       ├─ lọc: bỏ URL đã có (chuẩn hoá www/old/fragment), stickied/promoted, không phải self.nosleep,
       │       part/update/ooc, score < 10
       ├─ với tối đa 6 ứng viên: page.goto(bài) → page.evaluate(...) lấy div.usertext-body div.md
       │       → cần 1000–6000 từ
       ├─ emit NIGHTMARE_EGO_STORY=<base64 JSON> | NIGHTMARE_EGO_ERROR=<base64>
       └─ finally: task.finish({ keep: [] })
```

- Profile mặc định: `Ngọc Minh`; đổi bằng env `NIGHTMARE_EGO_PROFILE`.
- Kết quả/ lỗi in ra base64 vì `ego-browser nodejs` ghi console ra stderr qua encoding console
  Windows (ký tự tiếng Việt/curly quote sẽ bị mất nếu in thẳng).
- `FallbackSourceProvider` thử lần lượt; nếu tất cả lỗi thì gộp mọi thông báo vào `RuntimeError`
  → HTTP 422 → UI hiện lỗi kèm nút **Dán truyện thủ công**.
- `app/cli.py::_discover_source` cũng thử ego-browser sau khi Reddit HTTP lỗi (local story → Firecrawl
  → Reddit → ego-browser), nên CLI cũng có đường lấy truyện bằng ego-browser.

## TDD evidence

| Bước | Kết quả |
|---|---|
| RED | `tests/test_ego_browser_discovery.py` viết trước → `pytest` lỗi `ImportError: cannot import name 'FallbackSourceProvider'` |
| GREEN | Thêm `app/ego_browser_discovery.py`, `FallbackSourceProvider` trong `app/discovery.py`, nối mặc định trong `app/main.py` → 49 passed (`test_ego_browser_discovery.py` + `test_mode_c_api.py`) |
| Regression | `tests/test_ego_browser_discovery.py tests/test_mode_c_api.py tests/test_cli_extra.py tests/test_discovery.py tests/test_discovery_extra.py tests/test_firecrawl_discovery.py tests/test_api.py` → **136 passed** |
| Lint/format | `ruff check` + `ruff format --check` 7 file sửa/thêm → sạch |

Test bao phủ:

- profile mặc định `Ngọc Minh`, override bằng argument/env;
- script nhúng đúng profile, listing URL, existing URL đã chuẩn hoá, có marker + selector + `task.finish`;
- `canonical_reddit_post_url` gộp www/old/slug/fragment;
- parse marker base64 (giữ nguyên unicode), báo lỗi marker, stderr, non-zero exit, timeout;
- `run_ego_browser_script` gọi `ego-browser nodejs` với stdin UTF-8, fallback đường cài đặt
  `~/.local/share/ego/active_version_dir/ego-browser.exe`, lỗi khi thiếu CLI;
- `FallbackSourceProvider`: dừng ở provider đầu thành công, nhảy sang provider sau khi lỗi, gộp lỗi;
- API 1-click dùng provider mặc định: ego-browser được gọi **trước** → 201 tập `gemini`,
  pipeline nền gọi `approve_all=True`; ego-browser lỗi → mới thử Reddit; cả hai lỗi → 422 ghi đủ
  hai lỗi, không tạo tập;
- CLI `_discover_source`: Reddit lỗi → fallback ego-browser trả truyện.

## Bằng chứng chạy thật (ego-browser, profile "Ngọc Minh")

1. `EgoBrowserSourceProvider().discover(<URL đã có trong data/studio.db>)`:

```json
{
  "ok": true,
  "elapsed": 3.3,
  "profile": "Ngọc Minh",
  "title": "During Hurricane Odette, they locked us in our cells and left.",
  "url": "https://www.reddit.com/r/nosleep/comments/1y9djsu/during_hurricane_odette_they_locked_us_in_our/",
  "words": 2319
}
```

2. `POST /api/episodes/mode-c` không body trên app thật nhưng DB tạm + `production.resume` giả
   (không gọi LLM, không đụng `data/studio.db`): ego-browser là đường chính, lấy truyện → `201` trong 3.0s:

```json
{
  "status_code": 201,
  "elapsed": 3.0,
  "episode": {
    "title": "During Hurricane Odette, they locked us in our cells and left.",
    "production_mode": "gemini",
    "status": "selected"
  },
  "pipeline_calls": 1
}
```

3. Mở `http://127.0.0.1:3001/` bằng chính ego-browser profile "Ngọc Minh": nút
   **"▶ Tạo video bằng Mode C"** có trên trang Control.

4. Đã restart uvicorn 8000 để nạp code mới; `POST /api/episodes/mode-c` với body `{}` trả
   **422 validation** (route mới đã chạy; không tạo tập nào).

## Ghi chú vận hành

- Trước khi dùng UI, kiểm tra uvicorn 8000 đã chạy code mới (restart sau khi pull).
- Mỗi lần 1-click sẽ mở/đóng một tab trong ego-browser thật (profile "Ngọc Minh"), mất ~3–6s.
- ego-browser phải đang chạy (ego lite app) — service này có sẵn trên máy.
- Nếu muốn dùng profile khác: đặt `NIGHTMARE_EGO_PROFILE="<tên profile>"`.
