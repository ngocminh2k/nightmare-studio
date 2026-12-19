"""Config-as-data loader for the platform layer (D-96, PLATFORM_ARCHITECTURE §3).

Everything that used to be a content keyword list, threshold or provider `if/elif`
lives in `config/*.yaml`. This module only *reads and validates* that data — it never
decides content itself.

Design rules enforced here:

* **No silent defaults** for anything that changes behaviour (P-5). A missing file, a
  missing required key or an unknown reference is a :class:`ConfigError` that names the
  file, the key path and the fix (CODING_STANDARDS §4).
* **Secrets never leak.** `${ENV_VAR}` references are resolved at load time, and any
  key that looks like a credential is masked in ``repr()``, in ``masked_settings()``
  and in every error message.
* **Hot reload.** Loads are cached per ``(root, file mtimes/sizes, used env values)`` so
  editing a YAML file is picked up at the next load without restarting anything.
* **Deterministic.** File order, rule order and keyword order are explicit, so the same
  tree always produces the same objects.
"""

from __future__ import annotations

import os
import re
from dataclasses import dataclass, field
from pathlib import Path
from types import MappingProxyType
from typing import Any, Mapping

import yaml

CONFIG_DIR_ENV = "NIGHTMARE_CONFIG_DIR"
ALLOW_SYNTHETIC_ENV = "NIGHTMARE_ALLOW_SYNTHETIC_MEDIA"

#: Adapter kinds the platform ships (P-4: adding a vendor is a YAML block, not a class).
ADAPTER_KINDS = frozenset({"openai_compatible", "http_json", "command", "gemini", "router_text"})

#: Allowed rule severities. `block` stops the stage, `warn` continues, `log` records only.
SEVERITIES = frozenset({"block", "warn", "log"})

#: Where a rule may be overridden. `global` rules are engine invariants: no project and
#: no episode may switch them off.
SCOPES = frozenset({"global", "project", "episode"})

#: The op set from PLATFORM_ARCHITECTURE §3.2 — enough to port every rule in the code
#: without writing new Python per rule. Three ops are added on top of §3.2 so that a
#: *violation* condition (`when` = điều kiện vi phạm) can be written without wrapping it
#: in `not_`: `min_chars_exceeded` (spec §3.2 already uses it in its own MOTION-001
#: example), `numeric_lt` and `numeric_gt`.
TOKEN_OPS = frozenset({"contains_any", "contains_none", "missing_any_token"})
REGEX_OPS = frozenset({"regex", "regex_not"})
LENGTH_OPS = frozenset({"min_chars", "max_chars", "min_chars_exceeded", "min_words", "max_words"})
NUMERIC_OPS = frozenset({"numeric_gte", "numeric_lte", "numeric_lt", "numeric_gt"})
FILE_OPS = frozenset({"file_exists", "file_min_bytes"})
RULE_OPS = frozenset(TOKEN_OPS | REGEX_OPS | LENGTH_OPS | NUMERIC_OPS | FILE_OPS | {"enum_allowed"})
COMBINATORS = frozenset({"all_of", "any_of", "not_"})

#: Provider ids that synthesise fake media. Never allowed as a primary/fallback unless
#: explicitly enabled for a test run (D-102, AGENTS §4.1).
SYNTHETIC_PROVIDER_IDS = frozenset({"deterministic", "mock", "silence", "pink_noise"})

MASK = "***"

#: Whole-token matcher: the token must not be glued to letters/digits. Used for the
#: character vocabulary, where substring matching would make "victorian" look like
#: the protagonist "victor" (the trap already fixed once in app/validation.py).
_TOKEN_CACHE: dict[str, re.Pattern[str]] = {}


def _token_in(text: str, token: str) -> bool:
    """True when ``token`` occurs in ``text`` as a whole word (case-insensitive)."""
    pattern = _TOKEN_CACHE.get(token)
    if pattern is None:
        pattern = re.compile(rf"(?<![0-9A-Za-z]){re.escape(token)}(?![0-9A-Za-z])", re.IGNORECASE)
        _TOKEN_CACHE[token] = pattern
    return pattern.search(text) is not None


#: `${ENV_VAR}` / `${ENV_VAR:-default}`. Only UPPER_CASE names are environment
#: references — lowercase placeholders such as `${request_id}` are response templates.
_ENV_PATTERN = re.compile(r"\$\{([A-Z][A-Z0-9_]*)(?::-([^}]*))?\}")

_SECRET_KEY_PATTERN = re.compile(
    r"(token|secret|password|passwd|api[_-]?key|apikey|auth|credential|bearer|private[_-]?key)",
    re.IGNORECASE,
)

_YAML_SUFFIXES = (".yaml", ".yml")

_RULE_REQUIRED_KEYS = ("id", "stage", "severity", "when", "rationale", "message")


class ConfigError(ValueError):
    """Raised when `config/` is missing, malformed, or points at something unknown.

    The message always names the file, the key path inside it, and what to do next.

    It derives from :class:`ValueError` so that the long-standing contract of the
    public helpers ("an unusable setting raises ValueError") keeps holding for callers
    that were written before the config layer existed.
    """


# ---------------------------------------------------------------------------
# Secret masking
# ---------------------------------------------------------------------------


def is_secret_key(key: str) -> bool:
    """Return True when a config key name denotes a credential."""
    return bool(_SECRET_KEY_PATTERN.search(key))


def mask_secrets(value: Any) -> Any:
    """Recursively replace credential values with ``***`` (safe for repr/logs)."""
    if isinstance(value, Mapping):
        return {
            key: (MASK if is_secret_key(str(key)) and item not in (None, "") else mask_secrets(item))
            for key, item in value.items()
        }
    if isinstance(value, (list, tuple)):
        return [mask_secrets(item) for item in value]
    return value


# ---------------------------------------------------------------------------
# Loaded objects
# ---------------------------------------------------------------------------


@dataclass(frozen=True)
class SceneRange:
    """Design target for how many scenes an episode should have."""

    min: int
    max: int


@dataclass(frozen=True)
class StrategicConfig:
    """Episode-level strategy (D-71). `project_strategy` in the DB overrides this."""

    target_duration_minutes: float
    scenes_per_episode: SceneRange
    raw: Mapping[str, Any] = field(default_factory=dict, repr=False)


@dataclass(frozen=True)
class ResourceSpec:
    """One scheduler semaphore (P-6): episodes are limited by physical resources."""

    name: str
    concurrency: int
    reason: str
    cooldown_s: float | None = None
    batch_size: int | None = None
    shared_lease_with: tuple[str, ...] = ()


@dataclass(frozen=True)
class ProviderSpec:
    """A declared provider (P-4). Shape of the request is data, not a class."""

    id: str
    kind: str
    capabilities: tuple[str, ...]
    limits: Mapping[str, Any] = field(default_factory=dict)
    cost: Mapping[str, Any] = field(default_factory=dict)
    cooldown: Mapping[str, Any] = field(default_factory=dict)
    health: Mapping[str, Any] = field(default_factory=dict)
    request: Mapping[str, Any] = field(default_factory=dict)
    response: Mapping[str, Any] = field(default_factory=dict)
    extra_body: Mapping[str, Any] = field(default_factory=dict)
    argv: tuple[str, ...] = ()
    settings: Mapping[str, Any] = field(default_factory=dict, repr=False)

    def setting(self, key: str, default: Any = None) -> Any:
        """Read any declared key (``base_url``, ``api_key``, …) from the provider block."""
        value = self.settings.get(key, default)
        return value

    @property
    def base_url(self) -> str | None:
        """Declared base URL after `${ENV}` interpolation (never a secret)."""
        value = self.settings.get("base_url")
        return None if value is None else str(value)

    @property
    def path(self) -> str | None:
        """Declared request path for `openai_compatible`-style providers."""
        value = self.settings.get("path")
        return str(value) if value else None

    def masked_settings(self) -> Mapping[str, Any]:
        """The provider block with credentials replaced by ``***``."""
        return mask_secrets(self.settings)

    def __repr__(self) -> str:  # never prints a credential
        return (
            f"ProviderSpec(id={self.id!r}, kind={self.kind!r}, "
            f"capabilities={self.capabilities!r}, limits={dict(self.limits)!r})"
        )


@dataclass(frozen=True)
class CapabilityRoute:
    """Who serves a capability. `fallback == ()` means "do not silently switch" (P-5)."""

    primary: str
    fallback: tuple[str, ...] = ()


@dataclass(frozen=True)
class RuleSpec:
    """One content rule: id, severity, scope, reason, condition (P-2)."""

    id: str
    stage: tuple[str, ...]
    severity: str
    rationale: str
    message: str
    when: Mapping[str, Any]
    scope: str = "project"
    enabled: bool = True
    expires_at: str | None = None
    source: str = ""

    def applies_to(self, stage: str) -> bool:
        """True when this rule runs at ``stage`` (a rule may list several stages)."""
        return stage in self.stage


@dataclass(frozen=True)
class BeatKeyword:
    """A keyword → emotional beat mapping with an explicit priority."""

    priority: int
    keyword: str
    beat: str


