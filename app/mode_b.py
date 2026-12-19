"""Mode B HyperFrames renderer and composition builder.

Renders agent-authored Mode B HyperFrames HTML templates into verified MP4 clips
using the local ``hyperframes`` CLI and ``ffprobe`` (D-21, D-31, D-73, D-76,
D-93, D-94, D-95, D-97, D-113 / R-MODB-06, R-MODB-11, R-MODB-12, R-MODB-13).

Stdlib only — no third-party dependencies.
"""

from __future__ import annotations

import copy
import html as html_lib
import inspect
import json
import logging
import math
import os
import re
import shutil
import subprocess
from collections.abc import Callable, Mapping
from dataclasses import dataclass, field
from html.parser import HTMLParser
from pathlib import Path
from typing import Any

from app.mode_b_contract import (
    _CssRule,
    _Element,
    _find_composition_root,
    _inline_declarations,
    _is_layer,
    _parse_compound,
    _parse_css,
    _parse_html,
    _resolve_z_index,
    assert_valid_template,
    extract_layers,
    layer_identity,
)

__all__ = [
    "DEFAULT_LAYER_Z_INDEX",
    "DEFAULT_TEMPLATES_DIR",
    "MAX_CLIP_DURATION_SECONDS",
    "ModeBRenderError",
    "ModeBRenderResult",
    "MotionCapabilityReport",
    "SceneSpec",
    "build_composition",
    "build_dynamic_scene_spec",
    "discover_action_templates",
    "extract_template_placeholders",
    "ffmpeg_video_encode_args",
    "motion_capability",
    "probe_video_mp4",
    "register_novel_action_template",
    "render_clip",
    "resolve_gpu_enabled",
    "resolve_template",
]

LOGGER = logging.getLogger(__name__)

#: Hard clip duration ceiling (AGENTS §4.7 / D-97): rendered clips never exceed 10s.
MAX_CLIP_DURATION_SECONDS: float = 10.0

#: Contract paint-order scale (CONTRACT.md §5).
DEFAULT_LAYER_Z_INDEX: dict[str, int] = {
    "background": 0,
    "character": 10,
    "foreground": 20,
    "fx": 30,
    "text": 40,
}

#: Default directory for agent-authored Mode B templates.
DEFAULT_TEMPLATES_DIR: Path = Path(__file__).resolve().parents[1] / "templates" / "mode_b"

_DEFAULT_WIDTH = 1920
_DEFAULT_HEIGHT = 1080
_PLACEHOLDER_RE = re.compile(r"\{\{\s*([A-Za-z0-9_.:-]+)\s*\}\}")
_SCRIPT_RE = re.compile(r"<script\b[^>]*>(.*?)</script>", re.IGNORECASE | re.DOTALL)
_GSAP_CALL_RE = re.compile(r"\b[A-Za-z_$][\w$]*\s*\.\s*(?:to|from|fromTo)\s*\(\s*[\"']([^\"']+)[\"']")
_INACTIVE_MOTION_VALUES = frozenset({"", "none", "static", "false", "0"})
_CAMERA_MOVE_KEYS = frozenset(
    {"zoom", "pan", "pan_x", "pan_y", "push", "dolly", "tilt", "scale_delta", "move", "amount"}
)
_URL_PREFIXES = ("http://", "https://", "data:", "file://")


class ModeBRenderError(RuntimeError):
    """Raised when Mode B CLI rendering or MP4 verification fails."""


# ---------------------------------------------------------------------------
# Data models
# ---------------------------------------------------------------------------


def _parse_scene_number(data: Mapping[str, Any]) -> int:
    raw = data["scene_number"] if "scene_number" in data else data.get("number")
    if isinstance(raw, bool) or raw is None:
        raise ValueError("SceneSpec requires 'scene_number' (or 'number') as an integer >= 1.")
    if isinstance(raw, int):
        value = raw
    elif isinstance(raw, str) and raw.strip().isdigit():
        value = int(raw.strip())
    else:
        raise ValueError(f"Invalid scene_number {raw!r}: expected an integer >= 1.")
    if value < 1:
        raise ValueError(f"scene_number must be >= 1, got {value}.")
    return value


def _parse_duration_seconds(data: Mapping[str, Any]) -> float:
    raw = data["duration_seconds"] if "duration_seconds" in data else data.get("duration")
    if isinstance(raw, bool) or raw is None:
        raise ValueError("SceneSpec requires 'duration_seconds' (or 'duration') > 0.")
    try:
        value = float(raw)
    except (TypeError, ValueError) as exc:
        raise ValueError(f"Invalid duration_seconds {raw!r}: expected a number > 0.") from exc
    if not math.isfinite(value) or value <= 0:
        raise ValueError(f"duration_seconds must be a finite number > 0, got {raw!r}.")
    if value > MAX_CLIP_DURATION_SECONDS:
        LOGGER.warning(
            "Clamping Mode B clip duration from %.3fs to %.1fs (D-97 invariant).",
            value,
            MAX_CLIP_DURATION_SECONDS,
        )
        return MAX_CLIP_DURATION_SECONDS
    return value


