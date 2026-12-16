"""Tests for the multi-agent role layer (D-87…D-92, R-AGT-12…R-AGT-17).

``AgentTaskMixin`` is wired into ``StudioRepository``, whose ``_migrate`` calls
``migrate_agent_tables`` — so the real repository has the tables.
"""

from __future__ import annotations

import json
import sqlite3

import pytest

from app.agent_roles import (
    ROLE_ORDER,
    AgentRole,
    AgentTaskMixin,
    next_role,
    require_role,
)
from app.repository import StudioRepository


@pytest.fixture
def repo(tmp_path):
    return StudioRepository(tmp_path / "studio.db")


@pytest.fixture
def project(repo):
    return repo.create_project(name="Victor Kane", description="Weekly first-person horror")


@pytest.fixture
def episode(repo, project):
    return repo.create_episode(
        project_id=project["id"],
        title="The last passenger",
        source_url="https://www.reddit.com/r/nosleep/example",
        source_text="A short source story.",
    )


# --------------------------------------------------------------------------- roles


def test_agent_role_enum_is_the_single_source_of_truth():
    assert [role.value for role in AgentRole] == [
        "orchestrator",
        "narrator",
        "director",
        "acting_director",
        "artist",
        "qc",
        "channel_manager",
        "publisher",
    ]
    assert ROLE_ORDER == (
        "orchestrator",
        "narrator",
        "director",
        "acting_director",
        "artist",
        "qc",
        "channel_manager",
        "publisher",
    )


def test_next_role_follows_the_fixed_role_chain():
    assert next_role("orchestrator") == "narrator"
    assert next_role("narrator") == "director"
    assert next_role("director") == "acting_director"
    assert next_role("acting_director") == "artist"
    assert next_role("artist") == "qc"
    assert next_role("qc") == "channel_manager"
    assert next_role("channel_manager") == "publisher"
    assert next_role("publisher") is None


def test_next_role_rejects_an_unknown_role():
    with pytest.raises(ValueError) as excinfo:
        next_role("sound-designer")
    assert "orchestrator" in str(excinfo.value)


def test_require_role_raises_permission_error_with_a_clear_message():
    require_role("qc", {"qc"})
    with pytest.raises(PermissionError) as excinfo:
        require_role("narrator", {"qc"})
    assert "narrator" in str(excinfo.value)
    assert "qc" in str(excinfo.value)


def test_unknown_role_is_rejected_when_creating_a_task(repo):
    with pytest.raises(ValueError) as excinfo:
        repo.create_task(role="sound-designer", kind="render", payload={})
    message = str(excinfo.value)
    assert "sound-designer" in message
    for role in ROLE_ORDER:
        assert role in message


# --------------------------------------------------------------------------- tasks


def test_create_task_persists_the_payload_and_defaults_to_pending(repo, episode):
    task = repo.create_task(
        role="narrator",
        kind="write_script",
        payload={"angle": "abandoned train"},
        episode_id=episode["id"],
    )

    assert task["role"] == "narrator"
    assert task["kind"] == "write_script"
    assert task["status"] == "pending"
    assert task["payload"] == {"angle": "abandoned train"}
    assert task["result"] == {}
    assert task["episode_id"] == episode["id"]
    assert task["created_at"].endswith("+00:00")


def test_list_pending_tasks_filters_by_role_and_respects_the_limit(repo):
    repo.create_task(role="narrator", kind="write_script", payload={})
    repo.create_task(role="director", kind="storyboard", payload={})
    repo.create_task(role="artist", kind="paint", payload={})

    only_narrator = repo.list_pending_tasks("narrator")
    assert [task["role"] for task in only_narrator] == ["narrator"]

    assert len(repo.list_pending_tasks(limit=2)) == 2
    assert len(repo.list_pending_tasks()) == 3


def test_claimed_tasks_leave_the_pending_queue(repo):
    task = repo.create_task(role="narrator", kind="write_script", payload={})
    repo.claim_task(task["id"], "narrator")

    assert repo.list_pending_tasks("narrator") == []


def test_claim_task_is_exclusive(repo):
    task = repo.create_task(role="narrator", kind="write_script", payload={})
    claimed = repo.claim_task(task["id"], "narrator")
    assert claimed["status"] == "claimed"
    assert claimed["claimed_by"] == "narrator"

    with pytest.raises(ValueError):
        repo.claim_task(task["id"], "narrator")


def test_claim_task_rejects_a_role_that_does_not_own_the_task(repo):
    task = repo.create_task(role="narrator", kind="write_script", payload={})

    with pytest.raises(ValueError) as excinfo:
        repo.claim_task(task["id"], "director")
    assert "own role" in str(excinfo.value)


