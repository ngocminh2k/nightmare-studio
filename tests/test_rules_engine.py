"""Tests for the rules engine (config/rules/*.yaml -> findings -> decision).

Contract (PLATFORM_ARCHITECTURE §3.2): a rule's `when` is the VIOLATION condition.
`when` holds ⇒ one Finding. `when` does not hold ⇒ nothing happens.

The engine is pure: same config + same context ⇒ same findings, no I/O beyond the
optional file ops. RED first per CODING_STANDARDS.md §1.
"""

from __future__ import annotations

import json
import shutil
import textwrap
from datetime import datetime, timezone
from pathlib import Path

import pytest

from app.platform.config_loader import clear_config_cache, load_config
from app.platform.rules import Decision, Finding, Policy, RuleSet

CONFIG_ROOT = Path(__file__).resolve().parents[1] / "config"


@pytest.fixture(autouse=True)
def fresh_cache():
    clear_config_cache()
    yield
    clear_config_cache()


@pytest.fixture
def repo_config():
    return load_config(CONFIG_ROOT)


@pytest.fixture
def repo_rules(repo_config) -> RuleSet:
    return RuleSet.load(repo_config)


def build_config(tmp_path: Path, rules_yaml: str):
    """Copy the real config tree and replace its rules with the given document."""
    root = tmp_path / "config"
    shutil.copytree(CONFIG_ROOT, root)
    for existing in (root / "rules").glob("*.yaml"):
        existing.unlink()
    (root / "rules" / "test.yaml").write_text(textwrap.dedent(rules_yaml).strip() + "\n", encoding="utf-8")
    return load_config(root)


def build_rules(tmp_path: Path, rules_yaml: str, **kwargs) -> RuleSet:
    return RuleSet.load(build_config(tmp_path, rules_yaml), **kwargs)


def single_rule(
    when: str,
    *,
    severity: str = "block",
    stage: str = "test",
    scope: str = "project",
    extra: str = "",
) -> str:
    """Render a one-rule document; ``when`` is the already-indented violation block."""
    return (
        "version: 1\n"
        "rules:\n"
        "  - id: TEST-001\n"
        f"    stage: {stage}\n"
        f"    scope: {scope}\n"
        f"    severity: {severity}\n"
        "    enabled: true\n"
        '    rationale: "unit test"\n'
        '    message: "test rule fired"\n'
        f"{extra}"
        "    when:\n"
        f"{when}"
    )


def one_rule(tmp_path: Path, when: str, **kwargs) -> RuleSet:
    return build_rules(tmp_path, single_rule(when, **kwargs))


# ---------------------------------------------------------------------------
# Token matching must not match substrings (validation.py:56 taught us this)
# ---------------------------------------------------------------------------


def test_token_matching_respects_word_boundaries(tmp_path: Path):
    rules = one_rule(tmp_path, "      field: prompt\n      op: contains_any\n      tokens: [victor]\n")
    # "victorian" is not a mention of Victor ⇒ the violation must NOT fire.
    assert rules.evaluate("test", {"prompt": "a victorian manor at dusk"}) == []
    assert len(rules.evaluate("test", {"prompt": "Victor Kane steps inside"})) == 1


def test_hyphenated_tokens_match_as_words(tmp_path: Path):
    rules = one_rule(tmp_path, "      field: motion_prompt\n      op: contains_any\n      tokens: [close-up]\n")
    assert len(rules.evaluate("test", {"motion_prompt": "a slow close-up on the ring"})) == 1
    assert rules.evaluate("test", {"motion_prompt": "a closed-up room"}) == []


def test_contains_none_fires_when_every_token_is_absent(tmp_path: Path):
    rules = one_rule(tmp_path, "      field: prompt\n      op: contains_none\n      tokens: [crimson, gore]\n")
    assert rules.evaluate("test", {"prompt": "crimson light"}) == []
    assert len(rules.evaluate("test", {"prompt": "amber lantern light"})) == 1


