from __future__ import annotations

import json
import os
import re
import shutil
import subprocess
import sys
import time
from pathlib import Path
from typing import Any, Callable, Mapping

from export_csv import write_image_prompt_csv

from .audio import AudioProvider, configured_audio_provider
from .domain import EpisodeStatus
from .media import (
    DeterministicMediaProvider,
    MediaProvider,
    build_motion_prompt,
    build_victor_kane_image_prompt,
    clamp_video_duration,
    generate_starting_frame,
    generate_veo_prompt_plan,
    veo_video_prompt_messages,
)
from .nanobanana_prompt_rules import NANOBANANA_IMAGE_RULES
from .platform.scheduler import (
    DEFAULT_PRIORITY,
    enqueue_job,
    job_dedupe_key,
    stage_resource,
    video_concurrency,
)
from .providers import DeterministicLLMProvider, LLMProvider
from .repository import StudioRepository
from .systemone import (
    DeterministicSystemOneClient,
    SystemOneClient,
    classify_shot_type,
    decide_scene_transition,
    evaluate_scene_director,
)

BEAT_EXTRACTION_INSTRUCTION = (
    "Compress this horror story chunk into tension beats. Return one pipe-delimited line per beat: "
    "| beat | characters | core_event (5-15 words) | emotion |. Cover the chunk completely. No commentary."
)
SOURCE_BEAT_CHUNK_CHARS = 4000

# Every scene becomes one clip, so the scene count decides the episode's running time.
# The split points are ours, not the model's: leaving the count to the LLM is what
# produced one-minute episodes. The LLM only dresses each pre-split scene.
STORYBOARD_WORDS_PER_SCENE = 16
STORYBOARD_LLM_BATCH_SCENES = 16


def extract_source_beats(source: str, llm_provider: LLMProvider, chunk_chars: int = SOURCE_BEAT_CHUNK_CHARS) -> str:
    """Port of Toonflow's chapter event extraction: long sources become tension beats instead of being silently truncated."""

    if len(source) <= chunk_chars:
        return source
    beats: list[str] = []
    start = 0
    while start < len(source):
        end = start + chunk_chars
        if end < len(source):
            # Prefer a paragraph/line boundary so a beat never starts mid-sentence.
            boundary = max(
                source.rfind("\n\n", start, end), source.rfind("\n", start, end), source.rfind(" ", start, end)
            )
            if boundary > start:
                end = boundary
        chunk = source[start:end].strip()
        start = end
        if not chunk:
            continue
        response = llm_provider.generate(
            [{"role": "system", "content": BEAT_EXTRACTION_INSTRUCTION}, {"role": "user", "content": chunk}]
        ).strip()
        beats.append(response or chunk)
    return "\n".join(beats)


def supervise_draft(draft: str, llm_provider: LLMProvider) -> str:
    """Port of Toonflow's supervision layer: a QA pass whose notes inform, but never replace, the human gate."""

    if isinstance(llm_provider, DeterministicLLMProvider) or not draft.strip():
        return ""
    notes = llm_provider.generate(
        [
            {
                "role": "system",
                "content": "You are the horror desk supervisor. Review the narration draft for voice consistency, slow-burn pacing, and plot continuity. Return at most 5 short bullet notes in English; never rewrite the draft.",
            },
            {"role": "user", "content": draft[:8000]},
        ]
    ).strip()
    return notes[:1200]


def _target_word_count() -> int:
    """The narration length the episode needs. 2,500 words at 16 words per scene is ~120 clips."""
    raw = os.environ.get("NIGHTMARE_SCRIPT_TARGET_WORDS", "").strip().replace(",", "") or "2500"
    try:
        return max(600, int(float(raw)))
    except ValueError:
        return 2500


def _expansion_prompt(draft: str, target_words: int) -> str:
    """Ask the model to grow a short draft without changing its events or voice."""
    return (
        f"The horror narration below is {len(draft.split()):,} words. Expand it to roughly {target_words:,} words.\n"
        "Keep every existing event, in the same order, in the same first-person Victor Kane voice. "
        "Deepen sensory detail, extend the investigation, add natural dialogue with the people in it, and slow the "
        "pacing — but do not add a new ending or resolve the threat.\n\n"
        f"{draft}"
    )


def build_legacy_narrative_prompt(*, title: str, source: str, editorial_direction: str) -> str:
    """Build the long-form Victor Kane narration brief used by the former pipeline."""
    target_words = _target_word_count()
    word_target_phrase = (
        f"at roughly {target_words:,} words — never shorter than {int(target_words * 0.9):,} words. "
        "The source is only the opening incident: expand it into a full episode by deepening the investigation, "
        "the people in it, and the slow escalation."
    )
    return (
        "Rewrite the source into a long-form horror narrative for THE VICTOR KANE CHRONICLES. "
        "This is not a screenplay, scene list, outline, or production document. Return only finished prose.\n"
        f"Write in English, in Victor Kane's first-person voice, {word_target_phrase}.\n\n"
        "Victor is poised, observant, affluent, and unsettlingly composed. His narration is literary, precise, "
        "dry, darkly humorous, and morally cold without becoming cartoonish. He notices posture, small social "
        "failures, institutional cowardice, and sensory details before naming the supernatural. He does not panic, "
        "beg, or become a helpless victim.\n\n"
        "Follow this narrative flow naturally through paragraphs, without headings or labels:\n"
        "1. Start with a contrarian opening thesis that reframes the apparent haunting in one memorable line.\n"
        "2. Explain why Victor is at this ordinary, decaying place; reveal character through his professional motive "
        "and contempt for convenient explanations.\n"
        "3. Introduce one precise anomaly, then repeat or vary it until it becomes undeniable.\n"
        "4. Have Victor conduct a controlled investigation: observe, document, question someone, and uncover a buried "
        "human or institutional failure.\n"
        "5. Escalate from uncanny evidence to a confrontation that reveals the real appetite, system, or intelligence "
        "behind the apparent ghost.\n"
        "6. End with a calm but threatening coda: Victor has gained leverage or insight, yet the danger remains active.\n\n"
        "Use rich, concrete sensory detail, purposeful natural dialogue, and slow-burn psychological dread. Let the "
        "black leather notebook, silver ring, and cedarwood recur only when they arise naturally as Victor's habits or "
        "evidence; never treat them as a checklist. Avoid cheap jump scares, generic ghost-story phrasing, moral lessons, "
        "or commentary about the writing.\n\n"
        f"Editorial direction: {editorial_direction}\n"
        f"Original story ({title}):\n{source}"
    )


def parse_edit_decision_list(response: str, scene_durations: dict[int, float]) -> list[dict[str, Any]]:
    """Validate the LLM's machine-readable edit plan before it reaches FFmpeg."""

    match = re.search(r"\{.*\}", response, re.DOTALL)
    cleaned = (
        match.group(0)
        if match
        else response.strip().removeprefix("```json").removeprefix("```").removesuffix("```").strip()
    )
    try:
        items = json.loads(cleaned)["edl"]
        plan = [
            {
                "scene_number": int(item["scene_number"]),
                "start_seconds": float(item["start_seconds"]),
                "end_seconds": float(item["end_seconds"]),
                "playback_rate": float(item.get("playback_rate", 1)),
                "transition": str(item.get("transition", "cut")),
            }
            for item in items
        ]
    except (KeyError, TypeError, ValueError, json.JSONDecodeError) as exc:
        raise ValueError("LLM returned an invalid edit decision list; FFmpeg was not started") from exc
    numbers = [item["scene_number"] for item in plan]
    if set(numbers) != set(scene_durations) or len(numbers) != len(scene_durations):
        raise ValueError("Edit decision list must include every scene exactly once")
    if any(
        item["transition"] != "cut"
        or not 0 <= item["start_seconds"] < item["end_seconds"] <= scene_durations[item["scene_number"]]
        or not 0.5 <= item["playback_rate"] <= 1.7
        for item in plan
    ):
        raise ValueError("Edit decision list may use cut transitions, valid source trims, and 0.5x-1.7x playback")
    return plan


_EDL_EPSILON = 1e-6  # Absorbs IEEE 754 noise so a 2.5000000000000004s cut is not rejected.


def rendered_seconds(item: dict[str, Any]) -> float:
    return (item["end_seconds"] - item["start_seconds"]) / item["playback_rate"]


def edit_script_markdown(plan: list[dict[str, Any]]) -> str:
    return (
        "# Edit decision list\n\n"
        + "\n".join(
            f"- Scene {item['scene_number']}: {item['start_seconds']:.2f}s-{item['end_seconds']:.2f}s at {item['playback_rate']:.2f}x, {item['transition']}"
            for item in plan
        )
        + "\n"
    )


def apply_director_pacing(
    scenes: list[dict[str, Any]], script: str, client: SystemOneClient | None = None
) -> list[dict[str, Any]]:
    """Set dynamic 4-8 visual beats for every scene before image or video production."""
    if not scenes:
        return []

    script_words = re.findall(r"\S+", script)
    script_duration = len(script_words) / 2.5  # 150 words/minute narration reference.
    visual_budget = min(script_duration, len(scenes) * 8.0)
    scene_weights = [max(1, len(re.findall(r"\S+", str(scene.get("narration") or "")))) for scene in scenes]
    weight_total = sum(scene_weights) or 1

    director_decisions: dict[int, tuple[float, str, str]] = {}
    if client is not None:
        from concurrent.futures import ThreadPoolExecutor

        def _eval_scene(idx_scene: tuple[int, dict[str, Any]]) -> tuple[int, float, str, str]:
            i, sc = idx_scene
            narr = str(sc.get("narration") or "")
            next_narr = str(scenes[i + 1].get("narration") or "") if i + 1 < len(scenes) else ""
            dur, stype, trans = evaluate_scene_director(client, narr, next_narr)
            return i, dur, stype, trans

        workers = min(12, max(1, len(scenes)))
        with ThreadPoolExecutor(max_workers=workers) as pool:
            for idx, dur, stype, trans in pool.map(_eval_scene, enumerate(scenes)):
                director_decisions[idx] = (dur, stype, trans)

    for index, (scene, weight) in enumerate(zip(scenes, scene_weights)):
        narration = str(scene.get("narration") or "")
        try:
            directed_target = (
                float(scene["target_duration_seconds"]) if scene.get("target_duration_seconds") is not None else None
            )
        except (TypeError, ValueError):
            directed_target = None

        if directed_target is not None:
            target = directed_target
        elif client is not None and index in director_decisions:
            target = director_decisions[index][0]
        else:
            target = visual_budget * weight / weight_total

        target = min(8.0, max(4.0, target))
        # The voiceover must fit the clip it is muxed into: never cut narration short.
        target = max(target, len(narration.split()) / 2.5)
        target = min(8.0, max(4.0, target))
        scene["target_duration_seconds"] = round(target, 2)
        scene["script_duration_seconds"] = round(script_duration, 2)
        scene["visual_duration_budget_seconds"] = round(visual_budget, 2)
        scene["motion_prompt"] = build_motion_prompt(scene)

        if client is not None and index in director_decisions:
            scene["shot_type"] = director_decisions[index][1]
            scene["transition"] = director_decisions[index][2]
        elif client is not None:
            scene["shot_type"] = classify_shot_type(client, narration)
            next_narration = str(scenes[index + 1].get("narration") or "") if index + 1 < len(scenes) else ""
            scene["transition"] = decide_scene_transition(client, narration, next_narration)
        else:
            # Offline fallback: the framing decision still has to be made, because it is
            # what tells the prompt builder whether the protagonist is in frame.
            scene["shot_type"] = classify_shot_type(DeterministicSystemOneClient(), narration)
            scene["transition"] = "cut"

    return scenes


