"""TDD tests for the Acting Director role, YAML acting policy, persistence, and MCP tools (D-124)."""

from __future__ import annotations

import pytest

from app.acting_direction import (
    ActingDirectionError,
    load_acting_policy,
    validate_acting_plan,
)
from app.agent_roles import QC_ROUTE_ROLES, ROLE_ORDER, AgentRole, next_role
from app.mcp_agent_tools import AGENT_TOOL_NAMES, dispatch_agent_tool
from app.repository import StudioRepository


@pytest.fixture
def repo(tmp_path):
    return StudioRepository(tmp_path / "studio.db")


@pytest.fixture
def episode(repo):
    project = repo.create_project(name="The Victor Kane Chronicles", description="First-person horror")
    return repo.create_episode(
        project_id=project["id"],
        title="The Basement Beam",
        source_url="https://www.reddit.com/r/nosleep/acting-test",
        source_text="Something waited in the dark.",
        production_mode="code",
    )


def test_acting_director_role_is_wired_between_director_and_artist() -> None:
    assert AgentRole.ACTING_DIRECTOR.value == "acting_director"
    assert ROLE_ORDER.index("director") + 1 == ROLE_ORDER.index("acting_director")
    assert ROLE_ORDER.index("acting_director") + 1 == ROLE_ORDER.index("artist")
    assert next_role("director") == "acting_director"
    assert next_role("acting_director") == "artist"
    assert "acting_director" in QC_ROUTE_ROLES


def test_acting_policy_loads_from_yaml_data_not_hardcoded() -> None:
    policy = load_acting_policy()
    assert set(policy.rig_modes) == {
        "none",
        "subtle_human",
        "purposeful_prop_action",
        "uncanny_horror_rig",
    }
    assert "flashlight_aim_at_monster" in policy.reference_patterns


def test_validator_rejects_unnatural_walk_motion_for_human_character() -> None:
    bad_plan = [
        {
            "scene_number": 1,
            "subject_type": "human",
            "rig_mode": "subtle_human",
            "motivation": "Victor walks across the room.",
            "active_joints": ["head", "mouth"],
            "motions": ["walk"],
        }
    ]
    with pytest.raises(ActingDirectionError, match="walk"):
        validate_acting_plan(bad_plan)


def test_validator_rejects_uncanny_horror_rig_on_human() -> None:
    bad_plan = [
        {
            "scene_number": 2,
            "subject_type": "human",
            "rig_mode": "uncanny_horror_rig",
            "motivation": "Make Victor spin his arms.",
            "active_joints": ["arm_left", "arm_right"],
        }
    ]
    with pytest.raises(ActingDirectionError, match="human"):
        validate_acting_plan(bad_plan)


def test_validator_rejects_rig_without_story_motivation() -> None:
    bad_plan = [
        {
            "scene_number": 3,
            "subject_type": "human",
            "rig_mode": "subtle_human",
            "motivation": "   ",
            "active_joints": ["head", "mouth"],
        }
    ]
    with pytest.raises(ActingDirectionError, match="motivation"):
        validate_acting_plan(bad_plan)


def test_validator_requires_bespoke_asset_and_joints_for_purposeful_prop_action() -> None:
    missing_asset = [
        {
            "scene_number": 4,
            "subject_type": "human",
            "rig_mode": "purposeful_prop_action",
            "motivation": "Victor aims a flashlight straight into the monster's face.",
            "active_joints": ["arm_left", "wrist_prop", "prop_beam"],
            "required_action_asset": "",
        }
    ]
    with pytest.raises(ActingDirectionError, match="required_action_asset"):
        validate_acting_plan(missing_asset)


