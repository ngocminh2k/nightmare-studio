"""Production-time story selection, tách khỏi media job scheduler."""
from __future__ import annotations

from typing import Any

from .repository import StudioRepository
from .story_library import StoryError


class StoryProductionScheduler:
    """Chọn story ngay trước khi tạo episode cho mọi production mode."""

    def __init__(self, repository: StudioRepository):
        self.repository = repository

    def create_scheduled_episode(
        self,
        project_id: str,
        *,
        production_mode: str,
        actor: str = "scheduler",
        rationale: str = "highest ranked eligible story",
    ) -> dict[str, Any]:
        selection = self.repository.select_next_story(
            project_id,
            production_mode=production_mode,
            trigger="scheduled",
            actor=actor,
            rationale=rationale,
        )
        story_id = selection["story"]["id"]
        try:
            episode = self.repository.create_episode_from_story(
                project_id, story_id, production_mode=production_mode,
                trigger="scheduled", actor=actor, rationale=rationale,
            )
        except Exception:
            self.repository.release_story_reservation(story_id, reason="scheduled_episode_creation_failed")
            raise
        return {"episode": episode, "selection": selection["selection"]}
