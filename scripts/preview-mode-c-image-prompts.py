"""Xem trước toàn bộ prompt ảnh bước ⑤ của Mode C — KHÔNG gọi Gemini sinh ảnh.

Dùng:
    python scripts/preview-mode-c-image-prompts.py --episode-id <EPISODE_ID>

Xuất:
  - `data/outputs/<EPISODE_ID>/art_prompt_plan.json` (`approved: false`)
  - `data/outputs/<EPISODE_ID>/art_prompt_preview.md` (bản đọc nhanh cho PO)

Sau khi PO xem và duyệt, đánh dấu `"approved": true` (hoặc truyền `--approve`)
để bước ⑤ gửi **đúng nguyên văn** những prompt đã duyệt tới Gemini mà không gọi
lại LLM text.
"""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))

from app import mode_c_pipeline as pipeline  # noqa: E402
from app.cli import _make_runner  # noqa: E402
from app.repository import StudioRepository  # noqa: E402


def _render_markdown(episode: dict, backgrounds: list[dict], items: list[dict]) -> str:
    bg_items = [x for x in items if x["kind"] == "background"]
    char_items = [x for x in items if x["kind"] == "character"]
    new_calls = sum(1 for x in items if not x.get("reused"))
    reused = sum(1 for x in items if x.get("reused"))

    lines = [
        f"# Xem trước prompt ảnh bước ⑤ — {episode.get('title')}",
        "",
        f"- **Episode ID:** `{episode['id']}`",
        f"- **Số scene:** {len(episode.get('storyboard') or [])}",
        f"- **Số cụm nền:** {len(backgrounds)} ({len(bg_items)} mục)",
        f"- **Số nhân vật (roster):** {len(char_items)}",
        f"- **Tổng ảnh sẽ gọi Gemini:** **{new_calls}** (tái dùng từ thư viện: {reused})",
        "",
        "---",
        "",
        "## 1. Ảnh nền (opaque, 16:9)",
        "",
    ]
    for idx, item in enumerate(bg_items, start=1):
        tag = "REUSED" if item.get("reused") else "NEW GEMINI CALL"
        lines.extend(
            [
                f"### BG {idx:02d} — `{item['key']}` ({tag})",
                f"- **Scenes:** {item.get('scenes') or '-'}",
                f"- **File:** `{item['filename']}` · `{item['aspect_ratio']}` · `{item['image_size']}` · `{item['background']}`",
                "",
                "```text",
                item["prompt"],
                "```",
                "",
            ]
        )

    lines.extend(["---", "", "## 2. Ảnh nhân vật theo hành động/đạo cụ (transparent, 16:9)", ""])
    for idx, item in enumerate(char_items, start=1):
        lines.extend(
            [
                f"### CHAR {idx:02d} — `{item['key']}` (NEW GEMINI CALL)",
                f"- **Label:** `{item['label']}` · **Variant:** `{item.get('variant') or 'base (neutral)'}`",
                f"- **Scenes:** {item.get('scenes') or '-'}",
                f"- **File:** `{item['filename']}` · `{item['aspect_ratio']}` · `{item['image_size']}` · `{item['background']}`",
                "",
                "```text",
                item["prompt"],
                "```",
                "",
            ]
        )
    return "\n".join(lines)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--episode-id", required=True)
    parser.add_argument(
        "--approve",
        action="store_true",
        default=False,
        help="Đánh dấu art_prompt_plan.json là đã duyệt (không sinh ảnh).",
    )
    args = parser.parse_args()

    repo = StudioRepository(ROOT / "data" / "studio.db")
    episode = repo.get_episode(args.episode_id)
    if not episode:
        raise SystemExit(f"Không tìm thấy tập {args.episode_id}")

    output_dir = ROOT / "data" / "outputs" / args.episode_id
    plan_path = output_dir / "art_prompt_plan.json"

    if args.approve:
        if not plan_path.is_file():
            raise SystemExit(f"Chưa có {plan_path} để duyệt.")
        data = json.loads(plan_path.read_text(encoding="utf-8"))
        data["approved"] = True
        plan_path.write_text(json.dumps(data, ensure_ascii=False, indent=2), encoding="utf-8")
        print(f"Đã đánh dấu approved=true: {plan_path}")
        return 0

    scenes = episode.get("storyboard") or []
    if not scenes:
        raise SystemExit("Tập chưa có storyboard (chạy xong bước ③+④ trước).")

    runner = _make_runner(repo)
    context = runner._mode_c_context(episode)  # noqa: SLF001
    project_characters = repo.list_characters(episode["project_id"])
    cast_path = output_dir / "episode_cast.json"
    if cast_path.is_file():
        cast_data = json.loads(cast_path.read_text(encoding="utf-8"))
        characters = cast_data.get("characters") or project_characters
    else:
        script_final = str(episode.get("script_final") or "").strip()
        characters = pipeline.extract_episode_cast(
            context["bridge"],
            title=context["title"],
            script=script_final,
            project_characters=project_characters,
            scenes=scenes,
        )
        output_dir.mkdir(parents=True, exist_ok=True)
        cast_path.write_text(
            json.dumps({"episode_id": args.episode_id, "characters": characters}, ensure_ascii=False, indent=2),
            encoding="utf-8",
        )
    backgrounds = pipeline.cluster_backgrounds(scenes)
    acting_plan = repo.get_acting_direction(args.episode_id) or {}
    character_states = pipeline.character_action_variants(acting_plan, scenes, characters)

    items = pipeline.plan_art_set_prompts(
        context["bridge"],
        context["prompts"],
        title=context["title"],
        characters=characters,
        project_id=str(episode.get("project_id") or ""),
        backgrounds=backgrounds,
        character_states=character_states,
        scene_context=scenes,
        context=context["context_pack"],
        check_library=True,
    )

    output_dir.mkdir(parents=True, exist_ok=True)
    plan_payload = {
        "episode_id": args.episode_id,
        "approved": False,
        "scene_count": len(scenes),
        "background_clusters": len(backgrounds),
        "items": items,
    }
    plan_path.write_text(json.dumps(plan_payload, ensure_ascii=False, indent=2), encoding="utf-8")
    md_path = output_dir / "art_prompt_preview.md"
    md_path.write_text(_render_markdown(episode, backgrounds, items), encoding="utf-8")

    new_calls = sum(1 for x in items if not x.get("reused"))
    print(
        json.dumps(
            {
                "episode_id": args.episode_id,
                "scenes": len(scenes),
                "background_clusters": len(backgrounds),
                "characters": sum(1 for x in items if x["kind"] == "character"),
                "gemini_image_calls": new_calls,
                "plan_json": str(plan_path),
                "preview_md": str(md_path),
            },
            ensure_ascii=False,
            indent=2,
        )
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
