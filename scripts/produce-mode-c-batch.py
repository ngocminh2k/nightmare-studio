"""End-to-end batch Mode C producer (Firecrawl v2 -> minh -> Gemini 2K -> RTX 3060 CosyVoice 3 -> HyperFrames -> SFX/BGM master).

Supports auto-discovery via Firecrawl v2 (or a pre-saved candidates JSON), full
resume across restarts, parallel RTX 3060 CosyVoice 3 TTS + HyperFrames 2-worker
rendering per episode, and automatic SFX + auto-ducked horror BGM mixing.
"""

from __future__ import annotations

import argparse
import concurrent.futures
import json
import os
import shutil
import subprocess
import sys
import time
from pathlib import Path

project_root = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(project_root))

from dotenv import load_dotenv  # noqa: E402

load_dotenv(project_root / ".env")

from app.domain import EpisodeStatus  # noqa: E402
from app.firecrawl_discovery import discover_firecrawl_batch  # noqa: E402
from app.jobs import JobRunner, clip_duration_seconds  # noqa: E402
from app.mode_b import render_clip, resolve_template  # noqa: E402
from app.mode_c import GeminiBridge, asset_key_map, load_mode_c_prompts  # noqa: E402
from app.mode_c_pipeline import (  # noqa: E402
    assemble_final,
    build_edl,
    build_scene_spec_direct,
    character_action_variants,
    cluster_backgrounds,
    extract_episode_cast,
)
from app.platform.registry import ProviderRegistry  # noqa: E402
from app.repository import StudioRepository  # noqa: E402
from app.sfx_mixer import DEFAULT_SFX_DIR, discover_sfx_catalog, plan_episode_sfx  # noqa: E402

DEFAULT_PROJECT_ID = "198fbd6d-2db6-49a7-8356-ed88e9f2c522"


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description="Batch-produce N Mode C episodes end-to-end.")
    parser.add_argument("--count", type=int, default=10, help="Number of episodes to produce")
    parser.add_argument("--start-index", type=int, default=1, help="1-based candidate index to start from")
    parser.add_argument("--project-id", default=DEFAULT_PROJECT_ID)
    parser.add_argument(
        "--candidates",
        default="",
        help="Optional JSON file of discovered stories (otherwise discovers via Firecrawl v2).",
    )
    parser.add_argument(
        "--tts-urls",
        default="",
        help="Comma-separated VoiceStudio URLs for CosyVoice 3 (or path to secret file via --tts-pin-file).",
    )
    parser.add_argument("--tts-host", default="http://192.168.1.74:3901")
    parser.add_argument("--tts-pin-file", default="", help="Optional file containing 6-digit VoiceStudio LAN PIN.")
    parser.add_argument("--render-workers", type=int, default=2)
    parser.add_argument("--voice", default=os.environ.get("NIGHTMARE_STORY_VOICE", "mrkane_v2"))
    parser.add_argument(
        "--tts-mode",
        choices=("story", "scene"),
        default="story",
        help="TTS mode: 'story' uses LLM Story markup + VoiceStudio /audiobook/preview (default); 'scene' uses per-scene CosyVoice 3.",
    )
    return parser.parse_args()


def _resolve_tts_urls(args: argparse.Namespace) -> str:
    if args.tts_urls:
        return args.tts_urls.strip()
    if args.tts_pin_file and Path(args.tts_pin_file).is_file():
        raw = Path(args.tts_pin_file).read_text(encoding="utf-8").strip()
        if "pin=" in raw:
            return raw
        return f"{args.tts_host.rstrip('/')}/?pin={raw}"
    return os.environ.get("NIGHTMARE_VOICE_STUDIO_URLS") or os.environ.get(
        "NIGHTMARE_VOICE_STUDIO_URL", "http://127.0.0.1:3900"
    )


def _find_or_create_episode(
    repo: StudioRepository, *, project_id: str, title: str, url: str, text: str
) -> dict:
    for ep in repo.list_episodes():
        if str(ep.get("source_url") or "").strip() == url.strip():
            return repo.get_episode(ep["id"])
    ep = repo.create_episode(project_id, title, url, text, production_mode="gemini")
    return repo.get_episode(ep["id"])