@dataclass(frozen=True)
class BeatKeywordsConfig:
    """Beat detection data (replaces ``_BEAT_KEYWORDS`` in the Python module)."""

    match: str
    keywords: tuple[BeatKeyword, ...]
    default_beat: str
    allowed_beats: tuple[str, ...]
    beat_tag_pattern: str | None = None
    hyphen_to_space: bool = True
    source: str = ""

    def _normalize(self, text: str) -> str:
        normalized = text.lower()
        if self.hyphen_to_space:
            normalized = normalized.replace("-", " ")
        return normalized

    def matched_keyword(self, text: str) -> BeatKeyword | None:
        """Return the highest-priority keyword present in ``text``, or None."""
        normalized = self._normalize(text)
        tokens: set[str] = set()
        if self.match == "word":
            tokens = set(re.findall(r"[a-z0-9']+", normalized))
        for keyword in self.keywords:
            if self.match == "word":
                if keyword.keyword in tokens:
                    return keyword
            elif keyword.keyword in normalized:
                return keyword
        return None

    def tagged_beat(self, visual: str) -> str | None:
        """Read an explicit ``[BEAT:xxx]`` tag out of the visual description."""
        if not self.beat_tag_pattern or not visual:
            return None
        match = re.search(self.beat_tag_pattern, visual, re.IGNORECASE)
        if not match:
            return None
        candidate = match.group(1).lower()
        return candidate if candidate in self.allowed_beats else None

    def find_beat(self, text: str, visual: str = "") -> str:
        """Beat for a scene: explicit tag first, then keyword priority, then default."""
        tagged = self.tagged_beat(visual)
        if tagged:
            return tagged
        matched = self.matched_keyword(text)
        return matched.beat if matched else self.default_beat


@dataclass(frozen=True)
class PacingKeywordsConfig:
    """Pacing / framing keyword categories (replaces `_words()` constants)."""

    match: str
    categories: Mapping[str, tuple[str, ...]] = field(default_factory=dict)
    decisions: Mapping[str, Any] = field(default_factory=dict)
    source: str = ""

    def tokens(self, text: str) -> frozenset[str]:
        """Whole-word tokens of ``text`` (``[a-z]+``, same as ``systemone._words``)."""
        return frozenset(re.findall(r"[a-z]+", text.lower()))

    def has_word(self, text: str, category: str) -> bool:
        """True when ``text`` contains a keyword of ``category`` as a whole word."""
        try:
            keywords = self.categories[category]
        except KeyError:
            raise KeyError(
                f"Unknown pacing category {category!r}; declared categories: {sorted(self.categories)}"
            ) from None
        tokens = self.tokens(text)
        return any(keyword in tokens for keyword in keywords)

    def categories_for(self, text: str) -> tuple[str, ...]:
        """Every category whose keyword appears in ``text``, in declaration order."""
        tokens = self.tokens(text)
        return tuple(
            name for name, keywords in self.categories.items() if any(keyword in tokens for keyword in keywords)
        )

    def decide(self, question: str, text: str) -> Any:
        """The answer to ``question`` for ``text``, read from the decision table.

        The table lives in `config/prompt/pacing_keywords.yaml` so that neither the
        vocabulary nor the category→answer mapping is a literal in the code
        (D-96). The first category that matches wins — the categories are tried in
        the order they are declared in the YAML.

        Raises:
            KeyError: the question is not declared in the config.
        """
        try:
            table = self.decisions[question]
        except KeyError:
            raise KeyError(
                f"Pacing question {question!r} is not declared in the config; "
                f"declared questions: {sorted(self.decisions)}"
            ) from None
        for category, answer in table.items():
            if category == "default":
                continue
            if self.has_word(text, category):
                return answer
        return table.get("default")


@dataclass(frozen=True)
class BeatLightingConfig:
    """Emotional beat → (lighting description, palette description).

    Replaces the ``_BEAT_LIGHTING`` table in ``app/nanobanana_prompt_rules.py``.
    The table is art direction: every scene picks its lighting from the beat it
    belongs to, so a wrong beat turns the whole episode one colour.
    """

    beats: Mapping[str, tuple[str, str]] = field(default_factory=dict)
    default_beat: str = "default"
    source: str = ""

    def for_beat(self, beat: str) -> tuple[str, str]:
        """Lighting + palette of ``beat``; the default entry when the beat is unknown."""
        return self.beats.get(beat, self.beats[self.default_beat])

    def __getitem__(self, beat: str) -> tuple[str, str]:
        """Mapping-style access so ``config.beat_lighting[beat]`` keeps working."""
        return self.for_beat(beat)

    def get(self, beat: str, default: Any = None) -> Any:
        """``dict.get``-style access with an explicit default."""
        if beat in self.beats:
            return self.beats[beat]
        return default


@dataclass(frozen=True)
class CharacterIdentityConfig:
    """Protagonist vocabulary and framing signals.

    Replaces the word lists in ``app/nanobanana_prompt_rules.py`` (the character
    name tokens, the costume/reference tokens, the environment/subject signals and
    the detail-shot attribution tokens).
    """

    name_tokens: tuple[str, ...] = ()
    name_pattern: str = ""
    name_replacement: str = "the figure"
    reference_tokens: tuple[str, ...] = ()
    costume_tokens: tuple[str, ...] = ()
    #: The clause appended when the prompt names the protagonist but locks no identity.
    reference_clause: str = ", matching reference image character identity"
    #: The clause appended when the prompt describes no costume item.
    costume_clause: str = ""
    environment_signals: tuple[str, ...] = ()
    subject_signals: tuple[str, ...] = ()
    detail_attribution_tokens: tuple[str, ...] = ()
    source: str = ""

    def mentions_character(self, text: str) -> bool:
        """True when ``text`` names the protagonist.

        Matched on WHOLE WORDS: "victorian" (a Victorian manor) must not read as
        the protagonist "victor" — that trap was already fixed once in
        app/validation.py:56 and must not come back.
        """
        lowered = text.lower()
        return any(_token_in(lowered, token) for token in self.name_tokens)

    def has_reference(self, text: str) -> bool:
        """True when ``text`` locks the identity via a reference image.

        Substring match, exactly like the code this replaced: the prompt says
        "matching reference image identity", so the phrase "reference image"
        must be found anywhere in the text.
        """
        lowered = text.lower()
        return any(token in lowered for token in self.reference_tokens)

    def has_costume(self, text: str) -> bool:
        """True when ``text`` describes at least one costume item.

        Substring match, exactly like the code this replaced. "fur collar" is two
        words but one phrase, and it must still match.
        """
        lowered = text.lower()
        return any(token in lowered for token in self.costume_tokens)


@dataclass(frozen=True)
class ImageRulesConfig:
    """Prompt copy sent to the LLM / Nano Banana (art direction wording).

    Replaces the ``NANOBANANA_IMAGE_RULES`` / ``NANOBANANA_STYLE_LOCK`` /
    ``VICTOR_KANE_CHARACTER_SPEC`` literals in
    ``app/nanobanana_prompt_rules.py``.

    **Không có ``negative_prompt``** (D-150): Nano Banana không có field negative
    prompt, và viết "no X" vào prompt khiến model vẫn đọc thấy "X". Mọi ràng
    buộc "tránh" được diễn đạt bằng positive framing.
    """

    image_rules: str = ""
    style_lock: str = ""
    character_spec: str = ""
    background_prompt_guide: str = ""
    character_prompt_guide: str = ""
    prompt_output_format: str = ""
    source: str = ""


@dataclass(frozen=True)
class QualityRubricConfig:
    """Blind quality-gate vocabulary (narrative style signals).

    Replaces the opener/hook regexes and the tension-beat set in
    ``app/quality_gate.py``. The heuristic itself stays in code (AGENTS §4.6);
    only the vocabulary it matches on is data.
    """

    strong_hook_pattern: str = ""
    abstract_openers_pattern: str = ""
    tension_beats: tuple[str, ...] = ()
    long_scene_beats: tuple[str, ...] = ()
    style_lock_marker: str = "STYLE LOCK"
    subject_markers: tuple[str, ...] = ()
    source: str = ""

    def strong_hook(self, text: str) -> bool:
        """True when the narration opens with a concrete action/sound."""
        return bool(re.match(self.strong_hook_pattern, text, re.IGNORECASE))

    def abstract_opener(self, text: str) -> bool:
        """True when the narration opens with abstract philosophy."""
        return bool(re.match(self.abstract_openers_pattern, text, re.IGNORECASE))


