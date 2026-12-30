import pytest

from app.repository import StudioRepository
from app.story_scheduler import StoryProductionScheduler


@pytest.mark.parametrize("mode", ["flow", "code", "gemini"])
def test_scheduled_story_selection_creates_episode_with_audit(tmp_path, mode):
    repo = StudioRepository(tmp_path / "studio.db")
    project = repo.create_project("Horror", "")
    story, _ = repo.upsert_story_candidate(
        project["id"], url=f"https://reddit.com/r/nosleep/comments/{mode}",
        title="Story", text="body " * 100, status="eligible",
    )
    result = StoryProductionScheduler(repo).create_scheduled_episode(project["id"], production_mode=mode)
    assert result["episode"]["production_mode"] == mode
    assert result["selection"]["trigger"] == "scheduled"
    assert repo.get_story(story["id"])["status"] == "in_production"
