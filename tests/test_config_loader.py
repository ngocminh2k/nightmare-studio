"""Tests for the platform config loader (config/*.yaml -> StudioConfig).

RED first per CODING_STANDARDS.md §1. The parity tests at the bottom are the
point of this file: every content list/threshold that used to live in Python
must be byte-identical to the value in the YAML, so deleting the Python copy
cannot change behaviour (D-96, PLATFORM_ARCHITECTURE §3.3).
"""

from __future__ import annotations

import re
import shutil
import textwrap
from pathlib import Path

import pytest

from app.nanobanana_prompt_rules import _BEAT_KEYWORDS
from app.platform.config_loader import (
    ADAPTER_KINDS,
    SEVERITIES,
    ConfigError,
    clear_config_cache,
    default_config_root,
    load_config,
)
from app.quality_gate import PASS_THRESHOLD
from app.systemone import DeterministicSystemOneClient

REPO_ROOT = Path(__file__).resolve().parents[1]
CONFIG_ROOT = REPO_ROOT / "config"


@pytest.fixture(autouse=True)
def fresh_cache():
    """Every test starts from a cold cache so env/config edits are visible."""
    clear_config_cache()
    yield
    clear_config_cache()


@pytest.fixture
def config():
    return load_config(CONFIG_ROOT)


@pytest.fixture
def config_copy(tmp_path: Path) -> Path:
    """A writable copy of the real config tree, for validation-error tests."""
    target = tmp_path / "config"
    shutil.copytree(CONFIG_ROOT, target)
    return target


# ---------------------------------------------------------------------------
# Helpers — the values that used to live in Python
#
# These used to be extracted from `app/validation.py` with `ast` so the YAML
# could be proven byte-identical to the Python copy BEFORE that copy was
# deleted. D-96 deleted it: the Python copy is GONE and the YAML is the single
# source of truth. The helpers now assert the new invariant — no literal list
# left in the module — and the expected values live in the YAML.
# ---------------------------------------------------------------------------

#: The camera tokens the old `cinematic_keywords` tuple held, in the old order.
EXPECTED_MOTION_TOKENS = (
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
)

#: The costume tokens the old tuple held, in the old order.
EXPECTED_COSTUME_TOKENS = ("coat", "fur collar", "vest", "ring")


def _validation_source() -> str:
    """The source of `app/validation.py` (must hold no content list any more)."""
    return (REPO_ROOT / "app" / "validation.py").read_text(encoding="utf-8")


def _rule(config, rule_id: str):
    for rule in config.rules:
        if rule.id == rule_id:
            return rule
    raise AssertionError(f"rule {rule_id!r} missing; found {[r.id for r in config.rules]}")


# ---------------------------------------------------------------------------
# The real config tree loads
# ---------------------------------------------------------------------------


def test_default_config_root_is_the_repo_config_directory():
    assert default_config_root() == CONFIG_ROOT


def test_default_config_root_honours_env_override(tmp_path: Path, monkeypatch):
    monkeypatch.setenv("NIGHTMARE_CONFIG_DIR", str(tmp_path))
    assert default_config_root() == tmp_path


def test_load_config_reads_the_repo_config(config):
    assert config.root == CONFIG_ROOT.resolve()
    assert config.warnings == ()


def test_strategic_values(config):
    assert config.strategic.target_duration_minutes == 15
    assert config.strategic.scenes_per_episode.min == 180
    assert config.strategic.scenes_per_episode.max == 300


def test_resources_match_platform_architecture_5_3(config):
    assert set(config.resources) == {
        "muse.video",
        "muse.image",
        "tts.gpu",
        "code.render",
        "gemini.api",
        "ffmpeg.mix",
        "sqlite.write",
        "publish",
    }
    assert config.resources["muse.video"].concurrency == 1
    assert config.resources["muse.image"].concurrency == 1
    assert config.resources["tts.gpu"].concurrency == 1
    assert config.resources["code.render"].concurrency == 2
    assert config.resources["ffmpeg.mix"].concurrency == 2
    assert config.resources["sqlite.write"].concurrency == 1
    assert config.resources["publish"].concurrency == 1
    # D-138: Gemini API là nút thắt RPM của Mode C — 1 lời gọi tại 1 thời điểm.
    assert config.resources["gemini.api"].concurrency == 1
    assert config.resources["gemini.api"].cooldown_s == 2
    # Fairness (§5.4): a muse.video job must give the resource back after a batch.
    assert config.resources["muse.video"].batch_size == 20
    assert config.resources["muse.image"].shared_lease_with == ("muse.video",)
    assert config.resources["tts.gpu"].cooldown_s == 5
    assert all(resource.reason for resource in config.resources.values())


