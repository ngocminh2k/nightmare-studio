"""Shared image-prompt rules for Nano Banana 2 and Nano Banana Pro.

Design principle: every prompt must be scene-specific. Lighting, atmosphere,
and camera framing must match the emotional beat — not a template.

All *content* lives in `config/prompt/*.yaml` (D-96): the beat keywords, the
beat → lighting table, the character vocabulary and the prompt copy. This module
only assembles a prompt out of that data. Changing the art direction is a YAML
edit, not a deploy.
"""

from __future__ import annotations

import re
from typing import Any

from app.platform.config_loader import StudioConfig, load_config


def _config() -> StudioConfig:
    """The active config tree (cached by the loader, hot-reloaded on edit)."""
    return load_config()


#: Backwards-compatible module constants. They are resolved from `config/` on
#: first use, so `from app.nanobanana_prompt_rules import NANOBANANA_IMAGE_RULES`
#: keeps working for existing callers (app/jobs.py, scripts/).
def _image_rules_text() -> str:
    return _config().image_rules.image_rules


def _negative_prompt_text() -> str:
    return _config().image_rules.negative_prompt


def _style_lock_text() -> str:
    return _config().image_rules.style_lock


def _character_spec_text() -> str:
    return _config().image_rules.character_spec


#: The four module constants whose content now lives in `config/prompt/image_rules.yaml`.
#:
#: They are resolved through the module ``__getattr__`` below (PEP 562) so that an
#: *import* (``from app.nanobanana_prompt_rules import NANOBANANA_NEGATIVE_PROMPT``) still
#: yields a plain ``str`` that survives ``json.dumps`` and f-strings.
#:
#: The earlier `_LazyText` trick (a `str` subclass with an empty buffer) broke
#: serialisation: `json.dumps` reads the raw buffer of a `str` subclass and never calls
#: `__str__`, so a scene dict carrying the negative prompt was persisted as an empty
#: string.
#:
#: Inside this module the values are read through the loader functions directly. A module
#: level ``__getattr__`` is **not** consulted for global lookups inside function bodies,
#: so the helpers below are the in-module path.
_CONFIG_TEXT_ATTRS: dict[str, Any] = {
    "NANOBANANA_IMAGE_RULES": _image_rules_text,
    "NANOBANANA_STYLE_LOCK": _style_lock_text,
    "NANOBANANA_NEGATIVE_PROMPT": _negative_prompt_text,
    "VICTOR_KANE_CHARACTER_SPEC": _character_spec_text,
}


def __getattr__(name: str) -> str:
    """Resolve the config-backed prompt constants on attribute access (PEP 562).

    Existing callers (app/jobs.py, scripts/) keep importing the constants by name and
    now receive a plain ``str`` whose value is the current config content.
    """
    loader = _CONFIG_TEXT_ATTRS.get(name)
    if loader is None:
        raise AttributeError(f"module {__name__!r} has no attribute {name!r}")
    return loader()


def _image_rules() -> str:
    """The positive-prompt rule text from config."""
    return _image_rules_text()


def _style_lock() -> str:
    """The style-lock sentence from config."""
    return _style_lock_text()


def _negative_prompt() -> str:
    """The negative-prompt rejection list from config."""
    return _negative_prompt_text()


def _character_spec() -> str:
    """The protagonist character specification from config."""
    return _character_spec_text()
#: Emotional beat → (lighting description, palette description).
#: The table itself lives in `config/prompt/beat_lighting.yaml` (D-96). This is a
#: live view of the config, so ``_BEAT_LIGHTING["horror"]`` keeps working for
#: existing callers while the content stays editable as data.
class _BeatLightingView(dict):
    """A ``dict`` view over the configured beat → lighting table.

    Reads go straight to the config (hot reload on YAML edit); writes are refused
    because the table is data, not code state.
    """

    def _table(self) -> dict[str, tuple[str, str]]:
        return dict(_config().beat_lighting.beats)

    def __getitem__(self, key):
        return self._table()[key]

    def get(self, key, default=None):
        return self._table().get(key, default)

    def __contains__(self, key) -> bool:
        return key in self._table()

    def __iter__(self):
        return iter(self._table())

    def __len__(self) -> int:
        return len(self._table())

    def keys(self):
        return self._table().keys()

    def values(self):
        return self._table().values()

    def items(self):
        return self._table().items()

    def __eq__(self, other) -> bool:
        return self._table() == dict(other)

    def __ne__(self, other) -> bool:
        return not self.__eq__(other)

    def __repr__(self) -> str:
        return repr(self._table())

    def __setitem__(self, key, value):
        raise TypeError("_BEAT_LIGHTING là dữ liệu trong config/, không sửa được từ code")

    def update(self, *args, **kwargs):
        raise TypeError("_BEAT_LIGHTING là dữ liệu trong config/, không sửa được từ code")


_BEAT_LIGHTING = _BeatLightingView()


