"""Contract tests for the Mode B HyperFrames template validator.

Spec source: ``docs/product/TWO_MODE_ARCHITECTURE.md`` §4.4, ``PRODUCT_DECISIONS.md``
D-93/D-94/D-95, ``PRODUCT_REQUIREMENTS.md`` R-MODB-12/R-MODB-13.
"""

from __future__ import annotations

from pathlib import Path

import pytest

from app.mode_b_contract import (
    OPTIONAL_FIELDS,
    REQUIRED_FIELDS,
    REQUIRED_LAYERS,
    TemplateContractError,
    assert_valid_template,
    extract_layers,
    validate_template,
)

REPO_ROOT = Path(__file__).resolve().parents[1]
EXAMPLE_TEMPLATE = REPO_ROOT / "templates" / "mode_b" / "example_template.html"

DEFAULT_BACKGROUND = (
    '<div id="bg" class="clip layer-background" data-layer="background" '
    'data-start="0" data-duration="4.2" data-track-index="0" style="z-index: 0;"></div>'
)
DEFAULT_CHARACTER = (
    '<div id="vic" class="clip layer-character" data-layer="character" '
    'data-start="0" data-duration="4.2" style="z-index: 10;"></div>'
)


def _template(
    *,
    composition_id: str | None = "scene-042",
    width: str | None = "1920",
    height: str | None = "1080",
    background: str | None = DEFAULT_BACKGROUND,
    character: str | None = DEFAULT_CHARACTER,
    extra: str = "",
    style: str = "",
    html_attrs: str = "",
) -> str:
    """Build a HyperFrames-shaped document.

    The composition element is a ``<div>`` carrying ``data-composition-id`` /
    ``data-width`` / ``data-height`` (per the verified HyperFrames contract).
    """
    root_attrs: list[str] = []
    if composition_id is not None:
        root_attrs.append(f'data-composition-id="{composition_id}"')
    if width is not None:
        root_attrs.append(f'data-width="{width}"')
    if height is not None:
        root_attrs.append(f'data-height="{height}"')
    attr_text = (" " + " ".join(root_attrs)) if root_attrs else ""
    return (
        "<!DOCTYPE html>\n"
        f'<html lang="en"{html_attrs}>\n'
        '<head><meta charset="utf-8"><title>Scene</title>\n'
        f"<style>\n{style}\n</style>\n"
        "</head>\n"
        "<body>\n"
        f'<div id="root"{attr_text}>\n'
        f"{background or ''}\n"
        f"{character or ''}\n"
        f"{extra}\n"
        "</div>\n"
        "</body>\n"
        "</html>\n"
    )


# --------------------------------------------------------------------------
# Public API surface
# --------------------------------------------------------------------------


def test_required_fields_describe_the_four_conditions() -> None:
    assert len(REQUIRED_FIELDS) == 4
    assert all(isinstance(name, str) and name for name in REQUIRED_FIELDS)


def test_optional_fields_are_the_seven_capabilities() -> None:
    assert OPTIONAL_FIELDS == (
        "foreground",
        "camera",
        "transition",
        "motion",
        "fx",
        "audio",
        "variables",
    )


def test_required_layers_are_background_and_character() -> None:
    assert REQUIRED_LAYERS == ("background", "character")


# --------------------------------------------------------------------------
# Happy path
# --------------------------------------------------------------------------


def test_valid_template_has_no_violations() -> None:
    assert validate_template(_template()) == []


def test_valid_template_passes_assert_valid_template() -> None:
    assert_valid_template(_template())


def test_z_index_may_come_from_a_style_block() -> None:
    html = _template(
        background='<div id="bg" class="clip layer-background" data-layer="background" data-start="0" data-duration="4.2"></div>',
        character='<div id="vic" class="clip layer-character" data-layer="character" data-start="0" data-duration="4.2"></div>',
        style=".layer-background { z-index: 0; }\n.layer-character { z-index: 10; }",
    )
    assert validate_template(html) == []


def test_layer_identity_accepts_class_layer_background() -> None:
    html = _template(
        background='<div id="bg" class="clip layer-background" data-start="0" data-duration="4.2" style="z-index: 0;"></div>',
        character='<div id="vic" class="clip layer-character" data-start="0" data-duration="4.2" style="z-index: 10;"></div>',
    )
    assert validate_template(html) == []


def test_unknown_layer_names_are_not_violations() -> None:
    html = _template(
        extra='<div id="dust" class="clip layer-dust" data-layer="dust" data-start="0" data-duration="2" style="z-index: 20;"></div>'
    )
    assert validate_template(html) == []