def _extract_assets(data: Mapping[str, Any]) -> dict[str, str]:
    raw_assets = data.get("assets")
    if raw_assets is None:
        assets: dict[str, str] = {}
    elif isinstance(raw_assets, Mapping):
        assets = {str(k): str(v) for k, v in raw_assets.items() if v is not None}
    else:
        raise ValueError("SceneSpec 'assets' must be a mapping of name -> path.")

    frame = data.get("frame")
    if isinstance(frame, Mapping):
        frame_path = frame.get("path")
        if isinstance(frame_path, str) and frame_path.strip():
            assets.setdefault("frame", frame_path)
            assets.setdefault("background", frame_path)

    layers = data.get("layers")
    if isinstance(layers, list):
        for item in layers:
            if not isinstance(item, Mapping):
                continue
            kind = item.get("kind") or item.get("layer")
            path = item.get("path")
            if isinstance(kind, str) and kind.strip() and isinstance(path, str) and path.strip():
                assets.setdefault(kind.strip().lower(), path)
    return assets


@dataclass(frozen=True)
class SceneSpec:
    """Thin, immutable scene descriptor preserving the full agent payload (D-73)."""

    scene_number: int
    duration_seconds: float
    template: str = ""
    variables: dict[str, Any] = field(default_factory=dict)
    assets: dict[str, str] = field(default_factory=dict)
    raw: dict[str, Any] = field(default_factory=dict)

    @classmethod
    def from_dict(cls, data: Mapping[str, Any]) -> SceneSpec:
        if not isinstance(data, Mapping):
            raise ValueError("SceneSpec.from_dict expects a mapping.")
        raw_template = data.get("template", "")
        if raw_template is None:
            template = ""
        elif isinstance(raw_template, str):
            template = raw_template
        else:
            raise ValueError("SceneSpec 'template' must be a string.")

        raw_variables = data.get("variables")
        if raw_variables is None:
            variables: dict[str, Any] = {}
        elif isinstance(raw_variables, Mapping):
            variables = copy.deepcopy(dict(raw_variables))
        else:
            raise ValueError("SceneSpec 'variables' must be a mapping.")

        return cls(
            scene_number=_parse_scene_number(data),
            duration_seconds=_parse_duration_seconds(data),
            template=template,
            variables=variables,
            assets=_extract_assets(data),
            raw=copy.deepcopy(dict(data)),
        )

    @classmethod
    def from_json(cls, payload: str | bytes) -> SceneSpec:
        parsed = json.loads(payload)
        if not isinstance(parsed, Mapping):
            raise ValueError("SceneSpec JSON must decode to a JSON object.")
        return cls.from_dict(parsed)

    def to_dict(self) -> dict[str, Any]:
        merged = copy.deepcopy(self.raw)
        merged["scene_number"] = self.scene_number
        merged["duration_seconds"] = self.duration_seconds
        merged["template"] = self.template
        merged["variables"] = copy.deepcopy(self.variables)
        merged["assets"] = dict(self.assets)
        return merged


@dataclass(frozen=True)
class MotionCapabilityReport:
    """Advisory check for Mode B parallax/camera motion (D-21, D-31, R-MODB-06)."""

    independent_moving_layers: int
    has_camera_move: bool
    meets_minimum: bool
    warnings: tuple[str, ...]
    moving_layer_names: tuple[str, ...]


@dataclass(frozen=True)
class ModeBRenderResult:
    """Verified output of a Mode B HyperFrames render."""

    output_path: Path
    composition_path: Path
    duration_seconds: float
    fps: int
    warnings: tuple[str, ...]
    layers: list[dict[str, Any]]
    motion: MotionCapabilityReport


# ---------------------------------------------------------------------------
# Template resolution
# ---------------------------------------------------------------------------


def resolve_template(template_ref: str, *, templates_dir: Path | None = None) -> str:
    """Return inline HTML directly, or safely load a template from ``templates_dir``."""
    if not isinstance(template_ref, str) or not template_ref.strip():
        raise ValueError("template_ref must be a non-empty string.")
    if "<" in template_ref and ">" in template_ref:
        return template_ref

    base_dir = (templates_dir if templates_dir is not None else DEFAULT_TEMPLATES_DIR).resolve()
    ref_path = Path(template_ref.strip())
    if ref_path.is_absolute():
        raise ValueError(f"Template path must be relative to templates_dir: {template_ref!r}")

    candidate = (base_dir / ref_path).resolve()
    if not candidate.is_relative_to(base_dir):
        raise ValueError(f"Template path escapes templates_dir: {template_ref!r}")
    if candidate.is_file():
        return candidate.read_text(encoding="utf-8")

    if not ref_path.name.lower().endswith(".html"):
        html_candidate = (base_dir / f"{template_ref.strip()}.html").resolve()
        if html_candidate.is_relative_to(base_dir) and html_candidate.is_file():
            return html_candidate.read_text(encoding="utf-8")

    raise FileNotFoundError(f"Mode B template not found: {candidate}")


# ---------------------------------------------------------------------------
# Composition building (placeholder expansion + surgical tag updates)
# ---------------------------------------------------------------------------


def _format_number(value: float) -> str:
    return f"{value:.3f}".rstrip("0").rstrip(".") or "0"


def _stringify_value(value: Any) -> str:
    if isinstance(value, bool):
        return "true" if value else "false"
    if isinstance(value, float):
        return _format_number(value)
    return str(value)