@dataclass(frozen=True)
class StudioConfig:
    """Everything `config/` declares, validated and immutable."""

    root: Path
    strategic: StrategicConfig
    resources: Mapping[str, ResourceSpec]
    providers: Mapping[str, ProviderSpec]
    capabilities: Mapping[str, CapabilityRoute]
    rules: tuple[RuleSpec, ...]
    beat_keywords: BeatKeywordsConfig
    pacing_keywords: PacingKeywordsConfig
    #: Legacy media modes → the provider class they serve (declared, not coded).
    media_modes: Mapping[str, Mapping[str, Any]] = field(default_factory=dict)
    beat_lighting: BeatLightingConfig = field(default_factory=BeatLightingConfig)
    character_identity: CharacterIdentityConfig = field(default_factory=CharacterIdentityConfig)
    quality_rubric: QualityRubricConfig = field(default_factory=QualityRubricConfig)
    image_rules: ImageRulesConfig = field(default_factory=ImageRulesConfig)
    tts: Mapping[str, Any] = field(default_factory=dict)
    warnings: tuple[str, ...] = ()

    def provider(self, provider_id: str) -> ProviderSpec:
        """Return a declared provider, or raise :class:`ConfigError` naming what exists."""
        try:
            return self.providers[provider_id]
        except KeyError:
            raise ConfigError(
                f"{self.root / 'providers.yaml'}: provider {provider_id!r} chưa được khai báo. "
                f"Cách sửa: thêm block `providers.{provider_id}` hoặc dùng một trong: {sorted(self.providers)}."
            ) from None

    def provider_for(self, capability: str) -> ProviderSpec:
        """Resolve the primary provider of a capability (no silent fallback, P-5)."""
        try:
            route = self.capabilities[capability]
        except KeyError:
            raise ConfigError(
                f"{self.root / 'providers.yaml'}: capability {capability!r} chưa được khai báo. "
                f"Cách sửa: thêm mục `capabilities.{capability}` với `primary` + `fallback: []` "
                f"(hoặc một trong: {sorted(self.capabilities)})."
            ) from None
        return self.provider(route.primary)

    def resource(self, name: str) -> ResourceSpec:
        """Return a declared resource semaphore, or raise :class:`ConfigError`."""
        try:
            return self.resources[name]
        except KeyError:
            raise ConfigError(
                f"{self.root / 'resources.yaml'}: resource {name!r} chưa được khai báo. "
                f"Cách sửa: thêm mục `resources.{name}` hoặc dùng một trong: {sorted(self.resources)}."
            ) from None


# ---------------------------------------------------------------------------
# Read context: interpolation, warnings, error rendering
# ---------------------------------------------------------------------------


class _Context:
    """Per-load state: root, env substitutions and collected warnings."""

    def __init__(self, root: Path) -> None:
        self.root = root
        self.warnings: list[str] = []
        self.env_used: dict[str, str | None] = {}

    # -- helpers -----------------------------------------------------------

    def rel(self, path: Path) -> str:
        try:
            return path.resolve().relative_to(self.root).as_posix()
        except ValueError:
            return str(path)

    def warn(self, message: str) -> None:
        self.warnings.append(message)

    def error(self, path: Path, key_path: str, problem: str, fix: str) -> ConfigError:
        return ConfigError(f"{self.rel(path)}: `{key_path}` {problem}. Cách sửa: {fix}")

    def require_file(self, name: str) -> Path:
        path = self.root / name
        if not path.is_file():
            raise ConfigError(
                f"{name}: không tìm thấy file cấu hình bắt buộc (đang tìm ở {path}). "
                f"Cách sửa: tạo {name} trong {self.root} hoặc trỏ biến môi trường "
                f"{CONFIG_DIR_ENV} vào thư mục config đúng."
            )
        return path

    # -- YAML + env --------------------------------------------------------

    def load_yaml(self, path: Path) -> Mapping[str, Any]:
        try:
            raw = yaml.safe_load(path.read_text(encoding="utf-8"))
        except yaml.YAMLError as exc:
            raise ConfigError(
                f"{self.rel(path)}: YAML không hợp lệ ({exc}). "
                f"Cách sửa: sửa cú pháp YAML của file này (thường là thụt lề hoặc dấu ':' thiếu)."
            ) from exc
        except OSError as exc:
            raise ConfigError(
                f"{self.rel(path)}: không đọc được file ({exc}). Cách sửa: kiểm tra quyền đọc file."
            ) from exc
        if raw is None:
            raise ConfigError(
                f"{self.rel(path)}: file rỗng. Cách sửa: thêm `version: 1` và nội dung cấu hình bắt buộc."
            )
        if not isinstance(raw, dict):
            raise ConfigError(
                f"{self.rel(path)}: nội dung gốc phải là mapping YAML (key: value). "
                f"Cách sửa: bọc nội dung trong các khoá có tên, ví dụ `version: 1`."
            )
        return self.interpolate(raw, path, "")

    def interpolate(self, value: Any, path: Path, key_path: str) -> Any:
        if isinstance(value, str):
            return self._interpolate_text(value, path, key_path)
        if isinstance(value, Mapping):
            return {
                key: self.interpolate(item, path, f"{key_path}.{key}" if key_path else str(key))
                for key, item in value.items()
            }
        if isinstance(value, list):
            return [self.interpolate(item, path, f"{key_path}[{index}]") for index, item in enumerate(value)]
        return value

    def _interpolate_text(self, text: str, path: Path, key_path: str) -> str:
        if "${" not in text:
            return text

        def replace(match: re.Match[str]) -> str:
            name, default = match.group(1), match.group(2)
            value = os.environ.get(name)
            self.env_used[name] = value
            if value:
                return value
            if default is not None:
                return default
            self.warn(
                f"{self.rel(path)}: `{key_path}` tham chiếu ${{{name}}} nhưng biến môi trường chưa đặt "
                f"⇒ thay bằng chuỗi rỗng. Cách sửa: thêm {name} vào .env hoặc dùng ${{{name}:-giá-trị-mặc-định}}."
            )
            return ""

        return _ENV_PATTERN.sub(replace, text)


# ---------------------------------------------------------------------------
# Small validators
# ---------------------------------------------------------------------------


def _as_mapping(ctx: _Context, path: Path, key_path: str, raw: Any) -> Mapping[str, Any]:
    if not isinstance(raw, dict):
        raise ctx.error(
            path,
            key_path,
            f"phải là mapping (key: value) nhưng đang là {type(raw).__name__}",
            "sửa thành các dòng `ten_khoa: gia_tri`.",
        )
    return raw


def _require_text(
    ctx: _Context,
    path: Path,
    key_path: str,
    raw: Any,
    *,
    fix: str,
    allow_empty: bool = False,
) -> str:
    if not isinstance(raw, str) or (not allow_empty and not raw.strip()):
        raise ctx.error(path, key_path, "phải là chuỗi khác rỗng", fix)
    return raw.strip() if not allow_empty else raw


def _require_int(ctx: _Context, path: Path, key_path: str, raw: Any, *, minimum: int, fix: str) -> int:
    if isinstance(raw, bool) or not isinstance(raw, int) or raw < minimum:
        raise ctx.error(path, key_path, f"phải là số nguyên >= {minimum} nhưng đang là {raw!r}", fix)
    return raw


def _require_number(ctx: _Context, path: Path, key_path: str, raw: Any, *, fix: str) -> float:
    if isinstance(raw, bool) or not isinstance(raw, (int, float)):
        raise ctx.error(path, key_path, f"phải là số nhưng đang là {raw!r}", fix)
    return float(raw)


def _str_tuple(
    ctx: _Context, path: Path, key_path: str, raw: Any, *, fix: str, allow_scalar: bool = True
) -> tuple[str, ...]:
    if allow_scalar and isinstance(raw, str):
        raw = [raw]
    if not isinstance(raw, list) or any(not isinstance(item, str) or not item.strip() for item in raw):
        raise ctx.error(path, key_path, f"phải là danh sách chuỗi nhưng đang là {raw!r}", fix)
    return tuple(item.strip() for item in raw)


def _raw_str_tuple(ctx: _Context, path: Path, key_path: str, raw: Any, *, fix: str) -> tuple[str, ...]:
    """Like :func:`_str_tuple` but KEEPS the leading/trailing spaces of each item.

    Some signals are matched as a SUBSTRING and rely on their padding: the old
    ``subject_signals`` tuple used ``" man "``, ``" he "``, ``" his "`` … so that
    "he" does not match inside "the" and "man" does not match inside "woman".
    Stripping the padding would silently change that behaviour.
    """
    if isinstance(raw, str):
        raw = [raw]
    if not isinstance(raw, list) or any(not isinstance(item, str) or not item.strip() for item in raw):
        raise ctx.error(path, key_path, f"phải là danh sách chuỗi nhưng đang là {raw!r}", fix)
    return tuple(item for item in raw)


_EXPIRY_DATE = re.compile(r"^\d{4}-\d{2}-\d{2}$")


def _validate_expiry(ctx: _Context, path: Path, key_path: str, raw: Any) -> str:
    from datetime import date, datetime

    text = _require_text(
        ctx,
        path,
        key_path,
        raw,
        fix="dùng định dạng ISO, ví dụ `expires_at: '2026-12-31'` hoặc '2026-12-31T23:59:59+00:00'.",
    )
    try:
        if _EXPIRY_DATE.match(text):
            date.fromisoformat(text)
        else:
            datetime.fromisoformat(text.replace("Z", "+00:00"))
    except ValueError as exc:
        raise ctx.error(
            path,
            key_path,
            f"không phải ngày ISO hợp lệ ({text!r})",
            "dùng `YYYY-MM-DD` hoặc `YYYY-MM-DDTHH:MM:SS+00:00`.",
        ) from exc
    return text


# ---------------------------------------------------------------------------
# Rule condition normalization
# ---------------------------------------------------------------------------

_LEAF_KEYS = frozenset({"op", "field", "value", "tokens", "pattern", "allowed", "case_sensitive"})