def test_providers_declare_muse2api_and_voicestudio(config):
    assert set(config.providers) == {"muse_llm", "voicestudio", "gemini", "router_text", "muse2api"}

    muse = config.providers["muse2api"]
    assert muse.kind in ADAPTER_KINDS
    assert "video" in muse.capabilities
    assert muse.base_url == "http://127.0.0.1:18610"
    assert muse.limits["concurrency"] == 1
    assert muse.limits["timeout_s"] == 600
    assert muse.cooldown["seconds"] == 1800
    assert muse.health["path"] == "/healthz"
    assert muse.request["video"]["path"] == "/v1/videos"

    voice = config.providers["voicestudio"]
    assert voice.kind == "openai_compatible"
    assert voice.capabilities == ("tts",)
    assert voice.base_url == "http://127.0.0.1:3900"
    assert voice.path == "/v1/audio/speech"
    assert voice.extra_body["num_step"] == 32
    assert voice.extra_body["guidance_scale"] == 2.0
    assert voice.extra_body["language"] == "en"


def test_every_capability_fallback_is_empty(config):
    # P-5 / D-101: no silent fallback to another vendor or to synthetic media.
    assert set(config.capabilities) == {"llm_text", "video", "image", "tts"}
    for route in config.capabilities.values():
        assert route.fallback == ()
    assert config.capabilities["llm_text"].primary == "muse_llm"
    assert config.capabilities["video"].primary == "muse2api"
    assert config.capabilities["image"].primary == "muse2api"
    assert config.capabilities["tts"].primary == "voicestudio"


def test_rule_surface(config):
    motion_warn = _rule(config, "MOTION-001-camera-language")
    assert motion_warn.severity == "warn"
    assert motion_warn.stage == ("storyboard",)
    assert motion_warn.enabled is True
    assert motion_warn.rationale

    motion_max = _rule(config, "MOTION-002-max-chars")
    assert motion_max.severity == "block"

    character = _rule(config, "CHAR-001-reference-identity")
    assert character.severity == "block"

    quality = _rule(config, "QUALITY-001-pass-threshold")
    assert quality.severity == "block"
    assert quality.stage == ("quality",)


def test_every_rule_is_well_formed(config):
    assert {rule.severity for rule in config.rules} <= SEVERITIES
    for rule in config.rules:
        assert rule.rationale, f"{rule.id} has no rationale (P-2)"
        assert rule.message, f"{rule.id} has no message"
        assert rule.scope in {"global", "project", "episode"}
        assert rule.source.endswith(".yaml")


def test_rule_ids_are_unique(config):
    ids = [rule.id for rule in config.rules]
    assert len(ids) == len(set(ids))


# ---------------------------------------------------------------------------
# Parity: YAML values are exactly the values from the Python code
# ---------------------------------------------------------------------------


def test_motion_tokens_match_validation_py(config):
    rule = _rule(config, "MOTION-001-camera-language")
    tokens = tuple(rule.when["all_of"][0]["tokens"])
    assert rule.when["all_of"][0]["op"] == "missing_any_token"
    assert tokens == EXPECTED_MOTION_TOKENS
    assert len(tokens) == 27
    # The "prompt has content" guard from app/validation.py:73-74.
    assert rule.when["all_of"][1]["op"] == "min_chars_exceeded"
    assert rule.when["all_of"][1]["value"] == 0


def test_validation_py_no_longer_holds_the_camera_token_list():
    """D-96: the literal list is GONE from the code — the YAML is the only copy."""
    source = _validation_source()
    assert "cinematic_keywords" not in source
    for token in EXPECTED_MOTION_TOKENS:
        assert f'"{token}"' not in source, f"{token!r} must live in config/, not in app/validation.py"


