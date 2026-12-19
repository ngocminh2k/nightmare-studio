"""Probe bước ⑥ của Mode C trên tập có sẵn — KHÔNG chạy pipeline, KHÔNG tốn credit ảnh.

Dùng: python scripts/probe-mode-c-step6.py <EPISODE_ID> [số scene]
"""

from __future__ import annotations

import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))

from app import mode_c_pipeline as pipeline  # noqa: E402
from app.mode_c import asset_key_map  # noqa: E402
from app.repository import StudioRepository  # noqa: E402


def main() -> int:
    episode_id = sys.argv[1] if len(sys.argv) > 1 else "8c9eff4a-9daa-4981-a197-53784dea9d75"
    limit = int(sys.argv[2]) if len(sys.argv) > 2 else 5

    repo = StudioRepository(ROOT / "data" / "studio.db")
    episode = repo.get_episode(episode_id)
    if not episode:
        print(f"Không thấy tập {episode_id}")
        return 1

    scenes = episode.get("storyboard") or []
    assets = repo.list_assets(episode_id)
    asset_paths = asset_key_map(assets)
    backgrounds = pipeline.cluster_backgrounds(scenes)
    characters = repo.list_characters(episode["project_id"])

    print(f"Tập {episode_id[:8]} | {len(scenes)} scene | {len(assets)} asset | {len(backgrounds)} cụm nền")
    print(f"Cụm nền: {[c['label'] for c in backgrounds][:8]}")
    print(f"Asset khả dụng: {sorted(asset_paths)[:8]}")

    for scene in scenes[:limit]:
        chosen = pipeline.build_scene_assets(
            scene, backgrounds=backgrounds, asset_paths=asset_paths
        )
        resolved = {k: (asset_paths.get(v), Path(asset_paths[v]).is_file()) for k, v in chosen.items()}
        print(
            f"\nScene {scene['number']} | subject={scene.get('subject')!r} | env={scene.get('environment')!r}"
        )
        print(f"  assets: {chosen}")
        for layer, (path, exists) in resolved.items():
            print(f"    {layer}: {path} | file tồn tại: {exists}")

    # Suy ra subject (bước ③ mới) — xem có gán được nhân vật không.
    print("\n--- Suy ra subject (bước ③ mới) ---")
    for scene in scenes[:limit]:
        inferred = pipeline.infer_subject(scene, characters)
        print(f"  Scene {scene['number']}: {inferred!r}  ← {str(scene.get('visual_description'))[:70]}")

    print("\n--- Roster ---")
    for c in characters:
        print(f"  {c['name']}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
