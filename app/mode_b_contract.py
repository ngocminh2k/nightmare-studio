"""Mode B HyperFrames template contract.

Validates agent-authored HyperFrames HTML templates against the fixed Mode B
contract (D-73, D-76, D-94, D-95 / R-MODB-12, R-MODB-13).

The contract is deliberately thin: the studio owns the *layer names*, the
*compose rules* and the *error definition*; everything else (presentation,
transitions, camera moves, effects) belongs to the agent (D-73, D-76).

Key fact from the verified HyperFrames contract (D-94): paint order is decided
by CSS ``z-index``. ``data-track-index`` is display-only and is never read by
the runtime, so relying on it is a contract violation.

Parsing uses the stdlib ``html.parser`` only - no third-party dependency.
"""

from __future__ import annotations

import json
import re
from html.parser import HTMLParser
from typing import Any, Iterator, Optional

__all__ = [
    "OPTIONAL_FIELDS",
    "REQUIRED_FIELDS",
    "REQUIRED_LAYERS",
    "TemplateContractError",
    "assert_valid_template",
    "extract_layers",
    "validate_template",
]


#: The four mandatory conditions of the Mode B template contract (D-95).
REQUIRED_FIELDS: tuple[str, ...] = (
    "root composition element has data-composition-id + data-width + data-height",
    "template has at least one 'background' layer",
    "template has at least one 'character' layer",
    "every timed layer has data-start + data-duration + a CSS z-index",
)

#: The seven optional capabilities of the Mode B template contract (D-95).
OPTIONAL_FIELDS: tuple[str, ...] = (
    "foreground",
    "camera",
    "transition",
    "motion",
    "fx",
    "audio",
    "variables",
)

#: Layer identities the studio requires (D-76, D-95).
REQUIRED_LAYERS: tuple[str, ...] = ("background", "character")

_LAYER_ATTRIBUTE = "data-layer"
_LAYER_CLASS_PREFIX = "layer-"
_CLIP_CLASS = "clip"

_VOID_TAGS = frozenset(
    {
        "area", "base", "br", "col", "embed", "hr", "img", "input",
        "link", "meta", "param", "source", "track", "wbr",
    }
)

_NUMBER_RE = re.compile(r"^[+-]?(?:\d+(?:\.\d*)?|\.\d+)$")
_INTEGER_RE = re.compile(r"^[+-]?\d+$")


class TemplateContractError(ValueError):
    """Raised when a Mode B template violates the contract."""

    def __init__(self, message: str, violations: list[str] | None = None) -> None:
        super().__init__(message)
        self._violations: list[str] = list(violations or [])

    @property
    def violations(self) -> list[str]:
        """Every contract violation found, in reporting order."""
        return list(self._violations)


# ---------------------------------------------------------------------------
# HTML parsing
# ---------------------------------------------------------------------------


class _Element:
    """A minimal HTML element (tag, attributes, parent) in document order."""

    __slots__ = ("tag", "attrs", "index", "parent")

    def __init__(self, tag: str, attrs: dict[str, str], index: int, parent: int) -> None:
        self.tag = tag
        self.attrs = attrs
        self.index = index
        self.parent = parent

    @property
    def classes(self) -> list[str]:
        return self.attrs.get("class", "").split()

    @property
    def element_id(self) -> str:
        return self.attrs.get("id", "").strip()

    def describe(self) -> str:
        """Human-readable label naming the element (D-76 error clarity)."""
        parts: list[str] = []
        if self.element_id:
            parts.append(f"#{self.element_id}")
        layer = layer_identity(self)
        if layer:
            parts.append(f'{_LAYER_ATTRIBUTE}="{layer}"')
        if not parts:
            parts.append(f"<{self.tag}>")
        return " ".join(parts)


