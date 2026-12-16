"""Tests for the character roster / canon / two-tier digest work stream.

``CharacterMemoryMixin`` is wired into ``StudioRepository``, whose ``_migrate``
calls ``migrate_character_tables`` — so the real repository has the tables.
"""

from __future__ import annotations

import pytest

from app.repository import StudioRepository


@pytest.fixture
def repo(tmp_path):
    return StudioRepository(tmp_path / "studio.db")


def _project(repo, name="Nightmare Studio"):
    return repo.create_project(name=name, description="Horror channel")


def _publish(repo, episode_id):
    with repo._connection() as conn:
        conn.execute("UPDATE episodes SET status = 'published' WHERE id = ?", (episode_id,))


def _episode(repo, project_id, title="The well"):
    episode = repo.create_episode(project_id, title, "", "A short source story.")
    _publish(repo, episode["id"])
    return episode


def _character(repo, project_id, name="Victor Kane", **kwargs):
    return repo.create_character(project_id, name, **kwargs)


def _canon(repo, episode_id, character_id, scenes=(3, 4), event="Fell into the well"):
    return repo.save_canon_entries(
        episode_id,
        [
            {
                "kind": "timeline",
                "character_id": character_id,
                "event": event,
                "cause": "Went looking for the ring",
                "outcome": "Trapped for three nights",
                "where": "The old well",
                "scene_numbers": list(scenes),
            }
        ],
    )


def _digest(repo, episode_id, character_id, scenes=(3, 4), event="Fell into the well", **overrides):
    entry = {
        "character_id": character_id,
        "event": event,
        "cause": "Went looking for the ring",
        "outcome": "Trapped for three nights",
        "where": "The old well",
        "source_episode_ids": [episode_id],
        "source_scene_numbers": list(scenes),
    }
    entry.update(overrides)
    return repo.save_character_digest(episode_id, [entry])


# --- schema ---------------------------------------------------------------


def test_migrate_creates_the_three_character_tables(repo):
    with repo._connection() as conn:
        names = {
            row["name"]
            for row in conn.execute("SELECT name FROM sqlite_master WHERE type = 'table'").fetchall()
        }

    assert {"characters", "canon_entries", "character_digest_entries"} <= names


def test_migrate_is_idempotent(repo):
    with repo._connection() as conn:
        repo.migrate_character_tables(conn)
        repo.migrate_character_tables(conn)


# --- character roster -----------------------------------------------------


def test_create_character_persists_profile_and_relationships(repo):
    project = _project(repo)
    character = _character(
        repo,
        project["id"],
        name="Victor Kane",
        profile="Insomniac narrator",
        relationships_json='{"mother": "Esther"}',
        is_protagonist=True,
        image_asset_id="asset-1",
    )

    assert character["name"] == "Victor Kane"
    assert character["profile"] == "Insomniac narrator"
    assert character["relationships"] == {"mother": "Esther"}
    assert character["is_protagonist"] == 1
    assert character["is_primary_antagonist"] == 0
    assert character["image_asset_id"] == "asset-1"
    assert character["created_at"] and character["updated_at"]


def test_create_character_requires_an_existing_project(repo):
    with pytest.raises(ValueError, match="Project does not exist"):
        _character(repo, "missing-project")


def test_create_character_rejects_a_blank_name(repo):
    project = _project(repo)
    with pytest.raises(ValueError, match="name"):
        _character(repo, project["id"], name="   ")


def test_create_character_rejects_invalid_relationships_json(repo):
    project = _project(repo)
    with pytest.raises(ValueError, match="relationships_json"):
        _character(repo, project["id"], name="Broken", relationships_json="not json")


def test_create_character_rejects_non_object_relationships_json(repo):
    project = _project(repo)
    with pytest.raises(ValueError, match="relationships_json"):
        _character(repo, project["id"], name="Broken", relationships_json="[1, 2]")


def test_create_character_accepts_a_relationships_mapping(repo):
    project = _project(repo)
    character = _character(repo, project["id"], name="Victor", relationships_json={"mother": "Esther"})

    assert character["relationships"] == {"mother": "Esther"}


def test_create_character_rejects_duplicate_name_in_the_same_project(repo):
    project = _project(repo)
    _character(repo, project["id"], name="Victor Kane")
    with pytest.raises(ValueError, match="already exists"):
        _character(repo, project["id"], name="Victor Kane")


def test_create_character_allows_the_same_name_in_another_project(repo):
    first, second = _project(repo, "First"), _project(repo, "Second")
    _character(repo, first["id"], name="Victor Kane")
    character = _character(repo, second["id"], name="Victor Kane")

    assert character["project_id"] == second["id"]


def test_create_character_rejects_a_second_protagonist(repo):
    project = _project(repo)
    _character(repo, project["id"], name="Victor Kane", is_protagonist=True)
    with pytest.raises(ValueError, match="protagonist"):
        _character(repo, project["id"], name="Someone Else", is_protagonist=True)