def _resolve_asset_path(raw_path: str, assets_root: Path | str | None) -> str:
    text = raw_path.strip()
    if not text or text.startswith(_URL_PREFIXES):
        return text
    if assets_root is None:
        return text.replace("\\", "/")

    root = Path(assets_root).resolve()
    candidate = Path(text)
    if candidate.is_absolute():
        resolved = candidate.resolve()
        if resolved.is_relative_to(root):
            return f"./{resolved.relative_to(root).as_posix()}"
        return resolved.as_posix()

    resolved = (root / candidate).resolve()
    if not resolved.is_relative_to(root):
        raise ValueError(f"Asset path escapes assets_root: {raw_path!r}")
    rel = resolved.relative_to(root).as_posix()
    keep_dot = text.startswith("./") or text.startswith(".\\")
    return f"./{rel}" if keep_dot else rel


def _build_placeholder_context(
    spec: SceneSpec,
    *,
    assets_root: Path | str | None = None,
    composition_id: str | None = None,
    width: int | None = None,
    height: int | None = None,
) -> dict[str, str]:
    scene_id = f"scene-{spec.scene_number:03d}"
    dur_str = _format_number(spec.duration_seconds)
    context: dict[str, str] = {
        "scene_number": str(spec.scene_number),
        "scene_id": scene_id,
        "composition_id": composition_id or scene_id,
        "duration": dur_str,
        "duration_seconds": dur_str,
        "width": str(width if width is not None else _DEFAULT_WIDTH),
        "height": str(height if height is not None else _DEFAULT_HEIGHT),
    }
    for key, value in spec.variables.items():
        rendered = _stringify_value(value)
        context[f"variables.{key}"] = rendered
        context[f"var:{key}"] = rendered
        context.setdefault(str(key), rendered)
    for key, raw_path in spec.assets.items():
        resolved = _resolve_asset_path(raw_path, assets_root)
        context[f"assets.{key}"] = resolved
        context[f"asset:{key}"] = resolved
        context.setdefault(str(key), resolved)
    return context


def _expand_placeholders(template_html: str, context: Mapping[str, str]) -> str:
    return _PLACEHOLDER_RE.sub(
        lambda m: context[m.group(1)] if m.group(1) in context else m.group(0),
        template_html,
    )


@dataclass
class _TagSpan:
    index: int
    tag: str
    attrs_list: list[tuple[str, str | None]]
    start: int
    end: int
    raw_tag: str


class _SpanParser(HTMLParser):
    """Records exact source spans of every HTML start tag outside style/script."""

    def __init__(self, source: str) -> None:
        super().__init__(convert_charrefs=True)
        offsets = [0]
        for line in source.splitlines(keepends=True):
            offsets.append(offsets[-1] + len(line))
        self._line_offsets = offsets
        self.spans: list[_TagSpan] = []

    def _record(self, tag: str, attrs: list[tuple[str, str | None]]) -> None:
        raw_tag = self.get_starttag_text() or ""
        line, col = self.getpos()
        start = self._line_offsets[line - 1] + col
        self.spans.append(_TagSpan(len(self.spans), tag.lower(), list(attrs), start, start + len(raw_tag), raw_tag))

    def handle_starttag(self, tag: str, attrs: list[tuple[str, str | None]]) -> None:
        self._record(tag, attrs)

    def handle_startendtag(self, tag: str, attrs: list[tuple[str, str | None]]) -> None:
        self._record(tag, attrs)


def _scan_tag_spans(html_text: str) -> list[_TagSpan]:
    parser = _SpanParser(html_text)
    parser.feed(html_text)
    parser.close()
    return parser.spans


def _rebuild_start_tag(span: _TagSpan, updates: Mapping[str, str]) -> str:
    if not updates:
        return span.raw_tag
    self_closing = span.raw_tag.rstrip().endswith("/>")
    applied: set[str] = set()
    rendered_attrs: list[str] = []

    for name, value in span.attrs_list:
        lowered = name.lower()
        if lowered in updates:
            applied.add(lowered)
            rendered_attrs.append(f'{name}="{html_lib.escape(updates[lowered], quote=True)}"')
        elif value is None:
            rendered_attrs.append(name)
        else:
            rendered_attrs.append(f'{name}="{html_lib.escape(value, quote=True)}"')

    for key, value in updates.items():
        if key not in applied:
            rendered_attrs.append(f'{key}="{html_lib.escape(value, quote=True)}"')

    attr_blob = (" " + " ".join(rendered_attrs)) if rendered_attrs else ""
    return f"<{span.tag}{attr_blob}{' />' if self_closing else '>'}"


def _append_inline_z_index(existing_style: str, z_index: int) -> str:
    cleaned = existing_style.strip()
    if not cleaned:
        return f"z-index: {z_index};"
    return f"{cleaned}{' ' if cleaned.endswith(';') else '; '}z-index: {z_index};"


def _merge_variable_values(existing_raw: str | None, variables: Mapping[str, Any]) -> str:
    merged: dict[str, Any] = {}
    if existing_raw:
        try:
            parsed = json.loads(existing_raw)
            if isinstance(parsed, dict):
                merged.update(parsed)
        except (ValueError, TypeError):
            pass
    merged.update(variables)
    return json.dumps(merged, separators=(",", ":"), ensure_ascii=False)