def test_validator_accepts_po_curated_mix_of_none_subtle_flashlight_and_twisted_monster() -> None:
    good_plan = [
        {
            "scene_number": 1,
            "subject_type": "environment",
            "rig_mode": "none",
            "template_hint": "light_novel_style.html",
        },
        {
            "scene_number": 2,
            "subject_type": "human",
            "rig_mode": "subtle_human",
            "motivation": "Victor delivers key deduction; slight hand raise and mouth-flap only.",
            "active_joints": ["head", "mouth", "eyes", "arm_right_subtle"],
            "template_hint": "talking_character_v1.html",
        },
        {
            "scene_number": 3,
            "subject_type": "human",
            "rig_mode": "purposeful_prop_action",
            "motivation": "Narration cannot show the sudden reveal of aiming a flashlight straight into the monster's face.",
            "required_action_asset": "Victor holding dark heavy flashlight aimed forward with attached beam sprite",
            "active_joints": ["arm_left", "wrist_prop", "prop_beam"],
            "template_hint": "character_rigged_acting.html",
        },
        {
            "scene_number": 4,
            "subject_type": "entity",
            "rig_mode": "uncanny_horror_rig",
            "motivation": "Monster's violently twisted arms and crooked neck create unnatural horror.",
            "active_joints": ["neck_twist", "arm_left", "arm_right", "leg_left", "leg_right"],
            "motions": ["twisted_limbs", "rapid_spin"],
            "template_hint": "character_rigged_walk.html",
        },
    ]
    validated = validate_acting_plan(good_plan)
    assert len(validated) == 4
    assert validated[2]["required_action_asset"].startswith("Victor holding")
    assert validated[3]["rig_mode"] == "uncanny_horror_rig"


def test_mcp_save_and_get_acting_direction_enforces_role_and_feeds_episode_context(repo, episode) -> None:
    assert "save_acting_direction" in AGENT_TOOL_NAMES
    assert "get_acting_direction" in AGENT_TOOL_NAMES

    plan = [
        {
            "scene_number": 1,
            "subject_type": "human",
            "rig_mode": "purposeful_prop_action",
            "motivation": "Victor shines flashlight straight into the monster's face.",
            "required_action_asset": "Victor arm gripping flashlight + attached light beam",
            "active_joints": ["arm_left", "wrist_prop", "prop_beam"],
        }
    ]

    # Artist cannot author acting direction (strict role boundary)
    with pytest.raises(PermissionError):
        dispatch_agent_tool(
            repo,
            "save_acting_direction",
            {"episode_id": episode["id"], "scenes": plan, "role": "artist"},
        )

    # Acting Director saves valid plan
    saved = dispatch_agent_tool(
        repo,
        "save_acting_direction",
        {
            "episode_id": episode["id"],
            "scenes": plan,
            "summary": "Keep Victor restrained; rig flashlight aim only.",
            "role": "acting_director",
        },
    )
    assert saved["scene_count"] == 1

    # Artist reads acting direction directly and via get_episode_context
    fetched = dispatch_agent_tool(repo, "get_acting_direction", {"episode_id": episode["id"]})
    assert fetched["summary"] == "Keep Victor restrained; rig flashlight aim only."
    assert fetched["scenes"][0]["rig_mode"] == "purposeful_prop_action"

    ctx = dispatch_agent_tool(repo, "get_episode_context", {"episode_id": episode["id"]})
    assert ctx["acting_direction"]["scenes"][0]["active_joints"] == ["arm_left", "wrist_prop", "prop_beam"]


def test_task_handoff_chain_includes_acting_director_and_qc_reroute(repo, episode) -> None:
    t_dir = repo.create_task(role="director", kind="storyboard", payload={}, episode_id=episode["id"])
    t_act = repo.create_task(
        role="acting_director",
        kind="acting_direction",
        payload={},
        episode_id=episode["id"],
        parent_task_id=t_dir["id"],
    )
    t_art = repo.create_task(
        role="artist",
        kind="paint_and_spec",
        payload={},
        episode_id=episode["id"],
        parent_task_id=t_act["id"],
    )
    assert t_act["role"] == "acting_director"
    assert t_art["parent_task_id"] == t_act["id"]

    # QC can route a bad-rigging failure straight back to acting_director
    verdict = {
        "scores": {"acting": 5.0},
        "overall": 6.5,
        "verdict": "fail",
        "failing_scenes": [
            {
                "scene_number": 1,
                "route_to": "acting_director",
                "reason": "Human character walked unnaturally; remove walk rig.",
            }
        ],
        "evidence": [],
    }
    report = repo.save_qc_verdict(episode["id"], verdict, role="qc")
    assert report["failing_scenes"][0]["route_to"] == "acting_director"
