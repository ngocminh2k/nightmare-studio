"""Tests for app.qc_rubric — machine-readable form of the PO-approved QC rubric.

The rubric itself lives in docs/product/agents/qc.md §4 (D-75, R-QC-01).
These tests lock the module to that document: axis keys, anchor wording,
the Evidence Rule, the pass threshold and the routing table.
"""

from __future__ import annotations

import re
from pathlib import Path

import pytest

from app.qc_rubric import (
    AXES,
    PASS_THRESHOLD,
    Axis,
    FailingScene,
    RubricAxis,
    RubricVerdict,
    Verdict,
    assert_valid_verdict,
    missing_evidence_requirements,
    overall_score,
    route_for_dimension,
    validate_verdict,
)

QC_MD = Path(__file__).resolve().parents[1] / "docs" / "product" / "agents" / "qc.md"

EXPECTED_KEYS = ["hook", "consistency", "visual", "pacing", "retention"]
EXPECTED_ROUTES = {
    "hook": "narrator",
    "consistency": "narrator",
    "retention": "narrator",
    "pacing": "director",
    "visual": "artist",
}


def _qc_md_text() -> str:
    return QC_MD.read_text(encoding="utf-8")


def _qc_md_axis_names() -> list[str]:
    """Axis display names in the order they appear in the qc.md §4.2 table."""
    names: list[str] = []
    for line in _qc_md_text().splitlines():
        match = re.match(r"^\|\s*\*\*\d\*\*\s*\|", line)
        if not match:
            continue
        cells = [cell.strip() for cell in line.strip().strip("|").split("|")]
        names.append(cells[1].strip("*"))
    return names


def _valid_payload() -> dict:
    return {
        "episode_id": "ep-123",
        "scores": {"hook": 8.5, "consistency": 6, "visual": 8, "pacing": 7, "retention": 8},
        "overall": 7.5,
        "verdict": "fail",
        "failing_scenes": [
            {
                "scene_number": 47,
                "dimension": "consistency",
                "score": 4,
                "reason": "Lan nói chưa từng xuống hầm — mâu thuẫn digest tập trước, scene 31",
                "route_to": "narrator",
            }
        ],
        "evidence": ["scene 47 — Lan nói chưa từng xuống hầm"],
    }


# ---------------------------------------------------------------------------
# The rubric content is transcribed from qc.md §4.2
# ---------------------------------------------------------------------------


def test_axis_keys_match_the_qc_rubric():
    assert [axis.key for axis in AXES] == EXPECTED_KEYS
    assert [axis.key for axis in AXES] == [member.value for member in RubricAxis]


def test_axis_display_names_and_order_match_qc_md():
    assert [axis.name for axis in AXES] == _qc_md_axis_names()


def test_every_axis_declares_the_four_anchor_levels():
    for axis in AXES:
        assert set(axis.anchors) == {10, 7, 4, 0}, axis.key


def test_anchor_text_appears_verbatim_in_qc_md():
    text = _qc_md_text()
    for axis in AXES:
        for level, anchor in axis.anchors.items():
            assert anchor, f"{axis.key}@{level} anchor is empty"
            assert anchor in text, f"{axis.key}@{level} anchor is not verbatim in qc.md"


def test_axis_question_appears_verbatim_in_qc_md():
    text = _qc_md_text()
    for axis in AXES:
        assert axis.question in text, f"{axis.key} question is not verbatim in qc.md"


def test_axes_are_immutable():
    axis = AXES[0]
    with pytest.raises(Exception):
        axis.key = "other"  # type: ignore[misc]


# ---------------------------------------------------------------------------
# Scoring
# ---------------------------------------------------------------------------


def test_overall_score_is_the_average_of_the_five_axes():
    scores = {"hook": 8.5, "consistency": 6, "visual": 8, "pacing": 7, "retention": 8}
    assert overall_score(scores) == 7.5


def test_overall_score_is_rounded_to_two_decimals():
    scores = {"hook": 9, "consistency": 9, "visual": 9, "pacing": 9, "retention": 8.5}
    assert overall_score(scores) == 8.9


def test_overall_score_requires_every_axis():
    with pytest.raises(ValueError):
        overall_score({"hook": 8})


