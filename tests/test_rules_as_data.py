"""Rules-as-data: the content rules live in `config/`, the code only evaluates them.

This file is the acceptance test for D-96 (rules-as-data) and D-98 (MOTION-001
downgraded to `warn`). It asserts three things:

1. **No content list is left in the code.** The four modules that used to hold
   keyword lists — ``app/validation.py``, ``app/nanobanana_prompt_rules.py``,
   ``app/systemone.py``, ``app/quality_gate.py`` — must contain no literal
   content vocabulary any more.
2. **The behaviour is unchanged.** Every rule that used to fire in code still
   fires through the engine, with the same severity, except MOTION-001 which
   D-98 deliberately downgraded from ``block`` to ``warn``.
3. **The data is really data.** Editing a YAML file changes the behaviour
   without touching a single line of Python (hot reload).

RED first per CODING_STANDARDS.md §1.
"""

from __future__ import annotations

import re
import shutil
import textwrap
from pathlib import Path

import pytest

from app.platform.config_loader import ConfigError, clear_config_cache, load_config
from app.platform.rules import (
    RuleSet,
    clear_ruleset_cache,
    findings_to_messages,
    load_rule_set,
)

REPO_ROOT = Path(__file__).resolve().parents[1]
CONFIG_ROOT = REPO_ROOT / "config"

#: The four modules that used to hold content keyword lists (D-96).
CODE_MODULES = (
    "app/validation.py",
    "app/nanobanana_prompt_rules.py",
    "app/systemone.py",
    "app/quality_gate.py",
)


@pytest.fixture(autouse=True)
def fresh_cache():
    clear_config_cache()
    clear_ruleset_cache()
    yield
    clear_config_cache()
    clear_ruleset_cache()


@pytest.fixture
def repo_config():
    return load_config(CONFIG_ROOT)


@pytest.fixture
def repo_rules(repo_config) -> RuleSet:
    return load_rule_set(CONFIG_ROOT)


def _source(rel_path: str) -> str:
    return (REPO_ROOT / rel_path).read_text(encoding="utf-8")


def _code_only(rel_path: str) -> str:
    """The module source with comment lines removed (prose is not a keyword list)."""
    return "\n".join(line for line in _source(rel_path).splitlines() if not line.strip().startswith("#"))


def _strip_docstrings(source: str) -> str:
    """Remove docstrings so prose mentioning a keyword is not a false positive."""
    without = re.sub(r'"""(?:.|\n)*?"""', '""', source)
    return re.sub(r"'''(?:.|\n)*?'''", "''", without)


# ---------------------------------------------------------------------------
# 1. Acceptance criterion: no content word list survives in the code
# ---------------------------------------------------------------------------

#: Every content token that used to be hardcoded, grouped by the module it lived in.
CONTENT_TOKENS: dict[str, tuple[str, ...]] = {
    "app/validation.py": (
        "victor",
        "investigator",
        "coat",
        "fur collar",
        "vest",
        "ring",
        "reference image",
        "slow",
        "camera",
        "push",
        "pull",
        "pan",
        "subtle",
        "dread",
        "cinematic",
        "cut",
        "shot",
        "angle",
        "whip",
        "rack",
        "focus",
        "drift",
        "track",
        "close-up",
        "zoom",
        "creep",
        "tilt",
        "dolly",
        "orbit",
        "reveal",
        "lock",
        "anchor",
        "rotate",
        "sweep",
    ),
    "app/nanobanana_prompt_rules.py": (
        "horror",
        "scream",
        "monster",
        "dread",
        "blood",
        "stab",
        "tension",
        "stalked",
        "whisper",
        "eerie",
        "ghost",
        "chase",
        "sprint",
        "investigator",
        "fur collar",
    ),
    "app/systemone.py": (
        "snapped",
        "lunged",
        "crashed",
        "doll",
        "stared",
        "mold",
        "silence",
        "portrait",
        "finger",
        "letter",
    ),
    "app/quality_gate.py": (
        "horror",
        "dread",
        "tension",
        "violence",
        "eerie",
        "shock",
    ),
}