def test_claim_task_rejects_an_unknown_task(repo):
    with pytest.raises(ValueError):
        repo.claim_task("missing-task", "narrator")


def test_submit_task_requires_the_claiming_role(repo):
    task = repo.create_task(role="narrator", kind="write_script", payload={})
    repo.claim_task(task["id"], "narrator")

    with pytest.raises(ValueError):
        repo.submit_task(task["id"], "director", {"script_md": "..."})


def test_submit_task_requires_a_claimed_task(repo):
    task = repo.create_task(role="narrator", kind="write_script", payload={})

    with pytest.raises(ValueError):
        repo.submit_task(task["id"], "narrator", {"script_md": "..."})


def test_submit_task_stores_the_result(repo):
    task = repo.create_task(role="narrator", kind="write_script", payload={})
    repo.claim_task(task["id"], "narrator")

    submitted = repo.submit_task(task["id"], "narrator", {"script_md": "Once upon a time"})

    assert submitted["status"] == "submitted"
    assert submitted["result"] == {"script_md": "Once upon a time"}
    assert submitted["submitted_at"]


def test_submit_task_can_mark_a_task_failed(repo):
    task = repo.create_task(role="artist", kind="paint", payload={})
    repo.claim_task(task["id"], "artist")

    failed = repo.submit_task(task["id"], "artist", {"error": "no image quota"}, status="failed")

    assert failed["status"] == "failed"
    assert failed["error"] == "no image quota"


def test_submit_task_rejects_an_unknown_status(repo):
    task = repo.create_task(role="artist", kind="paint", payload={})
    repo.claim_task(task["id"], "artist")

    with pytest.raises(ValueError):
        repo.submit_task(task["id"], "artist", {}, status="cancelled")


def test_submit_task_rejects_a_non_dict_result(repo):
    task = repo.create_task(role="artist", kind="paint", payload={})
    repo.claim_task(task["id"], "artist")

    with pytest.raises(ValueError):
        repo.submit_task(task["id"], "artist", ["not", "a", "dict"])


def test_submit_task_rejects_an_unknown_task(repo):
    with pytest.raises(ValueError):
        repo.submit_task("missing-task", "narrator", {})


def test_submit_task_never_hands_work_to_another_role(repo):
    """D-91: the task table is the only dispatch channel; submitting creates no task."""
    task = repo.create_task(role="narrator", kind="write_script", payload={})
    repo.claim_task(task["id"], "narrator")
    before = len(repo.list_pending_tasks(limit=100))

    repo.submit_task(task["id"], "narrator", {"script_md": "..."})

    assert len(repo.list_pending_tasks(limit=100)) == before
    assert repo.list_pending_tasks("director") == []


def test_get_task_returns_none_for_an_unknown_id(repo):
    assert repo.get_task("missing-task") is None


def test_create_task_rejects_an_empty_kind(repo):
    with pytest.raises(ValueError):
        repo.create_task(role="narrator", kind="  ", payload={})


def test_create_task_rejects_a_non_dict_payload(repo):
    with pytest.raises(ValueError):
        repo.create_task(role="narrator", kind="write_script", payload=["not", "a", "dict"])


# --------------------------------------------------------------------------- chain


def _chain(repo):
    tasks = {}
    tasks["orchestrator"] = repo.create_task(role="orchestrator", kind="plan", payload={})
    tasks["narrator"] = repo.create_task(
        role="narrator", kind="write_script", payload={}, parent_task_id=tasks["orchestrator"]["id"]
    )
    tasks["director"] = repo.create_task(
        role="director", kind="storyboard", payload={}, parent_task_id=tasks["narrator"]["id"]
    )
    tasks["acting_director"] = repo.create_task(
        role="acting_director", kind="acting_direction", payload={}, parent_task_id=tasks["director"]["id"]
    )
    tasks["artist"] = repo.create_task(
        role="artist", kind="paint", payload={}, parent_task_id=tasks["acting_director"]["id"]
    )
    tasks["qc"] = repo.create_task(
        role="qc", kind="review", payload={}, parent_task_id=tasks["artist"]["id"]
    )
    tasks["channel_manager"] = repo.create_task(
        role="channel_manager", kind="packaging_review", payload={}, parent_task_id=tasks["qc"]["id"]
    )
    tasks["publisher"] = repo.create_task(
        role="publisher", kind="publish", payload={}, parent_task_id=tasks["channel_manager"]["id"]
    )
    return tasks