def test_overall_score_ignores_unknown_keys():
    scores = {"hook": 8, "consistency": 8, "visual": 8, "pacing": 8, "retention": 8}
    assert overall_score({**scores, "storytelling": 2}) == 8.0


def test_pass_threshold_is_eight():
    assert PASS_THRESHOLD == 8.0


def test_overall_of_exactly_eight_passes():
    scores = {"hook": 8, "consistency": 8, "visual": 8, "pacing": 8, "retention": 8}
    payload = _valid_payload()
    payload.update(
        scores=scores,
        overall=8.0,
        verdict="pass",
        failing_scenes=[],
        evidence=[],
    )
    assert validate_verdict(payload) == []
    assert Verdict(payload["verdict"]) is Verdict.PASS


def test_overall_of_seven_point_nine_fails():
    scores = {"hook": 7.5, "consistency": 8, "visual": 8, "pacing": 8, "retention": 8.5}
    payload = _valid_payload()
    payload.update(scores=scores, overall=7.9, verdict="fail")
    violations = validate_verdict(payload)
    assert any("overall" in v for v in violations)


# ---------------------------------------------------------------------------
# Evidence Rule (qc.md §4.3)
# ---------------------------------------------------------------------------


def test_axis_below_eight_without_evidence_is_a_violation():
    scores = {"hook": 7.5, "consistency": 8, "visual": 8, "pacing": 8, "retention": 8}
    payload = _valid_payload()
    payload.update(scores=scores, overall=7.9, verdict="fail", evidence=[])
    violations = validate_verdict(payload)
    assert any("hook" in v and "evidence" in v for v in violations)


def test_axis_below_eight_with_evidence_is_not_a_violation():
    scores = {"hook": 7.5, "consistency": 8, "visual": 8, "pacing": 8, "retention": 8}
    payload = _valid_payload()
    payload.update(
        scores=scores,
        overall=7.9,
        verdict="fail",
        evidence=["scene 12 — mở đầu lơ lửng, không có gì xảy ra"],
    )
    assert validate_verdict(payload) == []


def test_missing_evidence_requirements_lists_the_offending_axes():
    scores = {"hook": 7.5, "consistency": 7, "visual": 8, "pacing": 8, "retention": 8}
    assert missing_evidence_requirements(scores, []) == ["hook", "consistency"]
    assert missing_evidence_requirements(scores, ["scene 12 — abc"]) == []
    assert (
        missing_evidence_requirements({"hook": 8, "consistency": 8, "visual": 8, "pacing": 8, "retention": 8}, []) == []
    )


def test_evidence_tagged_for_another_axis_does_not_cover_a_different_axis():
    scores = {"hook": 7.5, "consistency": 8, "visual": 8, "pacing": 8, "retention": 8}
    assert missing_evidence_requirements(scores, ["consistency: scene 3 — lệch canon"]) == ["hook"]


# ---------------------------------------------------------------------------
# Routing (qc.md §4.5, D-90)
# ---------------------------------------------------------------------------


@pytest.mark.parametrize("dimension,expected", sorted(EXPECTED_ROUTES.items()))
def test_route_for_dimension_targets_the_owning_role(dimension, expected):
    assert route_for_dimension(dimension) == expected


def test_route_for_dimension_rejects_unknown_dimensions():
    with pytest.raises(ValueError):
        route_for_dimension("orchestrator")


def test_route_for_dimension_rejects_orchestrator():
    with pytest.raises(ValueError):
        route_for_dimension("orchestrator")


# ---------------------------------------------------------------------------
# Validation
# ---------------------------------------------------------------------------


def test_valid_payload_has_no_violations():
    assert validate_verdict(_valid_payload()) == []


def test_unknown_axis_key_is_a_violation():
    payload = _valid_payload()
    payload["scores"]["storytelling"] = 9
    violations = validate_verdict(payload)
    assert any("storytelling" in v and "unknown axis" in v for v in violations)


def test_missing_axis_is_a_violation():
    payload = _valid_payload()
    del payload["scores"]["pacing"]
    violations = validate_verdict(payload)
    assert any("pacing" in v and "missing axis" in v for v in violations)