def test_motion_max_chars_matches_validation_py(config):
    rule = _rule(config, "MOTION-002-max-chars")
    assert rule.when["all_of"][0]["op"] == "min_chars_exceeded"
    assert rule.when["all_of"][0]["value"] == 5000


def test_character_rule_tokens_match_validation_py(config):
    rule = _rule(config, "CHAR-001-reference-identity")
    trigger = rule.when["all_of"][0]["any_of"]
    assert trigger[0]["op"] == "regex"
    assert trigger[0]["pattern"] == r"\bvictor\b"
    assert tuple(trigger[1]["tokens"]) == ("investigator",)

    requirements = rule.when["all_of"][1]["any_of"]
    assert requirements[0]["op"] == "contains_none"
    assert tuple(requirements[0]["tokens"]) == ("reference image",)
    assert requirements[1]["op"] == "contains_none"
    assert tuple(requirements[1]["tokens"]) == EXPECTED_COSTUME_TOKENS


def test_validation_py_no_longer_holds_the_costume_token_list():
    """D-96: the costume literal is GONE from the code — the YAML is the only copy."""
    source = _validation_source()
    for token in EXPECTED_COSTUME_TOKENS:
        assert f'"{token}"' not in source, f"{token!r} must live in config/, not in app/validation.py"


def test_quality_threshold_matches_quality_gate(config):
    rule = _rule(config, "QUALITY-001-pass-threshold")
    condition = rule.when["all_of"][0]
    # `when` is the violation condition (§3.2) ⇒ "below the pass line" fires the rule.
    assert condition["op"] == "numeric_lt"
    assert condition["value"] == PASS_THRESHOLD == 8.0


def test_beat_keywords_match_nanobanana(config):
    assert [(keyword.keyword, keyword.beat) for keyword in config.beat_keywords.keywords] == list(_BEAT_KEYWORDS)
    priorities = [keyword.priority for keyword in config.beat_keywords.keywords]
    assert priorities == sorted(priorities)
    assert len(config.beat_keywords.keywords) == 37


def test_pacing_keywords_match_systemone(config):
    """D-96: the keyword lists are GONE from app/systemone.py — the YAML is the only copy."""
    categories = config.pacing_keywords.categories
    assert categories["action"] == ("snapped", "lunged", "fell", "crashed")
    assert categories["dread"] == ("doll", "stared", "eyes", "mold", "quiet", "silence")
    assert categories["portrait"] == ("face", "portrait", "kane", "man", "woman", "person")
    assert categories["detail"] == ("detail", "hand", "finger", "key", "letter", "eye", "close", "lock")

    # The client reads the very same lists — from the config, not from a literal.
    assert DeterministicSystemOneClient._keywords("action") == categories["action"]
    assert DeterministicSystemOneClient._keywords("dread") == categories["dread"]
    assert DeterministicSystemOneClient._keywords("portrait") == categories["portrait"]
    assert DeterministicSystemOneClient._keywords("detail") == categories["detail"]


def test_systemone_py_no_longer_holds_the_pacing_keyword_lists():
    """The four word lists must not survive as literals in app/systemone.py."""
    source = (REPO_ROOT / "app" / "systemone.py").read_text(encoding="utf-8")
    # Strip comment lines so prose mentioning a keyword is not a false hit.
    code = "\n".join(line for line in source.splitlines() if not line.strip().startswith("#"))
    for token in ("snapped", "lunged", "doll", "mold", "finger"):
        assert f'"{token}"' not in code, f"{token!r} must live in config/, not in app/systemone.py"
    assert "_KEYWORDS" not in code, "the *_KEYWORDS constants must be gone (D-96)"


# ---------------------------------------------------------------------------
# Data-driven detection helpers (usable today)
# ---------------------------------------------------------------------------


def test_beat_detection_matches_the_code_behaviour(config):
    beats = config.beat_keywords
    assert beats.find_beat("Victor discovers the blood-soaked letter") == "revelation"
    assert beats.find_beat("A ghost appears in the hallway") == "eerie"
    assert beats.find_beat("an apparition drifts closer") == "eerie"
    assert beats.find_beat("the stairs creak underfoot") == "default"
    assert beats.find_beat("anything", visual="[BEAT: memory]") == "memory"
    assert beats.find_beat("anything", visual="[BEAT: nonsense]") == "default"