def _normalize_condition(ctx: _Context, path: Path, key_path: str, raw: Any) -> dict[str, Any]:
    """Validate one condition node and return its canonical dict form."""
    if isinstance(raw, list):
        if not raw:
            raise ctx.error(path, key_path, "danh sách điều kiện rỗng", "thêm ít nhất một điều kiện con.")
        return {
            "all_of": [_normalize_condition(ctx, path, f"{key_path}[{index}]", item) for index, item in enumerate(raw)]
        }
    if not isinstance(raw, dict):
        raise ctx.error(
            path,
            key_path,
            f"phải là điều kiện (mapping có `op`) nhưng đang là {type(raw).__name__}",
            "dùng `op: <tên op>` + `field:`/`value:`, hoặc `all_of`/`any_of`/`not_`.",
        )

    combinators = [name for name in ("all_of", "any_of") if name in raw]
    if len(combinators) > 1:
        raise ctx.error(
            path,
            key_path,
            f"một node chỉ được có một tổ hợp ({sorted(COMBINATORS)}) nhưng đang có {combinators}",
            "tách thành node riêng — ví dụ bọc chúng trong `all_of:` — để thứ tự đánh giá rõ ràng.",
        )
    if combinators:
        unknown = set(raw) - set(combinators)
        if unknown:
            raise ctx.error(
                path,
                key_path,
                f"không được trộn khoá khác ({sorted(unknown)}) với {combinators[0]!r}",
                f"tách thành một node chỉ có `{combinators[0]}:`.",
            )
        items = raw[combinators[0]]
        if not isinstance(items, list) or not items:
            raise ctx.error(
                path,
                f"{key_path}.{combinators[0]}",
                "phải là danh sách điều kiện khác rỗng",
                "thêm ít nhất một điều kiện con có `op`.",
            )
        return {
            combinators[0]: [
                _normalize_condition(ctx, path, f"{key_path}.{combinators[0]}[{index}]", item)
                for index, item in enumerate(items)
            ]
        }
    if "not_" in raw:
        unknown = set(raw) - {"not_"}
        if unknown:
            raise ctx.error(
                path,
                key_path,
                f"`not_` không được đi kèm khoá khác ({sorted(unknown)})",
                "dùng duy nhất `not_:` bọc một điều kiện con.",
            )
        return {"not_": _normalize_condition(ctx, path, f"{key_path}.not_", raw["not_"])}

    return _normalize_leaf(ctx, path, key_path, raw)


def _normalize_leaf(ctx: _Context, path: Path, key_path: str, raw: Mapping[str, Any]) -> dict[str, Any]:
    if "op" not in raw:
        raise ctx.error(
            path,
            key_path,
            "thiếu `op`",
            f"thêm `op:` với một trong {sorted(RULE_OPS)}, hoặc bọc bằng `all_of`/`any_of`/`not_`.",
        )
    op = raw["op"]
    if not isinstance(op, str) or op not in RULE_OPS:
        raise ctx.error(
            path,
            f"{key_path}.op",
            f"op {op!r} không tồn tại (op hợp lệ: {sorted(RULE_OPS)})",
            "dùng một op có trong danh sách trên.",
        )
    unknown = set(raw) - _LEAF_KEYS
    if unknown:
        raise ctx.error(
            path,
            key_path,
            f"có khoá không hợp lệ cho op {op!r}: {sorted(unknown)}",
            f"chỉ dùng {sorted(_LEAF_KEYS)} cho một điều kiện.",
        )
    has_field = "field" in raw
    has_value = "value" in raw
    # Threshold ops read `value` as the THRESHOLD and need `field` as the subject, so the
    # "exactly one of field/value" rule only applies to the ops that test a value itself.
    threshold_ops = LENGTH_OPS | NUMERIC_OPS | {"file_min_bytes"}
    if op in threshold_ops:
        if not has_field:
            raise ctx.error(
                path,
                key_path,
                f"op {op!r} cần `field` (trường cần kiểm tra) và `value` (ngưỡng)",
                f"ví dụ `field: motion_prompt`, `op: {op}`, `value: 650`.",
            )
    elif has_field == has_value:
        raise ctx.error(
            path,
            key_path,
            "phải có đúng một trong `field` (đọc từ context) hoặc `value` (hằng số)",
            "thêm `field: <tên trường trong context>` hoặc `value: <hằng số>`.",
        )

    leaf: dict[str, Any] = {"op": op}
    if has_field:
        leaf["field"] = _require_text(
            ctx, path, f"{key_path}.field", raw["field"], fix="dùng tên trường trong context, ví dụ `motion_prompt`."
        )
    elif has_value:
        # `value` is the subject here; keep it off the threshold key so the two never clash.
        leaf["literal"] = raw["value"]

    if op in TOKEN_OPS:
        tokens = raw.get("tokens")
        if not isinstance(tokens, list) or not tokens:
            raise ctx.error(
                path,
                f"{key_path}.tokens",
                "phải là danh sách token khác rỗng",
                "ví dụ `tokens: [coat, fur collar, vest, ring]`.",
            )
        cleaned = [
            _require_text(ctx, path, f"{key_path}.tokens[{index}]", token, fix="mỗi token phải là chuỗi khác rỗng.")
            for index, token in enumerate(tokens)
        ]
        leaf["tokens"] = cleaned

    if op in REGEX_OPS:
        pattern = raw.get("pattern")
        if not isinstance(pattern, str) or not pattern:
            raise ctx.error(
                path,
                f"{key_path}.pattern",
                "phải là biểu thức chính quy khác rỗng",
                r"ví dụ `pattern: '\bvictor\b'`.",
            )
        flags = re.IGNORECASE
        if raw.get("case_sensitive") is True:
            flags = 0
        try:
            re.compile(pattern, flags)
        except re.error as exc:
            raise ctx.error(
                path,
                f"{key_path}.pattern",
                f"không compile được ({exc})",
                "sửa biểu thức chính quy cho hợp lệ.",
            ) from exc
        leaf["pattern"] = pattern
        if "case_sensitive" in raw:
            leaf["case_sensitive"] = bool(raw["case_sensitive"])

    if op in LENGTH_OPS or op == "file_min_bytes":
        limit = raw.get("value")
        if isinstance(limit, bool) or not isinstance(limit, int) or limit < 0:
            raise ctx.error(
                path,
                f"{key_path}.value",
                f"phải là số nguyên >= 0 nhưng đang là {limit!r}",
                "ví dụ `value: 650`.",
            )
        leaf["value"] = limit

    if op in NUMERIC_OPS:
        threshold = raw.get("value")
        if isinstance(threshold, bool) or not isinstance(threshold, (int, float)):
            raise ctx.error(
                path,
                f"{key_path}.value",
                f"phải là số nhưng đang là {threshold!r}",
                "ví dụ `value: 8.0`.",
            )
        leaf["value"] = threshold

    if op == "enum_allowed":
        allowed = raw.get("allowed")
        if not isinstance(allowed, list) or not allowed:
            raise ctx.error(
                path,
                f"{key_path}.allowed",
                "phải là danh sách giá trị khác rỗng",
                "ví dụ `allowed: [character_portrait, wide_establishing]`.",
            )
        leaf["allowed"] = list(allowed)

    return leaf


# ---------------------------------------------------------------------------
# Section parsers
# ---------------------------------------------------------------------------


def _parse_strategic(ctx: _Context) -> StrategicConfig:
    path = ctx.require_file("strategic.yaml")
    doc = ctx.load_yaml(path)
    if "target_duration_minutes" not in doc:
        raise ctx.error(
            path,
            "target_duration_minutes",
            "bị thiếu",
            "thêm `target_duration_minutes: 15` (D-43).",
        )
    target = _require_number(
        ctx,
        path,
        "target_duration_minutes",
        doc["target_duration_minutes"],
        fix="dùng số phút, ví dụ `target_duration_minutes: 15`.",
    )
    if target <= 0:
        raise ctx.error(path, "target_duration_minutes", "phải > 0", "dùng số phút dương, ví dụ 15.")
    scenes_raw = doc.get("scenes_per_episode")
    if scenes_raw is None:
        raise ctx.error(
            path,
            "scenes_per_episode",
            "bị thiếu",
            "thêm `scenes_per_episode: {min: 180, max: 300}` (D-12/D-43).",
        )
    scenes = _as_mapping(ctx, path, "scenes_per_episode", scenes_raw)
    minimum = _require_int(
        ctx, path, "scenes_per_episode.min", scenes.get("min"), minimum=1, fix="dùng số scene tối thiểu, ví dụ 180."
    )
    maximum = _require_int(
        ctx, path, "scenes_per_episode.max", scenes.get("max"), minimum=1, fix="dùng số scene tối đa, ví dụ 300."
    )
    if minimum > maximum:
        raise ctx.error(
            path,
            "scenes_per_episode",
            f"min ({minimum}) lớn hơn max ({maximum})",
            "đặt min <= max.",
        )
    return StrategicConfig(
        target_duration_minutes=target,
        scenes_per_episode=SceneRange(min=minimum, max=maximum),
        raw=MappingProxyType(dict(doc)),
    )


