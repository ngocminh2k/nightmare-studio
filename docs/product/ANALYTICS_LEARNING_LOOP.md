# Nightmare Studio — Analytics & Learning Loop Specification

**Status:** Draft for Product Owner review · 2026-12-13
**Traceability:** D-16, D-23, D-27, D-35, D-37 · R-ANL-xx, R-CONTROL-xx

> Yêu cầu lõi: *"AI Agent chịu trách nhiệm điều khiển, phân tích, đề xuất, áp dụng thay đổi dựa trên bằng chứng."* Đây là phần hiện **hoàn toàn chưa có** trong codebase (0 hit cho YouTube API, metrics, competitor).

---

## 1. Vòng lặp

```
      ┌─────────────────────────────────────────────────┐
      │                                                 │
      ▼                                                 │
  ┌────────┐   ┌──────────┐   ┌────────┐   ┌────────┐  │
  │ metrics│──▶│ phân tích│──▶│ đề xuất│──▶│ áp dụng│──┘
  │ nội bộ │   │ + đối thủ│   │ thay đổi│   │        │
  └────────┘   └──────────┘   └────────┘   └────────┘
        ▲                              │
        │                              ▼
        │                      ┌──────────────┐
        └──────────────────────│ ghi log quyết │
                               │ định + bằng  │
                               │ chứng        │
                               └──────────────┘
```

Không có bước duyệt của người trong vòng lặp (D-24, D-35). Chỉ có **bằng chứng** làm rào.

## 2. Nguồn dữ liệu

### 2.1 Metrics nội bộ (video đã đăng của chính kênn) — R-ANL-01
Lấy từ YouTube Data API (Analytics API):

| Metric | Vì sao cần |
|---|---|
| `impressions` | mức độ tiếp cận |
| `ctr` (click-through rate) | thumbnail + title có hiệu quả không |
| `average_view_duration` | pacing có giữ người xem không |
| `retention_curve` (theo phần trăm video) | chỗ nào người xem bỏ đi — **metric quan trọng nhất** cho horror narration |
| `watch_time_minutes` | tổng giá trị nội dung |
| `subs_gained` | kênh có lớn lên không |
| `likes`, `comments` | phản ứng cảm xúc |
| `avg_view_percentage` | so sánh với retention curve |

**Chu kỳ lấy:** 7 ngày (sớm) + 28 ngày (ổn định) sau publish. Agent tự quyết định chu kỳ.

### 2.2 Đối thủ (D-27, D-42, R-ANL-02)
Agent **tự tìm** kênh đối thủ, không cần user nhập. **Nguồn: Firecrawl** (đã có sẵn `app/firecrawl_discovery.py`). YouTube Data API **deferred** — chưa có key, không chặn v1.
1. Từ `content_strategy` + chủ đề các tập đã đăng → từ khoá tìm kiếm.
2. Tìm kênh qua Firecrawl (search web / scrape trang kênh).
3. Lưu vào `competitor_channels` (project_id, channel_id, url, topic, `source='firecrawl'`).
4. Lấy metrics công khai của họ: `competitor_metrics` (video_id, title, views, published_at).
5. Phân tích: chủ đề nào đang có view cao ở đối thủ, format nào, độ dài nào, hook nào.

> **Giới hạn đã biết của Firecrawl:** dữ liệu là scrape trang web công khai → **độ chính xác và độ phủ thấp hơn YouTube Data API** (view count có thể bị làm tròn, đếm trễ, hoặc không có cho một số video). Mọi phân tích dựa trên dữ liệu này phải ghi rõ `source` + `fetched_at`, và `evidence_strength` không được coi là `strong` nếu nguồn là Firecrawl scrape (độ tin cậy thấp hơn API).

**Phân tích đối thủ dùng để làm gì:**
- Tìm **khoảng trống**: chủ đề có view cao ở đối thủ nhưng kênh mình chưa làm.
- So sánh **hiệu quả**: view trên mỗi 1000 impression.
- Rủi ro copy: nếu Agent chọn chủ đề mà đối thủ đã làm tốt → cần differentiation (D-05).

**Guardrail:** Agent không được sao chép nội dung đối thủ. Chỉ lấy *chủ đề* và *dạng*, không lấy *câu chuyện*.

### 2.3 Phản hồi của người dùng (I-03)
User gõ text ở màn Review → `feedback` table → Agent đọc, phân tích, quyết định mức độ ưu tiên, hành động, ghi log.

## 3. Quyết định của Agent

