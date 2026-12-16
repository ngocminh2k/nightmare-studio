# HỢP ĐỒNG TEMPLATE MODE B

**Template HyperFrames do agent tự viết — studio giữ hợp đồng (D-73, D-76).**
Nguồn: `docs/product/PRODUCT_DECISIONS.md` (D-73, D-76, D-94, D-95),
`docs/product/PRODUCT_REQUIREMENTS.md` (R-MODB-11, R-MODB-12, R-MODB-13),
`docs/product/TWO_MODE_ARCHITECTURE.md` §4.4.

---

## 0. Ai viết, ai giữ gì

| Bên | Trách nhiệm |
|---|---|
| **Agent** (Artist/Director) | Tự tạo template mới cho dự án này, lưu ở `templates/mode_b/`, version trong Git. Tự do viết trình bày, transition, camera move, hiệu ứng **bên trong** khung hợp đồng này. |
| **Studio** | Giữ **tên lớp**, **quy tự compose**, **định nghĩa lỗi**. Validate template và **fail rõ ràng** khi thiếu. |

> Studio **không** đặt schema `spec.json` đầy đủ — sẽ giới hạn agent, mâu thuẫn D-73.
> Studio **không** ép token style chung (D-77) — tiêu chí chọn template là retention YouTube thật (D-74).

Validator: `app/mode_b_contract.py` — `validate_template(html)` trả về danh sách vi phạm,
`assert_valid_template(html)` ném `TemplateContractError` (kèm **toàn bộ** vi phạm).

---

## 1. Sự thật về HyperFrames (D-93, D-94)

Đọc từ `dist/docs/data-attributes.md` + `compositions.md` của package `hyperframes` v0.10.41.

| Sự thật | Hệ quả cho hợp đồng này |
|---|---|
| Composition là **một file HTML**. | Template = 1 file `.html`. |
| Phần tử gốc mang `data-composition-id` (**bắt buộc**), `data-width`, `data-height`. | Điều kiện bắt buộc #4. |
| **`data-track-index` CHỈ để hiển thị — runtime KHÔNG đọc, KHÔNG quyết định thứ tự vẽ.** | Thứ tự vẽ do **CSS `z-index`**. Dùng `data-track-index` để xếp lớp ⇒ **vi phạm**. |
| Element có thời gian thì gắn `class="clip"`. | Quy ước chuẩn cho lớp. |
| Media: `data-media-start`, `data-volume`, `data-fade-in`, `data-fade-out`, `data-has-audio`. | Nền tảng cho capability `audio`. |
| Lồng nhau: `data-composition-src`. | Nền tảng cho capability `variables`. |
| Biến: `data-composition-variables` (**mảng** `{id,type,label,default}`) + `data-variable-values` (**object** override). | Nền tảng cho capability `variables`. |

⇒ **"Lớp" của hợp đồng Mode B = phần tử HTML có `data-start`/`data-duration` + `z-index` tăng dần.**
Hợp đồng của ta là **lớp trên HyperFrames**, không phải khái niệm "layer" sẵn có của HyperFrames (D-94).

---

## 2. Quy ước nhận diện lớp

Mỗi lớp khai báo **tên lớp** của nó bằng **một trong hai** cách (validator chấp nhận cả hai, chuẩn hoá về tên lớp):

```html
<!-- ưu tiên -->
<div data-layer="background" ...>

<!-- hoặc tương đương -->
<div class="layer-background" ...>
```

- Tên lớp: chữ thường, không dấu gạch dưới. `background`, `character`, `foreground`, `fx`, `dust`, …
- **Tên lớp lạ KHÔNG phải vi phạm** — agent được thêm lớp tự do (ví dụ `fx`, `dust`, `panel`).
  Nhưng lớp lạ **vẫn** phải có `data-start` + `data-duration` + `z-index` như mọi lớp khác.
- `class="clip"` là quy ước của HyperFrames cho element có thời gian — nên có, nhưng validator
  không bắt buộc (runtime bật/tắt theo `data-start`, không theo class).

---

## 3. 4 ĐIỀU KIỆN BẮT BUỘC

Thiếu bất kỳ điều kiện nào ⇒ **template không hợp lệ ⇒ render fail với thông báo nêu rõ thiếu gì**.

### 3.1 Composition gốc có `data-composition-id` + `data-width` + `data-height`

```html
<div id="root" data-composition-id="scene-042" data-width="1920" data-height="1080">
```

- `data-composition-id`: **không rỗng**.
- `data-width` / `data-height`: **phải là số** (px), ví dụ `1920` / `1080`.
- Khung chuẩn của kênh: **16:9 ngang 1920×1080** (D-47).

### 3.2 Có lớp `background`

Ít nhất một lớp nhận diện `background`.

### 3.3 Có lớp `character` (≥ 1)

Ít nhất một lớp nhận diện `character`. Template chỉ có nền thì **không phải template tập**.

### 3.4 Mỗi lớp có `data-start` + `data-duration` + `z-index`

- `data-start`: số (giây), không rỗng. `data-start="0"`.
- `data-duration`: số **> 0** (giây). `data-duration="4.2"`. `0` hoặc âm ⇒ vi phạm.
- `z-index`: **CSS `z-index` nguyên** — khai báo trong `style="..."` **hoặc** trong thẻ `<style>`.
  `z-index: auto` **không** chấp nhận: paint order phải tất định.

---

## 4. 7 NĂNG LỰC TUỲ CHỌN

Thiếu thì không sao. **Có thì phải đúng hình dạng**, nếu không sẽ bị báo vi phạm.