def test_create_task_accepts_the_fixed_role_chain(repo):
    tasks = _chain(repo)

    assert tasks["qc"]["parent_task_id"] == tasks["artist"]["id"]
    assert tasks["channel_manager"]["parent_task_id"] == tasks["qc"]["id"]
    assert tasks["publisher"]["parent_task_id"] == tasks["channel_manager"]["id"]


def test_create_task_rejects_a_chain_violation(repo):
    orchestrator = repo.create_task(role="orchestrator", kind="plan", payload={})

    with pytest.raises(ValueError) as excinfo:
        repo.create_task(role="artist", kind="paint", payload={}, parent_task_id=orchestrator["id"])
    assert "chain" in str(excinfo.value).lower()


def test_create_task_rejects_a_missing_parent_task(repo):
    with pytest.raises(ValueError):
        repo.create_task(role="narrator", kind="write_script", payload={}, parent_task_id="missing")


def test_a_failed_qc_may_route_back_to_the_offending_role(repo):
    qc_task = repo.create_task(role="qc", kind="review", payload={})

    for role in ("narrator", "director", "artist"):
        routed = repo.create_task(role=role, kind="fix", payload={}, parent_task_id=qc_task["id"])
        assert routed["role"] == role


def test_a_failed_qc_may_not_route_back_to_the_orchestrator(repo):
    qc_task = repo.create_task(role="qc", kind="review", payload={})

    with pytest.raises(ValueError):
        repo.create_task(role="orchestrator", kind="replan", payload={}, parent_task_id=qc_task["id"])


# --------------------------------------------------------------------------- boundaries


def test_only_the_orchestrator_may_change_the_strategy(repo, project):
    with pytest.raises(PermissionError):
        repo.update_strategy(
            project["id"],
            {"pacing": "slower"},
            "retention dropped",
            {"retention": 0.3},
            role="director",
        )

    updated = repo.update_strategy(
        project["id"],
        {"pacing": "slower"},
        "retention dropped",
        {"retention": 0.3},
        role="orchestrator",
    )
    assert updated["strategy"] == {"pacing": "slower"}


def test_any_role_may_read_the_strategy(repo, project):
    repo.update_strategy(project["id"], {"pacing": "slower"}, "retention dropped", {}, role="orchestrator")

    assert repo.get_strategy(project["id"])["strategy"] == {"pacing": "slower"}


def test_strategy_upsert_keeps_a_single_row_per_project(repo, project):
    repo.update_strategy(project["id"], {"pacing": "slower"}, "first reason", {"a": 1})
    repo.update_strategy(project["id"], {"pacing": "faster"}, "second reason", {"b": 2})

    with repo._connection() as conn:
        rows = conn.execute("SELECT COUNT(*) AS total FROM project_strategy").fetchone()
    assert rows["total"] == 1

    current = repo.get_strategy(project["id"])
    assert current["strategy"] == {"pacing": "faster"}
    assert current["rationale"] == "second reason"


def test_strategy_changes_keep_their_history_in_the_decision_log(repo, project):
    repo.update_strategy(project["id"], {"pacing": "slower"}, "first reason", {"a": 1})
    repo.update_strategy(project["id"], {"pacing": "faster"}, "second reason", {"b": 2})

    decisions = repo.list_decisions(project_id=project["id"])
    assert [decision["rationale"] for decision in decisions] == ["second reason", "first reason"]
    assert all(decision["decision_type"] == "strategy_update" for decision in decisions)


def test_get_strategy_returns_none_when_nothing_was_written(repo, project):
    assert repo.get_strategy(project["id"]) is None


def test_update_strategy_rejects_malformed_input(repo, project):
    with pytest.raises(ValueError):
        repo.update_strategy(project["id"], ["not", "a", "dict"], "why", {})
    with pytest.raises(ValueError):
        repo.update_strategy(project["id"], {}, "why", ["not", "a", "dict"])


def test_update_strategy_rejects_an_unknown_project(repo):
    with pytest.raises(ValueError):
        repo.update_strategy("missing-project", {}, "why", {})


def test_only_qc_may_decide_pass_or_fail(repo, episode):
    verdict = {
        "scores": {"hook": 8.5, "consistency": 6, "visual": 8, "pacing": 7, "retention": 8},
        "overall": 7.5,
        "verdict": "fail",
        "failing_scenes": [
            {
                "scene_number": 47,
                "dimension": "consistency",
                "score": 4,
                "reason": "contradicts the digest",
                "route_to": "narrator",
            }
        ],
        "evidence": ["scene 47"],
    }

    with pytest.raises(PermissionError):
        repo.save_qc_verdict(episode["id"], verdict, role="director")

    stored = repo.save_qc_verdict(episode["id"], verdict, role="qc")
    assert stored["verdict"] == "fail"
    assert stored["overall"] == 7.5