### 3.1 Agent ĐƯỢC thay đổi (R-ANL-03, D-35)
| Lĩnh vực | Ví dụ |
|---|---|
| Chủ đề | ưu tiên chủ đề có view cao, ít cạnh tranh |
| Cadence | publish 2/tuần thay vì 1/tuần nếu retention tốt |
| Hook (mở đầu) | đổi câu mở đầu nếu retention 3s thấp |
| Độ dài | rút tập 18' → 10' nếu AVD thấp |
| Pacing | chia scene nhanh hơn/chậm hơn |
| Cấu trúc tập | thêm/không thêm "cold open", đổi ending |
| Format | bật/tắt 9:16 short (R-OUT-03; 16:9 luôn bật) |
| Ngân sách credit | phân bổ credit cho chủ đề có ROI cao |

### 3.2 Agent KHÔNG ĐƯỢC thay đổi (R-ANL-05)
`lore` · `narrative_identity` · `art_direction` · `continuity_rules` · `characters.is_protagonist` · bản sắc nhân vật.

Đây là ranh giới giữa "chiến lược" và "bản sắc". Chỉ user sửa được. **Không có đường ghi API nào cho Agent vào các trường này.**

### 3.3 Ràng buộc bằng chứng (R-ANL-04)
`agent_decisions.evidence_strength`:

| Mức | Điều kiện | Được phép |
|---|---|---|
| `weak` | 1 video, hoặc metric chưa ổn định (< 7 ngày) | Chỉ ghi log, **không** hành động |
| `moderate` | ≥ 3 video cùng mẫu, hoặc retention khác biệt rõ | Đổi chiến lược nhỏ (cadence, hook, format) |
| `strong` | ≥ 5 video cùng mẫu, hoặc khác biệt lớn + lặp lại | Đổi chiến lược lớn (chủ đề, độ dài, cấu trúc) |

**Anti-overfit (I-02):** 1 video viral **không** được đủ để đổi chiến lược. Cần tối thiểu 3 video trước khi coi là xu hướng. Ghi rõ trong log: "1 video, chưa đủ bằng chứng".

### 3.4 Cap tài nguyên (đã chốt — D-43…D-45, R-BUD-xx)

**Không có ngân sách cụ thể do PO đặt** — chiến lược do Antigravity/Agent quyết định (D-43). Nhưng có **hạn mức kỹ thuật cứng** Agent không được vượt:

| Hạn mức | Giá trị | Vượt → |
|---|---|---|
| **Credit Flow / tập** | ~900 (900 s × 1 credit/s) cho tập 15 phút | Dừng tập, báo user (D-32) |
| **Re-render do QC** | 30% thời lượng tập là **baseline so sánh** (≈270 s ≈ 270 credit) — **không chặn** (D-66) | **Log + tiếp tục**; dùng số liệu vượt để cải thiện prompt |
| **Quota ảnh Antigravity** | Theo tài khoản Antigravity | Dừng tập, báo user |
| **Ngân sách LLM + TTS / tập** | Chưa chốt — theo config | Dừng |
| **Publish / tuần** | Chưa chốt — theo config | Dừng lịch |

**Hai budget model tách biệt (I-06):** Mode A tính bằng **credit/giây**; Mode B **không** tốn credit Flow nào — tính bằng **quota ảnh Antigravity**. Không gộp chung một đơn vị, không hiển thị chung một con số.

**Vòng 6 (D-74, D-78) — tiêu chí chọn template Mode B là retention thật:** agent tạo nhiều template → test → đo retention → dùng cái hiệu quả. Trong lúc chưa có YouTube API, dùng QC nội bộ để sàng lọc nhưng **không kết luận**. *(I-17 đã hủy ở D-62 — quota ảnh KHÔNG còn dùng chung.)* ảnh **tách theo mode** ⇒ Mode A báo **quota ảnh Flow** (Nano Banana, theo Google account) + credit video; Mode B báo **quota ảnh Antigravity** — nhưng số ảnh Mode B nay **rất ít** (bộ nhân vật + bộ nền tái dùng theo Project, D-79/D-80), **không** nhân theo số scene. Hết quota ở mode nào thì **chỉ mode đó** `blocked` chờ hồi rồi resume (D-60), mode kia không bị ảnh hưởng. Dòng "quota ảnh" trên UI **ghi rõ nguồn** (Flow hay Antigravity) — không gộp chung một con số.

Vượt hạn mức → Agent dừng và báo (giống D-32). Đây là chốt chặn tài nguyên, không phải approval gate.

### 3.5 Chiến lược nằm ở config, không nằm trong code (D-48, R-AGT-05)

