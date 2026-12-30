# Design

## Context

Mode C tạo tập theo chuỗi: `build_storyboard` (LLM viết `visual_description`, `environment`, `subject`) → `pace_scenes` gán `target_duration_seconds` trong [4,0; 8,0] giây → `_run_mode_c_assets` gom scene theo `environment` bằng `cluster_backgrounds`, sinh/tái dùng ảnh nền qua `plan_art_set_prompts`/`make_art_set`, rồi gán asset cho từng scene bằng `build_scene_assets`/`build_scene_spec_direct` → `render_clips` (HyperFrames) → `build_edl`/`assemble_final`.

Hiện trạng đã xác minh trên tập `d5da485c`:

- `plan_art_set_prompts` tạo `hint = environment + 2 visual_description` rồi gọi `find_by_prompt_hint`; hàm này chỉ cần trùng một từ bất kỳ là tái dùng ảnh thư viện, không có ngưỡng hay kiểm tra canonical label.
- Kết quả: 12/16 nhãn nền tái dùng thư viện nhưng chỉ có 7 file khác nhau, 5 cặp nhãn trùng ảnh; `bg_01_prison_cell` lấy `bg_04_inside_car.png` (77 scene), `bg_05_prison_cells` lấy `service_corridor`, `bg_09_prison_roof`/`bg_11_hospital_room` cùng lấy `hospital_roof`.
- `cluster_backgrounds` gán 1 nhãn nền cho cả cluster environment, không có pool biến thể, không có lịch xoay vòng; 41 scene liên tiếp `prison cell` giữ cùng một ảnh 262,4 giây.
- `plan_art_set_prompts` không nhận thời lượng scene; `build_storyboard` không đưa ước lượng thời lượng vào payload gửi LLM.
- Ràng buộc dự án: text qua 9Router `router_text` (`minh`, không fallback), ảnh qua Gemini 1K, scene 4–8 giây (D-12/D-43/D-143/D-149/D-150/D-153/D-154); mọi luật nghiệp vụ phải là dữ liệu ở `config/rules/*.yaml`, code chỉ là evaluator (D-96).

## Goals / Non-Goals

**Goals:**

- Khớp thư viện nền chính xác theo canonical label; không bao giờ tái dùng ảnh sai bối cảnh.
- Mỗi scene có đúng một ảnh nền giữ đúng thời lượng scene (4,0–8,0 giây); chuỗi scene cùng environment luân phiên nền theo vòng, không lặp ảnh liền kề.
- LLM nhận ước lượng thời lượng của đoạn/scene trước khi mô tả/chọn nền, và nhận `target_duration_seconds` thực tế khi lập prompt nền.
- Readiness gate + báo cáo kiểm tra ngăn render cấu hình sai; resume tất định.
- Hồi lại tập `d5da485c` hiện tại: thay nền sai bằng pool nền đúng + biến thể, cập nhật spec, render lại clip và ghép lại master.

**Non-Goals:**

- Không đổi độ dài scene khỏi [4,0; 8,0] giây, không cắt lại lời kể/sentence segmentation, không đổi TTS/audio/EDL.
- Không đổi model/provider text/image, không thêm fallback `minh`, không đổi kích thước ảnh 1K.
- Không tự động hồi cố các tập khác ngoài `d5da485c`.
- Không đổi hành vi Mode B ngoài việc dùng chung hàm chuẩn hoá nếu không ảnh hưởng.

## Decisions

### D-01: Thư viện nền khớp theo canonical label, fail closed khi mơ hồ

- Thêm hàm chuẩn hoá canonical label dùng chung (trong `app/asset_library.py` hoặc module helper): bỏ tiền tố `bg_\d+_`, dấu, hoa/thường, dấu câu, khoảng trắng thừa; gộp số ít/số nhiều đơn giản (`cells` → `cell`) với danh sách ngoại lệ; tuỳ chọn alias tường minh trong `config/background_aliases.yaml`.
- `plan_art_set_prompts` tra thư viện bằng canonical label / alias, **không** truyền `hint` hay `visual_description` vào lookup. Nếu có nhiều ảnh thư viện cùng canonical environment, coi chúng là ứng viên pool hợp lệ và chọn/ghép theo thứ tự xác định (`bg_\d+` tăng dần, tối đa theo kích thước pool); nếu không có ảnh khớp canonical, sinh ảnh mới.
- Bỏ cơ chế chấm điểm từng từ của `find_by_prompt_hint` khỏi đường Mode C; giữ hàm cũ (nếu còn chỗ dùng khác) nhưng không dùng cho Mode C.
- Lý do: loại bỏ tận gốc lỗi `prison cell` → `inside_car`; đánh đổi là bỏ lỡ vài ảnh tương tự nhưng không cùng nhãn (ví dụ `prison corridor` vs `service corridor`) => chấp nhận sinh ảnh mới hoặc thêm alias tường minh sau khi PO duyệt.

### D-02: Background pool theo canonical environment + lịch gán theo scene

