"""Chạy 1 tập Mode C (code + LLM) từ đầu — dùng cho verify thật.

Dùng: python scripts/run-mode-c-episode.py [--title ...] [--project-id ...]
        [--resume <EPISODE_ID>]

Khác `python -m app.cli produce`: CLI **chưa** có cờ `--mode` ⇒ script này
gọi thẳng `EpisodeProductionService.produce(..., production_mode="gemini")`.
"""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))

from app.cli import _make_runner  # noqa: E402
from app.discovery import SourceStory  # noqa: E402
from app.production import EpisodeProductionService  # noqa: E402
from app.repository import StudioRepository  # noqa: E402


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--resume", default="", help="tiếp tục tập có sẵn")
    parser.add_argument("--project-id", default="198fbd6d-2db6-49a7-8356-ed88e9f2c522")
    parser.add_argument("--title", default="I Found an Abandoned Tunnel In Rural Appalachia (Mode C v4)")
    parser.add_argument("--url", default="")
    parser.add_argument("--story-file", default=str(ROOT / "data" / "scraped_reddit_story.json"))
    parser.add_argument("--approve-all", action="store_true", default=True)
    parser.add_argument(
        "--stop-before-assets",
        action="store_true",
        default=False,
        help="dừng ở awaiting_asset_review (trước bước ⑤ tốn credit Gemini)",
    )
    args = parser.parse_args()

    repo = StudioRepository(ROOT / "data" / "studio.db")
    runner = _make_runner(repo)
    service = EpisodeProductionService(repo, runner)

    if args.stop_before_assets and args.resume:
        episode = repo.get_episode(args.resume)
        if not episode:
            raise SystemExit(f"Không tìm thấy tập {args.resume}")
        if episode["status"] == "selected":
            service._run_job(args.resume, "rewrite")  # noqa: SLF001
            episode = repo.get_episode(args.resume) or episode
        if episode["status"] == "awaiting_script_review" and args.approve_all:
            repo.add_review(args.resume, "script", "approved", "CLI pre-asset approval")
            episode = repo.get_episode(args.resume) or episode
        if episode["status"] == "script_approved":
            service._run_job(args.resume, "storyboard")  # noqa: SLF001
        episode = repo.get_episode(args.resume) or episode
    elif args.resume:
        episode = service.resume(args.resume, approve_all=args.approve_all)
    else:
        data = json.loads(Path(args.story_file).read_text(encoding="utf-8"))
        # URL phải **duy nhất** — `produce` chặn trùng (`source_urls()`).
        base_url = args.url or str(data.get("url", ""))
        url = base_url
        suffix = 2
        while url in repo.source_urls():
            url = f"{base_url}#mc{suffix}"
            suffix += 1
        source = SourceStory(
            title=args.title,
            url=url,
            text=str(data.get("text", "")).strip(),
        )
        episode = service.produce(
            args.project_id, source, approve_all=args.approve_all, production_mode="gemini"
        )

    print(json.dumps({k: episode.get(k) for k in ("id", "title", "status", "blocked_reason")}, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