class _TemplateParser(HTMLParser):
    """Collects elements (with parent links) and inline ``<style>`` blocks."""

    def __init__(self) -> None:
        super().__init__(convert_charrefs=True)
        self.elements: list[_Element] = []
        self.style_blocks: list[str] = []
        self._style_depth = 0
        self._open: list[int] = []

    def handle_starttag(self, tag: str, attrs: list[tuple[str, Optional[str]]]) -> None:
        lowered = tag.lower()
        index = self._add(lowered, attrs)
        if lowered == "style":
            self._style_depth += 1
        if lowered not in _VOID_TAGS:
            self._open.append(index)

    def handle_startendtag(self, tag: str, attrs: list[tuple[str, Optional[str]]]) -> None:
        self._add(tag.lower(), attrs)

    def _add(self, tag: str, attrs: list[tuple[str, Optional[str]]]) -> int:
        collected = {key.lower(): (value or "") for key, value in attrs}
        parent = self._open[-1] if self._open else -1
        index = len(self.elements)
        self.elements.append(_Element(tag=tag, attrs=collected, index=index, parent=parent))
        return index

    def handle_endtag(self, tag: str) -> None:
        lowered = tag.lower()
        if lowered == "style" and self._style_depth > 0:
            self._style_depth -= 1
        if lowered in _VOID_TAGS:
            return
        for position in range(len(self._open) - 1, -1, -1):
            if self.elements[self._open[position]].tag == lowered:
                del self._open[position:]
                break

    def handle_data(self, data: str) -> None:
        if self._style_depth > 0:
            self.style_blocks.append(data)


def _parse_html(html: str) -> _TemplateParser:
    parser = _TemplateParser()
    parser.feed(html)
    parser.close()
    return parser


def _ancestry(elements: list[_Element], index: int) -> list[int]:
    """Return the ancestor chain of ``index`` (outermost first)."""
    chain: list[int] = []
    current = index
    while current >= 0:
        chain.append(current)
        current = elements[current].parent
    chain.reverse()
    return chain


def _common_ancestor(elements: list[_Element], indexes: list[int]) -> Optional[int]:
    """Lowest common ancestor of the given elements, or ``None``."""
    if not indexes:
        return None
    chains = [_ancestry(elements, index) for index in indexes]
    common = set(chains[0])
    for chain in chains[1:]:
        common &= set(chain)
    if not common:
        return None
    # Ancestor chains run outermost-first, so the deepest shared node is the
    # last entry of the first chain that also belongs to ``common``.
    for candidate in reversed(chains[0]):
        if candidate in common:
            return candidate
    return None


# ---------------------------------------------------------------------------
# CSS resolution (inline style + <style> rules)
# ---------------------------------------------------------------------------


class _SimpleSelector:
    """A compound selector such as ``div.layer-character`` or ``#vic``."""

    __slots__ = ("tag", "element_id", "classes", "attributes", "specificity")

    def __init__(
        self,
        tag: Optional[str],
        element_id: Optional[str],
        classes: list[str],
        attributes: list[tuple[str, Optional[str], Optional[str]]],
    ) -> None:
        self.tag = tag
        self.element_id = element_id
        self.classes = classes
        self.attributes = attributes
        self.specificity = (
            1 if element_id else 0,
            len(classes) + len(attributes),
            1 if tag else 0,
        )

    def matches(self, element: _Element) -> bool:
        if self.tag and self.tag != "*" and self.tag != element.tag:
            return False
        if self.element_id and self.element_id != element.element_id:
            return False
        if self.classes:
            element_classes = element.classes
            if any(name not in element_classes for name in self.classes):
                return False
        for name, operator, value in self.attributes:
            if name not in element.attrs:
                return False
            if operator is None:
                continue
            actual = element.attrs[name]
            expected = value or ""
            if operator == "=" and actual != expected:
                return False
            if operator == "~=" and expected not in actual.split():
                return False
            if operator == "^=" and not actual.startswith(expected):
                return False
            if operator == "$=" and not actual.endswith(expected):
                return False
            if operator == "*=" and expected not in actual:
                return False
        return True


class _CssRule:
    """A single CSS rule: a selector plus its declarations."""

    __slots__ = ("selectors", "declarations", "order")

    def __init__(self, selectors: list[_SimpleSelector], declarations: dict[str, str], order: int) -> None:
        self.selectors = selectors
        self.declarations = declarations
        self.order = order