def test_missing_any_token_fires_when_every_token_is_absent(tmp_path: Path):
    rules = one_rule(tmp_path, "      field: motion_prompt\n      op: missing_any_token\n      tokens: [slow, push, pan]\n")
    assert rules.evaluate("test", {"motion_prompt": "slow push in"}) == []
    assert rules.evaluate("test", {"motion_prompt": "the room breathes"})[0].rule_id == "TEST-001"


# ---------------------------------------------------------------------------
# Length, regex, enum, numeric, file ops
# ---------------------------------------------------------------------------


@pytest.mark.parametrize(
    ("op", "limit", "violating", "clean"),
    [
        # `when` is the VIOLATION condition, so each op fires on its "true" side.
        ("min_chars", 5, "abcdef", "abc"),
        ("max_chars", 10, "short", "way too many characters"),
        ("min_chars_exceeded", 3, "abcdef", "abc"),
        ("min_words", 3, "three words here", "two words"),
        ("max_words", 2, "two words", "way too many words"),
    ],
)
def test_length_ops(tmp_path: Path, op: str, limit: int, violating: str, clean: str):
    rules = one_rule(tmp_path, f"      field: text\n      op: {op}\n      value: {limit}\n")
    assert len(rules.evaluate("test", {"text": violating})) == 1
    assert rules.evaluate("test", {"text": clean}) == []


@pytest.mark.parametrize(
    ("op", "limit", "violating", "clean"),
    [
        ("numeric_gte", 8.0, 8.5, 7.99),
        ("numeric_lte", 10.0, 10.0, 10.5),
        ("numeric_lt", 8.0, 7.99, 8.0),
        ("numeric_gt", 8.0, 8.5, 8.0),
    ],
)
def test_numeric_ops(tmp_path: Path, op: str, limit: float, violating: float, clean: float):
    rules = one_rule(tmp_path, f"      field: score\n      op: {op}\n      value: {limit}\n")
    assert len(rules.evaluate("test", {"score": violating})) == 1
    assert rules.evaluate("test", {"score": clean}) == []


def test_numeric_op_cannot_prove_a_violation_from_a_missing_value(tmp_path: Path):
    rules = one_rule(tmp_path, "      field: avg\n      op: numeric_lt\n      value: 8.0\n")
    assert rules.evaluate("test", {}) == []
    assert rules.evaluate("test", {"avg": "not a number"}) == []
    finding = rules.evaluate("test", {"avg": 3.0})[0]
    assert finding.evidence["matched"][0]["observed"] == 3.0


def test_regex_is_case_insensitive_by_default(tmp_path: Path):
    rules = one_rule(tmp_path, "      field: prompt\n      op: regex\n      pattern: '\\bvictor\\b'\n")
    assert len(rules.evaluate("test", {"prompt": "VICTOR KANE"})) == 1
    assert rules.evaluate("test", {"prompt": "victorian"}) == []


def test_regex_not_fires_when_the_pattern_is_absent(tmp_path: Path):
    rules = one_rule(
        tmp_path,
        "      field: prompt\n      op: regex_not\n      pattern: 'STYLE LOCK'\n      case_sensitive: true\n",
    )
    assert len(rules.evaluate("test", {"prompt": "style lock missing"})) == 1
    assert rules.evaluate("test", {"prompt": "STYLE LOCK present"}) == []


def test_enum_allowed(tmp_path: Path):
    rules = one_rule(
        tmp_path,
        "      field: shot_type\n      op: enum_allowed\n      allowed: [character_portrait, wide_establishing]\n",
    )
    assert rules.evaluate("test", {"shot_type": "character_portrait"}) == []
    finding = rules.evaluate("test", {"shot_type": "moon_closeup"})[0]
    assert finding.evidence["matched"][0]["observed"] == "moon_closeup"
    assert finding.evidence["matched"][0]["allowed"] == ["character_portrait", "wide_establishing"]


def test_file_exists(tmp_path: Path):
    payload = tmp_path / "clip.mp4"
    payload.write_bytes(b"x" * 32)
    rules = one_rule(tmp_path, "      field: video_path\n      op: file_exists\n")
    assert rules.evaluate("test", {"video_path": str(payload)}) == []
    finding = rules.evaluate("test", {"video_path": str(tmp_path / "nope.mp4")})[0]
    assert finding.evidence["matched"][0]["op"] == "file_exists"