def _ensure_cast_and_sfx(
    repo: StudioRepository,
    bridge: GeminiBridge,
    ep: dict,
    out_dir: Path,
) -> list[dict]:
    scenes = ep.get("storyboard") or []
    cast_path = out_dir / "episode_cast.json"
    project_chars = repo.list_characters(ep["project_id"])
    if cast_path.is_file():
        cast = json.loads(cast_path.read_text(encoding="utf-8")).get("characters") or []
    else:
        script = (ep.get("script_final") or ep.get("script_draft") or "").strip()
        cast = extract_episode_cast(
            bridge,
            title=ep["title"],
            script=script,
            project_characters=project_chars,
            scenes=scenes,
        )
        cast_path.parent.mkdir(parents=True, exist_ok=True)
        cast_path.write_text(
            json.dumps({"episode_id": ep["id"], "characters": cast}, indent=2, ensure_ascii=False),
            encoding="utf-8",
        )

    sfx_path = out_dir / "sfx_plan.json"
    if not sfx_path.is_file():
        acting_plan = repo.get_acting_direction(ep["id"]) or {}
        catalog = discover_sfx_catalog(DEFAULT_SFX_DIR)
        cues = plan_episode_sfx(
            bridge,
            title=ep["title"],
            scenes=scenes,
            acting_plan=acting_plan,
            catalog=catalog,
            max_cues=24,
            allow_generated_fallback=True,
        )
        sfx_path.write_text(
            json.dumps({"episode_id": ep["id"], "cues": cues}, indent=2, ensure_ascii=False),
            encoding="utf-8",
        )
    return cast