def test_qc_verdict_round_trips_through_get_qc_verdict(repo, episode):
    verdict = {
        "scores": {"hook": 9, "consistency": 9, "visual": 8, "pacing": 8, "retention": 9},
        "overall": 8.6,
        "verdict": "pass",
        "failing_scenes": [],
        "evidence": ["scene 1 - strong hook"],
    }

    repo.save_qc_verdict(episode["id"], verdict, role="qc")
    loaded = repo.get_qc_verdict(episode["id"])

    assert loaded["scores"] == verdict["scores"]
    assert loaded["verdict"] == "pass"
    assert loaded["failing_scenes"] == []
    assert loaded["evidence"] == ["scene 1 - strong hook"]


def test_qc_verdict_rejects_an_unknown_verdict_value(repo, episode):
    with pytest.raises(ValueError):
        repo.save_qc_verdict(episode["id"], {"scores": {}, "overall": 5.0, "verdict": "maybe"}, role="qc")


def test_qc_verdict_may_not_route_back_to_the_orchestrator(repo, episode):
    verdict = {
        "scores": {"hook": 4},
        "overall": 4.0,
        "verdict": "fail",
        "failing_scenes": [{"scene_number": 1, "route_to": "orchestrator"}],
        "evidence": [],
    }

    with pytest.raises(ValueError):
        repo.save_qc_verdict(episode["id"], verdict, role="qc")


def test_qc_verdict_may_route_back_to_narrator_director_or_artist(repo, episode):
    for route in ("narrator", "director", "acting_director", "artist"):
        verdict = {
            "scores": {"hook": 4},
            "overall": 4.0,
            "verdict": "fail",
            "failing_scenes": [{"scene_number": 1, "route_to": route}],
            "evidence": [],
        }
        stored = repo.save_qc_verdict(episode["id"], verdict, role="qc")
        assert stored["failing_scenes"][0]["route_to"] == route


def test_get_qc_verdict_returns_none_without_a_report(repo, episode):
    assert repo.get_qc_verdict(episode["id"]) is None


def test_qc_verdict_rejects_malformed_payloads(repo, episode):
    with pytest.raises(ValueError):
        repo.save_qc_verdict(episode["id"], "not a dict", role="qc")
    with pytest.raises(ValueError):
        repo.save_qc_verdict(episode["id"], {"verdict": "pass", "scores": []}, role="qc")
    with pytest.raises(ValueError):
        repo.save_qc_verdict(episode["id"], {"verdict": "pass", "failing_scenes": {}}, role="qc")
    with pytest.raises(ValueError):
        repo.save_qc_verdict(episode["id"], {"verdict": "pass", "failing_scenes": ["nope"]}, role="qc")
    with pytest.raises(ValueError):
        repo.save_qc_verdict(episode["id"], {"verdict": "pass", "evidence": "nope"}, role="qc")
    with pytest.raises(ValueError):
        repo.save_qc_verdict(episode["id"], {"verdict": "pass", "overall": "high"}, role="qc")


def test_qc_verdict_rejects_an_unknown_episode(repo):
    with pytest.raises(ValueError):
        repo.save_qc_verdict("missing-episode", {"verdict": "pass"}, role="qc")


def test_a_second_qc_verdict_replaces_the_first(repo, episode):
    repo.save_qc_verdict(
        episode["id"], {"scores": {"hook": 5}, "overall": 5.0, "verdict": "fail"}, role="qc"
    )
    updated = repo.save_qc_verdict(
        episode["id"], {"scores": {"hook": 9}, "overall": 9.0, "verdict": "pass"}, role="qc"
    )

    assert updated["verdict"] == "pass"
    assert updated["overall"] == 9.0
    assert repo.get_qc_verdict(episode["id"])["scores"] == {"hook": 9}


# --------------------------------------------------------------------------- decisions


def test_decision_log_round_trip(repo, episode, project):
    saved = repo.save_decision(
        "topic_selection",
        "abandoned train outperforms the lake",
        {"retention": 0.42},
        "strong",
        episode_id=episode["id"],
        project_id=project["id"],
    )

    assert saved["decision_type"] == "topic_selection"
    assert saved["evidence_strength"] == "strong"
    assert saved["evidence"] == {"retention": 0.42}

    listed = repo.list_decisions(episode_id=episode["id"])
    assert len(listed) == 1
    assert listed[0]["rationale"] == "abandoned train outperforms the lake"