def test_create_character_rejects_a_second_primary_antagonist(repo):
    project = _project(repo)
    _character(repo, project["id"], name="The Warden", is_primary_antagonist=True)
    with pytest.raises(ValueError, match="antagonist"):
        _character(repo, project["id"], name="Another Warden", is_primary_antagonist=True)


def test_get_character_returns_none_for_an_unknown_id(repo):
    assert repo.get_character("nope") is None


def test_list_characters_returns_only_the_project_roster(repo):
    first, second = _project(repo, "First"), _project(repo, "Second")
    _character(repo, first["id"], name="Victor Kane", is_protagonist=True)
    _character(repo, first["id"], name="The Warden", is_primary_antagonist=True)
    _character(repo, second["id"], name="Somebody Else")

    roster = repo.list_characters(first["id"])

    assert [item["name"] for item in roster] == ["Victor Kane", "The Warden"]
    assert roster[0]["is_protagonist"] == 1


def test_update_character_changes_allowed_fields_only(repo):
    project = _project(repo)
    character = _character(repo, project["id"], name="Victor Kane")

    updated = repo.update_character(
        character["id"],
        profile="Now weary",
        relationships_json='{"mother": "Esther"}',
        is_protagonist=True,
        unknown_field="ignored",
    )

    assert updated["profile"] == "Now weary"
    assert updated["relationships"] == {"mother": "Esther"}
    assert updated["is_protagonist"] == 1
    assert "unknown_field" not in updated


def test_update_character_returns_none_for_an_unknown_id(repo):
    assert repo.update_character("nope", profile="x") is None


def test_update_character_ignores_a_change_set_with_nothing_known(repo):
    project = _project(repo)
    character = _character(repo, project["id"], name="Victor Kane")

    updated = repo.update_character(character["id"], unknown_field="ignored")

    assert updated["name"] == "Victor Kane"


def test_update_character_rejects_a_blank_name(repo):
    project = _project(repo)
    character = _character(repo, project["id"], name="Victor Kane")

    with pytest.raises(ValueError, match="name"):
        repo.update_character(character["id"], name="   ")


def test_update_character_can_clear_the_image_asset(repo):
    project = _project(repo)
    character = _character(repo, project["id"], name="Victor Kane", image_asset_id="asset-1")

    updated = repo.update_character(character["id"], image_asset_id=None)

    assert updated["image_asset_id"] is None


def test_update_character_rejects_promoting_a_second_protagonist(repo):
    project = _project(repo)
    _character(repo, project["id"], name="Victor Kane", is_protagonist=True)
    other = _character(repo, project["id"], name="Someone Else")

    with pytest.raises(ValueError, match="protagonist"):
        repo.update_character(other["id"], is_protagonist=True)


def test_update_character_rejects_renaming_to_an_existing_name(repo):
    project = _project(repo)
    _character(repo, project["id"], name="Victor Kane")
    other = _character(repo, project["id"], name="Someone Else")

    with pytest.raises(ValueError, match="already exists"):
        repo.update_character(other["id"], name="Victor Kane")


# --- canon ----------------------------------------------------------------


def test_save_canon_entries_appends_rows_for_the_episode(repo):
    project = _project(repo)
    episode = _episode(repo, project["id"])
    character = _character(repo, project["id"])

    saved = _canon(repo, episode["id"], character["id"])

    assert len(saved) == 1
    assert saved[0]["kind"] == "timeline"
    assert saved[0]["event"] == "Fell into the well"
    assert saved[0]["scene_numbers"] == [3, 4]
    assert saved[0]["project_id"] == project["id"]


def test_save_canon_entries_requires_an_existing_episode(repo):
    with pytest.raises(ValueError, match="Episode does not exist"):
        repo.save_canon_entries("missing", [{"event": "x"}])


def test_save_canon_entries_requires_an_event(repo):
    project = _project(repo)
    episode = _episode(repo, project["id"])
    with pytest.raises(ValueError, match="event"):
        repo.save_canon_entries(episode["id"], [{"event": "  "}])


def test_save_canon_entries_rejects_an_unknown_character(repo):
    project = _project(repo)
    episode = _episode(repo, project["id"])
    with pytest.raises(ValueError, match="does not exist"):
        _canon(repo, episode["id"], "missing-character")


def test_save_canon_entries_rejects_a_character_from_another_project(repo):
    project = _project(repo)
    other_project = _project(repo, "Other")
    episode = _episode(repo, project["id"])
    character = _character(repo, other_project["id"])

    with pytest.raises(ValueError, match="does not belong"):
        _canon(repo, episode["id"], character["id"])