def test_score_out_of_range_is_a_violation():
    payload = _valid_payload()
    payload["scores"]["hook"] = 11
    violations = validate_verdict(payload)
    assert any("hook" in v and "0-10" in v for v in violations)


def test_score_not_a_half_multiple_is_a_violation():
    payload = _valid_payload()
    payload["scores"]["hook"] = 8.3
    violations = validate_verdict(payload)
    assert any("hook" in v and "multiple of 0.5" in v for v in violations)


def test_half_scores_are_accepted():
    payload = _valid_payload()
    payload["scores"]["hook"] = 8.5
    payload["scores"]["consistency"] = 7.5
    payload["overall"] = 7.8
    payload["verdict"] = "fail"
    payload["evidence"] = ["scene 47 — lệch canon"]
    assert validate_verdict(payload) == []


def test_inconsistent_overall_is_a_violation():
    payload = _valid_payload()
    payload["overall"] = 9.9
    violations = validate_verdict(payload)
    assert any("overall" in v for v in violations)


def test_verdict_inconsistent_with_threshold_is_a_violation():
    payload = _valid_payload()
    payload["overall"] = 9.0
    payload["verdict"] = "fail"
    violations = validate_verdict(payload)
    assert any("verdict" in v for v in violations)


def test_unknown_verdict_value_is_a_violation():
    payload = _valid_payload()
    payload["verdict"] = "maybe"
    violations = validate_verdict(payload)
    assert any("verdict" in v for v in violations)


def test_failing_scene_with_orchestrator_route_is_a_violation():
    payload = _valid_payload()
    payload["failing_scenes"][0]["route_to"] = "orchestrator"
    violations = validate_verdict(payload)
    assert any("route_to" in v for v in violations)


def test_failing_scene_with_unknown_dimension_is_a_violation():
    payload = _valid_payload()
    payload["failing_scenes"][0]["dimension"] = "sound"
    violations = validate_verdict(payload)
    assert any("sound" in v and "dimension" in v for v in violations)


def test_fail_verdict_without_failing_scenes_is_a_violation():
    payload = _valid_payload()
    payload["failing_scenes"] = []
    violations = validate_verdict(payload)
    assert any("failing_scenes" in v for v in violations)


def test_pass_verdict_with_failing_scene_below_eight_is_a_violation():
    payload = _valid_payload()
    payload.update(
        scores={"hook": 8, "consistency": 8, "visual": 8, "pacing": 8, "retention": 8},
        overall=8.0,
        verdict="pass",
        failing_scenes=[
            {
                "scene_number": 3,
                "dimension": "hook",
                "score": 4,
                "reason": "mở đầu lơ lửng",
                "route_to": "narrator",
            }
        ],
        evidence=["scene 3 — mở đầu lơ lửng"],
    )
    violations = validate_verdict(payload)
    assert any("pass" in v for v in violations)


def test_pass_verdict_may_list_a_failing_scene_scoring_at_least_eight():
    payload = _valid_payload()
    payload.update(
        scores={"hook": 8, "consistency": 8, "visual": 8, "pacing": 8, "retention": 8},
        overall=8.0,
        verdict="pass",
        failing_scenes=[
            {
                "scene_number": 3,
                "dimension": "hook",
                "score": 8,
                "reason": "hook hơi chung chung",
                "route_to": "narrator",
            }
        ],
        evidence=[],
    )
    assert validate_verdict(payload) == []


def test_missing_episode_id_is_a_violation():
    payload = _valid_payload()
    del payload["episode_id"]
    violations = validate_verdict(payload)
    assert any("episode_id" in v for v in violations)


def test_missing_required_field_is_a_violation():
    payload = _valid_payload()
    del payload["evidence"]
    violations = validate_verdict(payload)
    assert any("evidence" in v for v in violations)


def test_non_mapping_payload_is_a_violation():
    violations = validate_verdict(["not", "a", "dict"])  # type: ignore[arg-type]
    assert violations


def test_assert_valid_verdict_raises_with_every_violation():
    payload = _valid_payload()
    payload["scores"]["hook"] = 42
    payload["verdict"] = "maybe"
    with pytest.raises(ValueError) as excinfo:
        assert_valid_verdict(payload)
    message = str(excinfo.value)
    assert "hook" in message
    assert "verdict" in message