def _produce_single_episode(
    repo: StudioRepository,
    ep_id: str,
    *,
    tts_urls: str,
    voice: str,
    render_workers: int,
    tts_mode: str = "story",
) -> Path:
    ep = repo.get_episode(ep_id)
    out_dir = (project_root / "data" / "outputs" / ep_id).resolve()
    out_dir.mkdir(parents=True, exist_ok=True)
    master_name = (
        "final_master_with_voiceover_story.mp4"
        if tts_mode == "story"
        else "final_master_with_voiceover_cosyvoice.mp4"
    )
    final_master = out_dir / master_name
    if final_master.is_file() and final_master.stat().st_size > 1_000_000:
        print(f"SKIP {ep_id} ({ep['title']}): final master ({master_name}) already exists.", flush=True)
        return final_master

    print(f"\n{'=' * 72}\nPRODUCING EPISODE: {ep['title']} ({ep_id})\n{'=' * 72}", flush=True)
    t_ep = time.time()

    runner = JobRunner(repo)

    # 1. Rewrite -> auto-approve script -> Storyboard + Step 4 Acting
    ep = repo.get_episode(ep_id)
    if ep["status"] in (
        EpisodeStatus.DISCOVERED.value,
        EpisodeStatus.SELECTED.value,
        EpisodeStatus.REWRITTEN.value,
    ):
        job = runner.enqueue(ep_id, "rewrite")
        res = runner.run(job["id"])
        if res.get("status") != "completed":
            raise RuntimeError(f"rewrite failed for {ep_id}: {res.get('error')}")
    ep = repo.get_episode(ep_id)
    if ep["status"] == EpisodeStatus.AWAITING_SCRIPT_REVIEW.value:
        repo.add_review(ep_id, "script", "approved", "Batch auto-approve")

    ep = repo.get_episode(ep_id)
    if not (ep.get("storyboard") and repo.get_acting_direction(ep_id)):
        job = runner.enqueue(ep_id, "storyboard")
        res = runner.run(job["id"])
        if res.get("status") != "completed":
            raise RuntimeError(f"storyboard failed for {ep_id}: {res.get('error')}")

    ep = repo.get_episode(ep_id)
    scenes = ep["storyboard"]

    # 2. Extract episode cast (before Step 5) + plan SFX cues (with minh)
    registry = ProviderRegistry()
    text_adapter = registry.adapter("router_text")
    gemini_adapter = registry.adapter("gemini")
    bridge = GeminiBridge(
        gemini_adapter,
        repository=repo,
        episode_id=ep_id,
        project_id=str(ep.get("project_id") or ""),
        text_adapter=text_adapter,
    )
    cast = _ensure_cast_and_sfx(repo, bridge, ep, out_dir)

    # 3. Auto-approve assets -> Step 5 (100% LLM English prompts + Gemini 2K) + Step 6 (specs)
    ep = repo.get_episode(ep_id)
    if ep["status"] == EpisodeStatus.STORYBOARDED.value:
        repo.transition_episode(ep_id, EpisodeStatus.AWAITING_ASSET_REVIEW, note="Batch ready for asset review")
        ep = repo.get_episode(ep_id)
    if ep["status"] == EpisodeStatus.AWAITING_ASSET_REVIEW.value:
        repo.add_review(ep_id, "assets", "approved", "Batch auto-approve Gemini 2K")
        ep = repo.get_episode(ep_id)
    if ep["status"] == EpisodeStatus.ASSETS_APPROVED.value:
        job = runner.enqueue(ep_id, "assets")
        res = runner.run(job["id"])
        if res.get("status") != "completed":
            raise RuntimeError(f"assets failed for {ep_id}: {res.get('error')}")

    # Ensure all specs use latest build_scene_spec_direct with prev_background_key + cast
    ep = repo.get_episode(ep_id)
    scenes = ep["storyboard"]
    acting_plan = repo.get_acting_direction(ep_id) or {}
    acting_by_scene = {int(r["scene_number"]): r for r in (acting_plan.get("scenes") or [])}
    backgrounds = cluster_backgrounds(scenes)
    asset_paths = asset_key_map(repo.list_assets(ep_id))
    variants = character_action_variants(acting_plan, scenes, characters=cast)
    specs = {}
    prev_bg = ""
    for sc in scenes:
        sn = int(sc["number"])
        spec = build_scene_spec_direct(
            sc,
            backgrounds=backgrounds,
            asset_paths=asset_paths,
            characters=cast,
            acting_row=acting_by_scene.get(sn),
            character_variants=variants,
            duration_seconds=float(sc.get("target_duration_seconds") or 5.0),
            prev_background_key=prev_bg,
        )
        prev_bg = str((spec.get("assets") or {}).get("background") or prev_bg)
        repo.upsert_spec(ep_id, sn, spec, template=spec["template"])
        specs[sn] = spec

    # 4. Run VoiceStudio TTS (Story or per-scene CosyVoice 3 on RTX 3060) AND HyperFrames IN PARALLEL!
    if tts_mode == "story":
        print(f"Launching parallel LLM Story Markup + VoiceStudio Story TTS + HyperFrames ({len(scenes)} scenes)...", flush=True)
        tts_cmd = [
            sys.executable,
            str(project_root / "scripts" / "regenerate-mrkane-story.py"),
            "--episode-id",
            ep_id,
            "--url",
            tts_urls.split(",")[0].strip(),
            "--voice",
            voice,
            "--max-chars",
            "1000",
            "--no-sync",
        ]
        audio_dir_name = "audio_story"
    else:
        print(f"Launching parallel CosyVoice 3 TTS + HyperFrames ({len(scenes)} scenes)...", flush=True)
        tts_cmd = [
            sys.executable,
            str(project_root / "scripts" / "regenerate-mrkane-cosyvoice.py"),
            "--episode-id",
            ep_id,
            "--urls",
            tts_urls,
            "--voice",
            voice,
            "--mode",
            "all",
            "--cooldown",
            "0.3",
            "--no-sync",
        ]
        audio_dir_name = "audio_cosyvoice"
    tts_proc = subprocess.Popen(tts_cmd)

    assets_root = out_dir / "assets"
    clips_dir = out_dir / "clips"
    clips_dir.mkdir(parents=True, exist_ok=True)
    template_html = resolve_template("comic_scene_v2.html")

    def _render_one(sc: dict) -> tuple[int, str]:
        sn = int(sc["number"])
        out_mp4 = (clips_dir / f"scene-{sn:03d}.mp4").resolve()
        if out_mp4.is_file() and out_mp4.stat().st_size > 10_000:
            return sn, str(out_mp4)
        spec = dict(specs[sn])
        spec["assets"] = {k: asset_paths.get(v, v) for k, v in (spec.get("assets") or {}).items()}
        last_err: Exception | None = None
        for attempt in range(3):
            try:
                render_clip(spec, template_html=template_html, output_path=out_mp4, assets_root=assets_root)
                return sn, str(out_mp4)
            except Exception as exc:
                last_err = exc
                out_mp4.unlink(missing_ok=True)
                if attempt < 2:
                    time.sleep(5.0 * (attempt + 1))
        assert last_err is not None
        raise last_err

    clips_map: dict[int, str] = {}
    done = 0
    with concurrent.futures.ThreadPoolExecutor(max_workers=max(1, render_workers)) as pool:
        futures = [pool.submit(_render_one, sc) for sc in scenes]
        for fut in concurrent.futures.as_completed(futures):
            sn, path = fut.result()
            clips_map[sn] = path
            done += 1
            if done % 15 == 0 or done == len(scenes):
                print(f"  [{ep['title'][:32]}] Rendered {done}/{len(scenes)} clips...", flush=True)

    tts_rc = tts_proc.wait()
    if tts_rc != 0:
        raise RuntimeError(f"CosyVoice 3 TTS failed (rc={tts_rc}) for episode {ep_id}")

    # 5. Build EDL + Assemble final_no_voiceover.mp4 + Sync CosyVoice 3 + SFX + BGM
    for sc in scenes:
        sn = int(sc["number"])
        if sn in clips_map:
            sc["video_path"] = clips_map[sn]
    repo.update_episode(ep_id, storyboard=scenes)

    prompts = load_mode_c_prompts()
    edl_path = out_dir / "edit_decision_list.json"
    if edl_path.is_file():
        edl = json.loads(edl_path.read_text(encoding="utf-8"))["edl"]
    else:
        source_durations = {sn: clip_duration_seconds(Path(path)) for sn, path in clips_map.items()}
        target_durations = {int(sc["number"]): float(sc.get("target_duration_seconds") or 5.0) for sc in scenes}
        edl = build_edl(
            bridge,
            prompts,
            scenes=scenes,
            source_durations=source_durations,
            target_durations=target_durations,
        )
        edl_path.write_text(json.dumps({"episode_id": ep_id, "edl": edl}, indent=2), encoding="utf-8")

    assemble_final(plan=edl, clips=clips_map, output_dir=out_dir)

    sync_res = subprocess.run(
        [
            sys.executable,
            str(project_root / "scripts" / "build-master-voiceover-sync.py"),
            "--episode-id",
            ep_id,
            "--audio-dir",
            audio_dir_name,
            "--output-name",
            master_name,
        ],
        check=False,
    )
    if sync_res.returncode != 0:
        raise RuntimeError(f"Voiceover/SFX/BGM sync failed for {ep_id} (rc={sync_res.returncode})")

    # Keep default final_master_with_voiceover.mp4 in sync too
    shutil.copy2(final_master, out_dir / "final_master_with_voiceover.mp4")
    repo.update_episode(ep_id, output_path=str(final_master))
    print(f"EPISODE COMPLETE in {(time.time() - t_ep) / 60:.1f} min -> {final_master}", flush=True)
    return final_master