@pytest.mark.parametrize("module", CODE_MODULES)
def test_no_content_keyword_list_survives_in_the_code(module: str):
    """D-96 acceptance criterion: grep must find 0 content lists in the code.

    The tokens are checked as *string literals*, so prose in a docstring that
    merely mentions a word is not a false positive.
    """
    code = _code_only(module)
    for token in CONTENT_TOKENS[module]:
        assert f'"{token}"' not in code, f"{token!r} must live in config/, not in {module}"
        assert f"'{token}'" not in code, f"{token!r} must live in config/, not in {module}"


def test_validation_py_holds_no_assignment_of_a_content_list():
    """The old code assigned `cinematic_keywords` — that name must be gone."""
    for module in CODE_MODULES:
        assert "cinematic_keywords" not in _source(module)


def test_the_content_tokens_still_live_in_the_config_tree():
    """The other half of the contract: the data really is in `config/`."""
    text = "\n".join(path.read_text(encoding="utf-8") for path in CONFIG_ROOT.rglob("*.yaml"))
    for token in ("fur collar", "investigator", "close-up", "sprint", "silence"):
        assert token in text, f"{token!r} must be declared in config/"


# ---------------------------------------------------------------------------
# 2. The engine drives the behaviour
# ---------------------------------------------------------------------------


def test_image_prompt_rules_come_from_the_config(repo_rules: RuleSet):
    """A prompt without 16:9 / STYLE LOCK / lighting / palette trips 4 rules."""
    findings = repo_rules.evaluate("image_prompt", {"prompt": "a man in a room"})
    assert [finding.rule_id for finding in findings] == [
        "IMAGE-001-aspect-ratio",
        "IMAGE-002-style-lock",
        "IMAGE-003-lighting",
        "IMAGE-004-palette",
    ]
    assert all(finding.severity == "block" for finding in findings)


def test_image_prompt_rules_are_silent_for_a_compliant_prompt(repo_rules: RuleSet):
    prompt = "16:9 frame. STYLE LOCK: 2.5D dark comic-book illustration. Lighting: moonlight. Color palette: charcoal."
    assert repo_rules.evaluate("image_prompt", {"prompt": prompt}) == []


def test_character_rule_keeps_its_block_severity(repo_rules: RuleSet):
    """D-99: CHAR-001 stays `block` — a wrong identity ruins the whole episode."""
    findings = repo_rules.evaluate("image", {"prompt": "Victor Kane walks through the fog"})
    assert [finding.rule_id for finding in findings] == ["CHAR-001-reference-identity"]
    assert findings[0].severity == "block"


def test_motion_camera_rule_is_a_warning_not_a_block(repo_rules: RuleSet):
    """D-98: MOTION-001 hạ từ `block` xuống `warn`."""
    findings = repo_rules.evaluate("storyboard", {"motion_prompt": "the corridor stretches away"})
    motion = [finding for finding in findings if finding.rule_id == "MOTION-001-camera-language"]
    assert len(motion) == 1
    assert motion[0].severity == "warn"


def test_motion_max_chars_stays_a_block(repo_rules: RuleSet):
    """D-99: MOTION-002 giữ `block` — 5000 ký tự là trần hiện tại (PO chốt 2026-12-30)."""
    findings = repo_rules.evaluate("storyboard", {"motion_prompt": "slow " + "x" * 5001})
    blocking = [finding for finding in findings if finding.severity == "block"]
    assert [finding.rule_id for finding in blocking] == ["MOTION-002-max-chars"]


def test_quality_threshold_is_readable_from_the_rule(repo_rules: RuleSet):
    assert repo_rules.threshold("QUALITY-001-pass-threshold", op="numeric_lt", field="avg") == 8.0


def test_findings_to_messages_cites_the_rule_id(repo_rules: RuleSet):
    findings = repo_rules.evaluate("storyboard", {"motion_prompt": "the corridor stretches away"})
    messages = findings_to_messages(findings)
    assert len(messages) == 1
    assert "[MOTION-001-camera-language]" in messages[0]


# ---------------------------------------------------------------------------
# 3. The public entry points still behave the same
# ---------------------------------------------------------------------------


def test_validate_motion_prompt_no_longer_fails_hard_on_a_missing_camera_word():
    """D-98: a motion prompt without camera language warns, it does not fail."""
    from app.validation import validate_motion_prompt, validate_motion_prompt_warnings

    assert validate_motion_prompt("The room is very dark and quiet.") == []
    assert any("camera" in warning for warning in validate_motion_prompt_warnings("The room is very dark and quiet."))


