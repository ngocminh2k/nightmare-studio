# Tasks

## 1. Chuẩn hoá nhãn nền, luật dữ liệu và khớp thư viện chính xác

- [ ] 1.1 Tạo `config/rules/background_asset.yaml` (D-96) chứa các luật nghiệp vụ dạng dữ liệu, có `severity: block` và `rationale`: thời lượng scene/nền trong `[4.0, 8.0]` giây, `pool_size = 3` biến thể khi environment có ≥2 scene (PO chốt), cấm lặp ảnh nền ở scene liền kề, bắt buộc khớp canonical label chính xác khi tái dùng thư viện; viết test load/evaluate luật (verify: test đơn vị `tests/test_background_rules.py` pass và đọc được ngưỡng từ YAML, không hardcode trong code).
- [ ] 1.2 Thêm `canonical_background_label()` trong `app/asset_library.py` (bỏ tiền tố `bg_\d+_`, dấu tiếng Việt, hoa/thường, dấu câu, khoảng trắng thừa; gộp số ít/số nhiều đơn giản có danh sách ngoại lệ; giữ nguyên nhãn `bg_NN_*` gốc cho asset key) kèm test các cặp `bg_01_prison_cell` / `bg_05_prison_cells`, `inside car`, nhãn có dấu (verify: test `tests/test_asset_library_matching.py` pass, coverage hàm ≥80%, ghi bằng chứng vào `docs/testing/`).
- [ ] 1.3 Thêm API tra thư viện theo canonical label (`find_library_entries_by_canonical_label`) + loader alias tường minh từ `config/background_aliases.yaml` (mặc định rỗng); fail closed khi nhiều entry không phân giải được; thêm test hồi quy `bg_01_prison_cell` KHÔNG được trả `bg_04_inside_car` và test alias tường minh (verify: test RED→GREEN pass trong `tests/test_asset_library_matching.py`).
- [ ] 1.4 Sửa `plan_art_set_prompts` trong `app/mode_c_pipeline.py` để tra thư viện bằng canonical label/alias, KHÔNG truyền `hint`, `visual_description`, `narration` vào lookup và không dùng `find_by_prompt_hint` cho đường Mode C; khi không có entry khớp an toàn thì chuyển sang sinh ảnh Gemini 1K mới, lỗi provider thì dừng stage `ModeCAssetError` không gán ảnh khác bối cảnh (verify: test tích hợp trong `tests/test_background_matching.py` mô phỏng fixture `prison cell` + thư viện `inside_car`, xác nhận không tái dùng và gọi nhánh sinh mới).
- [ ] 1.5 Ghi quyết định khớp canonical label + fail closed vào `docs/product/PRODUCT_DECISIONS.md` và luồng lookup vào `docs/product/MODE_C_ARCHITECTURE.md` (verify: đọc lại tài liệu thấy đúng tên hàm/đường code và ví dụ `prison cell` → `inside car`).

## 2. Truyền ước lượng thời lượng cho LLM

- [ ] 2.1 Bổ sung `estimated_duration_seconds` (tính bằng code từ lời kể theo công thức `pace_scenes`, kẹp `[4.0, 8.0]`) vào payload `_scene_lines`/`build_storyboard` và cập nhật prompt `build_storyboard` trong `config/prompt/mode_c.yaml` để LLM dùng ước lượng khi mô tả `visual_description`/`environment` (verify: test `tests/test_storyboard_duration_context.py` xác nhận payload gửi LLM có ước lượng từng scene và prompt yaml chứa biến/placeholder tương ứng).
- [ ] 2.2 Truyền `target_duration_seconds`/ước lượng thời lượng của từng scene trong cluster vào ngữ cảnh `plan_art_set_prompts` và prompt mô tả biến thể nền (verify: test `tests/test_background_prompt_duration.py` xác nhận payload gọi LLM khi lập prompt nền có `target_duration_seconds` của mọi scene được phân vùng).
- [ ] 2.3 Xử lý cập nhật ước lượng khi lời kể thay đổi và không dùng giá trị mặc định 5 giây khi chưa có thời lượng (verify: test thay đổi narration cập nhật ước lượng 4.5 → 8.0 trong payload/bản ghi plan; test thiếu thời lượng raise lỗi rõ ràng; ghi bằng chứng `docs/testing/`).