def clip_has_audio(clip: Path) -> bool:
    """Detect an original clip audio stream so silent clips can be padded safely."""

    ffprobe = shutil.which("ffprobe")
    if not ffprobe:
        raise RuntimeError("FFprobe is required to preserve original clip audio during assembly")
    result = subprocess.run(
        [
            ffprobe,
            "-v",
            "error",
            "-select_streams",
            "a",
            "-show_entries",
            "stream=codec_type",
            "-of",
            "csv=p=0",
            str(clip),
        ],
        capture_output=True,
        text=True,
        timeout=30,
    )
    if result.returncode != 0:
        raise RuntimeError(f"FFprobe could not inspect {clip.name}: {result.stderr[-500:]}")
    return "audio" in result.stdout


def clip_duration_seconds(clip: Path) -> float:
    ffprobe = shutil.which("ffprobe")
    if not ffprobe:
        raise RuntimeError("FFprobe is required to calculate scene pacing during assembly")
    result = subprocess.run(
        [
            ffprobe,
            "-v",
            "error",
            "-show_entries",
            "format=duration",
            "-of",
            "default=noprint_wrappers=1:nokey=1",
            str(clip),
        ],
        capture_output=True,
        text=True,
        timeout=30,
    )
    try:
        duration = float(result.stdout.strip())
    except ValueError as exc:
        raise RuntimeError(f"FFprobe could not read a duration for {clip.name}") from exc
    if result.returncode != 0 or duration <= 0:
        raise RuntimeError(f"FFprobe could not inspect {clip.name}: {result.stderr[-500:]}")
    return duration


def build_assemble_filters(plan: list[dict[str, Any]], has_audio_list: list[bool]) -> list[str]:
    """Build FFmpeg complex filter expressions with unified stereo 48kHz audio formatting."""
    filters: list[str] = []
    for index, item in enumerate(plan):
        start, end, rate = item["start_seconds"], item["end_seconds"], item["playback_rate"]
        filters.append(f"[{index}:v]trim=start={start}:end={end},setpts=PTS-STARTPTS,setpts=PTS/{rate}[v{index}]")
        if has_audio_list[index]:
            filters.append(
                f"[{index}:a]atrim=start={start}:end={end},asetpts=PTS-STARTPTS,atempo={rate},aformat=sample_rates=48000:channel_layouts=stereo[a{index}]"
            )
        else:
            filters.append(
                f"anullsrc=channel_layout=stereo:sample_rate=48000,atrim=duration={(end - start) / rate},asetpts=PTS-STARTPTS,aformat=sample_rates=48000:channel_layouts=stereo[a{index}]"
            )
    return filters


# A starting frame is an invariant (PLATFORM_ARCHITECTURE §2.1), approval is policy
# (D-17/D-24). Only these statuses mean "this image was asked to be replaced", so those
# are regenerated; any other status with a real file on disk is usable as-is.
_FRAME_STATUSES_TO_REGENERATE = frozenset({"failed", "regenerated"})
STARTING_FRAME_BLOCKED_REASON = "starting_frame_unavailable"
MODE_B_SPEC_BLOCKED_REASON = "missing_scene_spec"


class StartingFrameUnavailable(RuntimeError):
    """One or more scenes have no starting frame and none could be produced.

    The pipeline stops with a machine-readable, resumable reason instead of skipping the
    scene or rendering a clip from a placeholder image.
    """

    blocked_reason = STARTING_FRAME_BLOCKED_REASON

    def __init__(self, episode_id: str, problems: dict[int, str]) -> None:
        self.episode_id = episode_id
        self.problems = {int(number): str(reason) for number, reason in problems.items()}
        self.unavailable_scenes = sorted(self.problems)
        detail = "; ".join(f"scene {number}: {reason}" for number, reason in sorted(self.problems.items()))
        super().__init__(
            f"{STARTING_FRAME_BLOCKED_REASON}: {len(self.problems)} scene(s) have no usable starting frame and none "
            f"could be generated ({detail}). No clip was rendered from a placeholder image; fix the frame source and "
            f"resume the episode."
        )


class ModeBSpecUnavailable(RuntimeError):
    """One or more scenes in a Mode B episode lack an agent-submitted scene spec.

    Resumable stop (D-32 / D-60): never falls back to Mode A or Flow.
    """

    blocked_reason = MODE_B_SPEC_BLOCKED_REASON

    def __init__(self, episode_id: str, problems: dict[int, str]) -> None:
        self.episode_id = episode_id
        self.problems = {int(number): str(reason) for number, reason in problems.items()}
        self.unavailable_scenes = sorted(self.problems)
        detail = "; ".join(f"scene {number}: {reason}" for number, reason in sorted(self.problems.items()))
        super().__init__(
            f"{MODE_B_SPEC_BLOCKED_REASON}: {len(self.problems)} scene(s) in Mode B episode {episode_id} "
            f"have no scene spec ({detail}). Submit specs via MCP upsert_spec and resume."
        )


class ModeCBlocked(RuntimeError):
    """Mode C bị chặn ở giữa chuỗi — quota Gemini, lỗi schema, hay thiếu asset.

    Resumable stop (D-135): ghi `blocked_reason` rồi dừng, **không** fallback
    im lặng, **không** sinh media giả.
    """

    blocked_reason = "gemini_quota"

    def __init__(self, reason: str, detail: str) -> None:
        self.reason = str(reason)
        self.blocked_reason = str(reason)
        super().__init__(detail)


def _existing_file(value: Any) -> Path | None:
    """The path when it names a non-empty file on disk, otherwise None."""
    raw = str(value or "").strip()
    if not raw:
        return None
    candidate = Path(raw)
    if candidate.is_file() and candidate.stat().st_size > 0:
        return candidate
    return None