def test_composition_container_is_not_treated_as_a_layer() -> None:
    html = _template(
        composition_id="scene-042",
    ).replace(
        '<div id="root" data-composition-id="scene-042" data-width="1920" data-height="1080">',
        '<div id="root" data-composition-id="scene-042" data-width="1920" data-height="1080" data-start="0" data-duration="4.2">',
    )
    assert validate_template(html) == []


# --------------------------------------------------------------------------
# Required condition 1: root composition attributes
# --------------------------------------------------------------------------


def test_missing_composition_id_is_reported() -> None:
    violations = validate_template(_template(composition_id=None))
    assert any("data-composition-id" in v for v in violations)


def test_empty_composition_id_is_reported() -> None:
    violations = validate_template(_template(composition_id=""))
    assert any("data-composition-id" in v for v in violations)


def test_missing_width_is_reported() -> None:
    violations = validate_template(_template(width=None))
    assert any("data-width" in v for v in violations)


def test_missing_height_is_reported() -> None:
    violations = validate_template(_template(height=None))
    assert any("data-height" in v for v in violations)


def test_non_numeric_width_is_reported() -> None:
    violations = validate_template(_template(width="wide"))
    assert any("data-width" in v for v in violations)


def test_non_numeric_height_is_reported() -> None:
    violations = validate_template(_template(height="tall"))
    assert any("data-height" in v for v in violations)


def test_root_composition_is_named_in_the_violation() -> None:
    violations = validate_template(_template(composition_id=None))
    assert any("#root" in v for v in violations)


# --------------------------------------------------------------------------
# Required condition 2 + 3: background / character layers
# --------------------------------------------------------------------------


def test_missing_background_layer_is_reported() -> None:
    violations = validate_template(_template(background=None))
    assert any("background" in v for v in violations)


def test_missing_character_layer_is_reported() -> None:
    violations = validate_template(_template(character=None))
    assert any("character" in v for v in violations)


# --------------------------------------------------------------------------
# Required condition 4: per-layer timing + z-index
# --------------------------------------------------------------------------


def test_layer_without_z_index_is_reported() -> None:
    html = _template(
        background='<div id="bg" class="clip layer-background" data-layer="background" data-start="0" data-duration="4.2"></div>',
        character='<div id="vic" class="clip layer-character" data-layer="character" data-start="0" data-duration="4.2" style="z-index: 10;"></div>',
    )
    violations = validate_template(html)
    assert any("z-index" in v and "bg" in v for v in violations)


def test_z_index_auto_is_rejected() -> None:
    html = _template(
        background='<div id="bg" class="clip layer-background" data-layer="background" data-start="0" data-duration="4.2" style="z-index: auto;"></div>',
        character='<div id="vic" class="clip layer-character" data-layer="character" data-start="0" data-duration="4.2" style="z-index: 10;"></div>',
    )
    violations = validate_template(html)
    assert any("z-index" in v and "bg" in v for v in violations)


def test_track_index_without_z_index_is_reported() -> None:
    html = _template(
        background='<div id="bg" class="clip layer-background" data-layer="background" data-start="0" data-duration="4.2" data-track-index="0"></div>',
        character='<div id="vic" class="clip layer-character" data-layer="character" data-start="0" data-duration="4.2" style="z-index: 10;"></div>',
    )
    violations = validate_template(html)
    assert any("data-track-index" in v and "bg" in v for v in violations)
    assert any("z-index" in v for v in violations)


def test_track_index_with_z_index_is_allowed() -> None:
    html = _template(
        background='<div id="bg" class="clip layer-background" data-layer="background" data-start="0" data-duration="4.2" data-track-index="0" style="z-index: 0;"></div>',
        character='<div id="vic" class="clip layer-character" data-layer="character" data-start="0" data-duration="4.2" style="z-index: 10;"></div>',
    )
    assert validate_template(html) == []


def test_missing_data_start_is_reported() -> None:
    html = _template(
        background='<div id="bg" class="clip layer-background" data-layer="background" data-duration="4.2" style="z-index: 0;"></div>',
        character='<div id="vic" class="clip layer-character" data-layer="character" data-start="0" data-duration="4.2" style="z-index: 10;"></div>',
    )
    violations = validate_template(html)
    assert any("data-start" in v and "bg" in v for v in violations)