def _parse_resources(ctx: _Context) -> Mapping[str, ResourceSpec]:
    path = ctx.require_file("resources.yaml")
    doc = ctx.load_yaml(path)
    raw_resources = doc.get("resources")
    if not isinstance(raw_resources, dict) or not raw_resources:
        raise ctx.error(
            path,
            "resources",
            "phải là mapping khác rỗng",
            "khai báo semaphore, ví dụ `resources.flow.render: {concurrency: 1, reason: ...}`.",
        )
    parsed: dict[str, ResourceSpec] = {}
    for name, block in raw_resources.items():
        key_path = f"resources.{name}"
        block = _as_mapping(ctx, path, key_path, block)
        concurrency = _require_int(
            ctx,
            path,
            f"{key_path}.concurrency",
            block.get("concurrency"),
            minimum=1,
            fix="dùng số nguyên >= 1 (1 = chỉ một job giữ tài nguyên này tại một lúc).",
        )
        reason = _require_text(
            ctx,
            path,
            f"{key_path}.reason",
            block.get("reason"),
            fix="ghi 1 câu vì sao tài nguyên bị giới hạn (P-2: luật phải có lý do).",
        )
        cooldown = block.get("cooldown_s")
        if cooldown is not None:
            cooldown = _require_number(
                ctx, path, f"{key_path}.cooldown_s", cooldown, fix="dùng số giây, ví dụ `cooldown_s: 5`."
            )
        batch = block.get("batch_size")
        if batch is not None:
            batch = _require_int(
                ctx,
                path,
                f"{key_path}.batch_size",
                batch,
                minimum=1,
                fix="dùng số job tối đa giữ tài nguyên trước khi nhả (fairness, §5.4).",
            )
        shared: tuple[str, ...] = ()
        if "shared_lease_with" in block:
            shared = _str_tuple(
                ctx,
                path,
                f"{key_path}.shared_lease_with",
                block["shared_lease_with"],
                fix="dùng tên resource đã khai báo, ví dụ `shared_lease_with: flow.render`.",
            )
        parsed[str(name)] = ResourceSpec(
            name=str(name),
            concurrency=concurrency,
            reason=reason,
            cooldown_s=cooldown,
            batch_size=batch,
            shared_lease_with=shared,
        )
    for spec in parsed.values():
        for partner in spec.shared_lease_with:
            if partner not in parsed:
                raise ctx.error(
                    path,
                    f"resources.{spec.name}.shared_lease_with",
                    f"trỏ tới resource {partner!r} không tồn tại",
                    f"dùng một trong {sorted(parsed)}.",
                )
    return MappingProxyType(parsed)


_MAPPING_PROVIDER_KEYS = (
    "limits",
    "cost",
    "cooldown",
    "health",
    "request",
    "response",
    "extra_body",
)


def _parse_providers(
    ctx: _Context,
) -> tuple[
    Mapping[str, ProviderSpec],
    Mapping[str, CapabilityRoute],
    Mapping[str, Mapping[str, Any]],
]:
    path = ctx.require_file("providers.yaml")
    doc = ctx.load_yaml(path)
    raw_providers = doc.get("providers")
    if not isinstance(raw_providers, dict) or not raw_providers:
        raise ctx.error(
            path,
            "providers",
            "phải là mapping khác rỗng",
            "khai báo ít nhất một provider, ví dụ `providers.voicestudio: {kind: openai_compatible, ...}`.",
        )

    providers: dict[str, ProviderSpec] = {}
    for provider_id, block in raw_providers.items():
        key_path = f"providers.{provider_id}"
        block = _as_mapping(ctx, path, key_path, block)
        kind = block.get("kind")
        if kind not in ADAPTER_KINDS:
            raise ctx.error(
                path,
                f"{key_path}.kind",
                f"adapter kind {kind!r} không tồn tại (kind hợp lệ: {sorted(ADAPTER_KINDS)})",
                "dùng một trong các adapter kind có sẵn; nếu cần loại mới thì mở rộng adapter, "
                "không viết class riêng cho từng nhà cung cấp (P-4).",
            )
        capabilities = _str_tuple(
            ctx,
            path,
            f"{key_path}.capabilities",
            block.get("capabilities"),
            fix="liệt kê capability provider này phục vụ, ví dụ `capabilities: [tts]`.",
        )
        if "base_url" in block and not isinstance(block["base_url"], str):
            raise ctx.error(
                path,
                f"{key_path}.base_url",
                "phải là chuỗi",
                'ví dụ `base_url: "${NIGHTMARE_FLOWKIT_URL:-http://127.0.0.1:8100}"`.',
            )
        argv: tuple[str, ...] = ()
        if "argv" in block:
            argv = _str_tuple(
                ctx,
                path,
                f"{key_path}.argv",
                block["argv"],
                fix="dùng danh sách tham số argv, ví dụ `argv: [edge-tts, --voice, '{voice}']`.",
            )
        if kind == "command" and not argv:
            raise ctx.error(
                path,
                f"{key_path}.argv",
                "bị thiếu cho kind `command`",
                "khai báo `argv` dạng danh sách, không nối chuỗi shell.",
            )
        if kind in {"http_json", "openai_compatible"} and "base_url" not in block:
            raise ctx.error(
                path,
                f"{key_path}.base_url",
                "bị thiếu",
                'thêm `base_url`, có thể dùng biến môi trường: "${NIGHTMARE_FLOWKIT_URL:-http://127.0.0.1:8100}".',
            )

        settings = dict(block)
        mappings: dict[str, Mapping[str, Any]] = {}
        for name in _MAPPING_PROVIDER_KEYS:
            raw_value = block.get(name, {})
            mapping = _as_mapping(ctx, path, f"{key_path}.{name}", raw_value)
            mappings[name] = MappingProxyType(dict(mapping))

        providers[str(provider_id)] = ProviderSpec(
            id=str(provider_id),
            kind=str(kind),
            capabilities=capabilities,
            limits=mappings["limits"],
            cost=mappings["cost"],
            cooldown=mappings["cooldown"],
            health=mappings["health"],
            request=mappings["request"],
            response=mappings["response"],
            extra_body=mappings["extra_body"],
            argv=argv,
            settings=MappingProxyType(settings),
        )

    raw_capabilities = doc.get("capabilities") or {}
    if not isinstance(raw_capabilities, dict) or not raw_capabilities:
        raise ctx.error(
            path,
            "capabilities",
            "phải là mapping khác rỗng",
            "khai báo `capabilities.video: {primary: flowkit, fallback: []}` cho từng capability.",
        )
    allow_synthetic = os.environ.get(ALLOW_SYNTHETIC_ENV, "").strip() == "1"
    routes: dict[str, CapabilityRoute] = {}
    for capability, block in raw_capabilities.items():
        key_path = f"capabilities.{capability}"
        block = _as_mapping(ctx, path, key_path, block)
        primary = _require_text(
            ctx,
            path,
            f"{key_path}.primary",
            block.get("primary"),
            fix="trỏ tới một provider đã khai báo ở `providers:`.",
        )
        fallback: tuple[str, ...] = ()
        if "fallback" in block:
            fallback = _str_tuple(
                ctx,
                path,
                f"{key_path}.fallback",
                block["fallback"],
                fix="mặc định để rỗng (`fallback: []`) — không fallback ngầm (P-5).",
            )
        for provider_id in (primary, *fallback):
            if provider_id not in providers:
                raise ctx.error(
                    path,
                    key_path,
                    f"trỏ tới provider {provider_id!r} không tồn tại",
                    f"khai báo provider đó ở `providers:` hoặc dùng một trong {sorted(providers)}.",
                )
            provider = providers[provider_id]
            if capability not in provider.capabilities:
                raise ctx.error(
                    path,
                    key_path,
                    f"provider {provider_id!r} không khai báo capability {capability!r}",
                    f"thêm {capability!r} vào `providers.{provider_id}.capabilities` hoặc chọn provider khác.",
                )
            if provider_id in SYNTHETIC_PROVIDER_IDS and not allow_synthetic:
                raise ctx.error(
                    path,
                    key_path,
                    f"provider {provider_id!r} sinh media giả (pink noise/silence) — bị cấm (AGENTS §4.1, D-102)",
                    f"dùng provider thật; chỉ khi test mới đặt {ALLOW_SYNTHETIC_ENV}=1.",
                )
        routes[str(capability)] = CapabilityRoute(primary=primary, fallback=fallback)

    media_modes = _parse_media_modes(ctx, path, doc.get("media_modes") or {})
    return MappingProxyType(providers), MappingProxyType(routes), media_modes


def _parse_media_modes(ctx: _Context, path: Path, raw: Mapping[str, Any]) -> Mapping[str, Mapping[str, Any]]:
    """Parse the `media_modes` block: mode name → the media provider it serves.

    These are the seven legacy media implementations that used to live in a
    Python map (`app/platform/registry.py:MEDIA_MODE_CLASSES`). Moving them here
    keeps the rule "a provider is declared, not coded" true for media as well
    (P-4, D-101). No mode is removed — flowkit stays one option among many
    (D-70) and the legacy Kira provider is kept even though it is retired
    (D-22).
    """
    if not isinstance(raw, dict):
        raise ctx.error(
            path,
            "media_modes",
            "phải là mapping",
            "khai báo từng mode, ví dụ `media_modes.flowkit: {kind: media_class, class: GoogleFlowKitMediaProvider}`.",
        )
    modes: dict[str, Mapping[str, Any]] = {}
    for mode, block in raw.items():
        key_path = f"media_modes.{mode}"
        block = _as_mapping(ctx, path, key_path, block)
        kind = block.get("kind")
        if kind != "media_class":
            raise ctx.error(
                path,
                f"{key_path}.kind",
                f"media mode kind {kind!r} không hợp lệ",
                "media mode dùng kind `media_class` và khai báo class Python đã có trong app/media.py.",
            )
        class_name = _require_text(
            ctx,
            path,
            f"{key_path}.class",
            block.get("class"),
            fix="tên class trong app/media.py, ví dụ `class: GoogleFlowKitMediaProvider`.",
        )
        capabilities = _str_tuple(
            ctx,
            path,
            f"{key_path}.capabilities",
            block.get("capabilities"),
            fix="liệt kê capability mode này phục vụ, ví dụ `capabilities: [image, video]`.",
        )
        modes[str(mode)] = MappingProxyType(
            {
                "kind": str(kind),
                "class": class_name,
                "capabilities": capabilities,
                "reason": str(block.get("reason") or ""),
            }
        )
    return MappingProxyType(modes)