def _next_default_z_index(identity: str, used_z: set[int]) -> int:
    base = DEFAULT_LAYER_Z_INDEX.get(identity)
    if base is not None:
        candidate = base
        while candidate in used_z:
            candidate += 1
        return candidate
    return max(used_z, default=0) + 10


def _collect_root_updates(
    root: _Element,
    original_root: _Element | None,
    spec: SceneSpec,
    *,
    composition_id: str | None,
    width: int | None,
    height: int | None,
) -> dict[str, str]:
    updates: dict[str, str] = {}
    orig_attrs = original_root.attrs if original_root is not None else {}

    if composition_id is not None:
        updates["data-composition-id"] = composition_id
    elif not _PLACEHOLDER_RE.search(orig_attrs.get("data-composition-id", "")):
        updates["data-composition-id"] = f"scene-{spec.scene_number:03d}"

    if width is not None:
        updates["data-width"] = str(width)
    elif not root.attrs.get("data-width", "").strip():
        updates["data-width"] = str(_DEFAULT_WIDTH)

    if height is not None:
        updates["data-height"] = str(height)
    elif not root.attrs.get("data-height", "").strip():
        updates["data-height"] = str(_DEFAULT_HEIGHT)

    if spec.variables:
        updates["data-variable-values"] = _merge_variable_values(root.attrs.get("data-variable-values"), spec.variables)
    return updates


def _collect_layer_edits(
    elements: list[_Element],
    rules: list[_CssRule],
    spans: list[_TagSpan],
    dur_str: str,
) -> list[tuple[int, int, str]]:
    used_z = {
        z_val for el in elements if _is_layer(el) for z_val, _ in (_resolve_z_index(el, rules),) if z_val is not None
    }
    edits: list[tuple[int, int, str]] = []
    for element in elements:
        if not _is_layer(element) or element.index >= len(spans):
            continue
        updates: dict[str, str] = {"data-duration": dur_str}
        if not element.attrs.get("data-start", "").strip():
            updates["data-start"] = "0"
        z_val, raw_z = _resolve_z_index(element, rules)
        if z_val is None and raw_z is None:
            assigned_z = _next_default_z_index(layer_identity(element), used_z)
            used_z.add(assigned_z)
            updates["style"] = _append_inline_z_index(element.attrs.get("style", ""), assigned_z)
        span = spans[element.index]
        edits.append((span.start, span.end, _rebuild_start_tag(span, updates)))
    return edits


def _apply_span_edits(html_text: str, edits: list[tuple[int, int, str]]) -> str:
    if not edits:
        return html_text
    parts: list[str] = []
    cursor = 0
    for start, end, replacement in sorted(edits, key=lambda item: item[0]):
        parts.append(html_text[cursor:start])
        parts.append(replacement)
        cursor = end
    parts.append(html_text[cursor:])
    return "".join(parts)


def build_composition(
    spec: SceneSpec | Mapping[str, Any],
    template_html: str,
    *,
    assets_root: Path | str | None = None,
    composition_id: str | None = None,
    width: int | None = None,
    height: int | None = None,
) -> str:
    """Populate a Mode B template with ``spec`` values without breaking its contract."""
    parsed_spec = spec if isinstance(spec, SceneSpec) else SceneSpec.from_dict(spec)
    context = _build_placeholder_context(
        parsed_spec,
        assets_root=assets_root,
        composition_id=composition_id,
        width=width,
        height=height,
    )
    original_root = _find_composition_root(_parse_html(template_html).elements)
    expanded = _expand_placeholders(template_html, context)
    parsed = _parse_html(expanded)
    rules = _parse_css("\n".join(parsed.style_blocks))
    spans = _scan_tag_spans(expanded)

    edits: list[tuple[int, int, str]] = []
    root = _find_composition_root(parsed.elements)
    if root is not None and root.index < len(spans):
        root_updates = _collect_root_updates(
            root,
            original_root,
            parsed_spec,
            composition_id=composition_id,
            width=width,
            height=height,
        )
        if root_updates:
            span = spans[root.index]
            edits.append((span.start, span.end, _rebuild_start_tag(span, root_updates)))

    dur_str = _format_number(parsed_spec.duration_seconds)
    edits.extend(_collect_layer_edits(parsed.elements, rules, spans, dur_str))
    return _apply_span_edits(expanded, edits)


# ---------------------------------------------------------------------------
# Motion capability advisory check (D-21, D-31, R-MODB-06)
# ---------------------------------------------------------------------------


def _has_active_css_motion(declarations: Mapping[str, str]) -> bool:
    for prop in ("animation", "animation-name", "transition"):
        raw = declarations.get(prop, "").strip().lower()
        if raw and raw not in _INACTIVE_MOTION_VALUES:
            return True
    return False


def _element_has_css_motion(element: _Element, rules: list[_CssRule]) -> bool:
    if _has_active_css_motion(_inline_declarations(element)):
        return True
    return any(
        _has_active_css_motion(rule.declarations) and any(selector.matches(element) for selector in rule.selectors)
        for rule in rules
    )


def _gsap_target_matches(selector_text: str, element: _Element) -> bool:
    token = selector_text.strip().split()[0] if selector_text.strip() else ""
    compound = _parse_compound(token)
    return compound is not None and compound.matches(element)