## 3. Pool biến thể nền và scheduler xoay vòng theo scene

- [ ] 3.1 Thêm `plan_background_pool()` trong `app/mode_c_pipeline.py`: environment ≥2 scene cần **đúng 3 biến thể (`pool_size = 3`, đọc từ YAML)** (tái dùng thư viện khớp canonical trước, thiếu thì sinh bổ sung qua Gemini 1K), environment 1 scene cần 1 biến thể; đặt key biến thể tương thích `bg_{NN}_{slug}` + hậu tố `_v2`, `_v3`; lưu `canonical_environment`, `variant_index`, `scene_numbers`, `estimated_duration_seconds` (verify: test `tests/test_background_pool.py` pass với provider ảnh mock, không gọi mạng/credit; kiểm tra số biến thể và metadata).
- [ ] 3.2 Thêm scheduler thuần `assign_background_rotation(scenes, pools)` gán mỗi scene đúng 1 ảnh nền theo round-robin tất định, không lặp ảnh liền kề, không dùng ảnh thuộc environment khác, giữ thứ tự pool ổn định (verify: test `tests/test_background_rotation.py` cho pool [A,B], [A,B,C], 41 scene liên tiếp cùng `prison cell`, và trường hợp scene cuối environment này kề scene đầu environment khác; coverage ≥80%).
- [ ] 3.3 Tích hợp pool/rotation vào `cluster_backgrounds`, `build_scene_assets`, `build_scene_spec_direct`/`make_scene_specs`: mỗi scene spec nhận `background_meta` (canonical_environment, asset_key, variant_index, pool_size, cycle_index, estimated_duration_seconds, duration_seconds, start/end) và asset nền giữ đúng 1 ảnh cho đúng thời lượng scene (verify: test tích hợp `tests/test_scene_spec_background.py` xác nhận 178 scene fixture có `background_meta` hợp lệ và `comic_scene_v2.html` vẫn render được spec mới mà không đổi cấu trúc bắt buộc).
- [ ] 3.4 Đảm bảo resume tất định giữ lịch nền đã lưu khi pool/storyboard không đổi, và tính lại + đánh dấu render lại clip liên quan khi pool/storyboard thay đổi (verify: test `tests/test_background_resume.py` cho hai nhánh giữ nguyên và thay pool; kiểm tra cờ invalidation clip).
- [ ] 3.5 Cập nhật `docs/product/MODE_C_ARCHITECTURE.md` mô tả pool biến thể, round-robin, `background_meta` và cơ chế resume/invalidation (verify: tài liệu khớp tên hàm, field và luật thời lượng trong code).

## 4. Readiness gate, audit và báo cáo liên tục nền

- [ ] 4.1 Thêm `background_continuity_report()` trong `app/mode_c_pipeline.py` (và audit provenance): liệt kê pool theo environment, scene/environment/background_key/start/end/duration/estimated/cycle_index, các `violations` (thiếu pool, nền sai environment, trùng file ảnh giữa canonical label khác nhau, thời lượng ngoài `[4.0, 8.0]`, lặp ảnh liền kề) đọc ngưỡng từ `config/rules/background_asset.yaml` (verify: test `tests/test_background_continuity_report.py` pass với fixture lỗi `bg_01_prison_cell`→`bg_04_inside_car.png` và fixture hợp lệ; ghi bằng chứng `docs/testing/`).
- [ ] 4.2 Gọi readiness gate trong `app/jobs.py` (`_run_mode_c_assets` sau khi dựng spec, và `_run_mode_c_video` trước render), ghi `data/outputs/<episode_id>/background_continuity_report.json`, fail closed bằng `ModeCAssetError` khi có violation (verify: test tích hợp `tests/test_background_gate.py` xác nhận có report và stage dừng trước render khi vi phạm; không gọi HyperFrames/Gemini).
- [ ] 4.3 Thêm lệnh kiểm tra/audit (ví dụ `python -m app.cli backgrounds audit <episode_id>` hoặc script `scripts/audit-background-continuity.py`) dùng chung hàm report, chạy được không cần render (verify: chạy lệnh trên fixture/episode thử trả JSON report và mã thoát phù hợp; có test CLI).

## 5. Hồi cố tập `d5da485c`