def test_missing_data_duration_is_reported() -> None:
    html = _template(
        background='<div id="bg" class="clip layer-background" data-layer="background" data-start="0" style="z-index: 0;"></div>',
        character='<div id="vic" class="clip layer-character" data-layer="character" data-start="0" data-duration="4.2" style="z-index: 10;"></div>',
    )
    violations = validate_template(html)
    assert any("data-duration" in v and "bg" in v for v in violations)


@pytest.mark.parametrize("duration", ["0", "-1", "abc", ""])
def test_invalid_data_duration_is_reported(duration: str) -> None:
    html = _template(
        background=f'<div id="bg" class="clip layer-background" data-layer="background" data-start="0" data-duration="{duration}" style="z-index: 0;"></div>',
        character='<div id="vic" class="clip layer-character" data-layer="character" data-start="0" data-duration="4.2" style="z-index: 10;"></div>',
    )
    violations = validate_template(html)
    assert any("data-duration" in v and "bg" in v for v in violations)


def test_non_numeric_data_start_is_reported() -> None:
    html = _template(
        background='<div id="bg" class="clip layer-background" data-layer="background" data-start="soon" data-duration="4.2" style="z-index: 0;"></div>',
        character='<div id="vic" class="clip layer-character" data-layer="character" data-start="0" data-duration="4.2" style="z-index: 10;"></div>',
    )
    violations = validate_template(html)
    assert any("data-start" in v and "bg" in v for v in violations)


# --------------------------------------------------------------------------
# Optional capability: variables
# --------------------------------------------------------------------------


def test_malformed_composition_variables_is_reported() -> None:
    html = _template(html_attrs=""" data-composition-variables='{"id":"ink"}'""")
    violations = validate_template(html)
    assert any("data-composition-variables" in v for v in violations)


def test_malformed_variable_values_is_reported() -> None:
    html = _template(
        extra='<div id="sub" data-composition-src="./sub.html" data-variable-values="[1,2,3]"></div>',
    )
    violations = validate_template(html)
    assert any("data-variable-values" in v for v in violations)


def test_invalid_json_composition_variables_is_reported() -> None:
    html = _template(html_attrs=""" data-composition-variables="{not json" """)
    violations = validate_template(html)
    assert any("data-composition-variables" in v for v in violations)


def test_valid_variables_are_accepted() -> None:
    html = _template(
        html_attrs=(
            """ data-composition-variables='[{"id":"ink","type":"color","label":"Ink","default":"#0b0b0d"}]'"""
        ),
        extra='<div id="sub" data-composition-src="./sub.html" data-variable-values=\'{"ink":"#101010"}\'></div>',
    )
    assert validate_template(html) == []


def test_composition_variables_items_must_be_objects() -> None:
    html = _template(html_attrs=""" data-composition-variables='["ink"]'""")
    violations = validate_template(html)
    assert any("data-composition-variables" in v for v in violations)


def test_composition_variables_entry_without_id_is_reported() -> None:
    html = _template(
        html_attrs=""" data-composition-variables='[{"type":"color"}]'""",
    )
    violations = validate_template(html)
    assert any("data-composition-variables" in v for v in violations)


# --------------------------------------------------------------------------
# Optional capability: audio
# --------------------------------------------------------------------------


def test_non_numeric_volume_is_reported() -> None:
    html = _template(
        extra='<audio id="vo" class="clip" data-start="0" data-duration="4.2" data-volume="loud" style="z-index: 30;"></audio>',
    )
    violations = validate_template(html)
    assert any("data-volume" in v for v in violations)


# --------------------------------------------------------------------------
# Error clarity
# --------------------------------------------------------------------------


def test_assert_valid_template_lists_every_violation() -> None:
    html = _template(
        composition_id=None,
        background=None,
        character=None,
    )
    with pytest.raises(TemplateContractError) as excinfo:
        assert_valid_template(html)
    error = excinfo.value
    assert len(error.violations) >= 3
    assert "data-composition-id" in str(error)
    assert "background" in str(error)
    assert "character" in str(error)
    # Every violation is echoed in the message body.
    for violation in error.violations:
        assert violation in str(error)


def test_template_contract_error_carries_violations() -> None:
    error = TemplateContractError("boom", ["a", "b"])
    assert error.violations == ["a", "b"]
    assert isinstance(error, ValueError)


def test_template_contract_error_without_violations() -> None:
    error = TemplateContractError("boom")
    assert error.violations == []