Các mục "Agent được đổi" ở §3.1 — **phần lớn là giá trị config**, không phải code:

| Quyết định | Nơi lưu |
|---|---|
| Độ dài tập (target minutes) | config (`strategy.yaml` + `project_strategy`) |
| Cadence publish | config |
| Bật/tắt 9:16 | config (16:9 luôn bật, I-10) |
| Ngưỡng quality gate | config (mặc định 8.0) |
| Pacing / scene length | config |
| Prompt template (hook, ending) | config |
| Trọng số chủ đề, tỉ lệ đối thủ | `project_strategy` |

Chỉ khi cần **hành vi mới** (provider mới, thuật toán mới, cơ chế QC tự động) mới phải sửa code — và khi đó bắt buộc branch + test xanh + decision log (R-AGT-06). Chi tiết ranh giới: `PRODUCT_DECISIONS.md` §2.7.

## 4. Ghi log (R-PIPE-03, R-AGT-04)

Mỗi quyết định ghi 1 `agent_decisions` + N `agent_actions`:

```json
{
  "actor": "agent",
  "decision_type": "strategy_change",
  "rationale": "Retention 3s của 3 tập gần nhất là 41%, dưới 55% trung bình kênh. Tập có cold open 2 giây giữ được 62%. Đề xuất thêm cold open 2s vào mọi tập.",
  "evidence_json": {
    "recent_episodes": ["ep-181", "ep-184", "ep-189"],
    "retention_3s": [0.39, 0.42, 0.41],
    "channel_avg_3s": 0.55,
    "cold_open_cohort": {"n": 4, "retention_3s": 0.62}
  },
  "evidence_strength": "moderate",
  "applied": true
}
```

UI màn Review phải hiển thị được: **Agent đã quyết định gì, dựa trên bằng chứng nào, và kết quả ra sao** (R-UI-09).

## 5. Vòng lặp theo thời gian

| Mốc | Việc |
|---|---|
| T+0 | Publish. Ghi `Publication`. |
| T+7 ngày | Lấy metrics sơ bộ. Agent đánh giá xu hướng (thường chưa đủ bằng chứng). |
| T+28 ngày | Lấy metrics ổn định. Agent so sánh cohort. Nếu đủ bằng chứng → đề xuất thay đổi → áp dụng. |
| T+30 ngày | Agent rà soát `content_strategy` của Project → cập nhật. |
| Hằng tuần | Agent lập lịch nội dung tới hạn dựa trên chiến lược mới. |
| Hằng tháng | Agent rà soát kênh đối thủ: thêm/bỏ kênh, cập nhật metrics. |

## 6. Chốt chặn vận hành
| Chốt chặn | Mặc định |
|---|---|
| Không đổi chiến lược lớn khi `evidence_strength` < `strong` | Bật |
| Không đổi bản sắc kênh | Bật (chặn ở tầng API) |
| Cap re-render QC | **30% thời lượng tập** |
| Cap credit Flow / tập | **~900 credit** (tập 15 phút × 1 credit/s) |
| Cap quota ảnh Antigravity | Theo tài khoản Antigravity |
| Cap publish / tuần | Chưa chốt — đọc từ config |
| Rate limit YouTube API | Theo quota |
| Ngưỡng quality gate 8.0 trước publish | Bật (giá trị ở config) |
| Không publish 16:9 | Bật (bản chính luôn bật, I-10) |

## 7. Rủi ro
| Rủi ro | Giảm thiểu |
|---|---|
| Overfit 1 video viral | R-ANL-04 (≥3 video) |
| Mất bản sắc kênh | R-ANL-05 chặn ở tầng API |
| AI chạy vòng lặp vô tận / tốn credit | Cap tài nguyên + kill switch |
| Đối thủ đổi nội dung → metrics lỗi thời | Refresh định kỳ, ghi `fetched_at` |
| Copy nội dung đối thủ | Chỉ lấy chủ đề + dạng, không lấy câu chuyện; ghi log differentiation |
| **Dữ liệu đối thủ từ Firecrawl kém chính xác** (D-42) | Ghi `source` + `fetched_at`; không coi là `strong` evidence; sẵn sàng nâng lên YouTube Data API khi có key |
| **Agent sửa code phá hệ thống** (D-48) | Lớp config trung gian + branch/test/diff-hash (R-AGT-05, R-AGT-06) |
| **QC tự động chưa tồn tại** (D-46) → 30% re-render không kích hoạt được | R-BUD-03 là Must; xây trước khi cần tính năng re-render |