def test_decision_log_filters_by_project(repo, episode, project):
    repo.save_decision("topic_selection", "a", {}, "weak", episode_id=episode["id"], project_id=project["id"])
    repo.save_decision("topic_selection", "b", {}, "weak", project_id=project["id"])

    assert len(repo.list_decisions(project_id=project["id"])) == 2
    assert len(repo.list_decisions(episode_id=episode["id"])) == 1


def test_decision_log_rejects_an_unknown_evidence_strength(repo):
    with pytest.raises(ValueError):
        repo.save_decision("topic_selection", "why", {}, "certain")


def test_decision_log_rejects_an_empty_type_or_non_dict_evidence(repo):
    with pytest.raises(ValueError):
        repo.save_decision("  ", "why", {}, "weak")
    with pytest.raises(ValueError):
        repo.save_decision("topic_selection", "why", ["not", "a", "dict"], "weak")


# --------------------------------------------------------------------------- metrics


def test_video_metrics_round_trip(repo, episode):
    saved = repo.record_video_metrics(
        episode["id"],
        {"views": 1200, "retention": 0.41, "platform": "youtube", "video_id": "abc123"},
    )

    assert saved["episode_id"] == episode["id"]
    assert saved["platform"] == "youtube"
    assert saved["video_id"] == "abc123"
    assert saved["metrics"]["views"] == 1200

    listed = repo.list_video_metrics(episode_id=episode["id"])
    assert len(listed) == 1
    assert listed[0]["metrics"]["retention"] == 0.41


def test_video_metrics_default_to_youtube(repo, episode):
    saved = repo.record_video_metrics(episode["id"], {"views": 10})

    assert saved["platform"] == "youtube"
    assert saved["video_id"] == ""
    assert len(repo.list_video_metrics()) == 1


def test_video_metrics_never_block_on_a_re_render_ratio(repo, episode):
    """D-66: 30% re-render is a baseline, not a gate."""
    saved = repo.record_video_metrics(episode["id"], {"views": 10, "rerender_ratio": 0.9})

    assert saved["metrics"]["rerender_ratio"] == 0.9
    assert len(repo.list_video_metrics()) == 1


def test_video_metrics_reject_malformed_input(repo, episode):
    with pytest.raises(ValueError):
        repo.record_video_metrics(episode["id"], ["not", "a", "dict"])
    with pytest.raises(ValueError):
        repo.record_video_metrics("missing-episode", {"views": 1})


# --------------------------------------------------------------------------- schema


def test_migrate_agent_tables_is_idempotent(repo):
    with repo._connection() as conn:
        repo.migrate_agent_tables(conn)
        repo.migrate_agent_tables(conn)
        tables = {
            row["name"]
            for row in conn.execute("SELECT name FROM sqlite_master WHERE type = 'table'").fetchall()
        }

    for table in ("agent_tasks", "agent_decisions", "quality_reports", "project_strategy", "video_metrics"):
        assert table in tables


def test_agent_rows_are_stored_as_plain_json_serializable_dicts(repo, episode):
    task = repo.create_task(role="narrator", kind="write_script", payload={"angle": "train"})

    loaded = repo.get_task(task["id"])
    assert loaded is not None
    assert json.loads(json.dumps(loaded)) == loaded


def test_the_mixin_requires_a_connection_provider():
    mixin = AgentTaskMixin()
    with pytest.raises(NotImplementedError):
        with mixin._connection():
            pass


def test_the_mixin_delegates_the_connection_to_the_repository(tmp_path):
    """Once wired, the mixin's methods run on the repository's connection."""

    repository = StudioRepository(tmp_path / "studio.db")
    project = repository.create_project(name="P", description="")
    task = repository.create_task(role="narrator", kind="write_script", payload={})
    assert task["status"] == "pending"
    assert project["id"]


def test_agent_tasks_store_json_columns_as_text(repo):
    task = repo.create_task(role="narrator", kind="write_script", payload={"angle": "train"})

    with repo._connection() as conn:
        row = conn.execute(
            "SELECT payload_json, result_json, status FROM agent_tasks WHERE id = ?", (task["id"],)
        ).fetchone()

    assert json.loads(row["payload_json"]) == {"angle": "train"}
    assert row["result_json"] == "{}"
    assert row["status"] == "pending"


def test_agent_task_rows_are_not_sqlite_rows(repo):
    task = repo.create_task(role="narrator", kind="write_script", payload={})
    loaded = repo.get_task(task["id"])

    assert isinstance(loaded, dict)
    assert not isinstance(loaded, sqlite3.Row)