def main() -> int:
    args = parse_args()
    repo = StudioRepository(project_root / "data" / "studio.db")
    tts_urls = _resolve_tts_urls(args)

    if args.candidates and Path(args.candidates).is_file():
        stories_raw = json.loads(Path(args.candidates).read_text(encoding="utf-8"))[: args.count]
    else:
        existing = {
            str(ep.get("source_url") or "").strip()
            for ep in repo.list_episodes()
            if ep.get("source_url")
        }
        discovered = discover_firecrawl_batch(existing, count=args.count)
        stories_raw = [
            {"title": s.title, "url": s.url, "text": s.text} for s in discovered[: args.count]
        ]

    if not stories_raw:
        raise SystemExit("No stories available to produce.")

    results: list[dict] = []
    start_idx = max(1, int(args.start_index))
    for idx, item in enumerate(stories_raw, start=1):
        if idx < start_idx:
            continue
        title = str(item["title"]).strip()
        url = str(item["url"]).strip()
        text = str(item["text"]).strip()
        ep = _find_or_create_episode(repo, project_id=args.project_id, title=title, url=url, text=text)
        print(f"\n>>> BATCH [{idx}/{len(stories_raw)}] {title} (id={ep['id']})", flush=True)
        try:
            master = _produce_single_episode(
                repo,
                ep["id"],
                tts_urls=tts_urls,
                voice=args.voice,
                render_workers=args.render_workers,
                tts_mode=args.tts_mode,
            )
            results.append({"index": idx, "episode_id": ep["id"], "title": title, "status": "ok", "master": str(master)})
        except Exception as exc:
            print(f"ERROR BATCH [{idx}/{len(stories_raw)}] {title}: {exc}", flush=True)
            results.append({"index": idx, "episode_id": ep["id"], "title": title, "status": "error", "error": str(exc)})

    summary_path = project_root / "data" / "batch_10_summary.json"
    summary_path.write_text(json.dumps(results, indent=2, ensure_ascii=False), encoding="utf-8")
    ok_cnt = sum(1 for r in results if r["status"] == "ok")
    print(f"\nBATCH FINISHED: {ok_cnt}/{len(results)} succeeded -> {summary_path}", flush=True)
    return 0 if ok_cnt == len(results) else 1


if __name__ == "__main__":
    raise SystemExit(main())