def test_canon_entries_are_append_only(repo):
    project = _project(repo)
    episode = _episode(repo, project["id"])
    character = _character(repo, project["id"])
    _canon(repo, episode["id"], character["id"])

    assert not hasattr(repo, "update_canon_entry")
    assert not hasattr(repo, "delete_canon_entry")

    again = _canon(repo, episode["id"], character["id"], event="Something else")
    assert len(again) == 1
    assert len(repo.list_canon_entries(episode_id=episode["id"])) == 2


def test_list_canon_entries_filters_by_episode_and_character(repo):
    project = _project(repo)
    episode = _episode(repo, project["id"])
    other_episode = _episode(repo, project["id"], title="Another")
    character = _character(repo, project["id"])
    other_character = _character(repo, project["id"], name="The Warden")
    _canon(repo, episode["id"], character["id"])
    _canon(repo, episode["id"], other_character["id"], event="Watched from the gate")
    _canon(repo, other_episode["id"], character["id"], event="Came back")

    assert len(repo.list_canon_entries(episode_id=episode["id"])) == 2
    assert len(repo.list_canon_entries(character_id=character["id"])) == 2
    by_character = repo.list_canon_entries(
        episode_id=episode["id"], character_id=character["id"]
    )
    assert [item["event"] for item in by_character] == ["Fell into the well"]


def test_list_canon_entries_survives_a_corrupt_json_column(repo):
    project = _project(repo)
    episode = _episode(repo, project["id"])
    character = _character(repo, project["id"])
    _canon(repo, episode["id"], character["id"])

    with repo._connection() as conn:
        conn.execute("UPDATE canon_entries SET scene_numbers_json = 'not json'")

    entries = repo.list_canon_entries(episode_id=episode["id"])
    assert entries[0]["scene_numbers"] == []


# --- digest ---------------------------------------------------------------


def test_save_character_digest_stores_the_four_fields(repo):
    project = _project(repo)
    episode = _episode(repo, project["id"])
    character = _character(repo, project["id"])
    _canon(repo, episode["id"], character["id"])

    saved = _digest(repo, episode["id"], character["id"])

    assert len(saved) == 1
    entry = saved[0]
    assert entry["event"] == "Fell into the well"
    assert entry["cause"] == "Went looking for the ring"
    assert entry["outcome"] == "Trapped for three nights"
    assert entry["where"] == "The old well"
    assert entry["status"] == "current"
    assert entry["source_episode_ids"] == [episode["id"]]
    assert entry["source_scene_numbers"] == [3, 4]


@pytest.mark.parametrize(
    "missing, expected",
    [
        ("event", "event"),
        ("cause", "cause"),
        ("outcome", "outcome"),
        ("where", "where"),
    ],
)
def test_save_character_digest_requires_all_four_fields(repo, missing, expected):
    project = _project(repo)
    episode = _episode(repo, project["id"])
    character = _character(repo, project["id"])
    _canon(repo, episode["id"], character["id"])

    with pytest.raises(ValueError, match=expected):
        _digest(repo, episode["id"], character["id"], **{missing: "  "})


def test_save_character_digest_requires_a_published_episode(repo):
    project = _project(repo)
    episode = repo.create_episode(project["id"], "Not yet", "", "")
    character = _character(repo, project["id"])

    with pytest.raises(ValueError, match="published"):
        _digest(repo, episode["id"], character["id"])


def test_save_character_digest_rejects_an_unknown_episode(repo):
    with pytest.raises(ValueError, match="Episode does not exist"):
        _digest(repo, "missing", "missing-character")


def test_save_character_digest_rejects_empty_source_references(repo):
    project = _project(repo)
    episode = _episode(repo, project["id"])
    character = _character(repo, project["id"])
    _canon(repo, episode["id"], character["id"])

    with pytest.raises(ValueError, match="source_scene_numbers"):
        _digest(repo, episode["id"], character["id"], source_scene_numbers=[])


def test_save_character_digest_rejects_empty_source_episode_ids(repo):
    project = _project(repo)
    episode = _episode(repo, project["id"])
    character = _character(repo, project["id"])
    _canon(repo, episode["id"], character["id"])

    with pytest.raises(ValueError, match="source_episode_ids"):
        _digest(repo, episode["id"], character["id"], source_episode_ids=[])


def test_save_character_digest_rejects_source_episodes_from_another_episode(repo):
    project = _project(repo)
    episode = _episode(repo, project["id"])
    character = _character(repo, project["id"])
    _canon(repo, episode["id"], character["id"])

    with pytest.raises(ValueError, match="source_episode_ids"):
        _digest(repo, episode["id"], character["id"], source_episode_ids=["other-episode"])


def test_save_character_digest_rejects_ghost_memory_without_canon(repo):
    project = _project(repo)
    episode = _episode(repo, project["id"])
    character = _character(repo, project["id"])

    with pytest.raises(ValueError, match="canon"):
        _digest(repo, episode["id"], character["id"])


