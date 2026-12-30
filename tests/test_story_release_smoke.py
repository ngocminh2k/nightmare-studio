import pytest

from app.repository import StudioRepository
from app.story_ingestion import IngestCandidate, StoryIngestionCoordinator
from app.story_scheduler import StoryProductionScheduler


@pytest.mark.parametrize("mode", ["flow", "code", "gemini"])
def test_story_release_smoke_crawl_classify_rank_select_create(tmp_path, mode):
    repo = StudioRepository(tmp_path / f"{mode}.db")
    project = repo.create_project("Release smoke", "")
    run = StoryIngestionCoordinator(repo).ingest_candidates(
        project["id"], [IngestCandidate("Smoke story", f"https://reddit.com/r/nosleep/comments/{mode}-smoke", "body " * 500)]
    )
    assert run["episode_created"] is False
    story = repo.list_stories(project["id"])[0]
    repo.save_classification(story["id"], genre="horror", topics=["smoke"], tags=["fixture"], confidence=0.95)
    repo.transition_story(story["id"], "eligible")
    snapshots = repo.rank_stories(project["id"])
    assert snapshots and snapshots[0]["story_id"] == story["id"]
    result = StoryProductionScheduler(repo).create_scheduled_episode(project["id"], production_mode=mode)
    assert result["episode"]["source_type"] == "library"
    assert result["episode"]["production_mode"] == mode
    assert result["selection"]["trigger"] == "scheduled"
