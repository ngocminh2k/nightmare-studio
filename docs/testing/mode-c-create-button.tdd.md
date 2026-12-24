# Control: nút bắt đầu video Mode C (1-click + fallback dán truyện)

Phạm vi: một hành động thủ công trên trang Control (`/`). Xem
[Mode C architecture §3](../product/MODE_C_ARCHITECTURE.md#3-chuỗi-8-bước-của-mode-c).
Server dùng `source_provider.discover` có sẵn cho nhánh 1-click, hoặc nhận tiêu đề / URL /
nội dung truyện người vận hành dán vào qua modal. Endpoint trả `episode_id` ngay rồi chạy
pipeline Mode C ở nền; không tự duyệt thay người (trừ khi bật ô "Tự duyệt các cổng"),
không render/publish trực tiếp từ UI.

## Hợp đồng HTTP — `POST /api/episodes/mode-c`

| Nhánh | Body | Hành vi | Lỗi |
|---|---|---|---|
| 1-click (nút "▶ Tạo video bằng Mode C") | không có | `source_provider.discover(repository.source_urls())` → tạo tập `production_mode="gemini"`, chạy nền `approve_all=True` | discovery lỗi (`RuntimeError`/`ValueError`/`OSError`) ⇒ `422 {detail}`, **0** episode được tạo |
| Fallback (modal "Dán truyện thủ công") | `{project_id?, title, source_url?, source_text, approve_all?}` | như trên nhưng nguồn do người vận hành cung cấp; URL trùng tự gắn `#mc2`, `#mc3`… | thiếu `title`/`source_text` ⇒ `422`; project lạ ⇒ `404`; URL trùng không thể xảy ra (đã gắn hậu tố) ⇒ `409` |

`EpisodeProductionService` tách `start()` (tạo tập ở `selected`, **không** chạy stage) khỏi
`produce()` (= `start()` + `resume()`) để HTTP trả episode ngay trước khi pipeline chạy nền.

## TDD evidence

| Tầng | Điều được kiểm | File | Kết quả |
|---|---|---|---|
| API (payload) | tạo tập `gemini`, chạy nền đúng `approve_all`, giữ cổng kịch bản khi `approve_all=false`, thiếu nội dung ⇒ 422, URL trùng ⇒ `#mc2`, project lạ ⇒ 404, fallback project có sẵn | `tests/test_mode_c_api.py` | PASS |
| API (1-click) | không body ⇒ gọi `discover` với `existing_urls`, tạo tập `gemini` + chạy nền `approve_all=True`; discovery lỗi ⇒ 422 và 0 episode | `tests/test_mode_c_api.py` | PASS |
| Web lib | endpoint `episodes/mode-c`, payload snake_case + `approve_all`, validate tiêu đề/nội dung, thông báo nêu tên tập + id | `web/src/lib/modeC.test.ts` | PASS (5/5) |
| Web UI (Chromium thật) | 1-click không mở modal, hiện notice `role=status`; 422 ⇒ `role=alert` + nút "Dán truyện thủ công" ⇒ modal mở, form trống bị chặn, submit gửi đúng JSON body ⇒ đóng modal + notice | `web/tests/e2e/mode-c-create.spec.ts` | PASS (2/2) |
| Type/lint | `tsc --noEmit`; `eslint` ControlView + modeC | — | PASS (0 lỗi; 3 warning có sẵn trong ControlView) |

Lệnh đã chạy:

```powershell
python -m pytest -q tests/test_mode_c_api.py tests/test_api.py      # 42 passed
python -m pytest -q -W ignore                                       # full suite: 1501 passed, 0 failed/error
cd web; npx vitest run                                              # 21 passed (4 files)
cd web; npx tsc --noEmit                                            # 0 lỗi
cd web; npx eslint src/components/ControlView.tsx src/lib/modeC.ts src/lib/modeC.test.ts
cd web; npx playwright test tests/e2e/mode-c-create.spec.ts --reporter=list   # 2 passed
cd web; npm run build                                               # compiled + TypeScript OK (11 routes)
python -m ruff check app/main.py app/production.py tests/test_mode_c_api.py   # All checks passed
```

## Quyết định thiết kế

- **1-click trước, modal là fallback**: `RedditSourceProvider` có thể hết truyện mới
  (`RuntimeError: No uncrawled r/nosleep story…`) — khi đó UI hiện lỗi và nút
  "Dán truyện thủ công" thay vì bắt người vận hành nhập liệu mỗi lần.
- **`production.start()` trả về episode sau `transition_episode`** (`status="selected"`):
  bug phát hiện khi test — bản đầu trả dict trước khi chuyển trạng thái (`discovered`).
- **Lỗi nền ghi vào `activities`**: `_run_mode_c_pipeline` bắt `Exception` để một lỗi
  pipeline không làm sập server và vẫn truy vết được trong DB.
- Test HTTP không chạy pipeline thật: các test payload/1-click thay `production.resume`
  bằng hàm ghi nhận lời gọi (tránh gọi Gemini/LLM thật, giữ bộ test nhanh và tất định).
- Không dùng live model/provider, account, hay database sản xuất.