def test_file_min_bytes(tmp_path: Path):
    small = tmp_path / "small.mp4"
    small.write_bytes(b"x")
    rules = one_rule(tmp_path, "      field: video_path\n      op: file_min_bytes\n      value: 16\n")
    finding = rules.evaluate("test", {"video_path": str(small)})[0]
    assert finding.evidence["matched"][0]["observed"] == 1

    big = tmp_path / "big.mp4"
    big.write_bytes(b"x" * 64)
    assert rules.evaluate("test", {"video_path": str(big)}) == []


# ---------------------------------------------------------------------------
# Combinators
# ---------------------------------------------------------------------------


def test_all_of_any_of_not_nesting(tmp_path: Path):
    rules = one_rule(
        tmp_path,
        "      all_of:\n"
        "        - any_of:\n"
        "            - {field: prompt, op: contains_any, tokens: [victor]}\n"
        "            - {field: prompt, op: contains_any, tokens: [investigator]}\n"
        "        - any_of:\n"
        "            - {field: prompt, op: contains_none, tokens: [reference image]}\n"
        "            - {field: prompt, op: contains_none, tokens: [coat]}\n",
    )
    # nobody named -> no violation
    assert rules.evaluate("test", {"prompt": "an empty hallway"}) == []
    # named + full spec -> no violation
    assert rules.evaluate("test", {"prompt": "Victor in a coat with reference image"}) == []
    # named but missing both -> violation
    findings = rules.evaluate("test", {"prompt": "Victor and nothing else"})
    assert len(findings) == 1
    ops = {entry["op"] for entry in findings[0].evidence["matched"]}
    assert "contains_any" in ops and "contains_none" in ops


def test_not_combinator(tmp_path: Path):
    rules = one_rule(
        tmp_path,
        "      not_:\n"
        "        field: prompt\n"
        "        op: regex\n"
        "        pattern: 'STYLE LOCK'\n",
    )
    assert len(rules.evaluate("test", {"prompt": "no style marker"})) == 1
    assert rules.evaluate("test", {"prompt": "STYLE LOCK present"}) == []


# ---------------------------------------------------------------------------
# enabled / stage / scope / expiry / overrides
# ---------------------------------------------------------------------------


def test_disabled_rule_is_skipped(tmp_path: Path):
    rules = build_rules(
        tmp_path,
        single_rule("      field: prompt\n      op: min_chars_exceeded\n      value: 10\n").replace(
            "    enabled: true", "    enabled: false"
        ),
    )
    assert rules.rules == ()
    assert rules.evaluate("test", {"prompt": "a prompt far longer than ten characters"}) == []


def test_rule_for_another_stage_is_ignored(tmp_path: Path):
    rules = one_rule(tmp_path, "      field: prompt\n      op: min_chars_exceeded\n      value: 10\n")
    long_prompt = {"prompt": "a prompt far longer than ten characters"}
    assert rules.evaluate("storyboard", long_prompt) == []
    assert len(rules.evaluate("test", long_prompt)) == 1


def test_stage_list_applies_to_each_stage(tmp_path: Path):
    rules = build_rules(
        tmp_path,
        single_rule("      field: prompt\n      op: min_chars_exceeded\n      value: 10\n").replace(
            "    stage: test", "    stage: [image, video]"
        ),
    )
    long_prompt = {"prompt": "a prompt far longer than ten characters"}
    assert len(rules.evaluate("image", long_prompt)) == 1
    assert len(rules.evaluate("video", long_prompt)) == 1
    assert rules.evaluate("audio", long_prompt) == []


def test_expired_rule_is_skipped_and_reported(tmp_path: Path):
    rules = build_rules(
        tmp_path,
        single_rule("      field: prompt\n      op: min_chars_exceeded\n      value: 10\n").replace(
            "    scope: project", "    scope: project\n    expires_at: '2020-01-01'"
        ),
    )
    assert rules.rules == ()
    assert any("TEST-001" in warning and "expired" in warning.lower() for warning in rules.warnings)
    assert rules.evaluate("test", {"prompt": "a prompt far longer than ten characters"}) == []


