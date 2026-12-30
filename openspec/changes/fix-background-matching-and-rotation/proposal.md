# Proposal

## Why

Tập `d5da485c-5290-4103-aaf4-6b16ca4b6416` có 77 scene gắn nhãn nền `prison cell` nhưng ảnh thực tế là `bg_04_inside_car` (nội thất ô tô), và 41 scene liên tiếp (~4,4 phút) giữ nguyên một nền. Lỗi gốc nằm ở bước tái dùng thư viện ảnh nền theo trùng một từ khoá bất kỳ và ở việc chưa có cơ chế xoay vòng nền cho cùng một bối cảnh. PO chốt: giữ scene 4–8s, nền cũng 4–8s (không giữ một nền xuyên nhiều scene), LLM phải biết ước lượng thời lượng của đoạn khi quyết định/gọi nền, và phải sửa/hồi lại tập `d5da485c` hiện tại.

## What Changes

- Khớp thư viện ảnh nền theo **nhãn chuẩn chính xác**; không dùng `hint`, `visual_description` hay trùng từ đơn lẻ (`inside`, `room`, `prison`, `roof`, `corridor`, `tunnel`...) để tái dùng ảnh.
- Khi không có ảnh thư viện khớp an toàn, sinh ảnh nền mới bằng provider ảnh hiện tại thay vì gán ảnh thư viện khác bối cảnh.
- Chuẩn hoá bối cảnh nền (bỏ tiền tố `bg_NN_`, dấu, hoa/thường, số ít/số nhiều đơn giản) để tránh các cặp gần trùng như `prison cell` / `prison cells`.
- Tạo **pool nhiều biến thể nền** (`pool_size = 3` cho environment có ≥2 scene) cho mỗi bối cảnh; gán **mỗi scene một nền** (hoặc một đoạn nền) có thời lượng bằng scene đó trong khoảng **4,0–8,0 giây**, luân phiên theo vòng (round-robin), không lặp cùng ảnh nền ở hai scene liền kề.
- Truyền **ước lượng thời lượng của đoạn/scene** vào LLM ở các bước liên quan tới nền (storyboard và soạn prompt nền) để LLM biết đoạn đó kéo dài bao lâu trước khi mô tả/chọn/gọi nền; lưu ước lượng và thời lượng cuối trong dữ liệu scene/spec.
- Thêm readiness gate và báo cáo kiểm tra tính liên tục/ngữ nghĩa nền trước khi render; fail closed nếu vi phạm.
- **Hồi lại tập `d5da485c` hiện tại (PO đã duyệt chi phí remediation ngày 2026-12-23):** sửa mapping nền sai, tạo/sinh bổ sung nền đúng + biến thể (pool 3), cập nhật scene specs, render lại clip và ghép lại master (không đổi lời kể/audio/TTS nếu không cần).
- Không thay đổi routing model text (`router_text`/`minh`), provider ảnh Gemini 1K, quy tắc không fallback model, hay các quyết định D-12/D-43/D-96/D-143/D-149/D-150/D-153/D-154.

## Capabilities

### New Capabilities

- `asset-library-matching`: khớp và tái dùng ảnh nền từ thư viện theo nhãn chuẩn chính xác, kèm kiểm chứng nguồn gốc và fallback sinh ảnh mới an toàn.
- `scene-background-rotation`: quản lý pool biến thể nền, ước lượng thời lượng truyền cho LLM, lịch xoay vòng theo bối cảnh và ràng buộc mỗi nền chỉ giữ 4,0–8,0 giây (một nền cho mỗi scene/đoạn).

### Modified Capabilities

- (Không có — dự án chưa có capability spec nào trong `openspec/specs/`.)

## Impact

- `app/asset_library.py`: chuẩn hoá nhãn và API khớp chính xác cho ảnh nền.
- `app/mode_c_pipeline.py`: `build_storyboard`/`pace_scenes` (truyền ước lượng thời lượng), `plan_art_set_prompts`, `cluster_backgrounds`, `build_scene_spec_direct`, `make_scene_specs`, `render_clips` và readiness gate cho nền.
- `app/jobs.py`: kích hoạt pool/lịch nền, kiểm tra readiness trong bước assets/render; chạy lại hồi cố tập `d5da485c`.
- `config/prompt/mode_c.yaml`: bổ sung biến ước lượng thời lượng và hướng dẫn LLM mô tả nền theo độ dài đoạn.
- `templates/mode_b/comic_scene_v2.html`: hỗ trợ gắn nền theo scene/đoạn và thời lượng tương ứng (giữ tương thích spec cũ).
- `tests/`: test đơn vị và tích hợp cho matching, duration-aware prompt, scheduling, render và guard; bằng chứng lưu `docs/testing/`.
- `docs/product/PRODUCT_DECISIONS.md`, `docs/product/MODE_C_ARCHITECTURE.md`: ghi nhận quyết định và kiến trúc mới.
- Dữ liệu tập `d5da485c`: cập nhật `assets`, `scene_specs`, clip và master trong `data/outputs/d5da485c-5290-4103-aaf4-6b16ca4b6416/`.

**Ngoài phạm vi:** không đổi model/chi phí TTS, Flow hay 9Router; không cắt lại lời kể/audio/EDL thành scene <4s hoặc >8s; không tự động hồi cố các tập khác ngoài `d5da485c` nếu chưa được yêu cầu.