def test_violation_messages_name_the_offending_element() -> None:
    html = _template(
        character='<div id="ghost" class="clip layer-character" data-layer="character" data-start="0" data-duration="0" style="z-index: 10;"></div>',
    )
    violations = validate_template(html)
    assert violations
    assert all("ghost" in v for v in violations)


def test_violation_messages_state_the_fix() -> None:
    violations = validate_template(_template(composition_id=None))
    assert any("add" in v.lower() or "set" in v.lower() for v in violations)


# --------------------------------------------------------------------------
# extract_layers
# --------------------------------------------------------------------------


def test_extract_layers_returns_expected_fields() -> None:
    html = _template(
        extra='<div id="fx" class="clip layer-fx" data-layer="fx" data-start="0" data-duration="4.2" data-track-index="2" style="z-index: 20;"></div>',
    )
    layers = extract_layers(html)
    assert [layer["name"] for layer in layers] == ["bg", "vic", "fx"]

    bg, vic, fx = layers
    assert bg["layer"] == "background"
    assert bg["start"] == 0.0
    assert bg["duration"] == 4.2
    assert bg["z_index"] == 0
    assert bg["has_clip_class"] is True
    assert bg["track_index"] == "0"

    assert vic["layer"] == "character"
    assert vic["z_index"] == 10
    assert vic["track_index"] is None
    assert vic["has_clip_class"] is True

    assert fx["layer"] == "fx"
    assert fx["z_index"] == 20
    assert fx["track_index"] == "2"


def test_extract_layers_on_empty_document() -> None:
    assert extract_layers("") == []


def test_extract_layers_ignores_untimed_elements() -> None:
    html = _template(extra='<div id="static" class="not-a-clip"></div>')
    assert [layer["name"] for layer in extract_layers(html)] == ["bg", "vic"]


def test_extract_layers_reports_missing_z_index_as_none() -> None:
    html = _template(
        background='<div id="bg" class="clip layer-background" data-layer="background" data-start="0" data-duration="4.2"></div>',
    )
    layers = {layer["name"]: layer for layer in extract_layers(html)}
    assert layers["bg"]["z_index"] is None


# --------------------------------------------------------------------------
# CSS resolution
# --------------------------------------------------------------------------


def test_z_index_from_id_selector() -> None:
    html = _template(
        background='<div id="bg" class="clip layer-background" data-layer="background" data-start="0" data-duration="4.2"></div>',
        character='<div id="vic" class="clip layer-character" data-layer="character" data-start="0" data-duration="4.2"></div>',
        style="#bg { z-index: 0; }\n#vic { z-index: 10; }",
    )
    assert validate_template(html) == []


def test_z_index_from_attribute_selector() -> None:
    html = _template(
        background='<div id="bg" class="clip layer-background" data-layer="background" data-start="0" data-duration="4.2"></div>',
        character='<div id="vic" class="clip layer-character" data-layer="character" data-start="0" data-duration="4.2"></div>',
        style='[data-layer="background"] { z-index: 0; }\n[data-layer="character"] { z-index: 10; }',
    )
    assert validate_template(html) == []


def test_z_index_from_comma_separated_selector() -> None:
    html = _template(
        background='<div id="bg" class="clip layer-background" data-layer="background" data-start="0" data-duration="4.2"></div>',
        character='<div id="vic" class="clip layer-character" data-layer="character" data-start="0" data-duration="4.2"></div>',
        style=".layer-background, .layer-character { z-index: 5; }",
    )
    assert validate_template(html) == []


def test_z_index_inside_media_query_is_resolved() -> None:
    html = _template(
        background='<div id="bg" class="clip layer-background" data-layer="background" data-start="0" data-duration="4.2"></div>',
        character='<div id="vic" class="clip layer-character" data-layer="character" data-start="0" data-duration="4.2"></div>',
        style="@media screen { .layer-background { z-index: 0; } .layer-character { z-index: 10; } }",
    )
    assert validate_template(html) == []


def test_inline_style_beats_stylesheet_rule() -> None:
    html = _template(
        background='<div id="bg" class="clip layer-background" data-layer="background" data-start="0" data-duration="4.2" style="z-index: 3;"></div>',
        character='<div id="vic" class="clip layer-character" data-layer="character" data-start="0" data-duration="4.2" style="z-index: 10;"></div>',
        style=".layer-background { z-index: 99; }",
    )
    layers = {layer["name"]: layer for layer in extract_layers(html)}
    assert layers["bg"]["z_index"] == 3


