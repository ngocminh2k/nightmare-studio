import sqlite3

import pytest

from app.repository import StudioRepository


def test_story_library_migration_preserves_legacy_episode(tmp_path, monkeypatch):
    path = tmp_path / "studio.db"
    with monkeypatch.context() as patch:
        if hasattr(StudioRepository, "migrate_story_library_tables"):
            patch.setattr(StudioRepository, "migrate_story_library_tables", lambda self, conn: None)
        legacy = StudioRepository(path)
        project = legacy.create_project("Legacy", "")
        with sqlite3.connect(path) as conn:
            conn.execute("INSERT INTO episodes(id, project_id, title, source_url, source_text, status, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
                         ("old", project["id"], "Old title", "https://example.com/story", "Old text", "discovered", "2020", "2020"))
        episode = legacy.get_episode("old")

    for _ in range(2):
        repo = StudioRepository(path)
        current = repo.get_episode(episode["id"])
        assert current["story_id"] is None
        assert current["source_type"] == "legacy"
        assert {key: current[key] for key in episode} == episode
        with sqlite3.connect(path) as conn:
            tables = {row[0] for row in conn.execute("SELECT name FROM sqlite_master WHERE type = 'table'")}
            assert {"stories", "story_crawl_runs", "story_crawl_candidates", "story_classifications",
                    "story_ranking_snapshots", "story_ranking_features", "story_selections"} <= tables


def test_released_story_can_be_selected_by_another_mode(tmp_path):
    repo = StudioRepository(tmp_path / "studio.db")
    project = repo.create_project("Horror", "")
    story, _ = repo.upsert_story_candidate(
        project["id"], url="https://reddit.com/r/nosleep/comments/abc/story",
        title="Example", text="Fixture text " * 30, status="eligible",
    )
    first = repo.select_next_story(project["id"], production_mode="flow")
    repo.release_story_reservation(story["id"])
    second = repo.select_next_story(project["id"], production_mode="gemini")
    assert first["selection"]["id"] != second["selection"]["id"]
    assert second["story"]["id"] == story["id"]
    assert repo.get_selection(first["selection"]["id"])["status"] == "released"
    with pytest.raises(ValueError):
        repo.select_next_story(project["id"], production_mode="flow", story_id=story["id"])


def test_rank_stories_records_snapshot(tmp_path):
    repo = StudioRepository(tmp_path / "studio.db")
    project = repo.create_project("Horror", "")
    story, _ = repo.upsert_story_candidate(
        project["id"], url="https://reddit.com/r/nosleep/comments/abc/story",
        title="Example", text="Fixture text " * 30, status="eligible",
    )
    snapshots = repo.rank_stories(project["id"])
    assert snapshots[0]["story_id"] == story["id"]
    assert "youtube_signal_missing" in snapshots[0]["missing"]
    assert repo.latest_ranking(project["id"])[0]["id"] == snapshots[0]["id"]


def test_release_linked_story_clears_episode_reference(tmp_path):
    repo = StudioRepository(tmp_path / "studio.db")
    project = repo.create_project("Horror", "")
    story, _ = repo.upsert_story_candidate(
        project["id"], url="https://reddit.com/r/nosleep/comments/abc/story",
        title="Example", text="Fixture text " * 30, status="eligible",
    )
    repo.select_next_story(project["id"], production_mode="flow")
    repo.link_selection_to_episode(story["id"], "failed-episode")
    repo.release_story_reservation(story["id"])
    second = repo.select_next_story(project["id"], production_mode="code", story_id=story["id"])
    assert second["story"]["used_episode_id"] == ""


def test_youtube_feature_requires_metric_evidence():
    from app.story_library import extract_features

    story = {"genre": "horror", "topics": [], "content_text": "story"}
    features, _, missing = extract_features(story, learnings=[
        {"id": "1", "category": "horror", "lesson": "horror is popular", "evidence": {}}
    ])
    assert "youtube_topic_match" not in features
    assert "youtube_signal_missing" in missing


@pytest.mark.parametrize("mode", ["flow", "code", "gemini"])
def test_create_episode_from_library_is_atomic_and_snapshots_source(tmp_path, mode):
    repo = StudioRepository(tmp_path / "studio.db")
    project = repo.create_project("Horror", "")
    story, _ = repo.upsert_story_candidate(
        project["id"], url="https://reddit.com/r/nosleep/comments/abc/story",
        title="Example", text="Fixture text " * 30, status="eligible",
    )
    episode = repo.create_episode_from_story(project["id"], story["id"], production_mode=mode)
    assert (episode["story_id"], episode["source_type"], episode["production_mode"]) == (story["id"], "library", mode)
    assert (episode["title"], episode["source_text"]) == (story["title"], story["content_text"])
    # Pipeline contract: episode from library must land in `selected` so
    # resume_until() picks it up for the rewrite stage (regression: it used to
    # stay `discovered` and the pipeline stalled forever).
    assert episode["status"] == "selected"
    assert repo.get_story(story["id"])["status"] == "in_production"
    with pytest.raises(ValueError):
        repo.create_episode_from_story(project["id"], story["id"], production_mode=mode)
    assert len(repo.list_episodes(project["id"])) == 1
    used = repo.mark_story_used(episode["id"])
    assert used["used_episode_id"] == episode["id"]
    assert used["updated_at"] == used["used_at"]


