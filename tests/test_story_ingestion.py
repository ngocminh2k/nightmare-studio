from app.repository import StudioRepository
from app.story_ingestion import IngestCandidate, StaticCandidateAdapter, StoryIngestionCoordinator


def test_ingest_is_idempotent_and_does_not_create_episode(tmp_path):
    repo = StudioRepository(tmp_path / "studio.db")
    project = repo.create_project("Horror", "")
    candidates = [IngestCandidate("Story", "https://www.reddit.com/r/nosleep/comments/abc/story?utm_source=x", "body " * 100)]
    coordinator = StoryIngestionCoordinator(repo)
    first = coordinator.ingest_candidates(project["id"], candidates)
    second = coordinator.ingest_candidates(project["id"], candidates)
    assert first["stats"]["ingested"] == 1
    assert second["stats"]["duplicates"] == 1
    assert repo.list_stories(project["id"])
    assert not repo.list_episodes(project["id"])


def test_static_adapter_contract(tmp_path):
    adapter = StaticCandidateAdapter([IngestCandidate("A", "https://reddit.com/r/nosleep/comments/a", "text")])
    assert list(adapter.discover_candidates({}))[0].title == "A"