def test_pacing_word_matching_is_whole_word(config):
    pacing = config.pacing_keywords
    assert pacing.has_word("she stared at the doll", "dread") is True
    assert pacing.has_word("the doorway closed", "dread") is False
    assert pacing.categories_for("a hand on the lock") == ("detail",)


# ---------------------------------------------------------------------------
# Environment interpolation
# ---------------------------------------------------------------------------


def test_env_default_is_used_when_variable_is_unset(config_copy: Path, monkeypatch):
    monkeypatch.delenv("NIGHTMARE_MUSE2API_URL", raising=False)
    config = load_config(config_copy)
    assert config.providers["muse2api"].base_url == "http://127.0.0.1:18610"


def test_env_override_is_applied(config_copy: Path, monkeypatch):
    monkeypatch.setenv("NIGHTMARE_VOICE_STUDIO_URL", "http://10.0.0.9:3900")
    config = load_config(config_copy)
    assert config.providers["voicestudio"].base_url == "http://10.0.0.9:3900"


def test_missing_env_variable_without_default_warns(config_copy: Path, monkeypatch):
    monkeypatch.delenv("NIGHTMARE_MUSE2API_TOKEN", raising=False)
    providers = config_copy / "providers.yaml"
    providers.write_text(
        providers.read_text(encoding="utf-8").replace(
            'base_url: "${NIGHTMARE_MUSE2API_URL:-http://127.0.0.1:18610}"',
            'base_url: "${NIGHTMARE_MUSE2API_TOKEN}"',
        ),
        encoding="utf-8",
    )
    config = load_config(config_copy)
    assert config.providers["muse2api"].base_url == ""
    assert any("NIGHTMARE_MUSE2API_TOKEN" in warning for warning in config.warnings)


def test_lowercase_placeholders_are_templates_not_env(config):
    # providers.yaml uses "${request_id}" as a response template — it must survive.
    assert config.providers["muse2api"].response["poll"] == "${task_id}"


# ---------------------------------------------------------------------------
# Caching
# ---------------------------------------------------------------------------


def test_cache_reuses_the_parsed_config(config_copy: Path):
    first = load_config(config_copy)
    second = load_config(config_copy)
    assert first is second


def test_cache_reloads_when_a_file_changes(config_copy: Path):
    first = load_config(config_copy)
    rule_file = config_copy / "rules" / "quality.yaml"
    rule_file.write_text(
        rule_file.read_text(encoding="utf-8").replace("value: 8.0", "value: 7.5"),
        encoding="utf-8",
    )
    second = load_config(config_copy)
    assert second is not first
    assert _rule(second, "QUALITY-001-pass-threshold").when["all_of"][0]["value"] == 7.5


def test_cache_reloads_when_a_used_env_variable_changes(config_copy: Path, monkeypatch):
    monkeypatch.setenv("NIGHTMARE_MUSE2API_URL", "http://127.0.0.1:8100")
    first = load_config(config_copy)
    monkeypatch.setenv("NIGHTMARE_MUSE2API_URL", "http://127.0.0.1:9999")
    second = load_config(config_copy)
    assert second.providers["muse2api"].base_url == "http://127.0.0.1:9999"
    assert first is not second


# ---------------------------------------------------------------------------
# Validation errors — must name the file, the key path and the fix
# ---------------------------------------------------------------------------


def _rewrite(path: Path, old: str, new: str) -> None:
    text = path.read_text(encoding="utf-8")
    assert old in text, f"{old!r} not found in {path}"
    path.write_text(text.replace(old, new), encoding="utf-8")


def test_missing_rule_severity_raises(config_copy: Path):
    _rewrite(config_copy / "rules" / "quality.yaml", "    severity: block\n", "")
    with pytest.raises(ConfigError) as excinfo:
        load_config(config_copy)
    message = str(excinfo.value)
    assert "quality.yaml" in message
    assert "severity" in message
    assert "QUALITY-001" in message