def _iter_top_level_rules(css_text: str) -> Iterator[tuple[str, str]]:
    """Yield ``(selector, body)`` for top-level rules only (nested at-rules skipped)."""
    depth = 0
    selector_start = 0
    body_start = 0
    selector = ""
    for position, char in enumerate(css_text):
        if char == "{":
            if depth == 0:
                selector = css_text[selector_start:position].strip()
                body_start = position + 1
            depth += 1
        elif char == "}":
            depth -= 1
            if depth == 0:
                yield selector, css_text[body_start:position]
                selector_start = position + 1


def _split_top_level(text: str, separator: str) -> list[str]:
    """Split on ``separator`` while ignoring separators inside brackets/quotes."""
    parts: list[str] = []
    current: list[str] = []
    depth = 0
    quote: Optional[str] = None
    for char in text:
        if quote:
            current.append(char)
            if char == quote:
                quote = None
            continue
        if char in "\"'":
            quote = char
            current.append(char)
            continue
        if char == "[":
            depth += 1
        elif char == "]":
            depth = max(0, depth - 1)
        if char == separator and depth == 0:
            parts.append("".join(current))
            current = []
            continue
        current.append(char)
    parts.append("".join(current))
    return parts


_TOKEN_RE = re.compile(
    r"""
    (?P<tag>\*|[A-Za-z][A-Za-z0-9-]*)
    |\#(?P<id>[A-Za-z_][\w-]*)
    |\.(?P<cls>[A-Za-z_][\w-]*)
    |\[(?P<attr>[^\]=~^|$*]+)(?:(?P<op>[~^|$*]?=)(?P<value>"[^"]*"|'[^']*'|[^\]]*))?\]
    """,
    re.VERBOSE,
)

_UNSUPPORTED_SELECTOR_CHARS = ">+~:,"


def _parse_compound(selector: str) -> Optional[_SimpleSelector]:
    """Parse a compound selector, or return ``None`` when unsupported."""
    selector = selector.strip()
    if not selector:
        return None
    if any(char in _UNSUPPORTED_SELECTOR_CHARS for char in selector):
        return None
    if " " in selector:
        return None

    tag: Optional[str] = None
    element_id: Optional[str] = None
    classes: list[str] = []
    attributes: list[tuple[str, Optional[str], Optional[str]]] = []
    position = 0
    while position < len(selector):
        match = _TOKEN_RE.match(selector, position)
        if match is None:
            return None
        position = match.end()
        if match.group("tag"):
            tag = match.group("tag").lower()
        elif match.group("id"):
            element_id = match.group("id")
        elif match.group("cls"):
            classes.append(match.group("cls"))
        elif match.group("attr") is not None:
            name = match.group("attr").strip().lower()
            operator = match.group("op")
            value = match.group("value")
            if value is not None:
                value = value.strip().strip("\"'")
            attributes.append((name, operator, value))
    return _SimpleSelector(tag, element_id, classes, attributes)


def _parse_declarations(body: str) -> dict[str, str]:
    declarations: dict[str, str] = {}
    for chunk in body.split(";"):
        if ":" not in chunk:
            continue
        name, _, value = chunk.partition(":")
        declarations[name.strip().lower()] = value.strip()
    return declarations


def _parse_css(css_text: str) -> list[_CssRule]:
    """Parse a stylesheet into flat rules.

    Only simple compound selectors are honoured (tag / ``#id`` / ``.class`` /
    attribute). At-rules are unwrapped one level so ``@media`` blocks still
    contribute; anything more exotic is ignored rather than guessed.
    """
    rules: list[_CssRule] = []
    cleaned = re.sub(r"/\*.*?\*/", "", css_text, flags=re.DOTALL)
    order = 0
    for selector_text, body in _iter_top_level_rules(cleaned):
        if selector_text.startswith("@"):
            for nested_selector, nested_body in _iter_top_level_rules(body):
                rule = _build_rule(nested_selector, nested_body, order)
                if rule is not None:
                    rules.append(rule)
                    order += 1
            continue
        rule = _build_rule(selector_text, body, order)
        if rule is not None:
            rules.append(rule)
            order += 1
    return rules


def _build_rule(selector_text: str, body: str, order: int) -> Optional[_CssRule]:
    declarations = _parse_declarations(body)
    if not declarations:
        return None
    selectors: list[_SimpleSelector] = []
    for part in _split_top_level(selector_text, ","):
        compound = _parse_compound(part)
        if compound is not None:
            selectors.append(compound)
    if not selectors:
        return None
    return _CssRule(selectors, declarations, order)