def test_validate_motion_prompt_still_fails_on_the_length_limit():
    from app.validation import validate_motion_prompt

    prompt = "slow push-in " + "x" * 5001
    errors = validate_motion_prompt(prompt)
    # The wording is the original one from app/validation.py, with the measured
    # length interpolated from the evidence instead of baked into the message.
    assert any(f"Motion prompt length ({len(prompt)}) exceeds maximum 5000 characters." in error for error in errors)


def test_validate_motion_prompt_rejects_an_empty_prompt():
    from app.validation import validate_motion_prompt

    assert validate_motion_prompt("") == ["Motion prompt cannot be empty."]


def test_validate_image_prompt_still_requires_the_identity_for_a_named_character():
    from app.validation import validate_image_prompt

    prompt = (
        "16:9 frame. STYLE LOCK: 2.5D dark comic-book illustration. Lighting: moonlight. "
        "Color palette: charcoal. Victor stands in the corridor."
    )
    errors = validate_image_prompt(prompt)
    assert any("reference image" in error for error in errors)
    assert any("costume spec" in error for error in errors)


def test_validate_image_prompt_does_not_treat_victorian_as_the_character():
    from app.validation import validate_image_prompt

    prompt = (
        "16:9 frame. STYLE LOCK: 2.5D dark comic-book illustration. Lighting: moonlight. "
        "Color palette: charcoal. A Victorian parlour."
    )
    assert validate_image_prompt(prompt) == []


def test_validate_image_prompt_rejects_an_empty_prompt():
    from app.validation import validate_image_prompt

    assert validate_image_prompt("") == ["Image prompt cannot be empty."]


def test_quality_gate_threshold_comes_from_the_config():
    from app.quality_gate import PASS_THRESHOLD, pass_threshold

    assert PASS_THRESHOLD == 8.0  # kept as a fallback constant for old imports
    assert pass_threshold() == 8.0  # the real value, read from config/rules/quality.yaml


def test_quality_gate_result_keeps_its_shape(tmp_path: Path):
    import json
    import sqlite3

    from app.quality_gate import run_quality_gate

    schema = """
    CREATE TABLE projects(id TEXT PRIMARY KEY, name TEXT NOT NULL, description TEXT NOT NULL DEFAULT '', brand_bible TEXT NOT NULL DEFAULT '', created_at TEXT NOT NULL, updated_at TEXT NOT NULL);
    CREATE TABLE episodes(id TEXT PRIMARY KEY, project_id TEXT NOT NULL, title TEXT NOT NULL, source_url TEXT NOT NULL DEFAULT '', source_text TEXT NOT NULL DEFAULT '', status TEXT NOT NULL, script_draft TEXT NOT NULL DEFAULT '', script_final TEXT NOT NULL DEFAULT '', storyboard_json TEXT NOT NULL DEFAULT '[]', cost_total REAL NOT NULL DEFAULT 0, output_path TEXT NOT NULL DEFAULT '', created_at TEXT NOT NULL, updated_at TEXT NOT NULL);
    CREATE TABLE assets(id TEXT PRIMARY KEY, episode_id TEXT NOT NULL, kind TEXT NOT NULL, scene_number INTEGER, label TEXT NOT NULL, path TEXT NOT NULL DEFAULT '', prompt TEXT NOT NULL DEFAULT '', status TEXT NOT NULL DEFAULT 'pending', metadata_json TEXT NOT NULL DEFAULT '{}', created_at TEXT NOT NULL);
    """
    db = tmp_path / "studio.db"
    conn = sqlite3.connect(db)
    conn.executescript(schema)
    conn.execute("INSERT INTO projects VALUES ('p1','t','','','2024-01-01','2024-01-01')")
    conn.execute(
        "INSERT INTO episodes VALUES ('e1','p1','Test','','','scripted','','',?,'0','','2024-01-01','2024-01-01')",
        (
            json.dumps(
                [{"narration": "People say it was empty.", "story_beat": "memory", "visual_description": "short"}]
            ),
        ),
    )
    conn.commit()
    conn.close()

    result = run_quality_gate("e1", db)

    assert set(result["scores"]) == {
        "storytelling",
        "visual_variety",
        "prompt_quality",
        "pacing",
        "youtube_retention",
    }
    assert isinstance(result["pass"], bool)
    assert "failing_dims" in result
    assert "patches_written" in result