class JobRunner:
    """Deterministic local jobs. Provider adapters can replace these handlers later."""

    SUPPORTED_KINDS = {
        "rewrite",
        "storyboard",
        "starting_frames",
        "assets",
        "audio",
        "video",
        "assemble",
        "publish",
    }


    def __init__(
        self,
        repository: StudioRepository,
        llm_provider: LLMProvider | None = None,
        media_provider: MediaProvider | None = None,
        audio_provider: AudioProvider | None = None,
        systemone_client: SystemOneClient | None = None,
        mode_b_renderer: Any | None = None,
        mode_c_bridge: Any | None = None,
    ):
        self.repository = repository
        self.llm_provider = llm_provider or DeterministicLLMProvider()
        self.media_provider = media_provider or DeterministicMediaProvider()
        self.audio_provider = audio_provider or configured_audio_provider()
        self.systemone_client = systemone_client
        self.mode_b_renderer = mode_b_renderer
        self.mode_c_bridge = mode_c_bridge

    def enqueue(self, episode_id: str, kind: str) -> dict[str, Any]:
        """Xếp một job vào hàng đợi kèm tài nguyên + priority + dedupe key.

        D-105: job mang `resource` (semaphore nó cần), `priority` (công bằng khi
        xếp hàng) và `dedupe_key` (cùng episode + cùng stage ⇒ không xếp 2 lần).
        """
        if kind not in self.SUPPORTED_KINDS:
            raise ValueError(f"Unsupported job kind: {kind}")
        episode = self.repository.get_episode(episode_id)
        if not episode:
            raise ValueError("Episode does not exist")
        mode = str(episode.get("production_mode") or "flow")
        resource = stage_resource(kind, production_mode=mode)
        return enqueue_job(
            self.repository,
            episode_id,
            kind,
            resource=resource,
            priority=DEFAULT_PRIORITY,
            dedupe_key=job_dedupe_key(episode_id, kind),
        )

    def run(self, job_id: str) -> dict[str, Any]:
        job = self.repository.get_job(job_id)
        if not job:
            raise ValueError("Job does not exist")
        if job["status"] not in {"queued", "failed"}:
            return job
        self.repository.update_job(job_id, status="running", progress=5, error="")
        self.repository.add_job_event(job_id, "info", "Worker started")
        try:
            handler = getattr(self, f"_run_{job['kind']}")
            result = handler(job)
            self.repository.add_job_event(job_id, "success", "Worker completed")
            return self.repository.update_job(job_id, status="completed", progress=100, result=result)
        except Exception as exc:  # errors are part of the editorial record
            message = str(exc)
            self.repository.add_job_event(job_id, "error", message)
            blocked_reason = str(getattr(exc, "blocked_reason", "") or "")
            blocked: dict[str, Any] | None = None
            if blocked_reason:
                blocked = {
                    "blocked_reason": blocked_reason,
                    "unavailable_scenes": list(getattr(exc, "unavailable_scenes", [])),
                }
                self.repository.add_job_event(job_id, "blocked", blocked_reason)
            return self.repository.update_job(job_id, status="failed", progress=100, error=message, result=blocked)

    def _episode(self, job: dict[str, Any]) -> dict[str, Any]:
        episode = self.repository.get_episode(job["episode_id"])
        if not episode:
            raise ValueError("Episode was deleted")
        return episode

    @staticmethod
    def _is_mode_c(episode: Mapping[str, Any]) -> bool:
        """Tập này có chạy Mode C không (D-142: tên mode là `gemini`)."""
        return str(episode.get("production_mode") or "flow").strip().lower() == "gemini"

    @staticmethod
    def _mode_c_guard(handler: Callable[..., Any], *args: Any, **kwargs: Any) -> Any:
        """Biến lỗi của pipeline Mode C thành block **resume được** (D-135).

        Quota Gemini, schema lệch, hay thiếu asset — đều là chặn có lý do máy
        đọc được, không phải crash. Không fallback im lặng, không sinh media giả.
        """
        from . import mode_c_pipeline as pipeline
        from .mode_c import ModeCBlocked as PipelineBlocked
        from .mode_c import ModeCContractError

        try:
            return handler(*args, **kwargs)
        except PipelineBlocked as exc:
            raise ModeCBlocked(exc.blocked_reason, str(exc)) from exc
        except ModeCContractError as exc:
            raise ModeCBlocked("gemini_contract", str(exc)) from exc
        except pipeline.ModeCAssetError as exc:
            raise ModeCBlocked("gemini_missing_asset", str(exc)) from exc

    def _run_rewrite(self, job: dict[str, Any]) -> dict[str, Any]:
        episode = self._episode(job)
        if episode["status"] == EpisodeStatus.AWAITING_SCRIPT_REVIEW.value:
            return {"episode_id": episode["id"], "reused": True, "status": episode["status"]}
        if self._is_mode_c(episode):
            return self._mode_c_guard(self._run_mode_c_rewrite, job)
        source = episode["source_text"].strip() or "An editor has selected this unexplained incident."
        project = self.repository.get_project(episode["project_id"])
        brand_bible = (project or {}).get("brand_bible", "").strip()
        self.repository.update_job(job["id"], progress=35)
        title = episode["title"].strip() or "Untitled Incident"
        beat_threshold = int(os.environ.get("NIGHTMARE_BEAT_EXTRACTION_THRESHOLD", str(SOURCE_BEAT_CHUNK_CHARS)))
        if len(source) > beat_threshold:
            source = extract_source_beats(source, self.llm_provider)
            self.repository.add_activity(
                episode["id"], "rewrite", "Compressed the long source into tension beats before rewriting"
            )
        prompt = build_legacy_narrative_prompt(
            title=title,
            source=source,
            editorial_direction=brand_bible or "Grounded first-person horror with restrained dread.",
        )
        draft = self.llm_provider.generate([{"role": "user", "content": prompt}])
        # The model consistently under-delivers the requested length, and a short draft
        # becomes a short episode. Expand it until it reaches the length the run needs.
        target_words = _target_word_count()
        for attempt in range(1, 4):
            if len(draft.split()) >= target_words * 0.9:
                break
            self.repository.add_activity(
                episode["id"],
                "rewrite",
                f"Expanding draft to reach {target_words} words (attempt {attempt}, currently {len(draft.split())})",
            )
            draft = self.llm_provider.generate([{"role": "user", "content": _expansion_prompt(draft, target_words)}])
        if episode["status"] != EpisodeStatus.REWRITTEN.value:
            self.repository.transition_episode(episode["id"], EpisodeStatus.REWRITTEN, note="Rewrite draft generated")
        updated = self.repository.update_episode(
            episode["id"], script_draft=draft, cost_total=float(episode["cost_total"]) + 0.02
        )
        notes = supervise_draft(draft, self.llm_provider)
        if notes:
            self.repository.add_activity(episode["id"], "review", f"Supervisor QA notes: {notes}")
        self.repository.transition_episode(
            episode["id"], EpisodeStatus.AWAITING_SCRIPT_REVIEW, note="Draft ready for script review"
        )
        self.repository.update_job(job["id"], progress=85)
        return {"episode_id": episode["id"], "characters": len(draft), "status": updated["status"] if updated else ""}

    def _run_storyboard(self, job: dict[str, Any]) -> dict[str, Any]:
        episode = self._episode(job)
        if episode["status"] != EpisodeStatus.SCRIPT_APPROVED.value:
            raise ValueError("Storyboard requires an approved script")
        if self._is_mode_c(episode):
            return self._mode_c_guard(self._run_mode_c_storyboard, job)
        script = episode["script_final"].strip() or episode["script_draft"].strip()
        scenes = build_storyboard_scenes(script, self.llm_provider, client=self.systemone_client)
        if not scenes:
            raise ValueError("Approved script has no usable narration")
        self.repository.update_job(job["id"], progress=65)
        self.repository.update_episode(episode["id"], storyboard=scenes, cost_total=float(episode["cost_total"]) + 0.01)
        self.repository.transition_episode(
            episode["id"], EpisodeStatus.STORYBOARDED, note=f"Created {len(scenes)} storyboard scenes"
        )
        self.repository.transition_episode(
            episode["id"], EpisodeStatus.AWAITING_ASSET_REVIEW, note="Storyboard awaiting asset review"
        )
        return {"scene_count": len(scenes)}

    def _run_assets(self, job: dict[str, Any]) -> dict[str, Any]:
        episode = self._episode(job)
        if episode["status"] != EpisodeStatus.ASSETS_APPROVED.value:
            raise ValueError("Image CSV export and video-prompt preparation require an approved storyboard")
        if self._is_mode_c(episode):
            return self._mode_c_guard(self._run_mode_c_assets, job)
        scenes = episode["storyboard"]
        if not all(scene.get("target_duration_seconds") for scene in scenes):
            scenes = apply_director_pacing(
                scenes, episode["script_final"].strip() or episode["script_draft"].strip(), client=self.systemone_client
            )
            self.repository.update_episode(episode["id"], storyboard=scenes)
        output_dir = self.repository.database_path.parent / "outputs" / episode["id"]
        csv_path = write_image_prompt_csv(output_dir / "image_prompts.csv", scenes)
        if not all(scene.get("motion_prompt_plan_version") == 3 for scene in scenes):
            prompts = generate_veo_prompt_plan(scenes, self.llm_provider)
            for scene in scenes:
                num = int(scene["number"])
                if num in prompts:
                    scene["motion_prompt"] = prompts[num]
                    scene["motion_prompt_plan_version"] = 3
            self.repository.update_episode(episode["id"], storyboard=scenes)
            self.repository.add_activity(
                episode["id"],
                "assets",
                f"Generated FlowKit multi-shot motion prompt plan for {len(scenes)} scene(s) via LLM",
            )
        uploaded = [scene for scene in scenes if Path(str(scene.get("asset_path") or "")).is_file()]
        if len(uploaded) != len(scenes):
            self.repository.add_activity(
                episode["id"], "assets", f"Exported image CSV; awaiting {len(scenes) - len(uploaded)} scene upload(s)"
            )
            return {
                "csv_path": str(csv_path),
                "uploaded": len(uploaded),
                "awaiting_uploads": len(scenes) - len(uploaded),
            }
        for scene in scenes:
            scene["asset_status"] = "uploaded"
            if not scene["motion_prompt"]:
                raise ValueError(f"Scene {scene['number']} has no Veo 3.1 prompt plan")
        self.repository.update_episode(episode["id"], storyboard=scenes)
        self.repository.transition_episode(
            episode["id"], EpisodeStatus.ASSETS_READY, note="All scene images uploaded; Veo 3.1 prompts prepared"
        )
        return {"csv_path": str(csv_path), "asset_count": len(scenes), "video_prompts_prepared": len(scenes)}

    def _run_assemble(self, job: dict[str, Any]) -> dict[str, Any]:
        """Create one editorial script, then render the user-supplied clips with FFmpeg and no audio."""

        episode = self._episode(job)
        if self._is_mode_c(episode):
            return self._mode_c_guard(self._run_mode_c_assemble, job)
        if str(episode.get("production_mode") or "flow").strip().lower() == "code":
            return self._run_mode_b_assemble(job)
        if episode["status"] not in {
            EpisodeStatus.ASSETS_READY.value,
            EpisodeStatus.VIDEO_READY.value,
            EpisodeStatus.AWAITING_FINAL_REVIEW.value,
        }:
            raise ValueError("Final assembly requires ready scene images and their Veo prompt plan")
        scenes = episode["storyboard"]
        clips_by_scene = {int(scene["number"]): Path(str(scene.get("video_path") or "")) for scene in scenes}
        if not clips_by_scene or not all(clip.is_file() for clip in clips_by_scene.values()):
            raise ValueError("Upload every numbered scene video before final assembly")
        source_durations = {number: clip_duration_seconds(clip) for number, clip in clips_by_scene.items()}
        target_durations = {int(scene["number"]): float(scene.get("target_duration_seconds") or 5) for scene in scenes}
        narration_durations = {
            int(scene["number"]): float(scene.get("audio_duration_seconds") or 0)
            for scene in scenes
            if scene.get("audio_duration_seconds")
        }
        edit_request = (
            'Execute the pre-directed pacing plan. Return JSON only: {"edl":[{"scene_number":1,"start_seconds":0,"end_seconds":4.25,"playback_rate":0.85,"transition":"cut"}]}. Include every scene exactly once; only use cut transitions; playback_rate must be 0.5 to 1.7; never exceed the source duration; and rendered duration (end-start)/playback_rate must not exceed target_duration_seconds.\n\n'
            + json.dumps(
                [
                    {
                        "scene_number": scene["number"],
                        "source_duration_seconds": source_durations[int(scene["number"])],
                        "target_duration_seconds": target_durations[int(scene["number"])],
                        "narration": scene.get("narration"),
                        "shot": scene.get("shot"),
                    }
                    for scene in scenes
                ],
                ensure_ascii=False,
            )
        )
        try:
            plan = parse_edit_decision_list(
                self.llm_provider.generate([{"role": "user", "content": edit_request}]), source_durations
            )
        except Exception:
            # Deterministic pacing fallback: trim or conform playback rate to target duration
            plan = []
            for scene in scenes:
                num = int(scene["number"])
                src_d = source_durations.get(num, 6.0)
                tgt_d = target_durations.get(num, 5.0)
                if src_d >= tgt_d:
                    plan.append(
                        {
                            "scene_number": num,
                            "start_seconds": 0.0,
                            "end_seconds": round(tgt_d, 2),
                            "playback_rate": 1.0,
                            "transition": "cut",
                        }
                    )
                else:
                    rate = max(0.6, min(1.5, round(src_d / max(0.1, tgt_d), 2)))
                    plan.append(
                        {
                            "scene_number": num,
                            "start_seconds": 0.0,
                            "end_seconds": round(src_d, 2),
                            "playback_rate": rate,
                            "transition": "cut",
                        }
                    )
        # A scene's narration is the pacing authority: cut it whole and at natural
        # speed, so an editorial retime can never slice a line mid-sentence.
        for item in plan:
            num = item["scene_number"]
            narration_dur = narration_durations.get(num)
            if not narration_dur:
                continue
            item["start_seconds"] = 0.0
            item["end_seconds"] = round(min(source_durations[num], narration_dur), 3)
            item["playback_rate"] = 1.0

        # Absorb minor LLM/rounding pacing noise (<= 0.5s) to conform strictly to target duration
        for item in plan:
            num = item["scene_number"]
            tgt = target_durations[num]
            excess = rendered_seconds(item) - tgt
            if 0 < excess <= 0.5:
                item["end_seconds"] = min(
                    item["end_seconds"], item["start_seconds"] + (tgt * item["playback_rate"]) - 1e-4
                )

        if any(rendered_seconds(item) > target_durations[item["scene_number"]] + _EDL_EPSILON for item in plan):
            raise ValueError("Edit decision list exceeds a scene's pre-directed target duration")
        output_dir = self.repository.database_path.parent / "outputs" / episode["id"]
        output_dir.mkdir(parents=True, exist_ok=True)
        (output_dir / "edit_decision_list.json").write_text(json.dumps({"edl": plan}, indent=2), encoding="utf-8")
        (output_dir / "edit_script.md").write_text(edit_script_markdown(plan), encoding="utf-8")
        ffmpeg = shutil.which("ffmpeg")
        if not ffmpeg:
            raise RuntimeError("FFmpeg is required for final assembly but was not found on PATH")
        final_video = output_dir / "final_no_voiceover.mp4"
        inputs = [clips_by_scene[item["scene_number"]] for item in plan]

        if len(plan) <= 30:
            filters = build_assemble_filters(plan, [clip_has_audio(clip) for clip in inputs])
            filters.append(
                "".join(f"[v{index}][a{index}]" for index in range(len(plan)))
                + f"concat=n={len(plan)}:v=1:a=1[edited_video][edited_audio]"
            )
            command = (
                [ffmpeg, "-y"]
                + [argument for clip in inputs for argument in ("-i", str(clip))]
                + [
                    "-filter_complex",
                    ";".join(filters),
                    "-map",
                    "[edited_video]",
                    "-map",
                    "[edited_audio]",
                    "-c:v",
                    "libx264",
                    "-c:a",
                    "aac",
                    "-pix_fmt",
                    "yuv420p",
                    "-movflags",
                    "+faststart",
                    str(final_video),
                ]
            )
            completed = subprocess.run(command, capture_output=True, text=True, timeout=1800)
            if completed.returncode != 0 or not final_video.is_file():
                raise RuntimeError(f"FFmpeg assembly failed: {completed.stderr[-1000:]}")
        else:
            # Chunked assembly for large scene counts to avoid OS command-line length limits
            chunk_size = 25
            chunk_files: list[Path] = []
            for chunk_idx in range(0, len(plan), chunk_size):
                chunk_plan = plan[chunk_idx : chunk_idx + chunk_size]
                chunk_inputs = [clips_by_scene[item["scene_number"]] for item in chunk_plan]
                chunk_video = output_dir / f"assembly_chunk_{chunk_idx // chunk_size:03d}.mp4"
                c_filters = build_assemble_filters(chunk_plan, [clip_has_audio(c) for c in chunk_inputs])
                c_filters.append(
                    "".join(f"[v{i}][a{i}]" for i in range(len(chunk_plan)))
                    + f"concat=n={len(chunk_plan)}:v=1:a=1[c_vid][c_aud]"
                )
                c_cmd = (
                    [ffmpeg, "-y"]
                    + [arg for c in chunk_inputs for arg in ("-i", str(c))]
                    + [
                        "-filter_complex",
                        ";".join(c_filters),
                        "-map",
                        "[c_vid]",
                        "-map",
                        "[c_aud]",
                        "-c:v",
                        "libx264",
                        "-c:a",
                        "aac",
                        "-pix_fmt",
                        "yuv420p",
                        "-movflags",
                        "+faststart",
                        str(chunk_video),
                    ]
                )
                c_run = subprocess.run(c_cmd, capture_output=True, text=True, timeout=1800)
                if c_run.returncode != 0 or not chunk_video.is_file():
                    raise RuntimeError(f"FFmpeg chunk assembly failed (chunk {chunk_idx}): {c_run.stderr[-1000:]}")
                chunk_files.append(chunk_video)

            # Concat the chunk files
            concat_filters = [
                "".join(f"[{i}:v][{i}:a]" for i in range(len(chunk_files)))
                + f"concat=n={len(chunk_files)}:v=1:a=1[v][a]"
            ]
            merge_cmd = (
                [ffmpeg, "-y"]
                + [arg for cf in chunk_files for arg in ("-i", str(cf))]
                + [
                    "-filter_complex",
                    ";".join(concat_filters),
                    "-map",
                    "[v]",
                    "-map",
                    "[a]",
                    "-c:v",
                    "copy",
                    "-c:a",
                    "aac",
                    "-movflags",
                    "+faststart",
                    str(final_video),
                ]
            )
            completed = subprocess.run(merge_cmd, capture_output=True, text=True, timeout=1800)
            if completed.returncode != 0 or not final_video.is_file():
                merge_cmd = (
                    [ffmpeg, "-y"]
                    + [arg for cf in chunk_files for arg in ("-i", str(cf))]
                    + [
                        "-filter_complex",
                        ";".join(concat_filters),
                        "-map",
                        "[v]",
                        "-map",
                        "[a]",
                        "-c:v",
                        "libx264",
                        "-c:a",
                        "aac",
                        "-pix_fmt",
                        "yuv420p",
                        "-movflags",
                        "+faststart",
                        str(final_video),
                    ]
                )
                completed = subprocess.run(merge_cmd, capture_output=True, text=True, timeout=1800)
                if completed.returncode != 0 or not final_video.is_file():
                    raise RuntimeError(f"FFmpeg chunk merge failed: {completed.stderr[-1000:]}")
        self.repository.update_episode(episode["id"], output_path=str(final_video))
        if episode["status"] != EpisodeStatus.AWAITING_FINAL_REVIEW.value:
            self.repository.transition_episode(
                episode["id"],
                EpisodeStatus.VIDEO_READY,
                note="Rendered user-uploaded clips with FFmpeg; original clip audio preserved",
            )
            self.repository.transition_episode(
                episode["id"],
                EpisodeStatus.AWAITING_FINAL_REVIEW,
                note="Final video with original clip audio and edit script ready",
            )
        return {
            "final_video": str(final_video),
            "edit_script": str(output_dir / "edit_script.md"),
            "clip_count": len(plan),
        }

    def _run_audio(self, job: dict[str, Any]) -> dict[str, Any]:
        episode = self._episode(job)
        if episode["status"] not in {EpisodeStatus.ASSETS_READY.value, EpisodeStatus.ASSETS_APPROVED.value}:
            raise ValueError("Audio rendering requires ready or approved assets")

        scenes = episode.get("storyboard") or []
        output_dir = self.repository.database_path.parent / "outputs" / episode["id"]
        audio_dir = output_dir / "audio"
        audio_dir.mkdir(parents=True, exist_ok=True)

        # Whole-episode continuous audio generation
        script = (episode.get("script_final") or episode.get("script_draft") or "").strip()
        if not script and scenes:
            script = " ".join(str(s.get("narration") or "").strip() for s in scenes if s.get("narration"))

        master_audio = output_dir / "full_voiceover.mp3"
        voice = getattr(getattr(self.audio_provider, "settings", None), "default_voice", "mrkane")

        # Native VoiceStudio Story TTS + LLM markup + Whisper word alignment
        tts_mode = os.environ.get("NIGHTMARE_TTS_MODE", "").strip().lower()
        provider_name = str(getattr(self.audio_provider, "name", "")).strip().lower()
        if tts_mode == "story" and provider_name == "voice_studio":
            repo_root = Path(__file__).resolve().parents[1]
            story_script = repo_root / "scripts" / "regenerate-mrkane-story.py"
            if story_script.is_file():
                proc = subprocess.run(
                    [sys.executable, str(story_script), "--episode-id", episode["id"]],
                    cwd=str(repo_root),
                    capture_output=True,
                    text=True,
                    check=False,
                )
                if proc.returncode != 0:
                    raise RuntimeError(
                        f"VoiceStudio Story TTS failed (rc={proc.returncode}): {(proc.stderr or proc.stdout)[-400:]}"
                    )
                story_audio = output_dir / "full_voiceover_story.mp3"
                align_file = output_dir / "story_alignment.json"
                total_duration = clip_duration_seconds(story_audio) if story_audio.is_file() else 0.0
                if align_file.is_file():
                    al = json.loads(align_file.read_text(encoding="utf-8"))
                    by_num = {
                        int(s["scene_number"]): s
                        for s in (al.get("scenes") or [])
                        if isinstance(s, dict) and s.get("scene_number")
                    }
                    for scene in scenes:
                        info = by_num.get(int(scene["number"]))
                        if info:
                            dur = max(0.5, float(info.get("end_time", 0.0)) - float(info.get("start_time", 0.0)))
                            scene["audio_duration_seconds"] = round(dur, 2)
                self.repository.update_episode(episode["id"], storyboard=scenes, output_path=f"outputs/{episode['id']}")
                self.repository.transition_episode(
                    episode["id"],
                    EpisodeStatus.AUDIO_READY,
                    note="VoiceStudio Story TTS + Whisper alignment generated",
                )
                return {
                    "master_audio_path": str(story_audio),
                    "alignment_path": str(align_file),
                    "clip_count": len(scenes),
                    "total_duration_seconds": round(total_duration, 2),
                    "provider": "voice_studio_story",
                }

        if script and not (master_audio.is_file() and master_audio.stat().st_size > 1000):
            self.audio_provider.generate_speech(script, master_audio, voice=voice)

        clips: list[dict[str, Any]] = []
        total_duration = 0.0
        acting_plan = self.repository.get_acting_direction(episode["id"]) or {}
        acting_by_scene = {
            int(row.get("scene_number") or 0): row
            for row in (acting_plan.get("scenes") or [])
            if isinstance(row, dict)
        }
        is_cosyvoice = str(
            getattr(getattr(self.audio_provider, "settings", None), "default_model", "")
        ).strip().lower().startswith("cosyvoice")

        for scene in scenes:
            narration = str(scene.get("narration") or "").strip()
            num = int(scene["number"])
            audio_file = audio_dir / f"scene-{num:03d}.mp3"

            if narration:
                scene_voice = str(scene.get("voice") or voice)
                if not (audio_file.is_file() and audio_file.stat().st_size > 1000):
                    if is_cosyvoice and hasattr(self.audio_provider, "_synthesize_single_chunk"):
                        from .audio import decorate_text_for_cosyvoice, resolve_scene_voice_direction

                        act_row = acting_by_scene.get(num)
                        sc_instruct, sc_speed = resolve_scene_voice_direction(act_row)
                        sc_text = decorate_text_for_cosyvoice(narration, acting_row=act_row)
                        self.audio_provider.generate_speech(
                            sc_text,
                            audio_file,
                            voice=scene_voice,
                            speed=sc_speed,
                            instruct=sc_instruct,
                        )
                    else:
                        self.audio_provider.generate_speech(narration, audio_file, voice=scene_voice)
                try:
                    dur = clip_duration_seconds(audio_file)
                except Exception:
                    # Fallback for mock/fixture runs where dummy bytes have no audio stream
                    dur = max(1.0, round(len(narration.split()) / 2.5, 2))
            else:
                dur = 0.0

            scene["audio_path"] = str(audio_file)
            scene["audio_duration_seconds"] = dur
            total_duration += dur
            clips.append(
                {
                    "scene_number": num,
                    "path": str(audio_file),
                    "duration_seconds": dur,
                    "narration": narration,
                }
            )
            self.repository.update_episode(episode["id"], storyboard=scenes)

        self.repository.update_episode(episode["id"], storyboard=scenes, output_path=f"outputs/{episode['id']}")

        manifest_path = output_dir / "audio_manifest.json"
        manifest_data = {
            "episode_id": episode["id"],
            "provider": getattr(self.audio_provider, "name", "custom"),
            "master_audio_path": str(master_audio),
            "clips": clips,
            "total_duration_seconds": total_duration,
        }
        manifest_path.write_text(json.dumps(manifest_data, indent=2, ensure_ascii=False), encoding="utf-8")

        self.repository.transition_episode(
            episode["id"],
            EpisodeStatus.AUDIO_READY,
            note=f"Voiceover generated for {len(clips)} scene(s) via {getattr(self.audio_provider, 'name', 'audio provider')}",
        )
        return {
            "audio_manifest": str(manifest_path),
            "master_audio_path": str(master_audio),
            "clip_count": len(clips),
            "total_duration_seconds": total_duration,
            "provider": getattr(self.audio_provider, "name", "custom"),
        }

    def starting_frame_dir(self, episode_id: str) -> Path:
        """Folder for generated first frames of one episode."""
        return self.repository.database_path.parent / "outputs" / episode_id / "starting_frames"

    @staticmethod
    def _starting_frame_is_usable(frame: dict[str, Any] | None) -> bool:
        """A row is usable when it points at the real image the video stage may render from."""
        if not frame:
            return False
        if str(frame.get("status") or "") in _FRAME_STATUSES_TO_REGENERATE:
            return False
        path = str(frame.get("path") or "").strip()
        if not path:
            return False
        candidate = Path(path)
        return candidate.is_file() and candidate.stat().st_size > 0

    def _log_frame(self, episode_id: str, message: str) -> None:
        self.repository.add_activity(episode_id, "starting_frame", message)

    def ensure_starting_frames(self, episode: dict[str, Any]) -> dict[str, Any]:
        """Give every scene a real starting frame, persisted in `starting_frames`.

        This is the P0 fix. `generate_starting_frame()` used to have no caller, so the table
        stayed empty and the video stage could never start. A frame now comes from the image
        the operator already uploaded for the scene, or from a generated first frame. A scene
        that gets neither is reported as unavailable — never skipped, never faked.
        """
        episode_id = str(episode["id"])
        scenes = [scene for scene in (episode.get("storyboard") or []) if scene.get("number") is not None]
        known = {int(frame["scene_number"]): frame for frame in self.repository.list_starting_frames(episode_id)}
        output_dir = self.starting_frame_dir(episode_id)

        auto_advanced: list[int] = []
        adopted: list[int] = []
        generated: list[int] = []
        unavailable: dict[int, str] = {}
        paths: dict[int, str] = {}

        for scene in scenes:
            number = int(scene["number"])
            frame = known.get(number)
            if self._starting_frame_is_usable(frame):
                auto_advanced.append(number)
                paths[number] = str(frame["path"])  # type: ignore[index]
                scene["starting_frame_path"] = paths[number]
                continue
            uploaded = _existing_file(scene.get("asset_path"))
            if uploaded is not None:
                recorded = self.repository.upsert_starting_frame(
                    episode_id, number, str(uploaded), prompt=str(scene.get("prompt") or ""), provider="operator_upload"
                )
                adopted.append(number)
                paths[number] = str(recorded.get("path") or uploaded)
                scene["starting_frame_path"] = paths[number]
                self._log_frame(episode_id, f"Starting frame for scene {number} uses the uploaded scene image")
                continue

            try:
                result = generate_starting_frame(scene, self.media_provider, output_dir)
            except Exception as exc:  # a provider outage blocks the episode; it never skips the scene
                unavailable[number] = f"{type(exc).__name__}: {exc}"[:300]
                self._log_frame(
                    episode_id,
                    f"STARTING_FRAME_UNAVAILABLE: scene {number} has no starting frame — {unavailable[number]}",
                )
                continue
            recorded = self.repository.upsert_starting_frame(
                episode_id,
                number,
                str(result["path"]),
                prompt=str(result.get("prompt") or ""),
                provider=str(result.get("provider") or ""),
                model=str(result.get("model") or ""),
            )

            generated.append(number)
            paths[number] = str(recorded.get("path") or result["path"])
            scene["starting_frame_path"] = paths[number]
            self._log_frame(
                episode_id,
                f"Starting frame generated for scene {number} via {result.get('provider') or 'media provider'}",
            )

        if auto_advanced:
            sample = ", ".join(str(number) for number in auto_advanced[:12])
            suffix = ", …" if len(auto_advanced) > 12 else ""
            self._log_frame(
                episode_id,
                f"AUTO_ADVANCE: {len(auto_advanced)} scene(s) already have a starting frame "
                f"({sample}{suffix}); approval is not a gate (D-17/D-24)",
            )
        return {"auto_advanced": auto_advanced, "adopted": adopted, "generated": generated,
                "unavailable": unavailable, "paths": paths}

    def _run_starting_frames(self, job: dict[str, Any]) -> dict[str, Any]:
        """Generate and persist the first frames a storyboard still lacks (runs before video)."""
        episode = self._episode(job)
        if not episode.get("storyboard"):
            raise ValueError("Starting frames require a storyboard")
        if episode["status"] not in {
            EpisodeStatus.AWAITING_ASSET_REVIEW.value,
            EpisodeStatus.ASSETS_APPROVED.value,
            EpisodeStatus.ASSETS_READY.value,
            EpisodeStatus.AUDIO_READY.value,
        }:
            raise ValueError("Starting frames can only be generated once the storyboard exists")
        summary = self.ensure_starting_frames(episode)
        self.repository.update_episode(episode["id"], storyboard=episode["storyboard"])
        if summary["unavailable"]:
            raise StartingFrameUnavailable(episode["id"], summary["unavailable"])
        return {
            "generated": len(summary["generated"]),
            "adopted": len(summary["adopted"]),
            "reused": len(summary["auto_advanced"]),
        }

    def _run_mode_b_video(self, episode: dict[str, Any], job: dict[str, Any]) -> dict[str, Any]:
        """Render Mode B clips via HyperFrames (D-30, D-32, D-41, AC-D-01/D-06, Mode C parity).

        Never calls `self.media_provider` or generates images via Flow. Resolves both
        `assets` (Art Set RGBA/backgrounds) and `starting_frames`, retries transient
        Chromium/HyperFrames errors up to 3x, and raises a resumable
        `ModeBSpecUnavailable` if specs are missing.
        """
        from .mode_b import render_clip as default_mode_b_render
        from .mode_b import resolve_template
        from .mode_c import asset_key_map

        episode_id = str(episode["id"])
        scenes = episode.get("storyboard") or []
        specs_by_scene = {int(row["scene_number"]): row for row in self.repository.list_specs(episode_id)}
        frames_by_scene = self.repository.starting_frame_paths(episode_id)
        asset_paths = asset_key_map(self.repository.list_assets(episode_id))

        missing: dict[int, str] = {}
        for scene in scenes:
            num = int(scene["number"])
            if num not in specs_by_scene:
                missing[num] = "no scene spec submitted via MCP upsert_spec"
        if missing:
            raise ModeBSpecUnavailable(episode_id, missing)

        renderer = self.mode_b_renderer or default_mode_b_render
        output_dir = self.repository.database_path.parent / "outputs" / episode_id
        assets_root = output_dir / "assets"
        clips: list[dict[str, Any]] = []
        warning_count = 0

        for scene in scenes:
            num = int(scene["number"])
            video_path = self._artifact_path(episode_id, "clips", num, ".mp4")
            spec_row = specs_by_scene[num]
            spec_payload = dict(spec_row["spec"])
            spec_payload.setdefault("scene_number", num)
            if "duration_seconds" not in spec_payload and scene.get("target_duration_seconds"):
                spec_payload["duration_seconds"] = float(scene["target_duration_seconds"])

            if video_path.is_file() and video_path.stat().st_size > 0:
                scene["video_path"] = str(video_path)
                clips.append({"scene_number": num, "path": str(video_path), "reused": True})
                continue

            # Resolve Art Set asset keys (from upsert_project_asset) to real file paths
            raw_assets = dict(spec_payload.get("assets") or {})
            resolved_assets: dict[str, Any] = {}
            for slot, ref in raw_assets.items():
                if isinstance(ref, str) and ref in asset_paths:
                    resolved_assets[slot] = asset_paths[ref]
                else:
                    resolved_assets[slot] = ref
            frame_path = frames_by_scene.get(num)
            if frame_path:
                resolved_assets.setdefault("background", frame_path)
            if resolved_assets:
                spec_payload["assets"] = resolved_assets

            template_ref = str(
                spec_row.get("template") or spec_payload.get("template") or "comic_scene_v2.html"
            )
            template_html = resolve_template(template_ref)

            last_exc: Exception | None = None
            result = None
            for attempt in range(3):
                try:
                    result = renderer(spec_payload, template_html, video_path, assets_root=assets_root)
                    break
                except Exception as exc:
                    last_exc = exc
                    if attempt < 2:
                        time.sleep(1.5 * (attempt + 1))
            if result is None:
                assert last_exc is not None
                raise last_exc

            for warning in getattr(result, "warnings", ()):
                warning_count += 1
                self.repository.add_activity(episode_id, "mode_b_motion", f"Scene {num}: {warning}")
            rendered_path = Path(result.output_path)
            scene["video_path"] = str(rendered_path)
            clips.append(
                {
                    "scene_number": num,
                    "path": str(rendered_path),
                    "duration_seconds": float(getattr(result, "duration_seconds", 0.0)),
                    "template": template_ref,
                }
            )
            self.repository.update_episode(episode_id, storyboard=scenes)

        self.repository.update_episode(episode_id, storyboard=scenes, blocked_reason="")
        manifest_path = output_dir / "video_manifest.json"
        manifest_path.parent.mkdir(parents=True, exist_ok=True)
        manifest_path.write_text(
            json.dumps(
                {
                    "episode_id": episode_id,
                    "provider": "hyperframes",
                    "production_mode": "code",
                    "clips": clips,
                },
                indent=2,
            ),
            encoding="utf-8",
        )
        self.repository.transition_episode(
            episode_id, EpisodeStatus.VIDEO_READY, note="Mode B video clips rendered via HyperFrames"
        )
        self.repository.transition_episode(
            episode_id, EpisodeStatus.AWAITING_FINAL_REVIEW, note="Mode B video is ready for final review"
        )
        return {
            "video_manifest": str(manifest_path),
            "clip_count": len(clips),
            "provider": "hyperframes",
            "production_mode": "code",
            "motion_warnings": warning_count,
        }

    def _run_mode_b_assemble(self, job: dict[str, Any]) -> dict[str, Any]:
        """Mode B (Agent Runtime) final assembly — 0 external LLM calls, 100% Mode C audio/SFX/BGM parity.

        Uses agent-authored ``edit_decision_list.json`` (via MCP ``save_edl``) when present,
        or generates a deterministic 1:1 EDL across all rendered clips. When Story TTS audio
        (``full_voiceover_story.mp3`` + ``story_alignment.json``) exists, automatically runs
        lossless 1:1 audio-driven video sync + SFX (+30% loudnorm) + horror BGM (-18 LUFS).
        """
        from . import mode_c_pipeline as pipeline

        episode = self._episode(job)
        episode_id = str(episode["id"])
        output_dir = self.repository.database_path.parent / "outputs" / episode_id
        output_dir.mkdir(parents=True, exist_ok=True)
        scenes = episode.get("storyboard") or []
        clip_paths = {
            int(scene["number"]): str(scene.get("video_path") or "")
            for scene in scenes
            if str(scene.get("video_path") or "").strip() and Path(str(scene.get("video_path"))).is_file()
        }
        if not clip_paths:
            raise ValueError("Mode B assemble has no rendered clips to join")

        edl_path = output_dir / "edit_decision_list.json"
        plan: list[dict[str, Any]] = []
        if edl_path.is_file():
            try:
                saved_edl = json.loads(edl_path.read_text(encoding="utf-8"))
                raw_edl = saved_edl.get("edl") if isinstance(saved_edl, dict) else saved_edl
                if isinstance(raw_edl, list) and raw_edl:
                    plan = [dict(item) for item in raw_edl if isinstance(item, dict)]
            except (OSError, ValueError):
                plan = []

        if not plan:
            for scene in scenes:
                num = int(scene["number"])
                if num not in clip_paths:
                    continue
                src_dur = clip_duration_seconds(Path(clip_paths[num]))
                tgt_dur = float(scene.get("audio_duration_seconds") or scene.get("target_duration_seconds") or src_dur)
                plan.append(
                    {
                        "scene_number": num,
                        "start_seconds": 0.0,
                        "end_seconds": round(min(src_dur, max(0.5, tgt_dur)), 3),
                        "playback_rate": 1.0,
                        "transition": "cut",
                    }
                )
            edl_path.write_text(json.dumps({"edl": plan}, indent=2, ensure_ascii=False), encoding="utf-8")

        final_video = pipeline.assemble_final(plan=plan, clips=clip_paths, output_dir=output_dir)

        story_audio = output_dir / "full_voiceover_story.mp3"
        story_align = output_dir / "story_alignment.json"
        if story_audio.is_file() and story_align.is_file():
            repo_root = Path(__file__).resolve().parents[1]
            sync_script = repo_root / "scripts" / "build-master-voiceover-sync.py"
            if sync_script.is_file():
                proc = subprocess.run(
                    [sys.executable, str(sync_script), "--episode-id", episode_id, "--story-mode"],
                    cwd=str(repo_root),
                    capture_output=True,
                    text=True,
                    check=False,
                )
                story_master = output_dir / "final_master_with_voiceover_story.mp4"
                if proc.returncode == 0 and story_master.is_file() and story_master.stat().st_size > 0:
                    final_video = story_master

        self.repository.update_episode(episode_id, output_path=str(final_video), blocked_reason="")
        if episode.get("status") != EpisodeStatus.AWAITING_FINAL_REVIEW.value:
            self.repository.transition_episode(
                episode_id,
                EpisodeStatus.AWAITING_FINAL_REVIEW,
                note="Mode B (Agent Runtime) master assembled and ready for final review",
            )
        return {
            "final_video": str(final_video),
            "edit_script": str(edl_path),
            "clip_count": len(plan),
            "production_mode": "code",
        }

    # ── Mode C — code + LLM gọi Gemini API trực tiếp (D-129…D-142) ──────────
    #
    # Mode C chạy trên **cùng máy trạng thái** với Mode A/B: mỗi bước của
    # chuỗi 8 bước (D-132) bám vào 1 stage sẵn có, nên `resume()` sau khi bị
    # block là tiếp tục được (D-135) mà không cần máy trạng thái riêng.

    def _mode_c_bridge(self, episode: dict[str, Any]) -> Any:
        """Bridge gọi LLM cho 1 tập; dựng từ registry nếu chưa inject.

        D-143: **text** đi qua 9Router (`router_text`), **ảnh** đi thẳng Gemini
        (`gemini`). Nếu 9Router không cấu hình thì text lùi về Gemini — vẫn chạy
        được, chỉ tốn credit hơn.
        """
        if self.mode_c_bridge is not None:
            return self.mode_c_bridge
        from .mode_c import GeminiBridge
        from .platform.registry import ProviderRegistry

        registry = ProviderRegistry()
        adapter = registry.adapter("gemini")
        text_adapter = None
        try:
            text_adapter = registry.adapter("router_text")
        except Exception:
            # 9Router chưa cấu hình ⇒ text dùng Gemini (đường dự phòng).
            text_adapter = None
        return GeminiBridge(
            adapter,
            repository=self.repository,
            episode_id=str(episode["id"]),
            project_id=str(episode.get("project_id") or ""),
            text_adapter=text_adapter,
        )

    def _mode_c_context(self, episode: dict[str, Any]) -> dict[str, Any]:
        """Ngữ cảnh dùng chung cho các bước Mode C.

        `context_pack` là **một** gói context cho cả chuỗi: guide gốc (rút gọn),
        `brand_bible` của project, và `art_direction` của project (STYLE LOCK +
        negative prompt). Mọi bước LLM đều lấy từ đây ⇒ không bước nào trôi khỏi
        nhân vật hay phong cách (D-149).
        """
        from .context_pack import build_context_pack
        from .mode_c import load_mode_c_prompts

        episode_id = str(episode["id"])
        output_dir = self.repository.database_path.parent / "outputs" / episode_id
        project = self.repository.get_project(episode["project_id"]) or {}
        title = str(episode.get("title") or "").strip() or "Untitled Incident"
        return {
            "episode_id": episode_id,
            "bridge": self._mode_c_bridge(episode),
            "prompts": load_mode_c_prompts(),
            "output_dir": output_dir,
            "assets_root": output_dir / "assets",
            "brand_bible": str(project.get("brand_bible") or "").strip(),
            "title": title,
            "context_pack": build_context_pack(
                project_id=str(episode["project_id"]),
                repository=self.repository,
                title=title,
            ),
        }

    def _run_mode_c_rewrite(self, job: dict[str, Any]) -> dict[str, Any]:
        """① + ② — nén nguồn thành beats rồi viết lời tường thuật.

        Cả hai bước dùng chung 1 hàm gọi Gemini JSON (D-133); gộp vào stage
        `rewrite` vì `script_draft` và `script_final` là hai cột của cùng 1 tập.
        """
        from . import mode_c_pipeline as pipeline

        episode = self._episode(job)
        context = self._mode_c_context(episode)
        bridge = context["bridge"]
        prompts = context["prompts"]

        script_draft = str(episode.get("script_draft") or "").strip()
        if not script_draft:
            beats = pipeline.extract_beats(
                bridge,
                prompts,
                title=context["title"],
                source=str(episode.get("source_text") or ""),
            )
            script_draft = pipeline.beats_text(beats)
            self.repository.update_episode(context["episode_id"], script_draft=script_draft)

        script_final = str(episode.get("script_final") or "").strip()
        if not script_final:
            beats = [{"beat": line} for line in script_draft.splitlines() if line.strip()]
            script_final = pipeline.write_script(
                bridge,
                prompts,
                title=context["title"],
                brand_bible=context["brand_bible"],
                beats=beats,
            )
            self.repository.update_episode(context["episode_id"], script_final=script_final)

        if episode["status"] != EpisodeStatus.REWRITTEN.value:
            self.repository.transition_episode(
                context["episode_id"], EpisodeStatus.REWRITTEN, note="Mode C script written via Gemini"
            )
        self.repository.transition_episode(
            context["episode_id"],
            EpisodeStatus.AWAITING_SCRIPT_REVIEW,
            note="Mode C draft ready for script review",
        )
        return {
            "episode_id": context["episode_id"],
            "words": len(script_final.split()),
            "production_mode": "gemini",
        }

    def _run_mode_c_storyboard(self, job: dict[str, Any]) -> dict[str, Any]:
        """③ + ④ — dựng storyboard rồi chỉ đạo diễn xuất."""
        from . import mode_c_pipeline as pipeline

        episode = self._episode(job)
        context = self._mode_c_context(episode)
        bridge = context["bridge"]
        prompts = context["prompts"]

        script_final = str(episode.get("script_final") or "").strip()
        scenes = episode.get("storyboard") or []
        # D-155: lưu tiến độ **từng lô** ⇒ 1 lô timeout không mất cả tập.
        # `existing_scenes` = scene đã có (lần resume) ⇒ chỉ làm lô **còn thiếu**.
        def _save_progress(partial: list[dict[str, Any]]) -> None:
            self.repository.update_episode(context["episode_id"], storyboard=partial)

        # Đã có storyboard **đầy đủ** (mọi scene đều có mô tả hình) ⇒ khỏi gọi
        # LLM lại. Còn thiếu ⇒ chạy tiếp, chỉ làm lô chưa xong.
        complete = bool(scenes) and all(
            str(scene.get("visual_description") or "").strip() for scene in scenes
        )
        if not complete:
            scenes = pipeline.build_storyboard(
                bridge,
                prompts,
                title=context["title"],
                script=script_final,
                characters=self.repository.list_characters(episode["project_id"]),
                existing_scenes=scenes,
                on_progress=_save_progress,
            )
            self.repository.update_episode(context["episode_id"], storyboard=scenes)

        if self.repository.get_acting_direction(context["episode_id"]) is None:
            # Chia lô (D-154): 9Router tự dừng sau ~24 scene ⇒ scene không
            # được chỉ đạo thì thiếu `subject_type`/`rig_mode`.
            acting = pipeline.direct_acting_batched(
                bridge, prompts, title=context["title"], scenes=scenes
            )
            self.repository.save_acting_direction(
                context["episode_id"], acting["scenes"], summary=acting["summary"]
            )

        self.repository.transition_episode(
            context["episode_id"],
            EpisodeStatus.STORYBOARDED,
            note=f"Mode C created {len(scenes)} storyboard scenes",
        )
        self.repository.transition_episode(
            context["episode_id"],
            EpisodeStatus.AWAITING_ASSET_REVIEW,
            note="Mode C storyboard awaiting asset review",
        )
        return {"scene_count": len(scenes), "production_mode": "gemini"}

    def _run_mode_c_assets(self, job: dict[str, Any]) -> dict[str, Any]:
        """⑤ + ⑥ — sinh bộ ảnh rồi sinh scene spec cho từng scene."""
        from . import mode_c_pipeline as pipeline
        from .mode_c import asset_key_map

        episode = self._episode(job)
        context = self._mode_c_context(episode)
        bridge = context["bridge"]
        prompts = context["prompts"]
        scenes = episode.get("storyboard") or []

        art_assets = self.repository.list_assets(context["episode_id"])
        project_characters = self.repository.list_characters(episode["project_id"])
        characters = self._episode_cast_for(episode, context, project_characters, scenes)
        # Số nền do CỐT TRUYỆN quyết định (không để LLM tự chọn ⇒ 1 nền
        # mỗi scene). PO chốt 2026-12-17: **không cố định số nền**; nền đã
        # có trong thư viện project thì tái dùng (D-149).
        # Gom cụm **luôn** (kể cả khi ảnh đã có) — bước ⑥ cần cụm để gán nền.
        backgrounds = pipeline.cluster_backgrounds(scenes)
        acting_plan = self.repository.get_acting_direction(context["episode_id"]) or {}
        character_variants = pipeline.character_action_variants(
            acting_plan,
            scenes,
            characters,
        )
        approved_plan = self._load_approved_art_prompt_plan(context["output_dir"])
        existing_asset_keys = asset_key_map(art_assets)
        expected_keys: set[str] = set()
        from .mode_c import ASSET_KIND_BACKGROUND, ASSET_KIND_CHARACTER, scene_asset_key

        for bg in backgrounds:
            label = str(bg.get("label") or "").strip() if isinstance(bg, dict) else str(bg).strip()
            if label:
                expected_keys.add(scene_asset_key(ASSET_KIND_BACKGROUND, label))
        for char in characters:
            cname = str(char.get("name") or "").strip() if isinstance(char, dict) else ""
            if cname:
                expected_keys.add(scene_asset_key(ASSET_KIND_CHARACTER, cname))
        if isinstance(character_variants, dict):
            for char_name, var_list in character_variants.items():
                for var in var_list or ():
                    vname = str(var.get("variant") or "").strip() if isinstance(var, dict) else ""
                    if vname:
                        expected_keys.add(scene_asset_key(ASSET_KIND_CHARACTER, f"{char_name} {vname}"))

        missing_planned_assets = bool(
            approved_plan
            and any(
                str(entry.get("key") or "") not in existing_asset_keys
                for entry in approved_plan
            )
        )
        missing_expected_assets = bool(expected_keys and any(k not in existing_asset_keys for k in expected_keys))
        if not art_assets or missing_planned_assets or missing_expected_assets:
            # Nếu PO đã duyệt trước kế hoạch prompt ảnh (`art_prompt_plan.json`
            # có `"approved": true`) thì gửi ĐÚNG các prompt đã duyệt đó.
            art_assets = pipeline.make_art_set(
                bridge,
                prompts,
                title=context["title"],
                brand_bible=context["brand_bible"],
                characters=characters,
                assets_dir=context["assets_root"],
                repository=self.repository,
                episode_id=context["episode_id"],
                project_id=str(episode.get("project_id") or ""),
                backgrounds=backgrounds,
                character_states=character_variants,
                scene_context=scenes,
                context=context["context_pack"],
                prompt_plan=approved_plan,
            )
            self._link_character_art(episode, art_assets)
            self.repository.add_activity(
                context["episode_id"],
                "assets",
                f"Mode C: {len(backgrounds)} nền (gom cụm từ {len(scenes)} scene) "
                f"+ {len(art_assets) - len(backgrounds)} ảnh nhân vật.",
            )

        existing_specs = {
            int(row["scene_number"]): row for row in self.repository.list_specs(context["episode_id"])
        }
        # Khoá asset: **1 nguồn duy nhất** (D-152) — `asset_key_map` dùng cùng
        # công thức `scene_asset_key` với tên file trên đĩa.
        asset_paths = asset_key_map(art_assets)
        acting_by_scene = {
            int(row.get("scene_number") or 0): row
            for row in (acting_plan.get("scenes") or [])
            if isinstance(row, dict)
        }

        # Bước ⑥ dựng trực tiếp bằng code (D-153 + PO 2026-12-18): tuân thủ đầy đủ
        # chỉ đạo diễn xuất bước ④ và truyền `prev_background_key` để tránh giật zoom
        # khi hai cảnh liên tiếp dùng chung 1 ảnh nền.
        missing_specs = [
            scene for scene in scenes if int(scene["number"]) not in existing_specs
        ]
        prev_bg_key = ""
        for scene in scenes:
            scene_number = int(scene["number"])
            if scene_number in existing_specs:
                existing_inner = existing_specs[scene_number].get("spec") or {}
                if isinstance(existing_inner, dict):
                    prev_bg_key = str((existing_inner.get("assets") or {}).get("background") or prev_bg_key)
                continue
            duration = float(scene.get("target_duration_seconds") or 5.0)
            spec = pipeline.build_scene_spec_direct(
                scene,
                backgrounds=backgrounds,
                asset_paths=asset_paths,
                characters=characters,
                acting_row=acting_by_scene.get(scene_number),
                character_variants=character_variants,
                duration_seconds=duration,
                prev_background_key=prev_bg_key,
            )
            prev_bg_key = str((spec.get("assets") or {}).get("background") or prev_bg_key)
            self.repository.upsert_spec(
                context["episode_id"],
                scene_number,
                spec,
                template=str(spec.get("template") or pipeline.DEFAULT_SCENE_TEMPLATE),
            )

        self.repository.transition_episode(
            context["episode_id"],
            EpisodeStatus.ASSETS_READY,
            note=f"Mode C prepared {len(art_assets)} art asset(s) and {len(missing_specs)} scene spec(s)",
        )
        return {
            "asset_count": len(art_assets),
            "spec_count": len(missing_specs),
            "production_mode": "gemini",
        }

    @staticmethod
    def _episode_cast_for(
        episode: dict[str, Any],
        context: dict[str, Any],
        project_characters: list[dict[str, Any]],
        scenes: list[dict[str, Any]],
    ) -> list[dict[str, Any]]:
        """Tải `episode_cast.json` (dàn nhân vật chính + khách của tập) nếu có."""
        cast_path = Path(context["output_dir"]) / "episode_cast.json"
        if cast_path.is_file():
            try:
                data = json.loads(cast_path.read_text(encoding="utf-8"))
                chars = data.get("characters") if isinstance(data, dict) else data
                if isinstance(chars, list) and chars:
                    return [dict(c) for c in chars if isinstance(c, dict)]
            except (OSError, ValueError):
                pass
        return project_characters

    @staticmethod
    def _load_approved_art_prompt_plan(output_dir: Path) -> list[dict[str, Any]] | None:
        """Đọc `art_prompt_plan.json` nếu PO đã đánh dấu `approved: true`."""
        plan_path = output_dir / "art_prompt_plan.json"
        if not plan_path.is_file():
            return None
        try:
            data = json.loads(plan_path.read_text(encoding="utf-8"))
        except (OSError, ValueError):
            return None
        if not isinstance(data, dict) or not data.get("approved"):
            return None
        items = data.get("items")
        if not isinstance(items, list) or not items:
            return None
        return [dict(item) for item in items if isinstance(item, dict)]

    def _link_character_art(self, episode: dict[str, Any], assets: list[dict[str, Any]]) -> None:
        """Gắn ảnh nhân vật của bộ ảnh vào `characters.image_asset_id` (D-137).

        Khớp theo **slug không dấu** (D-152): `label` trong DB giữ dấu, còn khoá
        asset dùng `ascii_slug` ⇒ khớp theo chuỗi thô sẽ không trúng.
        """
        from .mode_c import ascii_slug

        by_slug = {ascii_slug(str(asset.get("label") or "")): asset for asset in assets}
        for character in self.repository.list_characters(episode["project_id"]):
            asset = by_slug.get(ascii_slug(str(character.get("name") or "")))
            if asset and asset.get("id"):
                self.repository.update_character(str(character["id"]), image_asset_id=str(asset["id"]))

    def _run_mode_c_video(self, episode: dict[str, Any], job: dict[str, Any]) -> dict[str, Any]:
        """⑦ — render clip bằng HyperFrames (không gọi LLM)."""
        from . import mode_c_pipeline as pipeline
        from .mode_c import asset_key_map

        context = self._mode_c_context(episode)
        scenes = episode.get("storyboard") or []
        specs: dict[int, dict[str, Any]] = {}
        for row in self.repository.list_specs(context["episode_id"]):
            spec_payload = dict(row.get("spec") or {})
            if not spec_payload.get("template") and row.get("template"):
                spec_payload["template"] = str(row["template"])
            specs[int(row["scene_number"])] = spec_payload
        asset_paths = asset_key_map(self.repository.list_assets(context["episode_id"]))
        clips = pipeline.render_clips(
            scenes=scenes,
            specs=specs,
            starting_frames=self.repository.starting_frame_paths(context["episode_id"]),
            output_dir=context["output_dir"],
            assets_root=context["assets_root"],
            asset_paths=asset_paths,
            renderer=self.mode_b_renderer,
        )
        clip_paths = {int(c["scene_number"]): str(c["path"]) for c in clips if c.get("path")}
        updated_scenes = [
            {**scene, "video_path": clip_paths[int(scene["number"])]}
            if int(scene["number"]) in clip_paths
            else dict(scene)
            for scene in scenes
        ]
        self.repository.update_episode(
            context["episode_id"], storyboard=updated_scenes, blocked_reason=""
        )
        manifest_path = context["output_dir"] / "video_manifest.json"
        manifest_path.parent.mkdir(parents=True, exist_ok=True)
        manifest_path.write_text(
            json.dumps(
                {
                    "episode_id": context["episode_id"],
                    "provider": "hyperframes",
                    "production_mode": "gemini",
                    "clips": clips,
                },
                indent=2,
                ensure_ascii=False,
            ),
            encoding="utf-8",
        )
        self.repository.transition_episode(
            context["episode_id"],
            EpisodeStatus.VIDEO_READY,
            note="Mode C video clips rendered via HyperFrames",
        )
        return {
            "video_manifest": str(manifest_path),
            "clip_count": len(clips),
            "provider": "hyperframes",
            "production_mode": "gemini",
        }

    def _run_mode_c_assemble(self, job: dict[str, Any]) -> dict[str, Any]:
        """⑧ — EDL do LLM chọn, code giữ luật, rồi ghép master."""
        from . import mode_c_pipeline as pipeline

        episode = self._episode(job)
        context = self._mode_c_context(episode)
        scenes = episode.get("storyboard") or []
        clip_paths = {
            int(scene["number"]): str(scene.get("video_path") or "")
            for scene in scenes
            if str(scene.get("video_path") or "").strip()
        }
        if not clip_paths:
            raise ValueError("Mode C assemble has no rendered clips to join")

        source_durations = {
            number: clip_duration_seconds(Path(path)) for number, path in clip_paths.items()
        }
        target_durations = {
            int(scene["number"]): float(scene.get("target_duration_seconds") or 5.0)
            for scene in scenes
        }
        plan = pipeline.build_edl(
            context["bridge"],
            context["prompts"],
            scenes=scenes,
            source_durations=source_durations,
            target_durations=target_durations,
        )
        (context["output_dir"] / "edit_decision_list.json").write_text(
            json.dumps({"edl": plan}, indent=2, ensure_ascii=False), encoding="utf-8"
        )
        final_video = pipeline.assemble_final(
            plan=plan, clips=clip_paths, output_dir=context["output_dir"]
        )
        # Auto-run lossless 1:1 Story Audio + SFX (+30% loudnorm) + BGM (-18 LUFS) mix when Story audio is present
        story_audio = context["output_dir"] / "full_voiceover_story.mp3"
        story_align = context["output_dir"] / "story_alignment.json"
        if story_audio.is_file() and story_align.is_file():
            repo_root = Path(__file__).resolve().parents[1]
            sync_script = repo_root / "scripts" / "build-master-voiceover-sync.py"
            if sync_script.is_file():
                proc = subprocess.run(
                    [sys.executable, str(sync_script), "--episode-id", context["episode_id"], "--story-mode"],
                    cwd=str(repo_root),
                    capture_output=True,
                    text=True,
                    check=False,
                )
                story_master = context["output_dir"] / "final_master_with_voiceover_story.mp4"
                if proc.returncode == 0 and story_master.is_file() and story_master.stat().st_size > 0:
                    final_video = story_master

        self.repository.update_episode(
            context["episode_id"], output_path=str(final_video), blocked_reason=""
        )
        self.repository.transition_episode(
            context["episode_id"],
            EpisodeStatus.AWAITING_FINAL_REVIEW,
            note="Mode C master assembled and ready for final review",
        )
        return {
            "final_video": str(final_video),
            "edit_script": str(context["output_dir"] / "edit_decision_list.json"),
            "clip_count": len(plan),
            "production_mode": "gemini",
        }

    def _run_video(self, job: dict[str, Any]) -> dict[str, Any]:
        episode = self._episode(job)
        if episode["status"] != EpisodeStatus.AUDIO_READY.value:
            raise ValueError("Video rendering requires ready audio")

        # D-32: production_mode is fixed for the episode's lifetime — Mode B never touches Flow.
        if str(episode.get("production_mode") or "flow").strip().lower() == "code":
            return self._run_mode_b_video(episode, job)
        if self._is_mode_c(episode):
            return self._mode_c_guard(self._run_mode_c_video, episode, job)
        # D-17/D-24: the automatic path has no approval gate. What the video stage needs is a
        # real starting frame per scene — an invariant (§2.1) — not a human approval (policy).
        # Missing frames are generated here; a scene that cannot get one blocks the episode.
        frames = self.ensure_starting_frames(episode)
        if frames["unavailable"]:
            raise StartingFrameUnavailable(episode["id"], frames["unavailable"])

        scenes = episode["storyboard"]
        # D-105: giới hạn đồng thời đọc từ `config/resources.yaml`
        # (`flow.render.concurrency = 1` — 1 Google account, AGENTS §4.5/§6).
        # `NIGHTMARE_VIDEO_CONCURRENCY` chỉ còn là override khi debug.
        concurrency = video_concurrency()

        def _image_source(scene: dict[str, Any]) -> Path:
            """starting_frames.path first, then the uploaded scene image; never a placeholder."""
            number = int(scene["number"])
            frame_path = _existing_file(frames["paths"].get(number))
            if frame_path is not None:
                return frame_path
            asset_image = _existing_file(scene.get("asset_path"))
            if asset_image is not None:
                return asset_image
            raise StartingFrameUnavailable(episode["id"], {number: "no image source for this scene"})

        image_sources: dict[int, Path] = {}
        broken: dict[int, str] = {}
        for scene in scenes:
            try:
                image_sources[int(scene["number"])] = _image_source(scene)
            except StartingFrameUnavailable as exc:
                broken.update(exc.problems)
        if broken:
            raise StartingFrameUnavailable(episode["id"], broken)

        def _calc_duration_s(target_dur: float | None) -> int:
            if target_dur is None or target_dur <= 0:
                return 8
            if target_dur <= 4.2:
                return 4
            if target_dur <= 6.2:
                return 6
            if target_dur <= 8.2:
                return 8
            return 10

        def _process_single_scene(scene: dict[str, Any]) -> dict[str, Any]:
            number = int(scene["number"])
            image_path = image_sources[number]
            scene["starting_frame_path"] = str(image_path)
            motion_prompt = str(scene.get("motion_prompt") or "")
            if not motion_prompt or scene.get("motion_prompt_plan_version", 0) < 3:
                try:
                    single_msgs = veo_video_prompt_messages(scene)
                    raw_single = self.llm_provider.generate(single_msgs)
                    clean_p = raw_single.strip().removeprefix("```text").removeprefix("```").removesuffix("```").strip()
                    if "\n\n" in clean_p and ("→" in clean_p or "skipped:" in clean_p):
                        clean_p = clean_p.split("\n\n")[0].strip()
                    motion_prompt = clean_p
                    scene["motion_prompt"] = motion_prompt
                    scene["motion_prompt_plan_version"] = 3
                except Exception:
                    motion_prompt = build_motion_prompt(scene)
            video_path = self._artifact_path(episode["id"], "clips", scene["number"], ".mp4")
            if video_path.is_file() and video_path.stat().st_size > 0:
                generated = video_path
            else:
                target_dur = float(scene.get("target_duration_seconds") or 0)
                dur_s = clamp_video_duration(_calc_duration_s(target_dur))
                print(f"   [Video Gen] Rendering Scene {scene['number']}/{len(scenes)} ({dur_s}s)...", flush=True)
                last_exc: Exception | None = None
                for attempt in range(1, 4):
                    try:
                        try:
                            generated = self.media_provider.generate_video(
                                image_path, motion_prompt, video_path, duration_s=dur_s
                            )
                        except TypeError:
                            generated = self.media_provider.generate_video(image_path, motion_prompt, video_path)
                        break
                    except Exception as exc:
                        last_exc = exc
                        if video_path.is_file():
                            try:
                                video_path.unlink()
                            except Exception:
                                pass
                        time.sleep(5)
                else:
                    if last_exc:
                        raise last_exc
            scene["motion_prompt"] = motion_prompt
            scene["video_path"] = str(generated)
            return {"scene_number": scene["number"], "path": str(generated), "motion_prompt": motion_prompt}

        from concurrent.futures import ThreadPoolExecutor

        clips: list[dict[str, str | int]] = []
        if concurrency > 1 and len(scenes) > 1:
            with ThreadPoolExecutor(max_workers=concurrency) as pool:
                clips = list(pool.map(_process_single_scene, scenes))
        else:
            for scene in scenes:
                clips.append(_process_single_scene(scene))
                self.repository.update_episode(episode["id"], storyboard=scenes)

        self.repository.update_episode(episode["id"], storyboard=scenes)
        manifest_path = self.repository.database_path.parent / "outputs" / episode["id"] / "video_manifest.json"
        manifest_path.parent.mkdir(parents=True, exist_ok=True)
        manifest_path.write_text(
            json.dumps(
                {
                    "episode_id": episode["id"],
                    "provider": getattr(self.media_provider, "name", "custom"),
                    "clips": clips,
                },
                indent=2,
            ),
            encoding="utf-8",
        )
        self.repository.transition_episode(episode["id"], EpisodeStatus.VIDEO_READY, note="Video composition rendered")
        self.repository.transition_episode(
            episode["id"], EpisodeStatus.AWAITING_FINAL_REVIEW, note="Video is ready for final review"
        )
        return {
            "video_manifest": str(manifest_path),
            "clip_count": len(scenes),
            "provider": getattr(self.media_provider, "name", "custom"),
            "starting_frames": {
                "generated": len(frames["generated"]),
                "adopted": len(frames["adopted"]),
                "reused": len(frames["auto_advanced"]),
            },
        }

    def _artifact_path(self, episode_id: str, asset_kind: str, number: int, suffix: str) -> Path:
        return (
            self.repository.database_path.parent / "outputs" / episode_id / asset_kind / f"scene-{number:03d}{suffix}"
        )

    def _run_publish(self, job: dict[str, Any]) -> dict[str, Any]:
        episode = self._episode(job)
        if episode["status"] != EpisodeStatus.FINAL_APPROVED.value:
            raise ValueError("Publishing requires final approval")

        # Publishing gate: all scene videos must exist before publishing.
        scenes = episode["storyboard"]
        missing_clips = []
        for scene in scenes:
            video_path = self._artifact_path(episode["id"], "clips", int(scene["number"]), ".mp4")
            if not video_path.is_file() or video_path.stat().st_size == 0:
                missing_clips.append(int(scene["number"]))
        if missing_clips:
            missing = ", ".join(str(s) for s in missing_clips)
            raise ValueError(
                f"Publishing blocked: {len(missing_clips)} scene(s) have no completed video clip "
                f"(scenes: {missing}). Render all video clips before publishing."
            )

        if os.environ.get("NIGHTMARE_YOUTUBE_AUTO_PUBLISH", "").strip().lower() in {"1", "true", "yes"}:
            from .youtube_publisher import prepare_episode_youtube_package, publish_episode_to_youtube

            out_dir = self.repository.database_path.parent / "outputs" / episode["id"]
            if not (out_dir / "youtube_package.json").is_file() or not (out_dir / "thumbnail_a.jpg").is_file():
                prepare_episode_youtube_package(
                    episode,
                    out_dir,
                    repository=self.repository,
                    evidence_path=self.repository.database_path.parent / "youtube_seo_evidence.json",
                )
            receipt = publish_episode_to_youtube(
                episode_id=episode["id"],
                output_dir=out_dir,
                repository=self.repository,
                privacy="private",
                schedule_vn_hour=17,
            )
            self.repository.transition_episode(
                episode["id"],
                EpisodeStatus.PUBLISHED,
                note=f"Scheduled on YouTube ({receipt.get('youtube_video_id')}) for {receipt.get('publish_at')}",
            )
            return {"publication": "scheduled", "provider": "youtube", **receipt}

        self.repository.transition_episode(
            episode["id"], EpisodeStatus.PUBLISHED, note="Marked published; connect a YouTube provider to upload"
        )
        return {"publication": "recorded", "provider": "manual"}