def _inline_declarations(element: _Element) -> dict[str, str]:
    style = element.attrs.get("style", "")
    return _parse_declarations(style) if style else {}


def _resolve_z_index(element: _Element, rules: list[_CssRule]) -> tuple[Optional[int], Optional[str]]:
    """Resolve the CSS ``z-index`` of an element.

    Returns ``(value, raw_value)``. ``value`` is ``None`` when no usable
    ``z-index`` exists; ``raw_value`` carries the offending text when a
    ``z-index`` was declared but is not an integer.
    """
    inline = _inline_declarations(element)
    if "z-index" in inline:
        raw = inline["z-index"].strip()
        if _INTEGER_RE.match(raw):
            return int(raw), raw
        return None, raw

    best_rule: Optional[_CssRule] = None
    best_specificity: tuple[int, int, int] = (-1, -1, -1)
    for rule in rules:
        if "z-index" not in rule.declarations:
            continue
        for selector in rule.selectors:
            if not selector.matches(element):
                continue
            if selector.specificity > best_specificity:
                best_specificity = selector.specificity
                best_rule = rule
            break
    if best_rule is None:
        return None, None
    raw = best_rule.declarations["z-index"].strip()
    if _INTEGER_RE.match(raw):
        return int(raw), raw
    return None, raw


# ---------------------------------------------------------------------------
# Layer helpers
# ---------------------------------------------------------------------------


def layer_identity(element: _Element) -> str:
    """Normalise the layer identity of an element.

    A layer declares its identity with ``data-layer="<name>"`` (preferred) or
    ``class="layer-<name>"``. Both are accepted; unknown names are allowed
    (agents may add layers) but still must satisfy the timing/z-index rules.
    """
    declared = element.attrs.get(_LAYER_ATTRIBUTE, "").strip().lower()
    if declared:
        return declared
    for class_name in element.classes:
        lowered = class_name.lower()
        if lowered.startswith(_LAYER_CLASS_PREFIX):
            name = lowered[len(_LAYER_CLASS_PREFIX) :].strip()
            if name:
                return name
    return ""


def _is_timed(element: _Element) -> bool:
    return "data-start" in element.attrs or "data-duration" in element.attrs


def _is_composition_container(element: _Element) -> bool:
    """True for the composition root or a nested composition embed."""
    return "data-composition-id" in element.attrs or "data-composition-src" in element.attrs


def _is_layer(element: _Element) -> bool:
    return _is_timed(element) and not _is_composition_container(element)


def _is_number(raw: str) -> bool:
    return bool(_NUMBER_RE.match(raw.strip()))


def _to_float(raw: Optional[str]) -> Optional[float]:
    if raw is None:
        return None
    text = raw.strip()
    if not _NUMBER_RE.match(text):
        return None
    return float(text)


# ---------------------------------------------------------------------------
# Validation
# ---------------------------------------------------------------------------


def _find_composition_root(elements: list[_Element]) -> Optional[_Element]:
    """Locate the root composition element.

    The root is the element carrying ``data-composition-id``. When the
    attribute is missing altogether, the common ancestor of the timed layers
    is used so the violation can still name the offending element.
    """
    declared = [element for element in elements if "data-composition-id" in element.attrs]
    if declared:
        outer = [element for element in declared if "data-composition-src" not in element.attrs]
        return outer[0] if outer else declared[0]

    timed = [element.index for element in elements if _is_timed(element)]
    common = _common_ancestor(elements, timed)
    if common is None:
        return None
    return elements[common]