def _beat_keywords() -> tuple[tuple[str, str], ...]:
    """The beat keyword table, in priority order, read from config.

    Replaces the ``_BEAT_KEYWORDS`` literal: the order is the ``priority`` field
    in `config/prompt/beat_keywords.yaml`, not the line order in a Python file
    (D-96).
    """
    return tuple((keyword.keyword, keyword.beat) for keyword in _config().beat_keywords.keywords)


class _BeatKeywordsView(tuple):
    """A tuple view over the configured beat keywords.

    Kept as a module-level name so existing imports (``from
    app.nanobanana_prompt_rules import _BEAT_KEYWORDS``) keep working, while the
    actual content comes from the YAML on every access.
    """

    def __new__(cls):
        return super().__new__(cls, ())

    def __iter__(self):
        return iter(_beat_keywords())

    def __len__(self) -> int:
        return len(_beat_keywords())

    def __getitem__(self, item):
        return _beat_keywords()[item]

    def __contains__(self, item) -> bool:
        return item in _beat_keywords()

    def __eq__(self, other) -> bool:
        return tuple(_beat_keywords()) == tuple(other)

    def __ne__(self, other) -> bool:
        return not self.__eq__(other)

    def __hash__(self) -> int:
        return hash(tuple(_beat_keywords()))

    def __repr__(self) -> str:
        return repr(list(_beat_keywords()))


_BEAT_KEYWORDS = _BeatKeywordsView()


def _detect_beat(text: str, visual: str = "") -> str:
    """Detect dominant emotional beat.

    Priority: explicit [BEAT:xxx] tag in visual_description (injected by storyboard LLM)
    → keyword scan of story_beat + narration → default.

    The keyword table and the tag pattern come from
    `config/prompt/beat_keywords.yaml` (D-96).
    """
    config = _config()
    beats = config.beat_lighting.beats
    # 1. Explicit tag wins — [BEAT:horror], [BEAT: dread], etc.
    tagged = config.beat_keywords.tagged_beat(visual)
    if tagged and tagged in beats:
        return tagged
    # 2. Keyword scan of story_beat + narration (NOT visual_description)
    matched = config.beat_keywords.matched_keyword(text)
    if matched is not None:
        return matched.beat
    return config.beat_keywords.default_beat



def _is_environment_only(visual: str, shot: str, action: str = "") -> bool:
    """Return True when the shot is clearly an establishing/environment frame with no subject.

    The signals come from `config/prompt/character_identity.yaml` (D-96).
    """
    combined = (visual + " " + shot + " " + action).lower()
    identity = _config().character_identity
    has_env = any(k in combined for k in identity.environment_signals)
    has_subject = any(k in combined for k in identity.subject_signals)
    return has_env and not has_subject


def character_present(scene: dict[str, Any]) -> bool:
    """Decide whether the protagonist is actually in frame for this scene.

    The SystemOne ``shot_type`` is the authority the director already paid for:
    a portrait shot has him, a wide establishing or object-detail shot does not.
    Framing wins over narration wording — first-person prose mentions him constantly
    without putting him on screen.
    """
    shot_type = str(scene.get("shot_type") or "").strip().lower()
    visual = str(scene.get("visual_description") or "").strip()
    shot = str(scene.get("shot") or "").strip()
    action = _extract_action_desc(scene)

    if shot_type == "character_portrait":
        return True
    if shot_type == "wide_establishing":
        return False
    if shot_type == "close_up_detail":
        # A detail shot is a prop shot unless a body part is explicitly attributed to a
        # person. Bare nouns like "eyes" are ambiguous ("drowned eyes" is the building).
        # The attribution tokens live in `config/prompt/character_identity.yaml` (D-96).
        detail_text = (visual + " " + action).lower()
        identity = _config().character_identity
        if any(k in detail_text for k in identity.name_tokens):
            return True
        return any(k in detail_text for k in identity.detail_attribution_tokens)

    return not _is_environment_only(visual, shot, action)


def _extract_action_desc(scene: dict[str, Any]) -> str:
    """Pull the most specific action description from the scene dict."""
    visual = str(scene.get("visual_description") or "").strip()
    story_beat = str(scene.get("story_beat") or "").strip()
    narration = str(scene.get("narration") or "").strip()

    if visual and len(visual) > 15:
        return visual[:300]
    if story_beat and len(story_beat) > 15:
        return story_beat[:250]
    if narration and len(narration) > 15:
        cleaned = re.sub(r'["\']', "", narration)
        sentences = re.split(r"(?<=[.!?])\s+", cleaned)
        return " ".join(sentences[:2])[:200]
    return "An ominous investigation unfolds in shadows."


# The protagonist by name. A scene that is not about him must not name him, or the
# reference-anchor rule would pull him back into frame. The pattern and the
# replacement come from `config/prompt/character_identity.yaml` (D-96).
def _name_regex() -> re.Pattern[str]:
    """The configured protagonist-name pattern (compiled, cached by the loader)."""
    identity = _config().character_identity
    return re.compile(identity.name_pattern, re.IGNORECASE)