- [ ] 5.1 Sao lưu assets, `scene_specs` liên quan, clips và master hiện có của `d5da485c-5290-4103-aaf4-6b16ca4b6416` ra thư mục backup ngoài git kèm bảng kê/checksum; không đụng `.env`, DB commit, media commit (verify: danh sách backup tồn tại và checksum khớp file gốc).
- [ ] 5.2 Chạy audit trên tập `d5da485c` để xác nhận danh sách lỗi hiện trạng (dự kiến các cặp `bg_01_prison_cell`=`bg_13_inside_car`, `bg_02`=`bg_05`, `bg_04`=`bg_16`, `bg_07`=`bg_08`, `bg_09`=`bg_11` cùng mapping sai `inside car`/`living room`/`service corridor`/`hospital roof`) (verify: report JSON liệt kê đủ violation kèm `library_path`; đối chiếu MD5).
- [ ] 5.3 Thêm script remediation `scripts/remediate-background-rotation.py --episode-id <uuid>` (dry-run mặc định, `--apply` để ghi): chỉ tác động assets/scene_specs/clips của episode, giữ nguyên narration/audio/EDL/TTS, tạo pool biến thể bằng thư viện exact + sinh ảnh Gemini 1K khi thiếu, gán lịch xoay vòng và lưu report (verify: test `tests/test_remediate_background_rotation.py` với DB tạm và provider mock; dry-run không ghi gì, `--apply` tạo pool/rotation đúng luật, không gọi TTS).
- [ ] 5.4 Chạy `scripts/remediate-background-rotation.py` trên `d5da485c` (**PO đã duyệt chi phí sinh ảnh ngày 2026-12-23**); cập nhật DB assets/scene_specs và report; chuẩn hoá environment nếu cần (verify: `background_continuity_report.json` có 0 violation, 178 scene, mỗi scene duration trong [4.0, 8.0] giây, mỗi environment ≥2 scene có pool 3, không lặp ảnh liền kề, ảnh `prison cell` không còn trỏ file `inside_car`).
- [ ] 5.5 Render lại các clip scene bị đổi nền bằng HyperFrames và ghép lại master (`final_no_voiceover.mp4`, và bản có voiceover nếu audio hiện có), giữ các clip không đổi nếu metadata chứng minh không ảnh hưởng (verify: đủ clip cho 178 scene, `edit_decision_list.json`/EDL vẫn khớp tổng thời lượng 1171.2s, file master mở/kiểm tra được bằng ffprobe).
- [ ] 5.6 Chạy `python -m app.cli rate d5da485c-5290-4103-aaf4-6b16ca4b6416` và `python -m app.cli status` (verify: tập vẫn `awaiting_final_review`, điểm quality gate ≥8.0/10, lưu bằng chứng vào `docs/testing/`).
- [ ] 5.7 Cập nhật `docs/product/PRODUCT_DECISIONS.md` ghi nhận quyết định rotation 4–8s, pool biến thể và kết quả hồi cố `d5da485c` (verify: tài liệu có ngày, quyết định, tham chiếu report/bằng chứng test).

## 6. Kiểm tra tích hợp

- [ ] 6.1 Chạy toàn bộ `pytest -q` và kiểm tra coverage ≥80% cho các module đã sửa (verify: tất cả test pass, báo cáo coverage kèm bằng chứng `docs/testing/`).
- [ ] 6.2 Chạy thử luồng Mode C trên fixture/DB tạm (không gọi Gemini/Flow thật) với storyboard → pool → rotation → spec → report (verify: test end-to-end pass và report 0 violation trên fixture mẫu).
- [ ] 6.3 Rà soát `git status`/`git diff` xác nhận không có `.env`, `data/`, DB, media được đưa vào commit và thay đổi nằm trên branch `feat/mode-c-start-button` (verify: `git status --short` sạch với các file bị ignore, diff chỉ gồm code/config/tests/docs/spec).

## Workflow follow-up

- Cập nhật lại PR #17 (https://github.com/ngocminh2k/nightmare-studio/pull/17) với diff code/config/tests/docs sau khi người dùng duyệt kế hoạch.
- Archive change `fix-background-matching-and-rotation` bằng OpenSpec sau khi apply và kiểm thử xong.