def test_future_expiry_keeps_the_rule(tmp_path: Path):
    rules = build_rules(
        tmp_path,
        single_rule("      field: prompt\n      op: min_chars_exceeded\n      value: 10\n").replace(
            "    scope: project", "    scope: project\n    expires_at: '2999-01-01'"
        ),
    )
    assert len(rules.rules) == 1
    assert rules.evaluate("test", {"prompt": "short"}) == []


def test_expiry_uses_the_injected_clock(tmp_path: Path):
    config = build_config(
        tmp_path,
        single_rule("      field: prompt\n      op: min_chars_exceeded\n      value: 10\n").replace(
            "    scope: project", "    scope: project\n    expires_at: '2026-06-30T23:59:59+00:00'"
        ),
    )
    before = RuleSet.load(config, now=datetime(2026, 6, 1, tzinfo=timezone.utc))
    after = RuleSet.load(config, now=datetime(2026, 7, 1, tzinfo=timezone.utc))
    assert len(before.rules) == 1
    assert after.rules == ()


def test_project_override_changes_severity(tmp_path: Path):
    rules = build_rules(
        tmp_path,
        single_rule("      field: prompt\n      op: min_chars_exceeded\n      value: 10\n"),
        overrides={"TEST-001": {"severity": "log"}},
    )
    findings = rules.evaluate("test", {"prompt": "a prompt far longer than ten characters"})
    assert findings[0].severity == "log"
    assert Policy().decide(findings).allow is True


def test_project_override_can_disable_a_rule(tmp_path: Path):
    rules = build_rules(
        tmp_path,
        single_rule("      field: prompt\n      op: min_chars_exceeded\n      value: 10\n"),
        overrides={"TEST-001": {"enabled": False}},
    )
    assert rules.evaluate("test", {"prompt": "a prompt far longer than ten characters"}) == []
    assert any("TEST-001" in warning for warning in rules.warnings)


def test_global_rule_cannot_be_overridden(tmp_path: Path):
    rules = build_rules(
        tmp_path,
        single_rule("      field: prompt\n      op: min_chars_exceeded\n      value: 10\n", scope="global"),
        overrides={"TEST-001": {"enabled": False, "severity": "log"}},
    )
    assert len(rules.evaluate("test", {"prompt": "a prompt far longer than ten characters"})) == 1
    assert any("global" in warning for warning in rules.warnings)


def test_unknown_override_id_is_reported(tmp_path: Path):
    rules = build_rules(
        tmp_path,
        single_rule("      field: prompt\n      op: min_chars_exceeded\n      value: 10\n"),
        overrides={"NOPE-404": {"enabled": False}},
    )
    assert any("NOPE-404" in warning for warning in rules.warnings)


def test_override_cannot_rewrite_the_condition(tmp_path: Path):
    from app.platform.config_loader import ConfigError

    with pytest.raises(ConfigError):
        build_rules(
            tmp_path,
            single_rule("      field: prompt\n      op: min_chars_exceeded\n      value: 10\n"),
            overrides={"TEST-001": {"when": {"op": "contains_any", "tokens": ["x"]}}},
        )


# ---------------------------------------------------------------------------
# Finding / Decision contract
# ---------------------------------------------------------------------------


def test_finding_shape_and_json_evidence(repo_rules: RuleSet):
    finding = repo_rules.evaluate("storyboard", {"motion_prompt": "the hallway is still"})[0]
    assert isinstance(finding, Finding)
    assert finding.rule_id == "MOTION-001-camera-language"
    assert finding.severity == "warn"
    assert finding.message
    evidence = json.loads(json.dumps(finding.evidence))
    assert evidence["rule_file"].endswith("motion_prompt.yaml")
    assert evidence["stage"] == "storyboard"
    assert evidence["matched"][0]["op"] == "missing_any_token"
    assert finding.as_dict()["rule_id"] == finding.rule_id