- `cluster_backgrounds` giữ vai trò gom scene theo canonical environment; thêm bước `plan_background_pool` tạo pool:
  - Environment xuất hiện ≥2 scene: **đúng `pool_size = 3` biến thể** (PO chốt 2026-12-23, cấu hình ở `config/rules/background_asset.yaml`). Biến thể lấy từ thư viện khớp canonical trước (tối đa 3), sau đó sinh bổ sung bằng `make_art_set_background` (Gemini 1K) cho đủ 3.
  - Environment chỉ xuất hiện 1 scene: 1 ảnh nền khớp canonical label là đủ.
  - Nhãn pool giữ tương thích asset key hiện tại: biến thể 1 dùng `bg_{NN}_{slug}`; biến thể tiếp theo dùng hậu tố xác định `_v2`, `_v3`... qua `scene_asset_key`/`ascii_slug`; mỗi entry lưu `canonical_environment`, `variant_index`, `scene_numbers` (phân vùng scene được gán), `estimated_duration_seconds` của các scene.
- Scheduler thuần `assign_background_rotation(scenes, pools)` gán nền tất định: mỗi scene nhận đúng 1 entry trong pool của canonical environment; duyệt pool theo round-robin (con trỏ tiếp tục từ vị trí kế tiếp của environment đó); không lặp ảnh liền kề trong cùng environment; nếu environment mới trùng ảnh với scene trước (trường hợp alias/hiếm) thì chọn entry khác.
- `backgrounds` truyền vào `make_art_set`/`build_scene_assets` vẫn giữ cấu trúc `[{label, hint, scene_numbers, ...}]`; vì `scene_numbers` được phân vùng theo lịch, `build_scene_assets` hiện có tự chọn đúng biến thể cho từng scene. `build_scene_spec_direct` ghi thêm metadata vào spec: `background_meta = {canonical_environment, asset_key, variant_index, pool_size, cycle_index, estimated_duration_seconds, duration_seconds}` và `assets.background` giữ nguyên như cũ để template không cần đổi.
- Lý do: tận dụng pipeline asset/spec/render sẵn có, không đổi format bắt buộc của template; mỗi nền giữ đúng 4–8 giây bằng thời lượng scene nên không cần cắt nền trong clip.

### D-03: Truyền thời lượng ước lượng cho LLM ở mọi bước liên quan tới nền

- Giai đoạn storyboard: trước khi gọi LLM cho batch scene, code tính `estimated_duration_seconds = clamp(words_in_sentence / 2.5, 4.0, 8.0)` cho từng scene (cùng công thức `pace_scenes`) và đưa vào `_scene_lines`/payload (`number | estimated_duration_seconds | narration`). Prompt `config/prompt/mode_c.yaml` (`build_storyboard`) được cập nhật yêu cầu LLM dùng ước lượng này để viết `visual_description`/`environment` phù hợp độ dài đoạn.
- Giai đoạn lập prompt nền: sau `pace_scenes`, `target_duration_seconds` là chính xác; `plan_art_set_prompts` thêm cho mỗi background target danh sách scene kèm `target_duration_seconds`/ước lượng và tổng thời lượng cluster, để LLM biết mỗi đoạn kéo dài bao lâu khi mô tả biến thể nền. `ModeCPrompts`/`_prompt_writing_user` nhận thêm khối thời lượng này.
- Quy ước: ước lượng ở storyboard có thể lệch nhẹ so với `pace_scenes` do tổng ngân sách tập; `target_duration_seconds` sau `pace_scenes` là giá trị quyết định cho lịch nền và kiểm tra 4–8 giây. Nếu lời kể đổi, estimate được tính lại; không dùng mặc định 5 giây khi thiếu.

### D-04: Readiness gate, audit và lưu trữ

- Thêm hàm dựng báo cáo `background_continuity_report` (trong `app/mode_c_pipeline.py`) trả JSON:
  - `episode_id`, `scene_count`, `backgrounds` pool theo canonical environment (label, source, library_path nếu có, variant_index).
  - `scenes`: number, environment, background_key, start/end/duration, estimated_duration_seconds, cycle_index.
  - `violations`: thiếu pool, nền sai environment, trùng ảnh giữa canonical label khác nhau, duration ngoài [4,0; 8,0], lặp ảnh liền kề.
- Gate gọi trong `_run_mode_c_assets` sau khi dựng spec, trước khi chuyển `ASSETS_READY`/render; ghi `data/outputs/<episode_id>/background_continuity_report.json`; nếu có violation raise `ModeCAssetError` (fail closed). `_run_mode_c_video` cũng kiểm tra nhanh report/spec trước khi gọi HyperFrames.
- Audit nguồn ảnh dùng chung cho remediation: phát hiện entry `source=library` có `library_path` canonical khác nhãn đích, hoặc nhiều nhãn khác canonical cùng MD5.
- Resume: lịch nền nằm trong `scene_specs`; nếu storyboard/pool không đổi thì giữ nguyên, không render lại clip đã có. Khi pool/storyboard đổi, xoá/đánh dấu spec+clip của scene bị ảnh hưởng (ví dụ invalidate theo `background_meta` + hash pool) để tránh dùng clip cũ.