@pytest.mark.parametrize("mode", ["flow", "code", "gemini"])
def test_api_creates_episode_from_story(tmp_path, mode):
    from fastapi.testclient import TestClient
    from app.main import create_app

    path = tmp_path / "studio.db"
    repo = StudioRepository(path)
    project = repo.create_project("Horror", "")
    story, _ = repo.upsert_story_candidate(project["id"], url="https://reddit.com/r/nosleep/comments/abc/story", title="Example", text="Fixture text " * 30, status="eligible")
    client = TestClient(create_app(path))
    response = client.post("/api/episodes", json={"project_id": project["id"], "story_id": story["id"], "production_mode": mode})
    assert response.status_code == 201, response.text
    assert response.json()["story_id"] == story["id"]
    assert client.post("/api/episodes", json={"project_id": project["id"], "story_id": story["id"], "production_mode": mode}).status_code == 409
    manual = client.post("/api/episodes", json={"project_id": project["id"], "title": "Manual", "source_text": "Text", "production_mode": mode})
    assert manual.status_code == 201
    assert manual.json()["source_type"] == "manual"
    other = repo.create_project("Other", "")
    foreign = client.post("/api/episodes", json={"project_id": other["id"], "story_id": story["id"], "production_mode": mode})
    assert foreign.status_code == 404
    assert not repo.list_episodes(other["id"])


def test_story_library_api_lists_and_ranks(tmp_path):
    from fastapi.testclient import TestClient
    from app.main import create_app

    path = tmp_path / "studio.db"
    repo = StudioRepository(path)
    project = repo.create_project("Horror", "")
    story, _ = repo.upsert_story_candidate(project["id"], url="https://reddit.com/r/nosleep/comments/a", title="Story", text="body " * 100, status="eligible")
    client = TestClient(create_app(path))
    assert client.get("/api/stories", params={"project_id": project["id"]}).json()[0]["id"] == story["id"]
    assert client.get(f"/api/stories/{story['id']}").json()["id"] == story["id"]
    assert client.post(f"/api/projects/{project['id']}/story-ranking").json()[0]["story_id"] == story["id"]
    assert client.get(f"/api/projects/{project['id']}/story-ranking").json()[0]["story_id"] == story["id"]


def test_list_stories_reports_current_exclusion(tmp_path):
    repo = StudioRepository(tmp_path / "studio.db")
    project = repo.create_project("Horror", "")
    story, _ = repo.upsert_story_candidate(project["id"], url="https://reddit.com/r/nosleep/comments/a", title="Empty", status="eligible")
    item = repo.list_stories(project["id"])[0]
    assert item["id"] == story["id"]
    assert item["exclusion_reason"] == "missing_content"


def test_story_filters_and_pagination(tmp_path):
    repo = StudioRepository(tmp_path / "studio.db")
    project = repo.create_project("Horror", "")
    first, _ = repo.upsert_story_candidate(project["id"], url="https://reddit.com/r/nosleep/comments/a", title="First", text="body " * 100, status="crawled", source="reddit")
    repo.upsert_story_candidate(project["id"], url="https://reddit.com/r/nosleep/comments/b", title="Second", text="other " * 100, status="crawled", source="other")
    repo.save_classification(first["id"], genre="ghost", topics=["house"], tags=["night"], confidence=0.9)
    matches = repo.list_stories(project["id"], source="reddit", genre="ghost", topic="house", tag="night", search="First", discovered_after=first["discovered_at"], discovered_before=first["discovered_at"], limit=1)
    assert [item["id"] for item in matches] == [first["id"]]
    assert repo.list_stories(project["id"], source="reddit", offset=1) == []


def test_selection_rejects_empty_content(tmp_path):
    from app.story_library import StoryError

    repo = StudioRepository(tmp_path / "studio.db")
    project = repo.create_project("Horror", "")
    repo.upsert_story_candidate(project["id"], url="https://reddit.com/r/nosleep/comments/a", title="Empty", status="eligible")
    with pytest.raises(StoryError):
        repo.select_next_story(project["id"], production_mode="flow")