def _strip_character_names(text: str) -> str:
    """Remove protagonist proper names from a description used on a non-character shot."""
    identity = _config().character_identity
    stripped = _name_regex().sub(identity.name_replacement, text)
    return re.sub(r"\s{2,}", " ", stripped).strip()


def build_nanobanana_image_prompt(scene: dict[str, Any]) -> str:
    """Build a scene-adaptive positive prompt conforming to NANOBANANA_IMAGE_RULES.

    Key fix over old version: lighting and palette are chosen per emotional beat,
    not hardcoded. Every scene should feel visually distinct.
    """
    shot = str(scene.get("shot") or "Cinematic horror medium shot").strip()
    action_desc = _extract_action_desc(scene)
    visual = str(scene.get("visual_description") or "").strip()

    # Derive emotional beat
    # Priority: [BEAT:xxx] tag in visual_description → keyword scan of story_beat+narration
    beat_source = " ".join(
        [
            str(scene.get("story_beat") or ""),
            str(scene.get("narration") or ""),
        ]
    )
    beat = _detect_beat(beat_source, visual=visual)
    lighting, palette = _config().beat_lighting.for_beat(beat)

    # Subject clause — the director's shot_type decides whether Victor is in frame.
    if character_present(scene):
        subject_clause = (
            f"Subject: {_character_spec()}, matching reference image identity. "
            f"Action and context: {action_desc}."
        )
    else:
        # Strip the protagonist's name: a shot without him must not name him, otherwise
        # the reference-anchor rule drags him back into frame.
        subject_clause = f"Subject and environment: {_strip_character_names(action_desc)}. No person in frame."

    parts = [
        "16:9 full-bleed single continuous still frame.",
        f"Camera framing: {shot}.",
        subject_clause,
        f"Lighting: {lighting}.",
        f"Color palette: {palette}.",
        f"STYLE LOCK: {_style_lock()}. Never photorealistic, anime, 3D render, or comic panel grid.",
    ]
    prompt = " ".join(parts)

    # Safety check: if character keywords are present, guarantee validation requirements are met
    p_lower = prompt.lower()
    identity = _config().character_identity
    if character_present(scene) and identity.mentions_character(p_lower):
        if not identity.has_reference(p_lower):
            prompt += identity.reference_clause
        if not identity.has_costume(p_lower):
            prompt += identity.costume_clause

    return prompt


def build_nanobanana_negative_prompt() -> str:
    return _negative_prompt()


# Self-check
if __name__ == "__main__":
    _scenes = [
        {
            "shot": "Low-angle medium shot",
            "story_beat": "Victor discovers the blood-soaked letter",
            "visual_description": "",
        },
        {
            "shot": "Wide establishing",
            "visual_description": "wide establishing shot of abandoned exterior building, no figures",
            "narration": "",
        },
        {
            "shot": "Close-up",
            "narration": "I remembered her face. The warmth of that afternoon felt like another life.",
            "visual_description": "",
        },
        {
            "shot": "Medium shot",
            "story_beat": "A ghost appears in the hallway",
            "visual_description": "eerie spirit materializes in fog",
        },
    ]
    for s in _scenes:
        p = build_nanobanana_image_prompt(s)
        assert "16:9" in p
        assert "STYLE LOCK" in p
        assert len(p) > 100
        print(f"[{s['shot']}] beat={'memory' if 'memory' in p else 'detected'}")
        print(p[:120], "...\n")

    # Framing decides who is in frame, not the narration wording.
    _portrait = {
        "shot_type": "character_portrait",
        "shot": "Character portrait shot",
        "narration": "I could not look away from him.",
    }
    _wide = {
        "shot_type": "wide_establishing",
        "shot": "Wide establishing shot",
        "narration": "I watched the manor sink into the fog.",
    }
    _detail = {
        "shot_type": "close_up_detail",
        "shot": "Close-up detail shot",
        "visual_description": "a rusted iron key resting on wet stone",
    }
    assert character_present(_portrait) is True
    assert character_present(_wide) is False
    assert character_present(_detail) is False

    # A non-character shot must not name him, or the reference anchor pulls him back in.
    _wide_prompt = build_nanobanana_image_prompt(
        {
            "shot_type": "wide_establishing",
            "shot": "Wide establishing shot",
            "visual_description": "wide establishing shot of the drowned manor, no figures",
            "narration": "Victor watched the manor sink into the fog.",
        }
    )
    assert "Victor" not in _wide_prompt
    assert "No person in frame" in _wide_prompt
    assert "reference image" not in _wide_prompt.lower()

    # A portrait shot keeps him, anchored to the reference image.
    _portrait_prompt = build_nanobanana_image_prompt(_portrait)
    _identity = _config().character_identity
    assert any(token in _portrait_prompt.lower() for token in _identity.reference_tokens)
    assert any(token in _portrait_prompt.lower() for token in _identity.costume_tokens)

    print("OK")