def _build_rule(ctx: _Context, path: Path, index: int, raw: Any, seen: dict[str, str]) -> RuleSpec:
    key_path = f"rules[{index}]"
    block = _as_mapping(ctx, path, key_path, raw)
    rule_id = block.get("id")
    if not isinstance(rule_id, str) or not rule_id.strip():
        raise ctx.error(
            path,
            f"{key_path}.id",
            "bị thiếu",
            "đặt id duy nhất, ví dụ `id: MOTION-001-camera-language`.",
        )
    rule_id = rule_id.strip()
    key_path = f"rules[{index}] (`{rule_id}`)"
    if rule_id in seen:
        raise ctx.error(
            path,
            f"{key_path}.id",
            f"bị trùng (duplicate) với luật đã định nghĩa trong {seen[rule_id]}",
            "đổi id cho duy nhất — mỗi vi phạm phải truy được về đúng một luật (P-3).",
        )
    seen[rule_id] = ctx.rel(path)

    missing = [key for key in _RULE_REQUIRED_KEYS if key not in block]
    if "stage" in missing:
        raise ctx.error(path, f"{key_path}.stage", "bị thiếu", "thêm `stage: storyboard` (hoặc danh sách stage).")
    if "severity" in missing:
        raise ctx.error(
            path,
            f"{key_path}.severity",
            "bị thiếu",
            f"thêm `severity: block|warn|log` cho luật này (hợp lệ: {sorted(SEVERITIES)}).",
        )

    stage = _str_tuple(
        ctx,
        path,
        f"{key_path}.stage",
        block["stage"],
        fix="dùng `stage: storyboard` hoặc `stage: [image, video]`.",
    )
    severity = block.get("severity")
    if severity not in SEVERITIES:
        raise ctx.error(
            path,
            f"{key_path}.severity",
            f"giá trị {severity!r} không hợp lệ (hợp lệ: {sorted(SEVERITIES)})",
            "dùng `block` (dừng stage), `warn` (đi tiếp + ghi) hoặc `log` (chỉ ghi).",
        )
    if "when" not in block:
        raise ctx.error(
            path,
            f"{key_path}.when",
            "bị thiếu",
            "thêm điều kiện `when:` (điều kiện ĐẠT); engine báo finding khi điều kiện này sai.",
        )
    when = _normalize_condition(ctx, path, f"{key_path}.when", block["when"])
    if "op" in when:  # a single leaf: wrap it so callers always see one uniform shape
        when = {"all_of": [when]}
    if "rationale" not in block:
        raise ctx.error(
            path,
            f"{key_path}.rationale",
            "bị thiếu",
            "ghi 1–2 câu vì sao luật tồn tại (P-2) — luật không có lý do thì không ai dám bỏ.",
        )
    rationale = _require_text(
        ctx,
        path,
        f"{key_path}.rationale",
        block["rationale"],
        fix="ghi 1–2 câu vì sao luật tồn tại (P-2).",
    )
    message = _require_text(
        ctx,
        path,
        f"{key_path}.message",
        block.get("message"),
        fix="viết 1 câu hiển thị cho người đọc biết chuyện gì sai.",
    )

    enabled = block.get("enabled", True)
    if not isinstance(enabled, bool):
        raise ctx.error(path, f"{key_path}.enabled", "phải là true/false", "dùng `enabled: false` để tắt luật.")
    scope = block.get("scope", "project")
    if scope not in SCOPES:
        raise ctx.error(
            path,
            f"{key_path}.scope",
            f"giá trị {scope!r} không hợp lệ (hợp lệ: {sorted(SCOPES)})",
            "dùng `global` (không ai tắt được), `project` hoặc `episode`.",
        )
    expires_at = None
    if block.get("expires_at") is not None:
        expires_at = _validate_expiry(ctx, path, f"{key_path}.expires_at", block["expires_at"])

    return RuleSpec(
        id=rule_id,
        stage=stage,
        severity=str(severity),
        rationale=rationale,
        message=message,
        when=MappingProxyType(when),
        scope=scope,
        enabled=enabled,
        expires_at=expires_at,
        source=ctx.rel(path),
    )


def _parse_rules(ctx: _Context) -> tuple[RuleSpec, ...]:
    rules_dir = ctx.root / "rules"
    if not rules_dir.is_dir():
        raise ConfigError(
            f"rules/: không tìm thấy thư mục luật (đang tìm ở {rules_dir}). "
            "Cách sửa: tạo `config/rules/` với các file *.yaml, mỗi file có `version: 1` và `rules:`."
        )
    files = sorted(path for suffix in _YAML_SUFFIXES for path in rules_dir.glob(f"*{suffix}"))
    if not files:
        raise ConfigError(
            "rules/: không có file luật nào. Cách sửa: thêm `config/rules/motion_prompt.yaml` "
            "(xem docs/product/PLATFORM_ARCHITECTURE.md §3.2)."
        )
    seen: dict[str, str] = {}
    rules: list[RuleSpec] = []
    for path in files:
        doc = ctx.load_yaml(path)
        raw_rules = doc.get("rules")
        if not isinstance(raw_rules, list) or not raw_rules:
            raise ctx.error(
                path,
                "rules",
                "phải là danh sách luật khác rỗng",
                "thêm `rules:` với ít nhất một luật có `id`, `stage`, `severity`, `when`, `rationale`.",
            )
        for index, raw in enumerate(raw_rules):
            rules.append(_build_rule(ctx, path, index, raw, seen))
    # Deterministic order everywhere: rules run sorted by id, not by file layout.
    return tuple(sorted(rules, key=lambda rule: rule.id))


def _parse_beat_keywords(ctx: _Context) -> BeatKeywordsConfig:
    path = ctx.require_file("prompt/beat_keywords.yaml")
    doc = ctx.load_yaml(path)
    match = doc.get("match", "substring")
    if match not in {"substring", "word"}:
        raise ctx.error(
            path,
            "match",
            f"giá trị {match!r} không hợp lệ",
            "dùng `match: substring` (giữ đúng hành vi _detect_beat) hoặc `match: word` (chặt hơn).",
        )
    raw_keywords = doc.get("keywords")
    if not isinstance(raw_keywords, list) or not raw_keywords:
        raise ctx.error(
            path,
            "keywords",
            "phải là danh sách khác rỗng",
            "thêm `keywords: [{priority: 10, keyword: horror, beat: horror}, ...]`.",
        )
    allowed_beats = _str_tuple(
        ctx,
        path,
        "allowed_beats",
        doc.get("allowed_beats"),
        fix="liệt kê các beat có bảng lighting/palette, ví dụ `allowed_beats: [horror, dread, default]`.",
    )
    default_beat = _require_text(
        ctx,
        path,
        "default_beat",
        doc.get("default_beat", "default"),
        fix="đặt `default_beat: default` (beat dùng khi không khớp keyword nào).",
    )
    if default_beat not in allowed_beats:
        raise ctx.error(
            path,
            "default_beat",
            f"{default_beat!r} không nằm trong allowed_beats",
            f"thêm {default_beat!r} vào `allowed_beats` hoặc đổi `default_beat`.",
        )
    keywords: list[BeatKeyword] = []
    for index, raw in enumerate(raw_keywords):
        key_path = f"keywords[{index}]"
        block = _as_mapping(ctx, path, key_path, raw)
        priority = _require_int(
            ctx,
            path,
            f"{key_path}.priority",
            block.get("priority"),
            minimum=0,
            fix="dùng số nguyên; số nhỏ được xét trước (first match wins).",
        )
        keyword = _require_text(
            ctx,
            path,
            f"{key_path}.keyword",
            block.get("keyword"),
            fix="dùng từ khoá cần tìm, ví dụ `keyword: scream`.",
        )
        beat = _require_text(
            ctx,
            path,
            f"{key_path}.beat",
            block.get("beat"),
            fix=f"dùng một beat trong `allowed_beats` ({sorted(allowed_beats)}).",
        )
        if beat not in allowed_beats:
            raise ctx.error(
                path,
                f"{key_path}.beat",
                f"beat {beat!r} không nằm trong allowed_beats",
                f"dùng một trong {sorted(allowed_beats)}.",
            )
        keywords.append(BeatKeyword(priority=priority, keyword=keyword, beat=beat))
    tag_pattern = doc.get("beat_tag_pattern")
    if tag_pattern is not None:
        if not isinstance(tag_pattern, str) or not tag_pattern:
            raise ctx.error(
                path,
                "beat_tag_pattern",
                "phải là biểu thức chính quy khác rỗng",
                r"ví dụ `beat_tag_pattern: '\[BEAT:\s*(\w+)\]'`.",
            )
        try:
            re.compile(tag_pattern)
        except re.error as exc:
            raise ctx.error(
                path, "beat_tag_pattern", f"không compile được ({exc})", "sửa biểu thức chính quy cho hợp lệ."
            ) from exc

    ordered = sorted(keywords, key=lambda keyword: keyword.priority)
    return BeatKeywordsConfig(
        match=match,
        keywords=tuple(ordered),
        default_beat=default_beat,
        allowed_beats=allowed_beats,
        beat_tag_pattern=tag_pattern,
        hyphen_to_space=bool(doc.get("hyphen_to_space", True)),
        source=ctx.rel(path),
    )