def test_save_character_digest_rejects_scene_numbers_without_canon(repo):
    project = _project(repo)
    episode = _episode(repo, project["id"])
    character = _character(repo, project["id"])
    _canon(repo, episode["id"], character["id"], scenes=(3, 4))

    with pytest.raises(ValueError, match="canon"):
        _digest(repo, episode["id"], character["id"], scenes=(99,))


def test_save_character_digest_rejects_a_character_from_another_project(repo):
    project = _project(repo)
    other_project = _project(repo, "Other")
    episode = _episode(repo, project["id"])
    character = _character(repo, other_project["id"])

    with pytest.raises(ValueError, match="does not belong"):
        _digest(repo, episode["id"], character["id"])


def test_save_character_digest_requires_a_character_id(repo):
    project = _project(repo)
    episode = _episode(repo, project["id"])

    with pytest.raises(ValueError, match="character_id"):
        _digest(repo, episode["id"], "", source_episode_ids=[episode["id"]])


def test_a_new_current_entry_supersedes_the_previous_one(repo):
    project = _project(repo)
    episode = _episode(repo, project["id"])
    character = _character(repo, project["id"])
    _canon(repo, episode["id"], character["id"])

    _digest(repo, episode["id"], character["id"])
    _digest(repo, episode["id"], character["id"], outcome="Escaped with a missing finger")

    current = repo.get_character_digest(project["id"], character_id=character["id"])
    assert len(current) == 1
    assert current[0]["outcome"] == "Escaped with a missing finger"

    history = repo.get_digest_entry_history(character["id"])
    assert len(history) == 2
    assert {item["status"] for item in history} == {"current", "superseded"}


def test_get_character_digest_defaults_to_current_entries(repo):
    project = _project(repo)
    episode = _episode(repo, project["id"])
    character = _character(repo, project["id"])
    _canon(repo, episode["id"], character["id"])
    _digest(repo, episode["id"], character["id"])
    _digest(repo, episode["id"], character["id"], outcome="Escaped")

    current = repo.get_character_digest(project["id"])
    assert len(current) == 1
    assert current[0]["status"] == "current"

    superseded = repo.get_character_digest(project["id"], status="superseded")
    assert len(superseded) == 1
    assert superseded[0]["status"] == "superseded"


def test_get_character_digest_rejects_an_unknown_status(repo):
    project = _project(repo)
    with pytest.raises(ValueError, match="status"):
        repo.get_character_digest(project["id"], status="everything")


def test_get_digest_entry_history_filters_by_episode_and_scene_numbers(repo):
    project = _project(repo)
    episode = _episode(repo, project["id"])
    other_episode = _episode(repo, project["id"], title="Another")
    character = _character(repo, project["id"])
    _canon(repo, episode["id"], character["id"], scenes=(3, 4))
    _canon(repo, other_episode["id"], character["id"], scenes=(9,), event="Came back")

    _digest(repo, episode["id"], character["id"], scenes=(3, 4))
    _digest(repo, episode["id"], character["id"], scenes=(3, 4), outcome="Escaped")
    _digest(repo, other_episode["id"], character["id"], scenes=(9,), event="Came back")

    by_episode = repo.get_digest_entry_history(character["id"], episode_id=episode["id"])
    assert len(by_episode) == 2
    assert all(item["episode_id"] == episode["id"] for item in by_episode)

    by_scene = repo.get_digest_entry_history(character["id"], scene_numbers=[9])
    assert len(by_scene) == 1
    assert by_scene[0]["event"] == "Came back"

    by_both = repo.get_digest_entry_history(
        character["id"], episode_id=other_episode["id"], scene_numbers=[3]
    )
    assert by_both == []


# --- roster summary -------------------------------------------------------


def test_character_roster_summary_reports_the_target(repo):
    project = _project(repo)
    _character(repo, project["id"], name="Victor Kane", is_protagonist=True)
    _character(repo, project["id"], name="The Warden", is_primary_antagonist=True)
    _character(repo, project["id"], name="Esther")

    summary = repo.character_roster_summary(project["id"])

    assert summary["total"] == 3
    assert summary["protagonists"] == 1
    assert summary["antagonists"] == 1
    assert summary["supporting"] == 1
    assert summary["target_total"] == 12
    assert summary["meets_target"] is False


def test_character_roster_summary_meets_the_target_with_twelve_characters(repo):
    project = _project(repo)
    _character(repo, project["id"], name="Victor Kane", is_protagonist=True)
    _character(repo, project["id"], name="The Warden", is_primary_antagonist=True)
    for index in range(10):
        _character(repo, project["id"], name=f"Extra {index}")

    summary = repo.character_roster_summary(project["id"])

    assert summary["total"] == 12
    assert summary["supporting"] == 10
    assert summary["meets_target"] is True