def test_unsupported_selector_is_ignored_without_breaking_validation() -> None:
    html = _template(
        background='<div id="bg" class="clip layer-background" data-layer="background" data-start="0" data-duration="4.2" style="z-index: 0;"></div>',
        character='<div id="vic" class="clip layer-character" data-layer="character" data-start="0" data-duration="4.2" style="z-index: 10;"></div>',
        style=".layer-background > .child { z-index: 5; }\n:root { --x: 1; }",
    )
    assert validate_template(html) == []


def test_multiple_style_blocks_are_combined() -> None:
    html = _template(
        background='<div id="bg" class="clip layer-background" data-layer="background" data-start="0" data-duration="4.2"></div>',
        character='<div id="vic" class="clip layer-character" data-layer="character" data-start="0" data-duration="4.2"></div>',
    ).replace(
        "</style>\n</head>",
        "</style>\n<style>.layer-background { z-index: 0; }</style>\n<style>.layer-character { z-index: 10; }</style>\n</head>",
    )
    assert validate_template(html) == []


def test_non_numeric_z_index_in_stylesheet_is_reported() -> None:
    html = _template(
        background='<div id="bg" class="clip layer-background" data-layer="background" data-start="0" data-duration="4.2"></div>',
        character='<div id="vic" class="clip layer-character" data-layer="character" data-start="0" data-duration="4.2" style="z-index: 10;"></div>',
        style=".layer-background { z-index: auto; }",
    )
    violations = validate_template(html)
    assert any("z-index" in v and "bg" in v for v in violations)


def test_layer_without_data_start_but_with_duration_is_reported() -> None:
    html = _template(
        background='<div id="bg" class="clip layer-background" data-layer="background" data-duration="4.2" style="z-index: 0;"></div>',
        character='<div id="vic" class="clip layer-character" data-layer="character" data-start="0" data-duration="4.2" style="z-index: 10;"></div>',
    )
    violations = validate_template(html)
    assert any("data-start" in v and "bg" in v for v in violations)


def test_empty_data_start_is_reported() -> None:
    html = _template(
        background='<div id="bg" class="clip layer-background" data-layer="background" data-start="" data-duration="4.2" style="z-index: 0;"></div>',
        character='<div id="vic" class="clip layer-character" data-layer="character" data-start="0" data-duration="4.2" style="z-index: 10;"></div>',
    )
    violations = validate_template(html)
    assert any("data-start" in v and "bg" in v for v in violations)


def test_non_numeric_media_start_is_reported() -> None:
    html = _template(
        extra='<audio id="vo" class="clip" data-start="0" data-duration="4.2" data-media-start="x" style="z-index: 30;"></audio>',
    )
    violations = validate_template(html)
    assert any("data-media-start" in v for v in violations)


def test_nested_composition_embed_is_not_a_layer() -> None:
    html = _template(
        extra='<div id="sub" data-composition-src="./sub.html" data-start="0" data-duration="4.2"></div>',
    )
    assert validate_template(html) == []
    assert "sub" not in {layer["name"] for layer in extract_layers(html)}


def test_html_root_may_carry_the_variable_declarations() -> None:
    html = _template(
        html_attrs=(
            """ data-composition-variables='[{"id":"title","type":"string","label":"Title","default":"Hi"}]'"""
        ),
    )
    assert validate_template(html) == []


def test_variable_declaration_without_type_is_reported() -> None:
    html = _template(html_attrs=""" data-composition-variables='[{"id":"title"}]'""")
    violations = validate_template(html)
    assert any("data-composition-variables" in v for v in violations)


def test_malformed_variable_values_json_is_reported() -> None:
    html = _template(
        extra='<div id="sub" data-composition-src="./sub.html" data-variable-values="{oops"></div>',
    )
    violations = validate_template(html)
    assert any("data-variable-values" in v for v in violations)


# --------------------------------------------------------------------------
# Shipped example template
# --------------------------------------------------------------------------


def test_shipped_example_template_is_valid() -> None:
    assert EXAMPLE_TEMPLATE.exists(), "templates/mode_b/example_template.html is missing"
    html = EXAMPLE_TEMPLATE.read_text(encoding="utf-8")
    assert validate_template(html) == []


def test_shipped_example_template_has_background_and_character() -> None:
    html = EXAMPLE_TEMPLATE.read_text(encoding="utf-8")
    layers = extract_layers(html)
    identities = {layer["layer"] for layer in layers}
    assert "background" in identities
    assert "character" in identities