def _parse_pacing_keywords(ctx: _Context) -> PacingKeywordsConfig:
    path = ctx.require_file("prompt/pacing_keywords.yaml")
    doc = ctx.load_yaml(path)
    match = doc.get("match", "word")
    if match not in {"substring", "word"}:
        raise ctx.error(
            path,
            "match",
            f"giá trị {match!r} không hợp lệ",
            "dùng `match: word` (giữ đúng hành vi _words()) hoặc `match: substring`.",
        )
    raw_categories = doc.get("categories")
    if not isinstance(raw_categories, dict) or not raw_categories:
        raise ctx.error(
            path,
            "categories",
            "phải là mapping khác rỗng",
            "khai báo `categories.action: [snapped, lunged, ...]`.",
        )
    categories: dict[str, tuple[str, ...]] = {}
    for name, raw_keywords in raw_categories.items():
        categories[str(name)] = _str_tuple(
            ctx,
            path,
            f"categories.{name}",
            raw_keywords,
            fix=f"liệt kê từ khoá của category {name!r}, ví dụ `[snapped, lunged]`.",
        )
    decisions = doc.get("decisions") or {}
    decisions = _as_mapping(ctx, path, "decisions", decisions)
    return PacingKeywordsConfig(
        match=match,
        categories=MappingProxyType(categories),
        decisions=MappingProxyType(dict(decisions)),
        source=ctx.rel(path),
    )


def _parse_beat_lighting(ctx: _Context) -> BeatLightingConfig:
    path = ctx.require_file("prompt/beat_lighting.yaml")
    doc = ctx.load_yaml(path)
    raw_beats = doc.get("beats")
    if not isinstance(raw_beats, dict) or not raw_beats:
        raise ctx.error(
            path,
            "beats",
            "phải là mapping khác rỗng",
            "khai báo `beats: {horror: {lighting: ..., palette: ...}, ...}`.",
        )
    beats: dict[str, tuple[str, str]] = {}
    for name, block in raw_beats.items():
        key_path = f"beats.{name}"
        block = _as_mapping(ctx, path, key_path, block)
        lighting = _require_text(
            ctx, path, f"{key_path}.lighting", block.get("lighting"), fix="mô tả lighting của beat này."
        )
        palette = _require_text(
            ctx, path, f"{key_path}.palette", block.get("palette"), fix="mô tả bảng màu của beat này."
        )
        beats[str(name)] = (lighting, palette)
    default_beat = _require_text(
        ctx,
        path,
        "default_beat",
        doc.get("default_beat", "default"),
        fix="đặt `default_beat: default` (beat dùng khi không khớp keyword nào).",
    )
    if default_beat not in beats:
        raise ctx.error(
            path,
            "default_beat",
            f"{default_beat!r} không nằm trong beats",
            f"thêm beat {default_beat!r} vào `beats:` hoặc đổi `default_beat`.",
        )
    return BeatLightingConfig(
        beats=MappingProxyType(beats),
        default_beat=default_beat,
        source=ctx.rel(path),
    )


def _parse_character_identity(ctx: _Context) -> CharacterIdentityConfig:
    path = ctx.require_file("prompt/character_identity.yaml")
    doc = ctx.load_yaml(path)
    name_tokens = _str_tuple(
        ctx,
        path,
        "name_tokens",
        doc.get("name_tokens"),
        fix="danh sách tên nhân vật chính, ví dụ `name_tokens: [victor, investigator]`.",
    )
    name_pattern = _require_text(
        ctx,
        path,
        "name_pattern",
        doc.get("name_pattern"),
        fix=r"dùng biểu thức chính quy, ví dụ `name_pattern: '\b(?:victor\s+kane|victor)\b'`.",
    )
    try:
        re.compile(name_pattern, re.IGNORECASE)
    except re.error as exc:
        raise ctx.error(
            path, "name_pattern", f"không compile được ({exc})", "sửa biểu thức chính quy cho hợp lệ."
        ) from exc
    reference_tokens = _str_tuple(
        ctx,
        path,
        "reference_tokens",
        doc.get("reference_tokens"),
        fix="danh sách token khoá identity, ví dụ `reference_tokens: [reference image]`.",
    )
    costume_tokens = _str_tuple(
        ctx,
        path,
        "costume_tokens",
        doc.get("costume_tokens"),
        fix="danh sách token trang phục, ví dụ `costume_tokens: [coat, fur collar, vest, ring]`.",
    )
    environment_signals = _raw_str_tuple(
        ctx,
        path,
        "environment_signals",
        doc.get("environment_signals"),
        fix="danh sách tín hiệu 'cảnh môi trường', ví dụ `environment_signals: [wide establishing]`.",
    )
    subject_signals = _raw_str_tuple(
        ctx,
        path,
        "subject_signals",
        doc.get("subject_signals"),
        fix="danh sách tín hiệu 'có nhân vật trong khung hình'.",
    )
    detail_attribution_tokens = _raw_str_tuple(
        ctx,
        path,
        "detail_attribution_tokens",
        doc.get("detail_attribution_tokens"),
        fix="danh sách bộ phận cơ thể được gán cho một người, ví dụ `detail_attribution_tokens: [his hand]`.",
    )
    name_replacement = doc.get("name_replacement", "the figure")
    if not isinstance(name_replacement, str) or not name_replacement.strip():
        raise ctx.error(path, "name_replacement", "phải là chuỗi khác rỗng", "dùng `name_replacement: the figure`.")
    reference_clause = doc.get("reference_clause", ", matching reference image character identity")
    if not isinstance(reference_clause, str):
        raise ctx.error(path, "reference_clause", "phải là chuỗi", "dùng `reference_clause: ', matching ...'`.")
    costume_clause = doc.get("costume_clause", "")
    if not isinstance(costume_clause, str):
        raise ctx.error(path, "costume_clause", "phải là chuỗi", "dùng `costume_clause: ', wearing ...'`.")
    return CharacterIdentityConfig(
        name_tokens=name_tokens,
        name_pattern=name_pattern,
        name_replacement=name_replacement.strip(),
        reference_tokens=reference_tokens,
        costume_tokens=costume_tokens,
        reference_clause=reference_clause,
        costume_clause=costume_clause,
        environment_signals=environment_signals,
        subject_signals=subject_signals,
        detail_attribution_tokens=detail_attribution_tokens,
        source=ctx.rel(path),
    )


def _parse_image_rules(ctx: _Context) -> ImageRulesConfig:
    path = ctx.require_file("prompt/image_rules.yaml")
    doc = ctx.load_yaml(path)
    image_rules = _require_text(
        ctx,
        path,
        "image_rules",
        doc.get("image_rules"),
        fix="khai báo khối luật prompt (multi-line string) cho storyboard LLM.",
    )
    style_lock = _require_text(
        ctx,
        path,
        "style_lock",
        doc.get("style_lock"),
        fix="khai báo câu STYLE LOCK chèn vào prompt dương.",
    )
    character_spec = _require_text(
        ctx,
        path,
        "character_spec",
        doc.get("character_spec"),
        fix="khai báo mô tả ngoại hình nhân vật chính cho mệnh đề 'Subject:'.",
    )
    background_prompt_guide = _require_text(
        ctx,
        path,
        "background_prompt_guide",
        doc.get("background_prompt_guide"),
        fix="khai báo cách viết prompt NỀN cho Nano Banana (nạp vào system của LLM).",
    )
    character_prompt_guide = _require_text(
        ctx,
        path,
        "character_prompt_guide",
        doc.get("character_prompt_guide"),
        fix="khai báo cách viết prompt NHÂN VẬT cho Nano Banana (nạp vào system của LLM).",
    )
    prompt_output_format = _require_text(
        ctx,
        path,
        "prompt_output_format",
        doc.get("prompt_output_format"),
        fix="khai báo cấu trúc JSON mà LLM phải trả về khi viết prompt ảnh.",
    )
    return ImageRulesConfig(
        image_rules=image_rules,
        style_lock=style_lock,
        character_spec=character_spec,
        background_prompt_guide=background_prompt_guide,
        character_prompt_guide=character_prompt_guide,
        prompt_output_format=prompt_output_format,
        source=ctx.rel(path),
    )