def _check_root_composition(elements: list[_Element]) -> list[str]:
    violations: list[str] = []
    root = _find_composition_root(elements)
    if root is None:
        violations.append(
            "No element carries 'data-composition-id' - add data-composition-id=\"<id>\" to the root "
            "composition element that holds the layers (the HyperFrames runtime requires it)."
        )
        return violations

    label = root.describe()
    if "data-composition-id" not in root.attrs:
        violations.append(
            f"Root composition element {label} is missing 'data-composition-id' - add "
            'data-composition-id="<id>" to it (the HyperFrames runtime requires it).'
        )
    else:
        composition_id = root.attrs.get("data-composition-id", "").strip()
        if not composition_id:
            violations.append(
                f"Root composition element {label} has an empty 'data-composition-id' - set a non-empty "
                "composition id."
            )

    for dimension, example in (("data-width", "1920"), ("data-height", "1080")):
        raw = root.attrs.get(dimension)
        if raw is None:
            violations.append(
                f"Root composition element {label} is missing '{dimension}' - set {dimension}=\"{example}\" "
                "so the renderer knows the canvas size."
            )
        elif not raw.strip():
            violations.append(
                f"Root composition element {label} has an empty '{dimension}' - set {dimension}=\"{example}\" "
                "so the renderer knows the canvas size."
            )
        elif not _is_number(raw):
            violations.append(
                f"Root composition element {label} has a non-numeric '{dimension}' (\"{raw}\") - use a "
                f"pixel number, e.g. {dimension}=\"{example}\"."
            )
    return violations


def _check_layers(elements: list[_Element], rules: list[_CssRule]) -> list[str]:
    violations: list[str] = []
    identities: set[str] = set()

    for element in elements:
        if not _is_layer(element):
            continue
        label = element.describe()
        identity = layer_identity(element)
        if identity:
            identities.add(identity)

        raw_start = element.attrs.get("data-start")
        if raw_start is None:
            violations.append(
                f"Layer {label} is missing 'data-start' - add data-start=\"0\" (seconds) so the runtime "
                "knows when the layer appears."
            )
        elif not raw_start.strip():
            violations.append(
                f"Layer {label} has an empty 'data-start' - add data-start=\"0\" (seconds)."
            )
        elif not _is_number(raw_start):
            violations.append(
                f"Layer {label} has a non-numeric 'data-start' (\"{raw_start}\") - use seconds, e.g. "
                "data-start=\"0\"."
            )

        raw_duration = element.attrs.get("data-duration")
        if raw_duration is None:
            violations.append(
                f"Layer {label} is missing 'data-duration' - add data-duration=\"4.2\" (seconds) so the "
                "runtime knows how long the layer stays on screen."
            )
        elif not raw_duration.strip():
            violations.append(
                f"Layer {label} has an empty 'data-duration' - add data-duration=\"4.2\" (seconds)."
            )
        elif not _is_number(raw_duration):
            violations.append(
                f"Layer {label} has a non-numeric 'data-duration' (\"{raw_duration}\") - use seconds, "
                "e.g. data-duration=\"4.2\"."
            )
        elif float(raw_duration) <= 0:
            violations.append(
                f"Layer {label} has a non-positive 'data-duration' (\"{raw_duration}\") - set a duration "
                "greater than 0 seconds."
            )

        z_index, raw_z_index = _resolve_z_index(element, rules)
        track_index = element.attrs.get("data-track-index")
        if z_index is None and raw_z_index is not None:
            violations.append(
                f"Layer {label} has a non-numeric CSS 'z-index' (\"{raw_z_index}\") - use an explicit "
                "integer z-index (e.g. z-index: 10); 'auto' does not define a deterministic paint order."
            )
        elif z_index is None and track_index is not None:
            violations.append(
                f"Layer {label} uses 'data-track-index' but has no CSS 'z-index' - HyperFrames never reads "
                "data-track-index for paint order (it is display-only); set an explicit CSS z-index instead."
            )
        elif z_index is None:
            violations.append(
                f"Layer {label} has no CSS 'z-index' - add z-index to its style (or a CSS rule) so the "
                "paint order is deterministic."
            )

    for required in REQUIRED_LAYERS:
        if required not in identities:
            violations.append(
                f"Template has no '{required}' layer - add at least one timed element declaring "
                f'{_LAYER_ATTRIBUTE}="{required}" (or class="{_LAYER_CLASS_PREFIX}{required}") with '
                "data-start, data-duration and a CSS z-index."
            )
    return violations