def _is_nonzero_motion(value: Any) -> bool:
    if value is None or isinstance(value, bool):
        return bool(value)
    if isinstance(value, (int, float)):
        return math.isfinite(value) and value != 0
    if isinstance(value, str):
        return value.strip().lower() not in _INACTIVE_MOTION_VALUES
    if isinstance(value, Mapping):
        for key, item in value.items():
            if str(key).lower() == "type":
                if isinstance(item, str) and item.strip().lower() not in _INACTIVE_MOTION_VALUES:
                    return True
                continue
            if _is_nonzero_motion(item):
                return True
        return False
    if isinstance(value, (list, tuple)):
        return any(_is_nonzero_motion(item) for item in value)
    return False


def _canonical_layer_names(layer_elements: list[_Element]) -> dict[int, str]:
    counts: dict[str, int] = {}
    for el in layer_elements:
        ident = layer_identity(el)
        if ident:
            counts[ident] = counts.get(ident, 0) + 1
    names: dict[int, str] = {}
    for el in layer_elements:
        ident = layer_identity(el)
        if ident and counts.get(ident, 0) == 1:
            names[el.index] = ident
        elif ident and el.element_id:
            names[el.index] = f"{ident}#{el.element_id}"
        else:
            names[el.index] = el.element_id or ident or f"{el.tag}[{el.index}]"
    return names


def _detect_spec_motion(spec_dict: Mapping[str, Any], moving_layers: set[str]) -> bool:
    has_camera = False
    camera = spec_dict.get("camera")
    if isinstance(camera, Mapping):
        cam_type = str(camera.get("type", "")).strip().lower()
        has_camera = (cam_type not in _INACTIVE_MOTION_VALUES) or any(
            _is_nonzero_motion(camera.get(k)) for k in _CAMERA_MOVE_KEYS if k in camera
        )
    elif isinstance(camera, str) and camera.strip().lower() not in _INACTIVE_MOTION_VALUES:
        has_camera = True

    raw_layers = spec_dict.get("layers")
    if isinstance(raw_layers, list):
        for idx, item in enumerate(raw_layers):
            if not isinstance(item, Mapping):
                continue
            if _is_nonzero_motion(item.get("motion")) or _is_nonzero_motion(item.get("parallax")):
                label = item.get("kind") or item.get("layer") or item.get("id") or item.get("name") or f"layer-{idx}"
                moving_layers.add(str(label).strip().lower())
    return has_camera


def _detect_html_camera_move(elements: list[_Element], rules: list[_CssRule], gsap_targets: list[str]) -> bool:
    for el in elements:
        cam_attr = el.attrs.get("data-camera", "").strip().lower()
        if cam_attr and cam_attr not in _INACTIVE_MOTION_VALUES:
            return True
        is_cam_node = el.element_id in {"root", "camera"} or "camera" in el.classes or "data-camera" in el.attrs
        if is_cam_node and (
            _element_has_css_motion(el, rules) or any(_gsap_target_matches(t, el) for t in gsap_targets)
        ):
            return True
    return False


def _detect_html_moving_layers(elements: list[_Element], rules: list[_CssRule], gsap_targets: list[str]) -> set[str]:
    layer_elements = [el for el in elements if _is_layer(el)]
    canonical_names = _canonical_layer_names(layer_elements)
    moving: set[str] = set()
    for el in layer_elements:
        data_motion = el.attrs.get("data-motion", "").strip().lower()
        if (
            data_motion not in _INACTIVE_MOTION_VALUES
            or _element_has_css_motion(el, rules)
            or any(_gsap_target_matches(t, el) for t in gsap_targets)
        ):
            moving.add(canonical_names[el.index])
    return moving


def motion_capability(
    template_html: str,
    spec: SceneSpec | Mapping[str, Any] | None = None,
) -> MotionCapabilityReport:
    """Advisory check for >=2 moving layers + camera move (never raises)."""
    parsed = _parse_html(template_html)
    rules = _parse_css("\n".join(parsed.style_blocks))
    gsap_targets = [
        match.group(1).strip()
        for script in _SCRIPT_RE.findall(template_html)
        for match in _GSAP_CALL_RE.finditer(script)
    ]
    moving_layers = _detect_html_moving_layers(parsed.elements, rules, gsap_targets)
    has_camera = _detect_html_camera_move(parsed.elements, rules, gsap_targets)
    if spec is not None:
        spec_dict = spec.raw if isinstance(spec, SceneSpec) else (spec if isinstance(spec, Mapping) else {})
        if _detect_spec_motion(spec_dict, moving_layers):
            has_camera = True

    sorted_names = tuple(sorted(moving_layers))
    count = len(sorted_names)
    warnings: list[str] = []
    if count < 2:
        warnings.append(
            f"Mode B motion warning: detected {count} independent moving layer(s) "
            "(minimum 2 required to avoid a static slideshow; D-21/D-31/R-MODB-06)."
        )
    if not has_camera:
        warnings.append(
            "Mode B motion warning: no camera move detected "
            "(camera push/pan/zoom required alongside moving layers; D-21/D-31/R-MODB-06)."
        )
    return MotionCapabilityReport(
        independent_moving_layers=count,
        has_camera_move=has_camera,
        meets_minimum=count >= 2 and has_camera,
        warnings=tuple(warnings),
        moving_layer_names=sorted_names,
    )