def _markdown_rows(markdown: str, expected_columns: int) -> list[list[str]]:
    rows: list[list[str]] = []
    for line in markdown.splitlines():
        cells = [cell.strip() for cell in line.strip().strip("|").split("|")]
        if "|" in line and len(cells) == expected_columns and not set("".join(cells)) <= {"-", ":", " "}:
            if not cells[0].lower().startswith(("stt", "stable diffusion")):
                rows.append(cells)
    return rows


def _segment_script_sentences(script: str, target_words: int = 16) -> list[str]:
    """Segment script into natural visual shots without truncation or dropped text."""
    words = re.findall(r"\S+", script)
    if not words:
        return []
    raw_sentences = [s.strip() for s in re.split(r"(?<=[.!?])\s+", script) if s.strip()]
    chunks: list[str] = []
    current: list[str] = []
    current_words = 0

    for sentence in raw_sentences:
        s_words = sentence.split()
        if len(s_words) > 28:
            if current:
                chunks.append(" ".join(current))
                current = []
                current_words = 0
            for i in range(0, len(s_words), target_words):
                chunks.append(" ".join(s_words[i : i + target_words]))
            continue

        w_count = len(s_words)
        if current_words > 0 and (current_words + w_count) > target_words * 1.5:
            chunks.append(" ".join(current))
            current = [sentence]
            current_words = w_count
        else:
            current.append(sentence)
            current_words += w_count
            if current_words >= target_words:
                chunks.append(" ".join(current))
                current = []
                current_words = 0

    if current:
        if chunks and current_words < 6:
            chunks[-1] += " " + " ".join(current)
        else:
            chunks.append(" ".join(current))

    return chunks


