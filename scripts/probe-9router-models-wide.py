"""Sàng model 9Router cho bước ③ Mode C (JSON 20 scene).

Dùng: python scripts/probe-9router-models-wide.py [mô hình ...]

Đo: độ trễ + **số scene JSON đầy đủ** (có `visual_description` + `subject` +
`environment`). Model nào sinh đủ 20 scene trong thời gian ngắn nhất thì
dùng cho bước ③.
"""

from __future__ import annotations

import json
import sys
import time
import urllib.request

BASE = "http://localhost:20128/v1"
TIMEOUT = 300

SCENES = [
    "Tiếng bàn tay đập vào cánh cửa rỉ sét làm tôi khựng lại",
    "Bóng người đàn ông lấp đầy cửa ra, denim và bụi bặm",
    "Tôi ngồi sau vô-lăng, gương chiếu hậu phản chiếu khuôn mặt tôi",
    "Bàn tay tôi siết chặt mép ghế bọc da nứt nẻ",
    "Ánh đèn pin quét qua gáy Thomas đang cúi xuống vũng nước",
    "Cánh đồng ngô khô héo rạp dưới gió bão đêm",
    "Đứa trẻ nằm co quắp dưới tấm chăn len rách",
    "Tiếng bước chân ngoài hành lang, chậm rãi",
    "Cánh cửa sắt mở ra, bên trong là bóng tối đặc quánh",
    "Mùi rỉ sắt trộn lẫn với mùi nước ngầm",
    "Tôi đưa tay ra chạm vào thứ gì đó mềm và lạnh",
    "Ánh sáng đèn pin nhấp nháy rồi tắt hẳn",
    "Tiếng hét vọng lại từ cuối đường hầm",
    "Bàn tay tôi nắm lấy thanh thép rung chuyển",
    "Mặt nước phẳng lặng như gương, không một gợn sóng",
    "Chiếc đèn ở tháp bị vặn hết cỡ",
    "Bóng tôi đổ nghiêng trên vách đá",
    "Một cánh cửa sổ hé mở, rèm bay",
    "Tiếng thở của ai đó ngay sau lưng",
    "Ánh đèn pha xẹt qua gương mặt tôi",
]

PROMPT = (
    "Tiêu đề: The Marrow Point Beacon\n\n"
    "Các scene (đã chia sẵn — giữ nguyên số thứ tự và lời kể):\n"
    + "\n".join(f"{i}: {text}" for i, text in enumerate(SCENES, start=1))
    + "\n\nTrả về JSON: {\"scenes\": [{\"number\": <số scene>, "
    "\"visual_description\": \"<mô tả hình 20-30 từ>\", \"shot_type\": \"...\", "
    "\"subject\": \"<tên nhân vật có mặt, rỗng nếu không ai>\", "
    "\"environment\": \"<nơi chốn>\", \"target_duration_seconds\": <số>}]} — "
    "đúng một mục cho mỗi scene, theo đúng số thứ tự trên."
)


def call(model: str) -> tuple[float, str, dict]:
    payload = {
        "model": model,
        "messages": [{"role": "user", "content": PROMPT}],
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
    body = raw.split("data: [DONE]")[0].strip()
    document = json.loads(body)
    content = document["choices"][0]["message"].get("content") or ""
    return elapsed, content, document


def score(content: str) -> tuple[int, int, int, int]:
    """(số scene, có subject, có environment, có visual_description)."""
    text = content.strip()
    if text.startswith("```"):
        text = text.split("```", 2)[1] if "```json" in text.split("```", 2)[0] else text
        text = text.replace("```json", "").replace("```", "").strip()
    try:
        scenes = json.loads(text).get("scenes", [])
    except ValueError:
        return (0, 0, 0, 0)
    return (
        len(scenes),
        sum(1 for s in scenes if s.get("subject")),
        sum(1 for s in scenes if s.get("environment")),
        sum(1 for s in scenes if s.get("visual_description")),
    )


def main() -> int:
    models = sys.argv[1:] or [
        "minh",
        "nvidia/poolside/laguna-xs-2.1",
        "nvidia/minimaxai/minimax-m3.1-flash",
        "nvidia/nemotron-3.5-lightning-30b-a3b",
        "nvidia/nemotron-3.5-bolt-e4b",
        "nvidia/meta/llama-3.3-70b-instruct",
        "oc/nemotron-3.5-lightning-free",
        "mmg/MiniMax-M3",
        "mmg/MiniMax-M2.7-highspeed",
    ]
    print(f"{'model':48s} {'giây':>7s} {'finish':10s} {'scene':>5s} {'subj':>5s} {'env':>5s} {'vd':>5s}")
    for model in models:
        try:
            elapsed, content, document = call(model)
        except Exception as exc:  # noqa: BLE001
            print(f"{model:48s} ERR {type(exc).__name__}")
            continue
        scenes, subjects, envs, vds = score(content)
        print(
            f"{model:48s} {elapsed:7.1f} "
            f"{str(document['choices'][0].get('finish_reason')):10s} "
            f"{scenes:5d} {subjects:5d} {envs:5d} {vds:5d}"
        )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