def test_assert_valid_verdict_passes_for_a_valid_payload():
    assert_valid_verdict(_valid_payload())


# ---------------------------------------------------------------------------
# Verdict serialisation
# ---------------------------------------------------------------------------


def test_verdict_round_trip():
    payload = _valid_payload()
    verdict = RubricVerdict.from_dict(payload)
    assert verdict.episode_id == "ep-123"
    assert verdict.verdict == "fail"
    assert verdict.overall == 7.5
    assert verdict.failing_scenes[0].scene_number == 47
    assert verdict.failing_scenes[0].route_to == "narrator"
    assert verdict.to_dict() == payload


def test_to_dict_shape_matches_the_qc_md_example():
    payload = _valid_payload()
    result = RubricVerdict.from_dict(payload).to_dict()
    assert set(result) == {
        "episode_id",
        "scores",
        "overall",
        "verdict",
        "failing_scenes",
        "evidence",
    }
    assert set(result["failing_scenes"][0]) == {
        "scene_number",
        "dimension",
        "score",
        "reason",
        "route_to",
    }


def test_from_dict_rejects_a_malformed_payload():
    with pytest.raises(ValueError):
        RubricVerdict.from_dict({"episode_id": "ep-1"})


def test_failing_scene_to_dict():
    scene = FailingScene(
        scene_number=1,
        dimension="pacing",
        score=5.0,
        reason="nhịp đều",
        route_to="director",
    )
    assert scene.to_dict() == {
        "scene_number": 1,
        "dimension": "pacing",
        "score": 5.0,
        "reason": "nhịp đều",
        "route_to": "director",
    }


def test_axis_dataclass_is_exported():
    axis = Axis(key="x", name="n", question="q", anchors={10: "a"})
    assert axis.key == "x"


def test_non_numeric_score_is_a_violation():
    payload = _valid_payload()
    payload["scores"]["hook"] = "8"
    violations = validate_verdict(payload)
    assert any("hook" in v and "must be a number" in v for v in violations)


def test_boolean_score_is_a_violation():
    payload = _valid_payload()
    payload["scores"]["hook"] = True
    violations = validate_verdict(payload)
    assert any("hook" in v and "must be a number" in v for v in violations)


def test_non_numeric_overall_is_a_violation():
    payload = _valid_payload()
    payload["overall"] = "7.5"
    violations = validate_verdict(payload)
    assert any("overall" in v for v in violations)


def test_scores_must_be_an_object():
    payload = _valid_payload()
    payload["scores"] = ["8"]
    violations = validate_verdict(payload)
    assert any("scores" in v for v in violations)


def test_failing_scenes_must_be_a_list():
    payload = _valid_payload()
    payload["failing_scenes"] = {}
    violations = validate_verdict(payload)
    assert any("failing_scenes" in v for v in violations)


def test_failing_scene_entries_must_be_objects():
    payload = _valid_payload()
    payload["failing_scenes"] = ["scene 47"]
    violations = validate_verdict(payload)
    assert any("failing_scenes[0]" in v for v in violations)


def test_failing_scene_score_must_be_a_number():
    payload = _valid_payload()
    payload["failing_scenes"][0]["score"] = "4"
    violations = validate_verdict(payload)
    assert any("failing_scenes[0].score" in v for v in violations)


def test_failing_scene_number_must_be_an_integer():
    payload = _valid_payload()
    payload["failing_scenes"][0]["scene_number"] = "47"
    violations = validate_verdict(payload)
    assert any("scene_number" in v for v in violations)


def test_failing_scene_reason_is_required():
    payload = _valid_payload()
    payload["failing_scenes"][0]["reason"] = "  "
    violations = validate_verdict(payload)
    assert any("reason" in v for v in violations)


def test_evidence_must_be_a_list_of_strings():
    payload = _valid_payload()
    payload["evidence"] = [42]
    violations = validate_verdict(payload)
    assert any("evidence" in v for v in violations)


def test_failing_scene_from_dict_rejects_a_malformed_payload():
    with pytest.raises(ValueError):
        FailingScene.from_dict({"scene_number": 1})
