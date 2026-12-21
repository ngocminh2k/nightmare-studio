"""Human-gated episode production orchestration and portable package export."""

from __future__ import annotations

import html
import json
from pathlib import Path

from export_csv import write_image_prompt_csv

from .discovery import SourceStory
from .domain import EpisodeStatus
from .jobs import JobRunner
from .platform.scheduler import Scheduler, ready_stages, stage_resource
from .repository import StudioRepository


class EpisodeProductionService:
    """Runs a discovered source through production while retaining explicit review records."""

    def __init__(
        self,
        repository: StudioRepository,
        runner: JobRunner,
        scheduler: Scheduler | None = None,
    ) -> None:
        self.repository = repository
        self.runner = runner
        # D-105: khi có scheduler, job được xếp vào hàng đợi kèm tài nguyên; một
        # stage đang chờ tài nguyên KHÔNG chặn các stage khác của cùng tập (và
        # không chặn tập khác — semaphore theo tài nguyên, không theo tập).
        self.scheduler = scheduler

    def start(
        self,
        project_id: str,
        source: SourceStory,
        *,
        production_mode: str = "flow",
    ) -> dict[str, object]:
        """Tạo tập và chuyển sang `selected` — **không** chạy stage nào.

        Tách khỏi `produce()` để HTTP có thể trả `episode_id` ngay cho UI rồi mới
        chạy pipeline ở nền (nút "Tạo video Mode C"): người vận hành thấy tập
        trong hàng đợi ngay, còn pipeline chạy tiếp dưới nền.
        """
        if not self.repository.get_project(project_id):
            raise ValueError("Project does not exist")
        if source.url in self.repository.source_urls():
            raise ValueError("Source URL was already produced")
        episode = self.repository.create_episode(
            project_id,
            source.title,
            source.url,
            source.text,
            production_mode=production_mode,
        )
        return self.repository.transition_episode(
            episode["id"], EpisodeStatus.SELECTED, "Selected from source discovery"
        )

    def produce(
        self,
        project_id: str,
        source: SourceStory,
        approve_all: bool = False,
        *,
        production_mode: str = "flow",
    ) -> dict[str, object]:
        episode = self.start(project_id, source, production_mode=production_mode)
        return self.resume(episode["id"], approve_all=approve_all)

    def auto_prepare(self, project_id: str, source: SourceStory) -> dict[str, object]:
        """Create an episode through source, rewrite, and storyboard without synthetic media."""

        episode = self.produce(project_id, source)
        if episode["status"] == EpisodeStatus.AWAITING_SCRIPT_REVIEW.value:
            self.repository.add_review(episode["id"], "script", "approved", "Automatic production workflow")
        episode = self._episode(episode["id"])
        if episode["status"] == EpisodeStatus.SCRIPT_APPROVED.value:
            self._run_job(episode["id"], "storyboard")
        return self._episode(episode["id"])

    def resume(self, episode_id: str, approve_all: bool = False) -> dict[str, object]:
        """Continue the first unfinished stage without replacing existing approved work.

        D-105: một stage chỉ chạy khi nó **đủ điều kiện** (episode đang ở status
        mà stage đó sinh ra). Một stage đang chờ tài nguyên **không** chặn các
        stage khác của cùng tập — và chắc chắn không chặn tập khác, vì tài nguyên
        là thứ quyết định ai chạy được (semaphore theo tài nguyên, không theo tập).
        """

        episode = self._episode(episode_id)
        if episode["status"] == EpisodeStatus.SELECTED.value:
            if not self._run_job(episode_id, "rewrite"):
                episode = self._episode(episode_id)
                if episode.get("blocked_reason"):
                    return episode  # bị chặn (D-135) ⇒ chờ provider, resume sau
        if not approve_all:
            return self._episode(episode_id)
        episode = self._episode(episode_id)
        if episode["status"] == EpisodeStatus.AWAITING_SCRIPT_REVIEW.value:
            self.repository.add_review(episode_id, "script", "approved", "CLI demo approval")
        episode = self._episode(episode_id)
        if episode["status"] == EpisodeStatus.SCRIPT_APPROVED.value:
            if not self._run_job(episode_id, "storyboard"):
                episode = self._episode(episode_id)
                if episode.get("blocked_reason"):
                    return episode
        episode = self._episode(episode_id)
        if episode["status"] == EpisodeStatus.AWAITING_ASSET_REVIEW.value:
            self.repository.add_review(episode_id, "assets", "approved", "CLI demo approval")
        episode = self._episode(episode_id)
        if episode["status"] == EpisodeStatus.ASSETS_APPROVED.value:
            if not self._run_job(episode_id, "assets"):
                episode = self._episode(episode_id)
                if episode.get("blocked_reason"):
                    return episode
        episode = self._episode(episode_id)
        production_mode = str(episode.get("production_mode") or "flow").strip().lower()
        if episode["status"] == EpisodeStatus.ASSETS_READY.value:
            scenes = episode.get("storyboard") or []
            frames = self.repository.starting_frame_paths(episode_id)
            missing = [scene["number"] for scene in scenes if int(scene["number"]) not in frames]
            if production_mode == "code":
                specs = self.repository.list_specs(episode_id)
                self.repository.add_activity(
                    episode_id,
                    "workflow",
                    f"Mode B (code): {len(frames)}/{len(scenes)} agent asset(s), "
                    f"{len(specs)}/{len(scenes)} scene spec(s) ready (D-32: mode fixed to code).",
                )
            elif production_mode == "gemini":
                art_assets = self.repository.list_assets(episode_id)
                specs = self.repository.list_specs(episode_id)
                self.repository.add_activity(
                    episode_id,
                    "workflow",
                    f"Mode C (gemini): {len(art_assets)} art asset(s), "
                    f"{len(specs)}/{len(scenes)} scene spec(s) ready "
                    "(D-132: code + LLM, không dùng Google Flow credit).",
                )
            else:
                self.repository.add_activity(
                    episode_id,
                    "workflow",
                    f"Starting frames: {len(frames)}/{len(scenes)} scene(s) already have an image; "
                    f"{len(missing)} will be generated before video (no approval gate, D-17).",
                )
            # Audio does not depend on starting frames — the pipeline can continue.
            self._run_job(episode_id, "audio")
        episode = self._episode(episode_id)
        if episode["status"] == EpisodeStatus.AUDIO_READY.value:
            # D-17/D-24/D-32: no approval gate; video stage honors episode.production_mode
            # without ever switching modes. A resumable block returns blocked_reason.
            blocked_reason = self._run_video_stage(episode_id)
            if blocked_reason:
                self.repository.update_episode(episode_id, blocked_reason=blocked_reason)
                episode = self._episode(episode_id)
                episode["blocked_reason"] = blocked_reason
                return episode
            self.repository.update_episode(episode_id, blocked_reason="")
        episode = self._episode(episode_id)
        if episode["status"] == EpisodeStatus.VIDEO_READY.value:
            # D-136: Mode C phải chạy `assemble` tường minh — Mode B nhảy thẳng
            # VIDEO_READY → AWAITING_FINAL_REVIEW nên bỏ qua bước ghép master.
            if str(episode.get("production_mode") or "flow").strip().lower() == "gemini":
                self._run_job(episode_id, "assemble")
            episode = self._episode(episode_id)
        if episode["status"] == EpisodeStatus.VIDEO_READY.value:
            self._run_quality_gate(episode_id)
        episode = self._episode(episode_id)
        if episode["status"] == EpisodeStatus.AWAITING_FINAL_REVIEW.value:
            self._export_package(episode_id)
        return self._episode(episode_id)

    def advance_ready_stages(self, episode_id: str) -> dict[str, object]:
        """Chạy mọi stage đang **đủ điều kiện** của một tập (D-105).

        Khác với `resume()` (đi tuần tự từ đầu), hàm này nhìn vào **trạng thái
        hiện tại** của episode và chạy những stage mà trạng thái đó mở ra. Một
        stage đang chờ tài nguyên được xếp hàng chờ và **không** chặn các stage
        khác — đó là điểm khác biệt giữa "chờ tài nguyên" và "kẹt".
        """
        episode = self._episode(episode_id)
        if self.scheduler is not None:
            self.scheduler.plan(episode)
        for kind in ready_stages(episode):
            if kind in {"rewrite", "storyboard", "assets"} and not self._auto_approve_ready(episode_id):
                continue
            self._run_job(episode_id, kind)
        return self._episode(episode_id)

    def _auto_approve_ready(self, episode_id: str) -> bool:
        """Có tự duyệt được các gate đang chờ không (chỉ khi `approve_all`)?"""
        episode = self._episode(episode_id)
        status = str(episode.get("status") or "")
        if status == EpisodeStatus.AWAITING_SCRIPT_REVIEW.value:
            self.repository.add_review(episode_id, "script", "approved", "Automatic workflow")
            return True
        if status == EpisodeStatus.AWAITING_ASSET_REVIEW.value:
            self.repository.add_review(episode_id, "assets", "approved", "Automatic workflow")
            return True
        return False

    def rebuild_package(self, episode_id: str) -> dict[str, object]:
        """Re-export the final-review package without replacing generated media."""

        episode = self._episode(episode_id)
        if episode["status"] != EpisodeStatus.AWAITING_FINAL_REVIEW.value:
            raise ValueError("Package rebuild requires an episode awaiting final review")
        scenes = episode["storyboard"]
        if not scenes:
            raise ValueError("Episode has no storyboard for a package rebuild")
        self.repository.add_activity(
            episode_id, "workflow", f"Re-exported {len(scenes)} scene package before final review"
        )
        self._export_package(episode_id)
        return self._episode(episode_id)

    def _run_quality_gate(self, episode_id: str) -> None:
        """Run heuristic quality gate after video render. Transitions to AWAITING_FINAL_REVIEW.

        If score < 8.0: records failing dimensions in activity log (blind — no patch history).
        Never blocks the pipeline; lets CLI/MCP decide whether to regenerate.
        """
        from .quality_gate import run_quality_gate

        db_path = self.repository.database_path
        result = run_quality_gate(episode_id, db_path)
        score = result["avg"]
        passed = result["pass"]

        dims = "; ".join(f"{d}={s:.1f}" for d, s in result["scores"].items())
        note = f"Quality gate {'PASS' if passed else 'FAIL'} {score:.1f}/10 — {dims}"
        self.repository.add_activity(episode_id, "quality_gate", note)
        self.repository.transition_episode(
            episode_id,
            EpisodeStatus.AWAITING_FINAL_REVIEW,
            note,
        )

    def _run_video_stage(self, episode_id: str) -> str:
        """Run the video stage; return the block reason, or "" when it advanced.

        A block is a resumable stop, not a crash: the episode keeps its status, the reason is
        recorded on the episode, and calling `resume()` again retries the same stage.
        """
        job = self.runner.enqueue(episode_id, "video")
        completed = self.runner.run(job["id"])
        if completed["status"] != "failed":
            return ""
        result = completed.get("result") or {}
        reason = str(result.get("blocked_reason") or "")
        if not reason:
            raise RuntimeError(f"video job failed: {completed['error']}")
        scenes = ", ".join(str(number) for number in result.get("unavailable_scenes", []))
        self.repository.add_activity(
            episode_id,
            "blocked",
            f"BLOCKED {reason}: scenes {scenes or 'unknown'} have no starting frame. "
            f"The episode stays resumable; no clip was rendered from a placeholder image.",
        )
        return reason

    def _resource_free(self, kind: str, *, production_mode: str = "flow") -> bool:
        """Tài nguyên của stage này có đang rảnh không?

        Không có scheduler (đường chạy tuần tự cũ) ⇒ luôn rảnh.
        """
        if self.scheduler is None:
            return True
        resource = stage_resource(kind, production_mode=production_mode)
        if not resource:
            return True
        return self.scheduler.resource_available(resource)

    def _defer(self, episode_id: str, kind: str, reason: str) -> None:
        """Xếp stage vào hàng đợi chờ tài nguyên — KHÔNG chặn các stage khác."""
        self.repository.add_activity(
            episode_id,
            "queued",
            f"{kind} chờ tài nguyên ({reason}); các stage khác của tập vẫn tiếp tục.",
        )

    def _run_job(self, episode_id: str, kind: str) -> bool:
        """Chạy một stage nếu tài nguyên rảnh; nếu không thì xếp hàng chờ.

        D-105: một stage chờ tài nguyên **không** được chạy vội (nó sẽ đâm vào
        1 Google account / 1 GPU 4GB), và cũng **không** được phép chặn cả
        pipeline của tập — nên nó được xếp vào hàng đợi và `resume()` đi tiếp.
        """
        episode = self._episode(episode_id)
        mode = str(episode.get("production_mode") or "flow")
        job = self.runner.enqueue(episode_id, kind)
        if not self._resource_free(kind, production_mode=mode):
            self._defer(episode_id, kind, stage_resource(kind, production_mode=mode))
            return False
        # Bắt đầu chạy lại ⇒ xoá `blocked_reason` cũ (nếu không thì `resume()`
        # sẽ dừng ngay ở lần gọi kế tiếp).
        if episode.get("blocked_reason"):
            self.repository.update_episode(episode_id, blocked_reason="")
        completed = self.runner.run(job["id"])
        if completed["status"] == "failed":
            # D-135: lỗi **hạ tầng** của provider (9Router / Gemini) ⇒ `blocked`
            # + `resume()` được, KHÔNG phải crash. `JobRunner.run` ghi
            # `blocked_reason` vào job result khi exception mang nó (Mode C guard).
            blocked_reason = str((completed.get("result") or {}).get("blocked_reason") or "")
            if blocked_reason:
                self.repository.update_episode(episode_id, blocked_reason=blocked_reason)
                self.repository.add_activity(
                    episode_id,
                    "workflow",
                    f"Mode C bị chặn ở stage {kind} ({blocked_reason}) — resume được khi provider sống lại.",
                )
                return False
            raise RuntimeError(f"{kind} job failed: {completed['error']}")
        return True

    def _export_package(self, episode_id: str) -> None:
        episode = self._episode(episode_id)
        output_dir = self.repository.database_path.parent / "outputs" / episode_id
        output_dir.mkdir(parents=True, exist_ok=True)
        # output_path is the operator's pointer to the rendered artifact. A package export
        # must never replace a finished video file with its containing directory.
        if not str(episode.get("output_path") or "").strip():
            self.repository.update_episode(episode_id, output_path=str(output_dir))
        episode = self._episode(episode_id)
        manifest = self.repository.episode_manifest(episode_id)
        (output_dir / "episode_manifest.json").write_text(
            json.dumps(manifest, ensure_ascii=False, indent=2), encoding="utf-8"
        )
        write_image_prompt_csv(output_dir / "image_prompts.csv", episode["storyboard"])
        self._write_storyboard_html(output_dir / "storyboard.html", episode)

    @staticmethod
    def _write_storyboard_html(path: Path, episode: dict[str, object]) -> None:
        rows = "".join(
            "<tr>"
            f"<td>{html.escape(str(scene.get('number', '')))}</td>"
            f"<td>{html.escape(str(scene.get('narration', '')))}</td>"
            f"<td>{html.escape(str(scene.get('shot', '')))}</td>"
            f"<td>{html.escape(str(scene.get('prompt', '')))}</td>"
            "</tr>"
            for scene in episode["storyboard"]
        )
        document = (
            "<!doctype html><html><head><meta charset='utf-8'><title>Storyboard</title>"
            "<style>body{font:16px system-ui;background:#121416;color:#f4eee3;padding:2rem}table{border-collapse:collapse;width:100%}"
            "th,td{border:1px solid #384045;padding:.75rem;text-align:left;vertical-align:top}th{color:#d8ab63}</style>"
            "</head><body>"
            f"<h1>{html.escape(str(episode['title']))}</h1>"
            "<table><thead><tr><th>#</th><th>Narration</th><th>Shot</th><th>Prompt</th></tr></thead>"
            f"<tbody>{rows}</tbody></table></body></html>"
        )
        path.write_text(document, encoding="utf-8")

    def _episode(self, episode_id: str) -> dict[str, object]:
        episode = self.repository.get_episode(episode_id)
        if not episode:
            raise ValueError("Episode was deleted")
        return episode