def _check_optional_capabilities(elements: list[_Element]) -> list[str]:
    violations: list[str] = []
    for element in elements:
        label = element.describe()

        raw_variables = element.attrs.get("data-composition-variables")
        if raw_variables is not None:
            violations.extend(_check_variable_declarations(label, raw_variables))

        raw_values = element.attrs.get("data-variable-values")
        if raw_values is not None:
            violations.extend(_check_variable_values(label, raw_values))

        raw_volume = element.attrs.get("data-volume")
        if raw_volume is not None and not _is_number(raw_volume):
            violations.append(
                f"Element {label} has a non-numeric 'data-volume' (\"{raw_volume}\") - use a gain number "
                "(1 = 0 dB, 0 = silence)."
            )

        raw_media_start = element.attrs.get("data-media-start")
        if raw_media_start is not None and not _is_number(raw_media_start):
            violations.append(
                f"Element {label} has a non-numeric 'data-media-start' (\"{raw_media_start}\") - use "
                "seconds, e.g. data-media-start=\"0\"."
            )
    return violations


def _check_variable_declarations(label: str, raw: str) -> list[str]:
    try:
        parsed = json.loads(raw)
    except (ValueError, TypeError):
        return [
            f"Element {label} has a malformed 'data-composition-variables' - it must be valid JSON, an "
            'array of declarations like [{"id":"ink","type":"color","label":"Ink","default":"#0b0b0d"}].'
        ]
    if not isinstance(parsed, list):
        return [
            f"Element {label} has a malformed 'data-composition-variables' - it must be a JSON array of "
            'variable declarations, e.g. [{"id":"ink","type":"color"}].'
        ]
    violations: list[str] = []
    for position, entry in enumerate(parsed):
        if not isinstance(entry, dict):
            violations.append(
                f"Element {label} has a malformed 'data-composition-variables' entry #{position} - every "
                "entry must be an object with id, type, label and default."
            )
            continue
        if not str(entry.get("id", "")).strip():
            violations.append(
                f"Element {label} has a 'data-composition-variables' entry #{position} without an 'id' - "
                "give every variable a unique id."
            )
        if not str(entry.get("type", "")).strip():
            violations.append(
                f"Element {label} has a 'data-composition-variables' entry #{position} without a 'type' - "
                "declare the variable type (e.g. \"color\", \"string\", \"number\")."
            )
    return violations


def _check_variable_values(label: str, raw: str) -> list[str]:
    try:
        parsed = json.loads(raw)
    except (ValueError, TypeError):
        return [
            f"Element {label} has a malformed 'data-variable-values' - it must be valid JSON, an object "
            'keyed by variable id, e.g. {"ink":"#101010"}.'
        ]
    if not isinstance(parsed, dict):
        return [
            f"Element {label} has a malformed 'data-variable-values' - it must be a JSON object keyed by "
            'variable id, e.g. {"ink":"#101010"}.'
        ]
    return []


def validate_template(html: str) -> list[str]:
    """Return the list of contract violations (empty list == valid)."""
    parser = _parse_html(html)
    rules = _parse_css("\n".join(parser.style_blocks))
    violations: list[str] = []
    violations.extend(_check_root_composition(parser.elements))
    violations.extend(_check_layers(parser.elements, rules))
    violations.extend(_check_optional_capabilities(parser.elements))
    return violations


def assert_valid_template(html: str) -> None:
    """Raise :class:`TemplateContractError` with every violation listed."""
    violations = validate_template(html)
    if not violations:
        return
    details = "\n".join(f"  - {violation}" for violation in violations)
    raise TemplateContractError(
        f"Mode B template violates the Mode B template contract "
        f"({len(violations)} violation(s)):\n{details}",
        violations,
    )


def extract_layers(html: str) -> list[dict[str, Any]]:
    """Return one dict per timed layer."""
    parser = _parse_html(html)
    rules = _parse_css("\n".join(parser.style_blocks))
    layers: list[dict[str, Any]] = []
    for element in parser.elements:
        if not _is_layer(element):
            continue
        z_index, _ = _resolve_z_index(element, rules)
        layers.append(
            {
                "name": element.element_id or f"{element.tag}[{element.index}]",
                "layer": layer_identity(element),
                "start": _to_float(element.attrs.get("data-start")),
                "duration": _to_float(element.attrs.get("data-duration")),
                "z_index": z_index,
                "has_clip_class": _CLIP_CLASS in element.classes,
                "track_index": element.attrs.get("data-track-index"),
            }
        )
    return layers