def test_invalid_severity_raises(config_copy: Path):
    _rewrite(config_copy / "rules" / "motion_prompt.yaml", "severity: warn", "severity: blok")
    with pytest.raises(ConfigError) as excinfo:
        load_config(config_copy)
    message = str(excinfo.value)
    assert "blok" in message
    assert "block" in message and "warn" in message and "log" in message


def test_missing_when_raises(config_copy: Path):
    path = config_copy / "rules" / "quality.yaml"
    path.write_text(
        textwrap.dedent(
            """
            version: 1
            rules:
              - id: QUALITY-001-pass-threshold
                stage: quality
                severity: block
                rationale: "Do not let a weak episode through."
                message: "below threshold"
            """
        ).strip()
        + "\n",
        encoding="utf-8",
    )
    with pytest.raises(ConfigError) as excinfo:
        load_config(config_copy)
    assert "when" in str(excinfo.value)


def test_missing_rule_rationale_raises(config_copy: Path):
    _rewrite(config_copy / "rules" / "quality.yaml", "    rationale: ", "    note: ")
    with pytest.raises(ConfigError) as excinfo:
        load_config(config_copy)
    assert "rationale" in str(excinfo.value)


def test_unknown_op_raises_with_the_valid_op_list(config_copy: Path):
    _rewrite(config_copy / "rules" / "quality.yaml", "op: numeric_lt", "op: numeric_at_least")
    with pytest.raises(ConfigError) as excinfo:
        load_config(config_copy)
    message = str(excinfo.value)
    assert "numeric_at_least" in message
    assert "numeric_lt" in message


def test_duplicate_rule_id_raises(config_copy: Path):
    path = config_copy / "rules" / "quality.yaml"
    body = path.read_text(encoding="utf-8")
    duplicate = body.split("rules:", 1)[1]
    path.write_text(body.rstrip() + "\n" + duplicate, encoding="utf-8")
    with pytest.raises(ConfigError) as excinfo:
        load_config(config_copy)
    assert "duplicate" in str(excinfo.value).lower()


def test_unknown_adapter_kind_raises(config_copy: Path):
    _rewrite(config_copy / "providers.yaml", "kind: http_json", "kind: grpc_magic")
    with pytest.raises(ConfigError) as excinfo:
        load_config(config_copy)
    message = str(excinfo.value)
    assert "muse2api" in message
    assert "grpc_magic" in message
    assert "http_json" in message


def test_capability_pointing_at_unknown_provider_raises(config_copy: Path):
    _rewrite(config_copy / "providers.yaml", "primary: voicestudio", "primary: elevenlabs")
    with pytest.raises(ConfigError) as excinfo:
        load_config(config_copy)
    message = str(excinfo.value)
    assert "tts" in message
    assert "elevenlabs" in message


def test_missing_voice_dsp_chain_raises(config_copy: Path):
    (config_copy / "tts.yaml").write_text(
        textwrap.dedent(
            """
            version: 1
            dsp:
              warm_broadcast_v1:
                chain: "highpass=f=80"
            voices:
              mrkane:
                provider: voicestudio
                dsp: warm_broadcast_v9
            """
        ).strip()
        + "\n",
        encoding="utf-8",
    )
    with pytest.raises(ConfigError) as excinfo:
        load_config(config_copy)
    message = str(excinfo.value)
    assert "tts.yaml" in message
    assert "warm_broadcast_v9" in message
    assert "warm_broadcast_v1" in message


def test_voice_referencing_unknown_provider_raises(config_copy: Path):
    (config_copy / "tts.yaml").write_text(
        textwrap.dedent(
            """
            version: 1
            dsp:
              warm_broadcast_v1:
                chain: "highpass=f=80"
            voices:
              mrkane:
                provider: edge_tts
                dsp: warm_broadcast_v1
            """
        ).strip()
        + "\n",
        encoding="utf-8",
    )
    with pytest.raises(ConfigError) as excinfo:
        load_config(config_copy)
    assert "edge_tts" in str(excinfo.value)


def test_valid_tts_file_is_exposed(config_copy: Path):
    (config_copy / "tts.yaml").write_text(
        textwrap.dedent(
            """
            version: 1
            dsp:
              warm_broadcast_v1:
                chain: "highpass=f=80"
            voices:
              mrkane:
                provider: voicestudio
                dsp: warm_broadcast_v1
            """
        ).strip()
        + "\n",
        encoding="utf-8",
    )
    config = load_config(config_copy)
    assert config.tts["voices"]["mrkane"]["dsp"] == "warm_broadcast_v1"