# ---------------------------------------------------------------------------
# MP4 verification & HyperFrames CLI execution
# ---------------------------------------------------------------------------


def _invoke_runner(
    runner: Callable[..., Any] | None,
    argv: list[str],
    *,
    timeout_s: float,
    cwd: Path | None = None,
) -> Any:
    if runner is None:
        return subprocess.run(
            argv,
            cwd=str(cwd) if cwd is not None else None,
            capture_output=True,
            text=True,
            timeout=timeout_s,
            check=False,
        )
    sig = inspect.signature(runner)
    accepts_kwargs = any(p.kind == inspect.Parameter.VAR_KEYWORD for p in sig.parameters.values())
    optional_kw: dict[str, Any] = {
        "capture_output": True,
        "text": True,
        "timeout": timeout_s,
    }
    if cwd is not None:
        optional_kw["cwd"] = str(cwd)
    if accepts_kwargs:
        return runner(argv, **optional_kw)
    kw = {k: v for k, v in optional_kw.items() if k in sig.parameters}
    return runner(argv, **kw)


def _unlink_if_exists(path: Path) -> None:
    try:
        if path.exists():
            path.unlink()
    except OSError:
        LOGGER.warning("Failed to remove partial/corrupt MP4 at %s", path)


def _parse_ffprobe_duration(stdout: str, path: Path) -> float:
    try:
        payload = json.loads(stdout or "")
    except (ValueError, TypeError) as exc:
        raise ModeBRenderError(f"ffprobe returned invalid JSON for {path}: {exc}") from exc
    if not isinstance(payload, dict):
        raise ModeBRenderError(f"ffprobe JSON payload was not an object for {path}.")

    streams = payload.get("streams")
    has_video = isinstance(streams, list) and any(
        isinstance(s, dict) and s.get("codec_type") == "video" for s in streams
    )
    if not has_video:
        raise ModeBRenderError(f"Rendered MP4 has no video stream: {path}")

    fmt = payload.get("format")
    raw_duration = fmt.get("duration") if isinstance(fmt, dict) else None
    try:
        duration = float(raw_duration)
    except (TypeError, ValueError) as exc:
        raise ModeBRenderError(f"Rendered MP4 has non-numeric duration {raw_duration!r}: {path}") from exc
    if not math.isfinite(duration) or duration <= 0:
        raise ModeBRenderError(f"Rendered MP4 has non-positive duration {duration!r}: {path}")
    return duration


def probe_video_mp4(
    mp4_path: Path | str,
    *,
    runner: Callable[..., Any] | None = None,
) -> float:
    """Verify ``mp4_path`` is a real, non-empty video MP4 and return duration in seconds."""
    path = Path(mp4_path)
    if not path.is_file():
        raise ModeBRenderError(f"Rendered MP4 does not exist: {path}")
    if path.stat().st_size <= 0:
        raise ModeBRenderError(f"Rendered MP4 is empty (0 bytes): {path}")

    cmd = "ffprobe"
    if runner is None:
        resolved_bin = shutil.which("ffprobe")
        if not resolved_bin:
            raise ModeBRenderError("ffprobe binary not found on PATH; cannot verify rendered MP4.")
        cmd = resolved_bin

    argv = [
        cmd,
        "-v",
        "error",
        "-select_streams",
        "v:0",
        "-show_entries",
        "stream=codec_type:format=duration",
        "-of",
        "json",
        str(path),
    ]
    try:
        proc = _invoke_runner(runner, argv, timeout_s=30.0)
    except (OSError, subprocess.SubprocessError) as exc:
        raise ModeBRenderError(f"ffprobe execution failed for {path}: {exc}") from exc

    if getattr(proc, "returncode", 1) != 0:
        stderr = (getattr(proc, "stderr", "") or "").strip()
        raise ModeBRenderError(f"ffprobe exited with code {getattr(proc, 'returncode', 1)} for {path}: {stderr}")
    return _parse_ffprobe_duration(getattr(proc, "stdout", "") or "", path)


def _write_composition_file(composed_html: str, out_path: Path, assets_root: Path | str | None) -> Path:
    out_path.parent.mkdir(parents=True, exist_ok=True)
    if assets_root is not None:
        comp_dir = Path(assets_root).resolve()
        comp_dir.mkdir(parents=True, exist_ok=True)
        comp_path = comp_dir / f"{out_path.stem}.composition.html"
    else:
        comp_path = out_path.parent / f"{out_path.stem}.composition.html"
    comp_path.write_text(composed_html, encoding="utf-8")
    return comp_path


_FALSEY_ENV_VALUES = frozenset({"0", "false", "no", "off"})


def resolve_gpu_enabled(use_gpu: bool | None = None) -> bool:
    """Resolve whether Mode B rendering/encoding uses GPU acceleration.

    Defaults to ``True`` so local NVIDIA GPUs (NVENC + Chrome GPU capture) are
    utilized when idle; set ``NIGHTMARE_MODE_B_GPU=0`` or pass ``use_gpu=False``
    to force software CPU encoding.
    """
    if use_gpu is not None:
        return bool(use_gpu)
    raw = os.environ.get("NIGHTMARE_MODE_B_GPU", "1").strip().lower()
    return raw not in _FALSEY_ENV_VALUES