def test_systemone_reads_its_keywords_from_the_config():
    from app.systemone import DeterministicSystemOneClient

    categories = load_config(CONFIG_ROOT).pacing_keywords.categories
    assert DeterministicSystemOneClient._keywords("action") == categories["action"]
    assert DeterministicSystemOneClient._keywords("dread") == categories["dread"]


def test_systemone_behaviour_is_unchanged():
    """The decisions the old constants produced must still be produced."""
    from app.systemone import DeterministicSystemOneClient, calculate_shot_duration, classify_shot_type

    client = DeterministicSystemOneClient()
    assert calculate_shot_duration(client, "Suddenly the branch snapped in the dark.") == 4.0
    assert calculate_shot_duration(client, "The porcelain doll remained motionless.") == 8.0
    assert calculate_shot_duration(client, "Victor Kane opened the notebook and wrote.") == 6.0
    assert classify_shot_type(client, "A brass key turned slowly in the lock.") == "close_up_detail"
    assert classify_shot_type(client, "Victor Kane's pale face showed no emotion.") == "character_portrait"


def test_beat_detection_reads_the_config():
    from app.nanobanana_prompt_rules import _detect_beat

    # "horrific" does NOT contain "horror", so the beat falls through to the next
    # keyword that does match. This mirrors the original `_BEAT_KEYWORDS` scan
    # (first match wins, substring match) — verified against `git show HEAD:`.
    assert _detect_beat("a horrific slaughter") == "violence"
    assert _detect_beat("a horror in the corridor") == "horror"
    assert _detect_beat("a blood-soaked floor") == "violence"
    assert _detect_beat("nothing notable", "a pool of blood") == "default"
    assert _detect_beat("anything", "[BEAT: memory]") == "memory"


# ---------------------------------------------------------------------------
# 4. It really is data: editing YAML changes the behaviour, no deploy needed
# ---------------------------------------------------------------------------


def _config_copy(tmp_path: Path) -> Path:
    target = tmp_path / "config"
    shutil.copytree(CONFIG_ROOT, target)
    return target


def test_editing_a_rule_changes_the_outcome_without_touching_python(tmp_path: Path):
    """Hot reload: raising the QC pass line in YAML must move the gate."""
    from app.quality_gate import pass_threshold

    root = _config_copy(tmp_path)
    rule_file = root / "rules" / "quality.yaml"
    rule_file.write_text(
        rule_file.read_text(encoding="utf-8").replace("value: 8.0", "value: 6.5"),
        encoding="utf-8",
    )
    clear_config_cache()
    clear_ruleset_cache()
    assert load_rule_set(root).threshold("QUALITY-001-pass-threshold", op="numeric_lt") == 6.5
    assert pass_threshold() == 8.0  # the repo config is untouched


def test_a_broken_config_raises_instead_of_falling_back(tmp_path: Path):
    """A broken config must fail loudly — never silently skip the rule."""
    root = _config_copy(tmp_path)
    (root / "rules" / "motion_prompt.yaml").write_text("version: 1\nrules: [\n", encoding="utf-8")
    clear_config_cache()
    clear_ruleset_cache()
    with pytest.raises(ConfigError):
        load_rule_set(root)


def test_a_missing_rule_is_reported_not_silently_ignored(tmp_path: Path):
    """Removing a rule must change the outcome — the engine does not fall back."""
    root = _config_copy(tmp_path)
    for path in (root / "rules").glob("*.yaml"):
        path.unlink()
    (root / "rules" / "only.yaml").write_text(
        textwrap.dedent(
            """
            version: 1
            rules:
              - id: TEST-001-only
                stage: image_prompt
                scope: project
                severity: block
                enabled: true
                rationale: "unit test"
                message: "test rule fired"
                when:
                  field: prompt
                  op: contains_none
                  tokens: ["16:9"]
            """
        ).strip()
        + "\n",
        encoding="utf-8",
    )
    clear_config_cache()
    clear_ruleset_cache()
    rules = load_rule_set(root)
    assert [rule.id for rule in rules.rules] == ["TEST-001-only"]


def test_the_message_template_renders_the_observed_value(repo_rules: RuleSet):
    """MOTION-002 reports the real length, interpolated from the evidence."""
    findings = repo_rules.evaluate("storyboard", {"motion_prompt": "slow " + "x" * 5001})
    message = findings_to_messages(findings)[0]
    assert "5006" in message
    assert "5000" in message