# Camera framing wording per SystemOne shot type. Framing decides whether the
# protagonist is in frame, so it must be settled before the image prompt is built.
_SHOT_BY_TYPE = {
    "close_up_detail": "Close-up detail shot",
    "wide_establishing": "Wide establishing shot",
    "character_portrait": "Character portrait shot",
}


def _fallback_storyboard_scenes(script: str, client: SystemOneClient | None = None) -> list[dict[str, Any]]:
    """Create complete-sentence storyboard scenes matching 4-8 SystemOne visual pacing."""
    chunks = _segment_script_sentences(script)
    if not chunks:
        return []

    scenes: list[dict[str, Any]] = []
    for index, chunk_text in enumerate(chunks):
        scenes.append(
            {
                "number": index + 1,
                "narration": chunk_text,
                "story_beat": chunk_text,
                "asset_status": "pending",
            }
        )

    # Pace first: the director's shot_type is what tells the prompt builder whether
    # the protagonist is on screen. Building the prompt earlier forced him into every frame.
    scenes = apply_director_pacing(scenes, script, client=client)
    for scene in scenes:
        shot = _SHOT_BY_TYPE.get(str(scene.get("shot_type") or ""), "Cinematic horror medium shot")
        scene["shot"] = shot
        scene["prompt"] = build_victor_kane_image_prompt(scene)
        scene["motion_prompt"] = build_motion_prompt(scene)
    return scenes