def ffmpeg_video_encode_args(
    *,
    use_gpu: bool | None = None,
    crf: int = 18,
    preset: str = "medium",
) -> list[str]:
    """Return FFmpeg H.264 video encoder flags for NVENC GPU or libx264 CPU."""
    if resolve_gpu_enabled(use_gpu):
        return [
            "-c:v",
            "h264_nvenc",
            "-preset",
            "p4",
            "-rc",
            "vbr",
            "-cq",
            str(crf),
            "-pix_fmt",
            "yuv420p",
        ]
    return [
        "-c:v",
        "libx264",
        "-preset",
        preset,
        "-crf",
        str(crf),
        "-pix_fmt",
        "yuv420p",
    ]


def _run_hyperframes_cli(
    comp_path: Path,
    out_path: Path,
    *,
    fps: int,
    quality: str,
    timeout_s: float,
    use_gpu: bool | None,
    runner: Callable[..., Any] | None,
    hyperframes_bin: str | None,
) -> None:
    cmd = hyperframes_bin if hyperframes_bin is not None else shutil.which("hyperframes")
    if not cmd:
        raise ModeBRenderError("HyperFrames CLI ('hyperframes') not found on PATH; install it or pass hyperframes_bin.")
    argv = [
        cmd,
        "render",
        "-c",
        str(comp_path),
        "-o",
        str(out_path),
        "-f",
        str(fps),
        "-q",
        str(quality),
        "--format",
        "mp4",
    ]
    if resolve_gpu_enabled(use_gpu):
        argv.extend(["--gpu", "--browser-gpu"])
    try:
        proc = _invoke_runner(runner, argv, timeout_s=timeout_s, cwd=comp_path.parent)
    except subprocess.TimeoutExpired as exc:
        _unlink_if_exists(out_path)
        raise ModeBRenderError(f"HyperFrames render timed out after {timeout_s:.1f}s for {comp_path}") from exc
    except (OSError, subprocess.SubprocessError) as exc:
        _unlink_if_exists(out_path)
        raise ModeBRenderError(f"HyperFrames render failed to execute: {exc}") from exc

    if getattr(proc, "returncode", 1) != 0:
        _unlink_if_exists(out_path)
        detail = (getattr(proc, "stderr", "") or getattr(proc, "stdout", "") or "unknown error").strip()
        raise ModeBRenderError(f"HyperFrames render exited with code {getattr(proc, 'returncode', 1)}: {detail}")


def _verify_rendered_mp4(out_path: Path, probe: Callable[[Path], float] | None) -> float:
    probe_fn = probe if probe is not None else probe_video_mp4
    try:
        actual_duration = float(probe_fn(out_path))
    except Exception as exc:
        _unlink_if_exists(out_path)
        if isinstance(exc, ModeBRenderError):
            raise
        raise ModeBRenderError(f"MP4 verification failed for {out_path}: {exc}") from exc

    if not math.isfinite(actual_duration) or actual_duration <= 0:
        _unlink_if_exists(out_path)
        raise ModeBRenderError(f"MP4 probe returned invalid duration {actual_duration!r} for {out_path}")
    return actual_duration


def _validate_template_early(
    parsed_spec: SceneSpec,
    template_html: str,
    *,
    assets_root: Path | str | None,
    composition_id: str | None,
    width: int | None,
    height: int | None,
) -> None:
    if not _PLACEHOLDER_RE.search(template_html):
        assert_valid_template(template_html)
        return
    context = _build_placeholder_context(
        parsed_spec,
        assets_root=assets_root,
        composition_id=composition_id,
        width=width,
        height=height,
    )
    assert_valid_template(_expand_placeholders(template_html, context))


def render_clip(
    spec: SceneSpec | Mapping[str, Any],
    template_html: str,
    output_path: Path | str,
    *,
    assets_root: Path | str | None = None,
    fps: int = 24,
    quality: str = "delivery",
    timeout_s: float = 300.0,
    use_gpu: bool | None = None,
    composition_id: str | None = None,
    width: int | None = None,
    height: int | None = None,
    runner: Callable[..., Any] | None = None,
    probe: Callable[[Path], float] | None = None,
    hyperframes_bin: str | None = None,
) -> ModeBRenderResult:
    """Validate, compose, render via HyperFrames CLI, and verify a Mode B MP4 clip."""
    parsed_spec = spec if isinstance(spec, SceneSpec) else SceneSpec.from_dict(spec)
    if fps < 1:
        raise ValueError(f"fps must be >= 1, got {fps}.")
    if timeout_s <= 0:
        raise ValueError(f"timeout_s must be > 0, got {timeout_s}.")

    _validate_template_early(
        parsed_spec,
        template_html,
        assets_root=assets_root,
        composition_id=composition_id,
        width=width,
        height=height,
    )
    composed_html = build_composition(
        parsed_spec,
        template_html,
        assets_root=assets_root,
        composition_id=composition_id,
        width=width,
        height=height,
    )
    assert_valid_template(composed_html)
    layers = extract_layers(composed_html)
    motion = motion_capability(composed_html, parsed_spec)

    out_path = Path(output_path)
    comp_path = _write_composition_file(composed_html, out_path, assets_root)
    _run_hyperframes_cli(
        comp_path,
        out_path,
        fps=fps,
        quality=quality,
        timeout_s=timeout_s,
        use_gpu=use_gpu,
        runner=runner,
        hyperframes_bin=hyperframes_bin,
    )
    actual_duration = _verify_rendered_mp4(out_path, probe)
    return ModeBRenderResult(
        output_path=out_path,
        composition_path=comp_path,
        duration_seconds=actual_duration,
        fps=fps,
        warnings=motion.warnings,
        layers=layers,
        motion=motion,
    )