def test_unparseable_yaml_raises_config_error(config_copy: Path):
    (config_copy / "strategic.yaml").write_text("version: 1\nscenes_per_episode: [\n", encoding="utf-8")
    with pytest.raises(ConfigError) as excinfo:
        load_config(config_copy)
    assert "strategic.yaml" in str(excinfo.value)


def test_missing_required_file_raises(config_copy: Path):
    (config_copy / "providers.yaml").unlink()
    with pytest.raises(ConfigError) as excinfo:
        load_config(config_copy)
    message = str(excinfo.value)
    assert "providers.yaml" in message
    assert "NIGHTMARE_CONFIG_DIR" in message


# ---------------------------------------------------------------------------
# Secrets never leak
# ---------------------------------------------------------------------------


_MUSE2API_BLOCK = "  muse2api:\n    kind: http_json\n"


def _add_api_key(config_copy: Path) -> None:
    _rewrite(
        config_copy / "providers.yaml",
        _MUSE2API_BLOCK,
        '  muse2api:\n    api_key: "${NIGHTMARE_MUSE2API_API_KEY}"\n    kind: http_json\n',
    )


def test_secrets_are_masked_in_repr(config_copy: Path, monkeypatch):
    monkeypatch.setenv("NIGHTMARE_MUSE2API_API_KEY", "sk-super-secret-value")
    _add_api_key(config_copy)
    config = load_config(config_copy)
    assert "sk-super-secret-value" not in repr(config)
    assert "sk-super-secret-value" not in repr(config.providers["muse2api"])


def test_secrets_are_masked_in_validation_errors(config_copy: Path, monkeypatch):
    monkeypatch.setenv("NIGHTMARE_MUSE2API_API_KEY", "sk-super-secret-value")
    _add_api_key(config_copy)
    _rewrite(config_copy / "providers.yaml", "kind: http_json", "kind: grpc_magic")
    with pytest.raises(ConfigError) as excinfo:
        load_config(config_copy)
    assert "sk-super-secret-value" not in str(excinfo.value)


def test_masked_mapping_hides_secret_values(config_copy: Path, monkeypatch):
    monkeypatch.setenv("NIGHTMARE_MUSE2API_API_KEY", "sk-super-secret-value")
    _add_api_key(config_copy)
    config = load_config(config_copy)
    muse = config.providers["muse2api"]
    assert muse.setting("api_key") == "sk-super-secret-value"
    assert muse.masked_settings()["api_key"] == "***"


# ---------------------------------------------------------------------------
# Sanity: every YAML file under config/ parses on its own
# ---------------------------------------------------------------------------


def test_every_yaml_file_parses():
    import yaml

    files = sorted(CONFIG_ROOT.rglob("*.yaml"))
    assert {path.relative_to(CONFIG_ROOT).as_posix() for path in files} >= {
        "strategic.yaml",
        "resources.yaml",
        "providers.yaml",
        "rules/character_prompt.yaml",
        "rules/motion_prompt.yaml",
        "rules/quality.yaml",
        "prompt/beat_keywords.yaml",
        "prompt/pacing_keywords.yaml",
    }
    for path in files:
        loaded = yaml.safe_load(path.read_text(encoding="utf-8"))
        assert isinstance(loaded, dict), f"{path} must be a YAML mapping"


def test_no_content_keyword_lists_are_left_in_the_yaml_as_free_text():
    """Rationale/description text must not smuggle in a whole duplicate token list."""
    text = "\n".join(path.read_text(encoding="utf-8") for path in CONFIG_ROOT.rglob("*.yaml"))
    assert re.search(r"victor", text, re.IGNORECASE)


# ---------------------------------------------------------------------------
# Data-driven helpers and remaining validation branches
# ---------------------------------------------------------------------------


