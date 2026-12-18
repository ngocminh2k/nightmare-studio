"""Đo độ trễ + chất lượng các model 9Router cho bước ③ của Mode C.

Dùng: python scripts/probe-9router-models.py

Đo 2 thứ cho mỗi model:
  1. **Độ trễ** — 1 lời gọi "viết 20 câu" (prompt ngắn).
  2. **Chất lượng JSON** — 1 lời gọi tạo JSON 20 scene có `visual_description`,
     `subject`, `environment` (giống hệt bước ③ của pipeline).
"""

from __future__ import annotations

import json
import time
import urllib.request

BASE = "http://localhost:20128/v1"
TIMEOUT = 240

SHORT_PROMPT = "Viết 20 câu tiếng Anh, mỗi câu 12 từ, đánh số."

SCENE_PROMPT = """Tiêu đề: The Marrow Point Beacon

Các scene (đã chia sẵn — giữ nguyên số thứ tự và lời kể):
1: Tiếng bàn tay đập vào cánh cửa rỉ sét làm tôi khựng lại
2: Bóng người đàn ông lấp đầy cửa ra, denim và bụi bặm
3: Tôi ngồi sau vô-lăng, gương chiếu hậu phản chiếu khuôn mặt tôi
4: Bàn tay tôi siết chặt mép ghế bọc da nứt nẻ
5: Ánh đèn pin quét qua gáy Thomas đang cúi xuống vũng nước
6: Cánh đồng ngô khô héo rạp dưới gió bão đêm
7: Đứa trẻ nằm co quắp dưới tấm chăn len rách
8: Tiếng bước chân ngoài hành lang, chậm rãi
9: Cánh cửa sắt mở ra, bên trong là bóng tối đặc quánh
10: Mùi rỉ sắt trộn lẫn với mùi nước ngầm
11: Tôi đưa tay ra chạm vào thứ gì đó mềm và lạnh
12: Ánh sáng đèn pin nhấp nháy rồi tắt hẳn
13: Tiếng hét vọng lại từ cuối đường hầm
14: Bàn tay tôi nắm lấy thanh thép rung chuyển
15: Mặt nước phẳng lặng như gương, không một gợn sóng
16: Chiếc đèn ở tháp bị vặn hết cỡ
17: Bóng tôi đổ nghiêng trên vách đá
18: Một cánh cửa sổ hé mở, rèm bay
19: Tiếng thở của ai đó ngay sau lưng
20: Ánh đèn pha xẹt qua gương mặt tôi

Trả về JSON: {"scenes": [{"number": <số scene>, "visual_description": "...",
"shot_type": "...", "subject": "<tên nhân vật có mặt, rỗng nếu không ai>",
"environment": "<nơi chốn>", "target_duration_seconds": <số>}]} — đúng một
mục cho mỗi scene, theo đúng số thứ tự trên."""


def call(model: str, prompt: str) -> tuple[float, dict]:
    payload = {
        "model": model,
        "messages": [{"role": "user", "content": prompt}],
        "max_tokens": 50000,
    }
    request = urllib.request.Request(
        f"{BASE}/chat/completions",
        data=json.dumps(payload).encode(),
        headers={"Content-Type": "application/json"},
    )
    started = time.monotonic()
    with urllib.request.urlopen(request, timeout=TIMEOUT) as response:
        raw = response.read().decode("utf-8", errors="replace")
    elapsed = time.monotonic() - started
    # 9Router trả thêm "data: [DONE]" sau JSON ⇒ cắt trước.
    body = raw.split("data: [DONE]")[0].strip()
    return elapsed, json.loads(body)


def main() -> int:
    with urllib.request.urlopen(f"{BASE}/models", timeout=30) as response:
        catalog = json.loads(response.read())
    ids = [m["id"] for m in catalog["data"]]
    wanted = [
        mid
        for mid in ids
        if mid in ("minh", "nvidia/poolside/laguna-xs-2.1", "nvidia/minimaxai/minimax-m3.1-flash")
    ]
    print(f"Model 9Router: {wanted}\n")
    for model in wanted:
        for label, prompt in (("ngắn", SHORT_PROMPT), ("JSON 20 scene", SCENE_PROMPT)):
            try:
                elapsed, document = call(model, prompt)
            except Exception as exc:  # noqa: BLE001
                print(f"{model:38s} | {label:16s} | ERR {type(exc).__name__}")
                continue
            usage = document.get("usage") or {}
            content = document["choices"][0]["message"].get("content") or ""
            scenes = content.count('"number"')
            print(
                f"{model:38s} | {label:16s} | {elapsed:6.1f}s | "
                f"finish={document['choices'][0].get('finish_reason'):8s} | "
                f"out={usage.get('completion_tokens')} | scene={scenes}"
            )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