def test_evaluation_is_deterministic(repo_rules: RuleSet):
    context = {"motion_prompt": "x" * 700, "prompt": "Victor in the dark", "avg": 3.0}
    first = repo_rules.evaluate("storyboard", context)
    second = repo_rules.evaluate("storyboard", context)
    assert [(f.rule_id, f.severity, f.message) for f in first] == [(f.rule_id, f.severity, f.message) for f in second]
    assert json.dumps([f.as_dict() for f in first], sort_keys=True) == json.dumps(
        [f.as_dict() for f in second], sort_keys=True
    )
    assert [f.rule_id for f in repo_rules.evaluate("image", context)] == ["CHAR-001-reference-identity"]


def test_findings_are_ordered_by_rule_id(repo_rules: RuleSet):
    findings = repo_rules.evaluate("storyboard", {"motion_prompt": "x" * 700})
    # 700 chars, no camera token: both motion rules fire, in id order.
    assert [finding.rule_id for finding in findings] == [
        "MOTION-001-camera-language",
        "MOTION-002-max-chars",
    ]


def test_policy_blocks_on_block_findings():
    blocking = Finding(rule_id="A", severity="block", message="no", evidence={})
    warning = Finding(rule_id="B", severity="warn", message="eh", evidence={})
    informational = Finding(rule_id="C", severity="log", message="fyi", evidence={})

    decision = Policy().decide([blocking, warning, informational])
    assert isinstance(decision, Decision)
    assert decision.allow is False
    assert decision.blocking == (blocking,)
    assert decision.warnings == (warning, informational)
    assert decision.findings == (blocking, warning, informational)


def test_policy_allows_when_only_warn_and_log():
    decision = Policy().decide(
        [
            Finding(rule_id="B", severity="warn", message="eh", evidence={}),
            Finding(rule_id="C", severity="log", message="fyi", evidence={}),
        ]
    )
    assert decision.allow is True
    assert decision.blocking == ()
    assert len(decision.warnings) == 2


def test_policy_allows_on_empty_findings():
    decision = Policy().decide([])
    assert decision.allow is True
    assert decision.blocking == () and decision.warnings == ()


def test_policy_rejects_an_unknown_severity():
    with pytest.raises(ValueError):
        Policy(fail_on=("fatal",))


# ---------------------------------------------------------------------------
# Integration with the real config/rules/*
# ---------------------------------------------------------------------------


def test_motion_rule_warns_without_camera_language(repo_rules: RuleSet):
    findings = repo_rules.evaluate("storyboard", {"motion_prompt": "the corridor stretches away"})
    motion = [f for f in findings if f.rule_id == "MOTION-001-camera-language"]
    assert len(motion) == 1
    assert motion[0].severity == "warn"
    assert Policy().decide(findings).allow is True


def test_motion_rule_silent_when_camera_language_present(repo_rules: RuleSet):
    assert repo_rules.evaluate("storyboard", {"motion_prompt": "slow push-in on the door"}) == []


def test_motion_rule_ignores_empty_prompt(repo_rules: RuleSet):
    # An empty prompt is another gate's job (invariant), not this aesthetic policy.
    assert repo_rules.evaluate("storyboard", {"motion_prompt": ""}) == []


def test_motion_max_chars_blocks_over_650(repo_rules: RuleSet):
    findings = repo_rules.evaluate("storyboard", {"motion_prompt": "slow " + "x" * 700})
    blocking = [f for f in findings if f.severity == "block"]
    assert [f.rule_id for f in blocking] == ["MOTION-002-max-chars"]
    assert blocking[0].evidence["matched"][0]["observed"] == 705
    assert Policy().decide(findings).allow is False


def test_motion_max_chars_allows_exactly_650(repo_rules: RuleSet):
    assert repo_rules.evaluate("storyboard", {"motion_prompt": "slow " + "x" * 645}) == []
    assert repo_rules.evaluate("storyboard", {"motion_prompt": "slow " + "x" * 646}) != []