| Năng lực | Dạng thức | Quy tắc |
|---|---|---|
| `foreground` | lớp `data-layer="foreground"` | Như mọi lớp: `data-start` + `data-duration` + `z-index`. |
| `camera` | script/GSAP trong template | Tự do. Không validate. |
| `transition` | script/GSAP trong template | Tự do. Không validate. |
| `motion` | script/GSAP trong template | Tự do. Không validate. |
| `fx` | lớp `data-layer="fx"` | Như mọi lớp. |
| `audio` | `data-volume`, `data-media-start`, `data-fade-in`, `data-fade-out` | `data-volume` và `data-media-start` phải là **số** (`1` = 0 dB, `0` = im lặng). |
| `variables` | `data-composition-variables` + `data-variable-values` | `data-composition-variables` = JSON **mảng** các object `{id,type,label,default}` (mỗi entry cần `id` và `type`). `data-variable-values` = JSON **object** khoá theo `id`. Sai hình dạng hoặc JSON hỏng ⇒ vi phạm. |

---

## 5. QUY TẮC COMPOSE (thứ tự vẽ)

**Thứ tự vẽ do CSS `z-index` quyết định — KHÔNG phải `data-track-index`.**

`data-track-index` chỉ là "làn timeline hiển thị trong Studio"; runtime HyperFrames **không đọc** nó,
nó **không** quyết định thứ tự vẽ và **không** ngăn lớp chồng lên nhau.

Thang `z-index` chuẩn của hợp đồng (tăng dần từ sau ra trước):

| z-index | Lớp | Vai trò |
|---|---|---|
| `0` | `background` | Nền, phủ kín khung. Luôn có. |
| `10` | `character` | Nhân vật. ≥ 1. |
| `20` | `foreground` | Che phía trước (bụi, giọt nước, lá cây). |
| `30` | `fx` | Haze, grain, vignette, light shaft. |
| `40` | `text` / panel | Chữ truyện tranh, viền panel, SFX. |

Quy tắc bắt buộc:
- **`z-index` phải tăng dần** theo thứ tự trên. Không có hai lớp cùng `z-index` trừ khi thực sự cố ý.
- `z-index` phải **được khai báo tường minh** cho **mọi** lớp — không dựa vào mặc định, không dựa vào thứ tự DOM.
- Lớp **không có `z-index`** ⇒ vi phạm (paint order không tất định).
- Lớp dùng `data-track-index` **mà không có `z-index`** ⇒ vi phạm, thông báo sẽ chỉ rõ phải dùng CSS `z-index`.

> Ràng buộc bất di bất dịch khác của Mode B: **≥ 2 lớp chuyển động độc lập + camera move**, nếu không
> template sẽ thành slideshow/zoom generic (D-21, D-31, R-MODB-06).

---

## 6. ĐỊNH NGHĨA LỖI (studio báo gì)

Studio validate template trước khi render. Khi template vi phạm, **render fail rõ ràng**:

- **Liệt kê TOÀN BỘ vi phạm một lượt**, không chỉ vi phạm đầu tiên.
- Mỗi vi phạm ghi rõ: **phần tử nào** (`#id`, `data-layer="..."`), **thiếu gì**, và **làm gì để sửa**.
- Thiếu lớp bắt buộc ⇒ thông báo **nêu đúng tên lớp** (`background` / `character`).
- Thiếu `data-composition-id` ⇒ thông báo **nêu đúng tên trường**.
- Thiếu `z-index` ⇒ thông báo **nêu đúng lớp**.
- Template thiếu 1 trong 4 điều kiện ⇒ **fail**, không render "cho có".

Ngoài ra, các vi phạm sau cũng bị chặn vì làm template không render được / sai nghĩa:
`data-duration` ≤ 0 hoặc không phải số · `data-start` không phải số · `data-width`/`data-height`
không phải số · `data-volume`/`data-media-start` không phải số · `data-composition-variables` /
`data-variable-values` sai hình dạng.

---

## 7. VÍ DỤ TỐI THIỂU (hợp lệ)

Bản đầy đủ nằm ở [`example_template.html`](example_template.html).

```html
<!DOCTYPE html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <title>Scene 042</title>
  <style>
    .layer-background { position: absolute; inset: 0; z-index: 0; }
    .layer-character { position: absolute; inset: 0; z-index: 10; }
  </style>
</head>
<body>
  <div id="root" data-composition-id="scene-042" data-width="1920" data-height="1080">

    <div id="bg"
         class="clip layer-background"
         data-layer="background"
         data-start="0"
         data-duration="4.2"
         data-track-index="0"
         style="z-index: 0;">
      <img src="./assets/scene-042-background.png" alt="" width="1920" height="1080">
    </div>

    <div id="victor"
         class="clip layer-character"
         data-layer="character"
         data-start="0"
         data-duration="4.2"
         style="z-index: 10;">
      <img src="./assets/victor.png" alt="" width="1920" height="1080">
    </div>

  </div>
</body>
</html>
```

Render: `hyperframes render -c <composition> -o <out> -f <fps>` (CLI v0.10.41, D-93).

---

## 8. Checklist trước khi nộp template

- [ ] Element gốc có `data-composition-id` + `data-width="1920"` + `data-height="1080"`.
- [ ] Có lớp `background` (z-index thấp nhất).
- [ ] Có ≥ 1 lớp `character`.
- [ ] **Mọi** lớp có `data-start` + `data-duration` (> 0) + `z-index` nguyên tường minh.
- [ ] Không dùng `data-track-index` để xếp lớp (nếu có thì `z-index` phải có sẵn).
- [ ] `z-index` tăng dần theo thang §5.
- [ ] `class="clip"` trên element có thời gian.
- [ ] ≥ 2 lớp chuyển động độc lập + camera move (không được slideshow/zoom).
- [ ] Nếu dùng `variables`: JSON đúng hình dạng (§4).