### D-05: Hồi cố tập `d5da485c` theo một lượt riêng có kiểm soát (PO đã duyệt chi phí 2026-12-23)

- Chạy audit trên tập hiện tại để lập danh sách mapping sai/trùng (dự kiến: `bg_01→inside_car`, `bg_04→living_room`, `bg_05→service_corridor`, `bg_09`/`bg_11→hospital_roof`, `bg_07`/`bg_08` trùng tunnel).
- Giữ nguyên storyboard narration/audio và 178 scene; chuẩn hoá environment (`prison cells` → `prison cell`, ...), lập pool **3 biến thể** mới cho các canonical environment có ≥2 scene (1 biến thể cho environment 1 scene), tái dùng thư viện chỉ khi exact canonical (`inside car`, `bedroom`, `living room`...), sinh bổ sung bằng Gemini 1K. Chi phí sinh ảnh đã được PO duyệt.
- Sao lưu metadata/output cũ (assets, scene_specs, clips, master) vào thư mục backup ngoài commit trước khi thay; cập nhật `assets`/`scene_specs`, render lại clip bằng HyperFrames, chạy `_run_mode_c_assemble` để ghép lại `final_no_voiceover.mp4` (và master có voiceover nếu file story audio tồn tại), rồi chạy `python -m app.cli rate d5da485c-...` và xác nhận trạng thái `awaiting_final_review`.
- Không gửi lại TTS/audio; không đụng `data/studio.db` ngoài các bản ghi assets/specs/output của episode; không commit media/DB.

## Risks / Trade-offs

- **Chi phí Gemini tăng do pool 3 biến thể và remediation (đã được PO duyệt):** từ 16 ảnh nền hiện tại lên khoảng 32–36 ảnh cho `d5da485c` (tận dụng tối đa thư viện khớp exact, còn lại sinh bù Gemini 1K). Mitigation: `pool_size = 3` cấu hình ở `config/rules/background_asset.yaml`, tái dùng thư viện exact trước, chỉ sinh cho environment thực sự cần, render lại chỉ clip bị ảnh hưởng.
- **Prompt biến thể có thể quá giống nhau hoặc lệch bối cảnh:** validate bằng `config/rules/image_prompt.yaml` sẵn có + prompt hướng dẫn cùng environment nhưng khác góc/trạng thái; audit + duyệt nhanh qua `art_prompt_plan` nếu cần.
- **LLM estimate lệch `pace_scenes`:** chấp nhận vì là ước lượng; lịch nền dùng `target_duration_seconds` cuối; validator chặn mọi đoạn ngoài [4,0; 8,0]. Cập nhật lại prompt nếu lời kể đổi.
- **Render lại 178 clip tốn thời gian local:** HyperFrames render lại toàn bộ clip có thể kéo dài hàng chục phút; mitigation: chỉ render lại các scene bị đổi spec/asset, giữ checkpoint/resume, chạy ngoài giờ cần thiết.
- **Bỏ lỡ tái dùng thư viện hợp lệ do khớp exact:** `prison corridor` vs `service corridor` sẽ sinh ảnh mới; mitigation: alias tường minh qua config sau khi PO duyệt, không quay lại khớp từng từ.
- **Mode B dùng chung `cluster_backgrounds`:** nếu chuẩn hoá plural làm đổi cluster của Mode B thì cần test hồi quy; mitigation: giữ hành vi cũ trong API cũ, chỉ dùng canonical normalization cho Mode C hoặc thêm flag, test Mode B hiện có.

## Migration Plan

1. Triển khai sau cờ cấu hình cho Mode C; episode mới tự động dùng pool + rotation; spec cũ không có `background_meta` vẫn render như trước.
2. Tập `d5da485c`: chạy lại asset/spec/render/assemble theo D-05 sau khi test pass; có backup để rollback nếu lỗi.
3. Rollback: khôi phục backup `assets`, `scene_specs`, `clips`, master và report cũ; tắt cờ scheduler/pool nếu cần quay lại hành vi cũ cho episode mới.
4. Không cần migration DB schema (chỉ thêm field vào JSON `scene_specs`/metadata).

## Open Questions

Không còn câu hỏi chặn spec. Các tham số vận hành đã chốt: **`pool_size = 3`** (PO chốt 2026-12-23, cấu hình qua `config/rules/background_asset.yaml`), alias rỗng ban đầu (thêm tường minh qua `config/background_aliases.yaml` khi cần), **remediation `d5da485c` đã được duyệt chi phí** ngày 2026-12-23 để test hiệu quả spec.

Lưu ý phạm vi đã chốt theo tin nhắn PO 2026-12-23: giữ scene 4–8 giây và nền giữ đúng thời lượng scene (4–8 giây), thay cho ràng buộc trần ≤5 giây nêu ở giai đoạn khám phá trước. Hệ quả: một ảnh nền có thể được giữ tối đa 8,0 giây (bằng thời lượng scene dài nhất), không quá 8,0 giây; muốn trần ≤5 giây thì phải cắt sub-shot trong scene >5 giây và cần một change khác.