def test_character_rule_blocks_victor_without_reference_or_costume(repo_rules: RuleSet):
    findings = repo_rules.evaluate("image", {"prompt": "Victor Kane walks through the fog"})
    assert [f.rule_id for f in findings] == ["CHAR-001-reference-identity"]
    assert findings[0].severity == "block"
    assert Policy().decide(findings).allow is False


def test_character_rule_passes_with_reference_and_costume(repo_rules: RuleSet):
    prompt = (
        "Subject: Victor Kane, dark charcoal wool coat with black fur collar, silver ring, "
        "matching reference image identity."
    )
    assert repo_rules.evaluate("image", {"prompt": prompt}) == []


def test_character_rule_does_not_fire_on_victorian(repo_rules: RuleSet):
    assert repo_rules.evaluate("image", {"prompt": "a Victorian manor in the fog"}) == []


def test_character_rule_fires_on_investigator(repo_rules: RuleSet):
    findings = repo_rules.evaluate("image", {"prompt": "an investigator in the fog"})
    assert [f.rule_id for f in findings] == ["CHAR-001-reference-identity"]


def test_character_rule_reports_which_requirement_is_missing(repo_rules: RuleSet):
    findings = repo_rules.evaluate(
        "image", {"prompt": "Victor Kane, matching reference image identity, no clothing described"}
    )
    assert len(findings) == 1
    matched = findings[0].evidence["matched"]
    assert any(entry.get("tokens") == ["coat", "fur collar", "vest", "ring"] for entry in matched)


def test_quality_rule_boundary(repo_rules: RuleSet):
    assert repo_rules.evaluate("quality", {"avg": 8.0}) == []
    failing = repo_rules.evaluate("quality", {"avg": 7.99})
    assert [f.rule_id for f in failing] == ["QUALITY-001-pass-threshold"]
    assert Policy().decide(failing).allow is False


def test_decision_matches_the_old_hard_gate_for_a_realistic_episode(repo_rules: RuleSet):
    decision = Policy().decide(repo_rules.evaluate("storyboard", {"motion_prompt": "the room is silent and still"}))
    # Old code failed hard here; D-98 deliberately downgraded it to a warning.
    assert decision.allow is True
    assert [finding.rule_id for finding in decision.warnings] == ["MOTION-001-camera-language"]


# ---------------------------------------------------------------------------
# Field resolution / op coverage details
# ---------------------------------------------------------------------------


def test_dotted_field_paths_are_resolved(tmp_path: Path):
    rules = one_rule(tmp_path, "      field: scene.motion_prompt\n      op: min_chars_exceeded\n      value: 5\n")
    assert len(rules.evaluate("test", {"scene": {"motion_prompt": "slow push in on the door"}})) == 1
    assert rules.evaluate("test", {"scene": {"motion_prompt": "x"}}) == []
    assert rules.evaluate("test", {"scene": {}}) == []


def test_list_index_field_paths_are_resolved(tmp_path: Path):
    rules = one_rule(tmp_path, "      field: scenes.0.prompt\n      op: contains_any\n      tokens: [victor]\n")
    assert len(rules.evaluate("test", {"scenes": [{"prompt": "Victor waits"}]})) == 1
    assert rules.evaluate("test", {"scenes": [{"prompt": "nobody waits"}]}) == []
    assert rules.evaluate("test", {"scenes": []}) == []


def test_literal_subject_can_replace_a_field(tmp_path: Path):
    rules = one_rule(tmp_path, "      value: a victorian manor\n      op: contains_any\n      tokens: [victor]\n")
    assert rules.evaluate("test", {}) == []


def test_evidence_truncates_a_very_long_value(tmp_path: Path):
    rules = one_rule(tmp_path, "      field: prompt\n      op: missing_any_token\n      tokens: [slow]\n")
    finding = rules.evaluate("test", {"prompt": "y" * 500})[0]
    observed = finding.evidence["matched"][0]["observed"]
    assert observed.endswith("...")
    assert len(observed) <= 80


def test_unknown_pacing_category_raises(repo_config):
    with pytest.raises(KeyError):
        repo_config.pacing_keywords.has_word("text", "no_such_category")