# ---------------------------------------------------------------------------
# Dynamic Novel Action Template Synthesis & Generic Spec Builder (D-128)
# ---------------------------------------------------------------------------

_SLUG_RE = re.compile(r"[^a-z0-9_]+")
_BUILTIN_PLACEHOLDERS = frozenset(
    {"scene_number", "scene_id", "composition_id", "duration", "duration_seconds", "width", "height"}
)


def extract_template_placeholders(template_html: str) -> dict[str, list[str]]:
    """Inspect a Mode B template and classify its asset vs variable placeholders."""
    assets: set[str] = set()
    variables: set[str] = set()
    for match in _PLACEHOLDER_RE.finditer(template_html):
        token = match.group(1)
        if token in _BUILTIN_PLACEHOLDERS:
            continue
        if token.startswith("assets."):
            assets.add(token.split(".", 1)[1])
        elif token.startswith("asset:"):
            assets.add(token.split(":", 1)[1])
        elif token.startswith("variables."):
            variables.add(token.split(".", 1)[1])
        elif token.startswith("var:"):
            variables.add(token.split(":", 1)[1])
        else:
            variables.add(token)
    return {"assets": sorted(assets), "variables": sorted(variables)}


def discover_action_templates(templates_dir: Path | None = None) -> dict[str, Path]:
    """Dynamically discover all ``action_*.html`` Mode B templates on disk."""
    root = templates_dir if templates_dir is not None else DEFAULT_TEMPLATES_DIR
    if not root.is_dir():
        return {}
    return {p.name: p for p in sorted(root.glob("action_*.html")) if p.is_file()}


def register_novel_action_template(
    slug: str,
    html_source: str,
    *,
    templates_dir: Path | None = None,
    overwrite: bool = False,
) -> Path:
    """Validate an agent-authored novel action HTML template and save it to ``templates/mode_b/``."""
    clean_slug = _SLUG_RE.sub("_", str(slug).strip().lower()).strip("_")
    if clean_slug.startswith("action_"):
        clean_slug = clean_slug[len("action_") :]
    if not clean_slug:
        raise ValueError("Novel action template slug must contain alphanumeric characters.")

    # Validate contract using dummy placeholder substitution before writing a single byte!
    placeholders = extract_template_placeholders(html_source)
    dummy_spec = SceneSpec(
        scene_number=1,
        duration_seconds=5.0,
        assets={k: f"{k}.png" for k in placeholders["assets"]},
        variables={k: "0" for k in placeholders["variables"]},
    )
    probe_ctx = _build_placeholder_context(dummy_spec)
    assert_valid_template(_expand_placeholders(html_source, probe_ctx))

    root = templates_dir if templates_dir is not None else DEFAULT_TEMPLATES_DIR
    root.mkdir(parents=True, exist_ok=True)
    target = root / f"action_{clean_slug}.html"
    if target.exists() and not overwrite:
        raise FileExistsError(f"Action template already exists: {target}")
    target.write_text(html_source, encoding="utf-8")
    return target


def build_dynamic_scene_spec(
    scene: Mapping[str, Any],
    duration_seconds: float,
    *,
    templates_dir: Path | None = None,
) -> dict[str, Any]:
    """Build a Mode B SceneSpec dict generically for ANY template (built-in or novel action)."""
    template_name = str(scene.get("template", "")).strip()
    if not template_name:
        raise ValueError("Scene requires a 'template' name.")
    root = templates_dir if templates_dir is not None else DEFAULT_TEMPLATES_DIR
    tpl_path = root / template_name
    if not tpl_path.is_file():
        raise FileNotFoundError(f"Mode B template not found: {tpl_path}")

    tpl_html = tpl_path.read_text(encoding="utf-8")
    req = extract_template_placeholders(tpl_html)

    assets = {str(k): str(v) for k, v in (scene.get("assets") or {}).items() if v is not None}
    if "background" not in assets and scene.get("bg"):
        assets["background"] = str(scene["bg"])
    variables = {str(k): v for k, v in (scene.get("variables") or {}).items() if v is not None}

    missing_assets = [k for k in req["assets"] if k not in assets]
    if missing_assets:
        raise ValueError(
            f"Scene {scene.get('scene_number')} missing required asset(s) for {template_name}: {missing_assets}"
        )
    missing_vars = [k for k in req["variables"] if k not in variables and k not in assets]
    if missing_vars:
        raise ValueError(
            f"Scene {scene.get('scene_number')} missing required variable(s) for {template_name}: {missing_vars}"
        )

    return {
        "scene_number": int(scene.get("scene_number", 1)),
        "duration_seconds": round(min(MAX_CLIP_DURATION_SECONDS, max(1.0, float(duration_seconds))), 3),
        "template": template_name,
        "assets": assets,
        "variables": variables,
    }