def _describe_scenes(scene_texts: list[str], llm_provider: LLMProvider) -> dict[int, str]:
    """Ask the LLM for one visual description per pre-split scene.

    The scene split is decided before the LLM is called, so the model only dresses
    scenes that already exist. It returns a table keyed by scene number.
    """
    instruction = (
        "You are a professional storyboard director. For each numbered scene below, write one Scene Visual "
        "Description of 120-180 characters describing exactly what the camera sees: the subject's visible age, "
        "build, clothing, expression, and physical action, plus the environment around them. "
        "BEAT RULE: Embed [BEAT:horror|dread|shock|revelation|memory|violence|tension|eerie|action] in each description. "
        "Describe each scene's mood in English without proper names. "
        "Return one row per scene and nothing else: | Scene | Scene Visual Description |\n|---|---|\n\n"
        f"{NANOBANANA_IMAGE_RULES}"
    )
    descriptions: dict[int, str] = {}
    for start in range(0, len(scene_texts), STORYBOARD_LLM_BATCH_SCENES):
        batch = scene_texts[start : start + STORYBOARD_LLM_BATCH_SCENES]
        body = "\n".join(f"{start + offset + 1}. {text}" for offset, text in enumerate(batch))
        rows = _markdown_rows(
            llm_provider.generate(
                [
                    {"role": "system", "content": instruction},
                    {"role": "user", "content": body},
                ]
            ),
            2,
        )
        for row in rows:
            digits = re.sub(r"[^0-9]", "", row[0])
            if not digits or not row[1]:
                continue
            index = int(digits) - 1
            if 0 <= index < len(batch):
                descriptions[start + index + 1] = row[1]
    return descriptions