def _parse_quality_rubric(ctx: _Context) -> QualityRubricConfig:
    path = ctx.require_file("prompt/quality_rubric.yaml")
    doc = ctx.load_yaml(path)
    patterns: dict[str, str] = {}
    for key in ("strong_hook_pattern", "abstract_openers_pattern"):
        value = _require_text(
            ctx, path, key, doc.get(key), fix="dùng biểu thức chính quy, ví dụ `pattern: '^(the moment…'`."
        )
        try:
            re.compile(value, re.IGNORECASE)
        except re.error as exc:
            raise ctx.error(path, key, f"không compile được ({exc})", "sửa biểu thức chính quy cho hợp lệ.") from exc
        patterns[key] = value
    tension_beats = _str_tuple(
        ctx,
        path,
        "tension_beats",
        doc.get("tension_beats"),
        fix="danh sách beat tạo tension, ví dụ `tension_beats: [horror, dread, tension]`.",
    )
    long_scene_beats = _str_tuple(
        ctx,
        path,
        "long_scene_beats",
        doc.get("long_scene_beats"),
        fix="danh sách beat được phép kéo dài quá 5s, ví dụ `long_scene_beats: [dread, horror]`.",
    )
    style_lock_marker = _require_text(
        ctx,
        path,
        "style_lock_marker",
        doc.get("style_lock_marker", "STYLE LOCK"),
        fix="dùng `style_lock_marker: STYLE LOCK`.",
    )
    subject_markers = _str_tuple(
        ctx,
        path,
        "subject_markers",
        doc.get("subject_markers"),
        fix="danh sách mệnh đề subject, ví dụ `subject_markers: ['matching reference image identity']`.",
    )
    return QualityRubricConfig(
        strong_hook_pattern=patterns["strong_hook_pattern"],
        abstract_openers_pattern=patterns["abstract_openers_pattern"],
        tension_beats=tension_beats,
        long_scene_beats=long_scene_beats,
        style_lock_marker=style_lock_marker,
        subject_markers=subject_markers,
        source=ctx.rel(path),
    )


def _parse_tts(ctx: _Context, providers: Mapping[str, ProviderSpec]) -> Mapping[str, Any]:
    """Validate the optional `tts.yaml` (D-103, D-104).

    Two voice shapes are accepted:

    * ``adapter: <id>`` — the D-103 shape: the voice points at an adapter
      declared in the ``adapters:`` block of `tts.yaml`.
    * ``provider: <id>`` — the older shape: the voice points at a provider
      declared in `providers.yaml`.

    Both are validated eagerly, so a broken voice fails at load time and never
    in the middle of an episode.
    """
    path = ctx.root / "tts.yaml"
    if not path.is_file():
        return MappingProxyType({})
    doc = ctx.load_yaml(path)

    adapters = _as_mapping(ctx, path, "adapters", doc.get("adapters") or {})
    for adapter_id, block in adapters.items():
        key_path = f"adapters.{adapter_id}"
        block = _as_mapping(ctx, path, key_path, block)
        kind = block.get("kind")
        if kind not in ADAPTER_KINDS:
            raise ctx.error(
                path,
                f"{key_path}.kind",
                f"adapter kind {kind!r} không tồn tại (kind hợp lệ: {sorted(ADAPTER_KINDS)})",
                "dùng một trong các adapter kind có sẵn; nếu cần loại mới thì mở rộng adapter, "
                "không viết class riêng cho từng nhà cung cấp (P-4).",
            )
        if kind == "command" and not block.get("argv"):
            raise ctx.error(
                path,
                f"{key_path}.argv",
                "bị thiếu cho kind `command`",
                "khai báo `argv` dạng danh sách, không nối chuỗi shell.",
            )

    dsp_chains = doc.get("dsp") or doc.get("dsp_chains") or {}
    dsp_chains = _as_mapping(ctx, path, "dsp", dsp_chains)
    voices = doc.get("voices") or {}
    voices = _as_mapping(ctx, path, "voices", voices)
    for name, voice in voices.items():
        key_path = f"voices.{name}"
        voice = _as_mapping(ctx, path, key_path, voice)
        adapter_id = voice.get("adapter")
        provider_id = voice.get("provider")
        if adapter_id is not None:
            if not isinstance(adapter_id, str) or adapter_id not in adapters:
                raise ctx.error(
                    path,
                    f"{key_path}.adapter",
                    f"trỏ tới adapter {adapter_id!r} không tồn tại",
                    f"khai báo adapter đó ở `adapters:` hoặc dùng một trong {sorted(adapters) or 'chưa có adapter nào'}.",
                )
        elif provider_id is not None:
            if not isinstance(provider_id, str) or provider_id not in providers:
                raise ctx.error(
                    path,
                    f"{key_path}.provider",
                    f"trỏ tới provider {provider_id!r} không tồn tại",
                    f"dùng một provider có capability `tts`: {sorted(pid for pid, spec in providers.items() if 'tts' in spec.capabilities)}.",
                )
            if "tts" not in providers[provider_id].capabilities:
                raise ctx.error(
                    path,
                    f"{key_path}.provider",
                    f"provider {provider_id!r} không khai báo capability 'tts'",
                    f"thêm 'tts' vào `providers.{provider_id}.capabilities` hoặc chọn provider TTS khác.",
                )
        else:
            raise ctx.error(
                path,
                key_path,
                "thiếu `adapter`",
                f"khai báo `adapter: <id>` trỏ tới một adapter ở `adapters:` ({sorted(adapters) or 'chưa có adapter nào'}).",
            )
        dsp = voice.get("dsp")
        if dsp is not None:
            if not isinstance(dsp, str) or not dsp:
                raise ctx.error(
                    path, f"{key_path}.dsp", "phải là tên chuỗi của một DSP chain", "ví dụ `dsp: warm_broadcast_v1`."
                )
            if dsp not in dsp_chains:
                raise ctx.error(
                    path,
                    f"{key_path}.dsp",
                    f"trỏ tới DSP chain {dsp!r} không tồn tại (đã khai báo: {sorted(dsp_chains) or 'chưa có chain nào'})",
                    "thêm chain đó vào `dsp:` trong cùng file, hoặc sửa tên (D-104: chuỗi ffmpeg khai báo trong config).",
                )
    return MappingProxyType(dict(doc))


# ---------------------------------------------------------------------------
# Cache
# ---------------------------------------------------------------------------


@dataclass
class _CacheEntry:
    fingerprint: tuple[tuple[str, int, int], ...]
    env_used: dict[str, str | None]
    config: StudioConfig

    def env_matches(self) -> bool:
        return all(os.environ.get(name) == value for name, value in self.env_used.items())


_CACHE: dict[str, _CacheEntry] = {}


def _fingerprint(root: Path) -> tuple[tuple[str, int, int], ...]:
    """``(relative path, mtime_ns, size)`` for every YAML file, sorted."""
    entries: list[tuple[str, int, int]] = []
    if not root.is_dir():
        return ()
    for suffix in _YAML_SUFFIXES:
        for path in root.rglob(f"*{suffix}"):
            try:
                stat = path.stat()
            except OSError:
                continue
            entries.append((path.relative_to(root).as_posix(), stat.st_mtime_ns, stat.st_size))
    return tuple(sorted(entries))


def config_fingerprint(root: Path | str | None = None) -> tuple[tuple[str, int, int], ...]:
    """Public fingerprint of a config tree: ``(relative path, mtime_ns, size)`` per YAML file.

    Callers that cache something derived from ``config/`` (e.g. the compiled rule
    set) use this to notice an edit without re-parsing every YAML file.
    """
    root_path = Path(root).expanduser() if root is not None else default_config_root()
    return _fingerprint(root_path.resolve())


def clear_config_cache() -> None:
    """Drop the load cache (tests, and `nightmare config reload`)."""
    _CACHE.clear()


# ---------------------------------------------------------------------------
# Public API
# ---------------------------------------------------------------------------


def default_config_root() -> Path:
    """`$NIGHTMARE_CONFIG_DIR` when set, else the repository's `config/` directory."""
    override = os.environ.get(CONFIG_DIR_ENV, "").strip()
    if override:
        return Path(override).expanduser()
    return Path(__file__).resolve().parents[2] / "config"


def load_config(root: Path | str | None = None) -> StudioConfig:
    """Load and validate `config/`, returning an immutable :class:`StudioConfig`.

    Cached per ``(root, YAML mtimes/sizes, resolved env values)`` so editing a YAML file
    or the environment is picked up on the next call without a restart.

    Raises:
        ConfigError: when a required file/key is missing, a value is invalid, or a
            reference points at something undeclared. The message names the file, the
            key path and the fix.
    """
    root_path = Path(root).expanduser() if root is not None else default_config_root()
    root_path = root_path.resolve()
    cache_key = str(root_path)
    fingerprint = _fingerprint(root_path)
    cached = _CACHE.get(cache_key)
    if cached is not None and cached.fingerprint == fingerprint and cached.env_matches():
        return cached.config

    ctx = _Context(root_path)
    strategic = _parse_strategic(ctx)
    resources = _parse_resources(ctx)
    providers, capabilities, media_modes = _parse_providers(ctx)
    rules = _parse_rules(ctx)
    beat_keywords = _parse_beat_keywords(ctx)
    pacing_keywords = _parse_pacing_keywords(ctx)
    beat_lighting = _parse_beat_lighting(ctx)
    character_identity = _parse_character_identity(ctx)
    quality_rubric = _parse_quality_rubric(ctx)
    image_rules = _parse_image_rules(ctx)
    tts = _parse_tts(ctx, providers)

    config = StudioConfig(
        root=root_path,
        strategic=strategic,
        resources=resources,
        providers=providers,
        capabilities=capabilities,
        media_modes=media_modes,
        rules=rules,
        beat_keywords=beat_keywords,
        pacing_keywords=pacing_keywords,
        beat_lighting=beat_lighting,
        character_identity=character_identity,
        quality_rubric=quality_rubric,
        image_rules=image_rules,
        tts=tts,
        warnings=tuple(ctx.warnings),
    )
    _CACHE[cache_key] = _CacheEntry(fingerprint=fingerprint, env_used=dict(ctx.env_used), config=config)
    return config
