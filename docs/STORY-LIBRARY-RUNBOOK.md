# Story Library Runbook

## Vòng đời

`discovered -> crawled -> classified -> eligible -> selected -> in_production -> used`.
Candidate lỗi hoặc bị loại giữ lại trong DB với `lifecycle_reason`; pipeline thất bại có thể giải phóng reservation để chọn lại.

## Crawl thủ công (fixture/dry-run)

API:

```bash
curl -X POST http://127.0.0.1:8001/api/projects/<PROJECT_ID>/story-crawl-runs \
  -H 'Content-Type: application/json' \
  -d '{"trigger":"manual","candidates":[{"title":"Fixture","url":"https://reddit.com/r/nosleep/comments/demo","text":"..."}]}'
```

Crawl chỉ ingest/checkpoint candidate, không tự tạo episode. Sau đó gọi classify/rank và explicit selection.

## Phân loại và xếp hạng

- `POST /api/stories/<STORY_ID>/classification`: lưu genre/topic/tags, classifier source, confidence và taxonomy version.
- `POST /api/projects/<PROJECT_ID>/story-ranking`: tạo ranking snapshot bất biến.
- `GET /api/stories/<STORY_ID>/ranking-explanation`: xem breakdown, evidence, missing signal và exclusion reason.

Thiếu YouTube evidence phải hiển thị `youtube_signal_missing`, không được xem là tín hiệu đã học.

## Chọn và tạo episode

- `POST /api/projects/<PROJECT_ID>/stories/select` chọn nguyên tử cho `flow`, `code` hoặc `gemini`.
- `POST /api/episodes` với `story_id` tạo episode và snapshot title/source vào episode.
- Không có story phù hợp trả lỗi `409`; manual fallback vẫn dùng title/source_text và ghi `source_type=manual`.

Reservation phải được giải phóng nếu tạo episode thất bại; story không bị xóa.