def build_storyboard_scenes(
    script: str,
    llm_provider: LLMProvider | None = None,
    client: SystemOneClient | None = None,
) -> list[dict[str, Any]]:
    """Use the configured legacy scene-table stage when an LLM is available."""
    if not script.strip() or not llm_provider or isinstance(llm_provider, DeterministicLLMProvider):
        return _fallback_storyboard_scenes(script, client=client)

    # The scene count is ours. Every scene becomes one clip, so letting the model choose
    # the split is what produced one-minute episodes from a full-length script.
    scene_texts = _segment_script_sentences(script, STORYBOARD_WORDS_PER_SCENE)
    if not scene_texts:
        return _fallback_storyboard_scenes(script, client=client)

    try:
        descriptions = _describe_scenes(scene_texts, llm_provider)
    except (ValueError, IndexError, RuntimeError):
        # A provider outage (RuntimeError from RouterLLMProvider.generate) must not hard-fail
        # the storyboard job: fall back to the deterministic plan so the pipeline keeps moving.
        return _fallback_storyboard_scenes(script, client=client)

    scenes = [
        {
            "number": index,
            "narration": text,
            "story_beat": text,
            "visual_description": descriptions.get(index, ""),
            "asset_status": "pending",
        }
        for index, text in enumerate(scene_texts, start=1)
    ]

    # Pace first, then author full image prompts via LLM (zero code-gluing when
    # a real LLM is available; deterministic fallback only when offline/missing).
    from .nanobanana_prompt_rules import author_scene_image_prompts

    scenes = apply_director_pacing(scenes, script, client=client)
    for scene in scenes:
        scene["shot"] = _SHOT_BY_TYPE.get(str(scene.get("shot_type") or ""), "Cinematic horror medium shot")
    try:
        authored_prompts = author_scene_image_prompts(scenes, llm_provider)
    except (ValueError, IndexError, RuntimeError):
        authored_prompts = {}
    for scene in scenes:
        scene_num = int(scene.get("number") or 0)
        scene["prompt"] = authored_prompts.get(scene_num) or build_victor_kane_image_prompt(scene)
        scene["motion_prompt"] = build_motion_prompt(scene)
    return scenes