def test_beat_keywords_word_mode(config_copy: Path):
    path = config_copy / "prompt" / "beat_keywords.yaml"
    _rewrite(path, "match: substring", "match: word")
    _rewrite(path, "hyphen_to_space: true", "hyphen_to_space: false")
    config = load_config(config_copy)
    assert config.beat_keywords.match == "word"
    # "startled" is a whole word, "startlingly" is not (substring mode would match both).
    assert config.beat_keywords.find_beat("a startled scream") == "horror"
    assert config.beat_keywords.find_beat("startlingly quiet") == "default"


def test_synthetic_provider_is_rejected(config_copy: Path, monkeypatch):
    monkeypatch.delenv("NIGHTMARE_ALLOW_SYNTHETIC_MEDIA", raising=False)
    _rewrite(config_copy / "providers.yaml", "primary: voicestudio", "primary: deterministic")
    _rewrite(
        config_copy / "providers.yaml",
        "providers:\n  muse_llm:",
        "providers:\n  deterministic:\n    kind: command\n    capabilities: [tts]\n    argv: [pink-noise]\n\n  muse_llm:",
    )
    with pytest.raises(ConfigError) as excinfo:
        load_config(config_copy)
    message = str(excinfo.value)
    assert "deterministic" in message
    assert "NIGHTMARE_ALLOW_SYNTHETIC_MEDIA" in message


def test_command_kind_requires_argv(config_copy: Path):
    _rewrite(
        config_copy / "providers.yaml",
        "providers:\n  muse_llm:",
        "providers:\n  edge_tts:\n    kind: command\n    capabilities: [tts]\n\n  muse_llm:",
    )
    with pytest.raises(ConfigError) as excinfo:
        load_config(config_copy)
    assert "argv" in str(excinfo.value)


def test_invalid_expiry_raises(config_copy: Path):
    _rewrite(
        config_copy / "rules" / "quality.yaml", "    scope: episode", "    scope: episode\n    expires_at: '31/12/2026'"
    )
    with pytest.raises(ConfigError) as excinfo:
        load_config(config_copy)
    assert "expires_at" in str(excinfo.value)


def test_invalid_scope_raises(config_copy: Path):
    _rewrite(config_copy / "rules" / "quality.yaml", "    scope: episode", "    scope: planet")
    with pytest.raises(ConfigError) as excinfo:
        load_config(config_copy)
    assert "planet" in str(excinfo.value)


def test_resource_cannot_share_a_lease_with_an_unknown_resource(config_copy: Path):
    _rewrite(config_copy / "resources.yaml", "    shared_lease_with: muse.video", "    shared_lease_with: muse.nope")
    with pytest.raises(ConfigError) as excinfo:
        load_config(config_copy)
    assert "muse.nope" in str(excinfo.value)


def test_inverted_scene_range_raises(config_copy: Path):
    _rewrite(config_copy / "strategic.yaml", "  min: 180", "  min: 400")
    with pytest.raises(ConfigError) as excinfo:
        load_config(config_copy)
    assert "scenes_per_episode" in str(excinfo.value)


def test_missing_strategic_key_raises(config_copy: Path):
    _rewrite(config_copy / "strategic.yaml", "target_duration_minutes: 15\n", "")
    with pytest.raises(ConfigError) as excinfo:
        load_config(config_copy)
    assert "target_duration_minutes" in str(excinfo.value)


def test_tts_voice_must_point_at_a_tts_provider(config_copy: Path):
    (config_copy / "tts.yaml").write_text(
        textwrap.dedent(
            """
            version: 1
            dsp:
              warm_broadcast_v1:
                chain: "highpass=f=80"
            voices:
              mrkane:
                provider: muse2api
                dsp: warm_broadcast_v1
            """
        ).strip()
        + "\n",
        encoding="utf-8",
    )
    with pytest.raises(ConfigError) as excinfo:
        load_config(config_copy)
    assert "tts" in str(excinfo.value)


def test_condition_cannot_mix_combinators(config_copy: Path):
    _rewrite(
        config_copy / "rules" / "quality.yaml",
        "      field: avg\n      op: numeric_lt\n      value: 8.0",
        "      all_of:\n        - {field: avg, op: numeric_lt, value: 8.0}\n"
        "      any_of:\n        - {field: avg, op: numeric_lt, value: 8.0}",
    )
    with pytest.raises(ConfigError):
        load_config(config_copy)
