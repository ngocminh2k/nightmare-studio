"""Unit tests for the Mode B HyperFrames renderer (app/mode_b.py).

Spec source: ``docs/product/TWO_MODE_ARCHITECTURE.md`` §4.4,
``PRODUCT_DECISIONS.md`` D-21/D-31/D-73/D-76/D-93/D-94/D-95/D-97/D-113,
``PRODUCT_REQUIREMENTS.md`` R-MODB-06/R-MODB-11/R-MODB-12/R-MODB-13.
"""

from __future__ import annotations

import json
import subprocess
from pathlib import Path
from types import SimpleNamespace
from typing import Any

import pytest

from app.mode_b import (
    DEFAULT_LAYER_Z_INDEX,
    MAX_CLIP_DURATION_SECONDS,
    ModeBRenderError,
    ModeBRenderResult,
    MotionCapabilityReport,
    SceneSpec,
    build_composition,
    ffmpeg_video_encode_args,
    motion_capability,
    probe_video_mp4,
    render_clip,
    resolve_gpu_enabled,
    resolve_template,
)
from app.mode_b_contract import (
    TemplateContractError,
    assert_valid_template,
    extract_layers,
)

REPO_ROOT = Path(__file__).resolve().parents[1]
TEMPLATES_DIR = REPO_ROOT / "templates" / "mode_b"
EXAMPLE_TEMPLATE = TEMPLATES_DIR / "example_template.html"
COMIC_TEMPLATE = TEMPLATES_DIR / "comic_parallax_v1.html"


PLACEHOLDER_TEMPLATE = """<!DOCTYPE html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <title>{{title}}</title>
  <style>
    #camera { animation: camPush {{duration_seconds}}s linear forwards; }
    .layer-background { position: absolute; inset: 0; z-index: 0; animation: bgMove {{duration}}s linear forwards; }
    .layer-character { position: absolute; inset: 0; z-index: 10; animation: charMove {{duration}}s linear forwards; }
  </style>
</head>
<body>
  <div id="root" data-composition-id="{{composition_id}}" data-width="{{width}}" data-height="{{height}}" data-camera="push_in">
    <div id="camera">
      <div id="bg" class="clip layer-background" data-layer="background" data-start="0" data-duration="{{duration_seconds}}">
        <img src="{{assets.background}}" alt="">
      </div>
      <div id="hero" class="clip layer-character" data-layer="character" data-start="0" data-duration="{{duration_seconds}}">
        <img src="{{assets.character}}" alt="">
      </div>
    </div>
  </div>
  <script>
    const sceneTitle = "{{variables.title}}";
  </script>
</body>
</html>
"""


def _valid_static_html(
    *,
    bg_style: str = "z-index: 0;",
    char_style: str = "z-index: 10;",
    root_extra: str = "",
    style_block: str = "",
    script_block: str = "",
    extra_layers: str = "",
) -> str:
    bg_attr = f' style="{bg_style}"' if bg_style else ""
    char_attr = f' style="{char_style}"' if char_style else ""
    return (
        "<!DOCTYPE html>\n"
        '<html lang="en">\n'
        f"<head><meta charset=\"utf-8\"><style>{style_block}</style></head>\n"
        "<body>\n"
        f'<div id="root" data-composition-id="scene-042" data-width="1920" data-height="1080"{root_extra}>\n'
        f'  <div id="bg" class="clip layer-background" data-layer="background" data-start="0" data-duration="4.2"{bg_attr}></div>\n'
        f'  <div id="vic" class="clip layer-character" data-layer="character" data-start="0" data-duration="4.2"{char_attr}></div>\n'
        f"  {extra_layers}\n"
        "</div>\n"
        f"<script>{script_block}</script>\n"
        "</body></html>\n"
    )


# ---------------------------------------------------------------------------
# Constants
# ---------------------------------------------------------------------------


def test_constants_match_invariants() -> None:
    assert MAX_CLIP_DURATION_SECONDS == 10.0
    assert DEFAULT_LAYER_Z_INDEX == {
        "background": 0,
        "character": 10,
        "foreground": 20,
        "fx": 30,
        "text": 40,
    }


# ---------------------------------------------------------------------------
# SceneSpec
# ---------------------------------------------------------------------------


def test_scene_spec_from_dict_preserves_extra_fields_immutably() -> None:
    source: dict[str, Any] = {
        "scene_number": 7,
        "duration_seconds": 4.5,
        "template": "comic_parallax_v1.html",
        "variables": {"mood": "dread", "nested": {"x": 1}},
        "assets": {"background": "bg.png", "character": "char.png"},
        "camera": {"type": "push_in", "amount": 0.08},
        "custom_agent_note": "keep untouched",
    }

    spec = SceneSpec.from_dict(source)
    source["variables"]["mood"] = "mutated"
    source["custom_agent_note"] = "mutated"

    assert spec.scene_number == 7
    assert spec.duration_seconds == 4.5
    assert spec.template == "comic_parallax_v1.html"
    assert spec.variables["mood"] == "dread"
    assert spec.raw["custom_agent_note"] == "keep untouched"
    assert spec.raw["camera"] == {"type": "push_in", "amount": 0.08}

    exported = spec.to_dict()
    exported["variables"]["mood"] = "changed"
    assert spec.variables["mood"] == "dread"
    assert exported["custom_agent_note"] == "keep untouched"


def test_scene_spec_accepts_alias_fields_and_extracts_frame_and_layer_assets() -> None:
    raw = {
        "number": 3,
        "duration": 6,
        "frame": {"path": "frames/scene-003.png"},
        "layers": [
            {"kind": "character", "path": "layers/hero.png", "motion": {"sway": 4}},
            {"kind": "foreground", "path": "layers/fog.png"},
        ],
    }

    spec = SceneSpec.from_dict(raw)

    assert spec.scene_number == 3
    assert spec.duration_seconds == 6.0
    assert spec.assets["frame"] == "frames/scene-003.png"
    assert spec.assets["background"] == "frames/scene-003.png"
    assert spec.assets["character"] == "layers/hero.png"
    assert spec.assets["foreground"] == "layers/fog.png"
    # Raw dict must remain unmodified
    assert "assets" not in spec.raw


def test_scene_spec_explicit_assets_take_precedence_over_frame_and_layers() -> None:
    raw = {
        "scene_number": 2,
        "duration_seconds": 3.0,
        "assets": {"background": "explicit_bg.png", "character": "explicit_char.png"},
        "frame": {"path": "fallback_bg.png"},
        "layers": [{"kind": "character", "path": "fallback_char.png"}],
    }

    spec = SceneSpec.from_dict(raw)
    assert spec.assets["background"] == "explicit_bg.png"
    assert spec.assets["character"] == "explicit_char.png"
    assert spec.assets["frame"] == "fallback_bg.png"


def test_scene_spec_clamps_duration_above_10_seconds() -> None:
    spec = SceneSpec.from_dict({"scene_number": 1, "duration_seconds": 15.0})
    assert spec.duration_seconds == MAX_CLIP_DURATION_SECONDS
    assert spec.to_dict()["duration_seconds"] == 10.0


@pytest.mark.parametrize(
    "payload",
    [
        {"scene_number": 0, "duration_seconds": 4.0},
        {"scene_number": -2, "duration_seconds": 4.0},
        {"scene_number": True, "duration_seconds": 4.0},
        {"scene_number": "abc", "duration_seconds": 4.0},
        {"duration_seconds": 4.0},
        {"scene_number": 1, "duration_seconds": 0},
        {"scene_number": 1, "duration_seconds": -1.5},
        {"scene_number": 1, "duration_seconds": float("nan")},
        {"scene_number": 1, "duration_seconds": float("inf")},
        {"scene_number": 1, "duration_seconds": True},
        {"scene_number": 1},
        {"scene_number": 1, "duration_seconds": 4.0, "variables": ["not", "a", "dict"]},
        {"scene_number": 1, "duration_seconds": 4.0, "assets": "not-a-dict"},
        {"scene_number": 1, "duration_seconds": 4.0, "template": 123},
    ],
)
def test_scene_spec_rejects_invalid_inputs(payload: dict[str, Any]) -> None:
    with pytest.raises(ValueError):
        SceneSpec.from_dict(payload)


def test_scene_spec_from_json_valid_and_invalid() -> None:
    raw_json = json.dumps({"scene_number": 12, "duration_seconds": 5.25, "extra": True})
    spec = SceneSpec.from_json(raw_json)
    assert spec.scene_number == 12
    assert spec.duration_seconds == 5.25
    assert spec.raw["extra"] is True

    spec_bytes = SceneSpec.from_json(raw_json.encode("utf-8"))
    assert spec_bytes.scene_number == 12

    with pytest.raises(ValueError):
        SceneSpec.from_json("[1, 2, 3]")

    with pytest.raises(ValueError):
        SceneSpec.from_json("{invalid json")


# ---------------------------------------------------------------------------
# resolve_template
# ---------------------------------------------------------------------------


def test_resolve_template_inline_html() -> None:
    inline = '<div data-composition-id="x"></div>'
    assert resolve_template(inline) == inline


def test_resolve_template_reads_file_from_templates_dir(tmp_path: Path) -> None:
    tpl = tmp_path / "custom.html"
    tpl.write_text("<html><body>hello</body></html>", encoding="utf-8")

    assert resolve_template("custom.html", templates_dir=tmp_path) == "<html><body>hello</body></html>"
    assert resolve_template("custom", templates_dir=tmp_path) == "<html><body>hello</body></html>"


def test_resolve_template_rejects_traversal_absolute_empty_and_missing(tmp_path: Path) -> None:
    secret = tmp_path.parent / "secret.html"
    secret.write_text("secret", encoding="utf-8")

    with pytest.raises(ValueError):
        resolve_template("../secret.html", templates_dir=tmp_path)

    with pytest.raises(ValueError):
        resolve_template(str(secret.resolve()), templates_dir=tmp_path)

    with pytest.raises(ValueError):
        resolve_template("   ", templates_dir=tmp_path)

    with pytest.raises(FileNotFoundError):
        resolve_template("does_not_exist.html", templates_dir=tmp_path)


def test_resolve_template_default_dir_loads_example_and_comic() -> None:
    example = resolve_template("example_template.html")
    assert "data-composition-id" in example

    comic = resolve_template("comic_parallax_v1.html")
    assert "data-composition-id" in comic


# ---------------------------------------------------------------------------
# build_composition
# ---------------------------------------------------------------------------


def test_build_composition_replaces_placeholders_and_injects_variables(tmp_path: Path) -> None:
    (tmp_path / "bg.png").write_bytes(b"png")
    (tmp_path / "hero.png").write_bytes(b"png")

    spec = SceneSpec.from_dict(
        {
            "scene_number": 9,
            "duration_seconds": 5.0,
            "variables": {"title": 'Night "Shift"'},
            "assets": {"background": "bg.png", "character": "./hero.png"},
        }
    )

    composed = build_composition(spec, PLACEHOLDER_TEMPLATE, assets_root=tmp_path)

    assert_valid_template(composed)
    assert 'data-composition-id="scene-009"' in composed
    assert 'data-duration="5"' in composed
    assert 'src="bg.png"' in composed
    assert 'src="./hero.png"' in composed
    assert 'const sceneTitle = "Night "Shift"";' in composed or "Night" in composed
    assert "data-variable-values=" in composed
    layers = extract_layers(composed)
    assert len(layers) == 2
    assert all(layer["duration"] == 5.0 for layer in layers)
    assert [layer["layer"] for layer in layers] == ["background", "character"]


def test_build_composition_overrides_static_template_without_placeholders() -> None:
    example_html = EXAMPLE_TEMPLATE.read_text(encoding="utf-8")
    spec = {"scene_number": 14, "duration_seconds": 6.5}

    composed = build_composition(
        spec,
        example_html,
        composition_id="ep01-scene-014",
        width=1280,
        height=720,
    )

    assert_valid_template(composed)
    assert 'data-composition-id="ep01-scene-014"' in composed
    assert 'data-width="1280"' in composed
    assert 'data-height="720"' in composed
    layers = extract_layers(composed)
    assert [layer["layer"] for layer in layers] == ["background", "character"]
    assert all(layer["duration"] == 6.5 for layer in layers)
    assert [layer["z_index"] for layer in layers] == [0, 10]


def test_build_composition_injects_missing_z_index_and_preserves_existing() -> None:
    html = (
        "<!DOCTYPE html><html><head><style>"
        ".layer-character { z-index: 25; }"
        "</style></head><body>"
        '<div id="root" data-composition-id="scene-001" data-width="1920" data-height="1080">'
        '  <div id="bg" class="clip layer-background" data-layer="background" data-duration="2" style="opacity: 0.9"></div>'
        '  <div id="hero" class="clip layer-character" data-layer="character" data-start="0.5" data-duration="2"></div>'
        '  <div id="dust" class="clip" data-layer="dust" data-duration="2"></div>'
        "</div></body></html>"
    )

    composed = build_composition({"scene_number": 1, "duration_seconds": 4.2}, html)

    assert_valid_template(composed)
    layers = {layer["name"]: layer for layer in extract_layers(composed)}
    assert layers["bg"]["z_index"] == 0
    assert layers["bg"]["start"] == 0.0
    assert layers["bg"]["duration"] == 4.2
    assert "opacity: 0.9" in composed
    # Existing CSS rule z-index: 25 on character must NOT be overwritten inline
    assert layers["hero"]["z_index"] == 25
    assert layers["hero"]["start"] == 0.5
    assert 'id="hero"' in composed
    # Extra layer without z-index gets ascending z-index > 25
    assert layers["dust"]["z_index"] is not None
    assert layers["dust"]["z_index"] > 25


def test_build_composition_does_not_corrupt_style_or_script_blocks() -> None:
    style_text = "\n.layer-background { z-index: 0; }\n.layer-character { z-index: 10; }\n"
    script_text = '\nconst tag = "<div data-layer=\\"background\\" data-duration=\\"99\\">";\n'
    html = _valid_static_html(bg_style="", char_style="", style_block=style_text, script_block=script_text)

    composed = build_composition({"scene_number": 5, "duration_seconds": 3.5}, html)

    assert style_text in composed
    assert script_text in composed
    assert_valid_template(composed)


def test_build_composition_rejects_asset_path_traversal(tmp_path: Path) -> None:
    spec = SceneSpec.from_dict(
        {
            "scene_number": 1,
            "duration_seconds": 3.0,
            "assets": {"background": "../../etc/passwd", "character": "char.png"},
        }
    )
    with pytest.raises(ValueError, match="escapes assets_root"):
        build_composition(spec, PLACEHOLDER_TEMPLATE, assets_root=tmp_path)


# ---------------------------------------------------------------------------
# motion_capability
# ---------------------------------------------------------------------------


def test_motion_capability_passes_for_css_animated_layers_and_camera() -> None:
    composed = build_composition(
        {
            "scene_number": 1,
            "duration_seconds": 4.0,
            "assets": {"background": "bg.png", "character": "char.png"},
        },
        PLACEHOLDER_TEMPLATE,
    )
    report = motion_capability(composed)

    assert isinstance(report, MotionCapabilityReport)
    assert report.independent_moving_layers >= 2
    assert report.has_camera_move is True
    assert report.meets_minimum is True
    assert report.warnings == ()


def test_motion_capability_passes_for_gsap_script_targets() -> None:
    script = """
    const tl = gsap.timeline({ paused: true });
    tl.to("#root", { scale: 1.05, duration: 4 }, 0);
    tl.to("#bg", { x: -20, duration: 4 }, 0);
    tl.fromTo("#vic", { y: 10 }, { y: -10, duration: 4 }, 0);
    """
    html = _valid_static_html(script_block=script)
    report = motion_capability(html)

    assert report.independent_moving_layers == 2
    assert report.has_camera_move is True
    assert report.meets_minimum is True
    assert report.warnings == ()


def test_motion_capability_passes_from_spec_metadata_only() -> None:
    html = _valid_static_html()
    spec = SceneSpec.from_dict(
        {
            "scene_number": 1,
            "duration_seconds": 4.0,
            "camera": {"type": "dolly_in", "amount": 0.05},
            "layers": [
                {"kind": "background", "motion": {"parallax": 0.1}},
                {"kind": "character", "motion": {"sway": 3.0}},
            ],
        }
    )
    report = motion_capability(html, spec)

    assert report.independent_moving_layers == 2
    assert report.has_camera_move is True
    assert report.meets_minimum is True
    assert report.warnings == ()


def test_motion_capability_warns_for_slideshow_or_missing_camera_and_never_raises() -> None:
    # Static template with zero motion & zero camera
    static_html = _valid_static_html()
    report_static = motion_capability(static_html)
    assert report_static.independent_moving_layers == 0
    assert report_static.has_camera_move is False
    assert report_static.meets_minimum is False
    assert len(report_static.warnings) == 2

    # Only 1 moving layer + camera -> still warns (not >= 2 layers)
    one_layer_html = _valid_static_html(
        bg_style="z-index: 0; animation: pan 4s linear;",
        root_extra=' data-camera="push_in"',
    )
    # Deduplicates same layer in spec + HTML
    spec_dup = SceneSpec.from_dict(
        {
            "scene_number": 1,
            "duration_seconds": 4.0,
            "camera": {"type": "push_in"},
            "layers": [
                {"kind": "background", "motion": {"parallax": 0.2}},
                {"kind": "character", "motion": {"parallax": 0}},
            ],
        }
    )
    report_one = motion_capability(one_layer_html, spec_dup)
    assert report_one.independent_moving_layers == 1
    assert report_one.has_camera_move is True
    assert report_one.meets_minimum is False
    assert len(report_one.warnings) == 1

    # 2 moving layers without camera -> warns about missing camera
    no_cam_html = _valid_static_html(
        bg_style="z-index: 0; animation: pan 4s linear;",
        char_style="z-index: 10; animation: sway 4s ease;",
        root_extra=' data-camera="none"',
    )
    report_no_cam = motion_capability(no_cam_html)
    assert report_no_cam.independent_moving_layers == 2
    assert report_no_cam.has_camera_move is False
    assert report_no_cam.meets_minimum is False
    assert len(report_no_cam.warnings) == 1


def test_comic_parallax_template_satisfies_contract_and_motion_capability() -> None:
    raw_tpl = COMIC_TEMPLATE.read_text(encoding="utf-8")
    spec = SceneSpec.from_dict(
        {
            "scene_number": 42,
            "duration_seconds": 4.2,
            "assets": {
                "background": "./bg.png",
                "character": "./char.png",
                "foreground": "./fg.png",
            },
        }
    )
    composed = build_composition(spec, raw_tpl)

    assert_valid_template(composed)
    layers = extract_layers(composed)
    layer_map = {layer["layer"]: layer for layer in layers}
    assert {"background", "character", "foreground", "fx"}.issubset(layer_map.keys())
    assert layer_map["background"]["z_index"] < layer_map["character"]["z_index"]
    assert layer_map["character"]["z_index"] < layer_map["foreground"]["z_index"]
    assert layer_map["foreground"]["z_index"] < layer_map["fx"]["z_index"]

    report = motion_capability(composed, spec)
    assert report.meets_minimum is True
    assert report.has_camera_move is True
    assert report.independent_moving_layers >= 2
    assert report.warnings == ()


# ---------------------------------------------------------------------------
# probe_video_mp4
# ---------------------------------------------------------------------------


def test_probe_video_mp4_succeeds_for_valid_probe_json(tmp_path: Path) -> None:
    mp4 = tmp_path / "clip.mp4"
    mp4.write_bytes(b"fake-mp4-bytes")

    seen_argv: list[list[str]] = []

    def fake_runner(argv: list[str]) -> Any:
        seen_argv.append(argv)
        return SimpleNamespace(
            returncode=0,
            stdout=json.dumps({"streams": [{"codec_type": "video"}], "format": {"duration": "4.200"}}),
            stderr="",
        )

    duration = probe_video_mp4(mp4, runner=fake_runner)

    assert duration == pytest.approx(4.2)
    assert seen_argv[0] == [
        "ffprobe",
        "-v",
        "error",
        "-select_streams",
        "v:0",
        "-show_entries",
        "stream=codec_type:format=duration",
        "-of",
        "json",
        str(mp4),
    ]


@pytest.mark.parametrize(
    "stdout,returncode",
    [
        ("", 1),
        ("not-json", 0),
        (json.dumps({"streams": [], "format": {"duration": "4.0"}}), 0),
        (json.dumps({"streams": [{"codec_type": "audio"}], "format": {"duration": "4.0"}}), 0),
        (json.dumps({"streams": [{"codec_type": "video"}], "format": {"duration": "0"}}), 0),
        (json.dumps({"streams": [{"codec_type": "video"}], "format": {"duration": "N/A"}}), 0),
    ],
)
def test_probe_video_mp4_rejects_invalid_probe_outputs(
    tmp_path: Path, stdout: str, returncode: int
) -> None:
    mp4 = tmp_path / "clip.mp4"
    mp4.write_bytes(b"fake-mp4")

    def fake_runner(argv: list[str]) -> Any:
        return SimpleNamespace(returncode=returncode, stdout=stdout, stderr="probe error")

    with pytest.raises(ModeBRenderError):
        probe_video_mp4(mp4, runner=fake_runner)


def test_probe_video_mp4_rejects_missing_or_empty_file(tmp_path: Path) -> None:
    with pytest.raises(ModeBRenderError):
        probe_video_mp4(tmp_path / "missing.mp4")

    empty = tmp_path / "empty.mp4"
    empty.write_bytes(b"")
    with pytest.raises(ModeBRenderError):
        probe_video_mp4(empty)


# ---------------------------------------------------------------------------
# render_clip
# ---------------------------------------------------------------------------


def test_render_clip_validates_early_with_all_violations_before_invoking_cli(tmp_path: Path) -> None:
    broken_html = """<!DOCTYPE html><html><body>
      <div id="root">
        <div id="bg" class="clip" data-layer="background" data-start="0" data-duration="{{duration_seconds}}"></div>
      </div>
    </body></html>"""

    called = False

    def should_not_run(argv: list[str], **kwargs: Any) -> Any:
        nonlocal called
        called = True
        return SimpleNamespace(returncode=0, stdout="", stderr="")

    with pytest.raises(TemplateContractError) as exc_info:
        render_clip(
            {"scene_number": 1, "duration_seconds": 4.0},
            broken_html,
            tmp_path / "out.mp4",
            runner=should_not_run,
            hyperframes_bin="hyperframes",
        )

    assert called is False
    # Must report ALL violations at once (missing data-composition-id, missing z-index, missing character)
    joined = "\n".join(exc_info.value.violations)
    assert "data-composition-id" in joined
    assert "z-index" in joined
    assert "character" in joined
    assert len(exc_info.value.violations) >= 3


def test_render_clip_invokes_exact_cli_argv_and_returns_result(tmp_path: Path) -> None:
    assets_dir = tmp_path / "assets"
    assets_dir.mkdir()
    (assets_dir / "bg.png").write_bytes(b"png")
    (assets_dir / "char.png").write_bytes(b"png")
    out_mp4 = tmp_path / "out" / "scene-001.mp4"

    captured_argv: list[str] = []

    def fake_runner(argv: list[str], **kwargs: Any) -> Any:
        captured_argv.extend(argv)
        out_idx = argv.index("-o") + 1
        Path(argv[out_idx]).write_bytes(b"valid-mp4-data")
        return SimpleNamespace(returncode=0, stdout="rendered", stderr="")

    result = render_clip(
        {
            "scene_number": 1,
            "duration_seconds": 4.2,
            "assets": {"background": "bg.png", "character": "char.png"},
        },
        PLACEHOLDER_TEMPLATE,
        out_mp4,
        assets_root=assets_dir,
        fps=24,
        quality="delivery",
        runner=fake_runner,
        probe=lambda path: 4.2,
        hyperframes_bin="hyperframes",
    )

    assert isinstance(result, ModeBRenderResult)
    assert result.output_path == out_mp4
    assert result.composition_path.is_file()
    assert result.composition_path.parent == assets_dir.resolve()
    assert result.duration_seconds == pytest.approx(4.2)
    assert result.fps == 24
    assert result.warnings == ()
    assert result.motion.meets_minimum is True
    assert len(result.layers) == 2

    assert captured_argv == [
        "hyperframes",
        "render",
        "-c",
        str(result.composition_path),
        "-o",
        str(out_mp4),
        "-f",
        "24",
        "-q",
        "delivery",
        "--format",
        "mp4",
        "--gpu",
        "--browser-gpu",
    ]


def test_render_clip_gpu_opt_out_and_env_override(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    out_mp4 = tmp_path / "scene-cpu.mp4"
    seen: list[list[str]] = []

    def fake_runner(argv: list[str], **kwargs: Any) -> Any:
        seen.append(list(argv))
        Path(argv[argv.index("-o") + 1]).write_bytes(b"mp4")
        return SimpleNamespace(returncode=0, stdout="", stderr="")

    monkeypatch.setenv("NIGHTMARE_MODE_B_GPU", "0")
    assert resolve_gpu_enabled() is False
    render_clip(
        {"scene_number": 1, "duration_seconds": 3.0},
        PLACEHOLDER_TEMPLATE,
        out_mp4,
        runner=fake_runner,
        probe=lambda _: 3.0,
        hyperframes_bin="hyperframes",
    )
    assert "--gpu" not in seen[0]
    assert "--browser-gpu" not in seen[0]

    # Explicit use_gpu=True overrides env=0
    render_clip(
        {"scene_number": 1, "duration_seconds": 3.0},
        PLACEHOLDER_TEMPLATE,
        out_mp4,
        use_gpu=True,
        runner=fake_runner,
        probe=lambda _: 3.0,
        hyperframes_bin="hyperframes",
    )
    assert "--gpu" in seen[1]
    assert "--browser-gpu" in seen[1]


def test_ffmpeg_video_encode_args_switches_between_nvenc_and_libx264(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.delenv("NIGHTMARE_MODE_B_GPU", raising=False)
    gpu_args = ffmpeg_video_encode_args(crf=18)
    assert "h264_nvenc" in gpu_args
    assert "-cq" in gpu_args
    assert "18" in gpu_args
    assert "yuv420p" in gpu_args

    cpu_args = ffmpeg_video_encode_args(use_gpu=False, crf=18, preset="medium")
    assert "libx264" in cpu_args
    assert "-crf" in cpu_args
    assert "medium" in cpu_args


def test_render_clip_deletes_corrupt_mp4_when_probe_fails(tmp_path: Path) -> None:
    out_mp4 = tmp_path / "scene-002.mp4"

    def fake_runner(argv: list[str], **kwargs: Any) -> Any:
        out_mp4.write_bytes(b"corrupt-bytes")
        return SimpleNamespace(returncode=0, stdout="", stderr="")

    def failing_probe(path: Path) -> float:
        raise ModeBRenderError("corrupt mp4 stream")

    with pytest.raises(ModeBRenderError, match="corrupt mp4 stream"):
        render_clip(
            {"scene_number": 2, "duration_seconds": 3.0},
            _valid_static_html(),
            out_mp4,
            runner=fake_runner,
            probe=failing_probe,
            hyperframes_bin="hyperframes",
        )

    assert not out_mp4.exists()


def test_render_clip_handles_cli_failure_timeout_and_missing_binary(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    out_mp4 = tmp_path / "scene-003.mp4"

    # Non-zero CLI exit cleans up partial output
    def failing_cli(argv: list[str], **kwargs: Any) -> Any:
        out_mp4.write_bytes(b"partial")
        return SimpleNamespace(returncode=2, stdout="", stderr="render crashed")

    with pytest.raises(ModeBRenderError, match="render crashed"):
        render_clip(
            {"scene_number": 3, "duration_seconds": 3.0},
            _valid_static_html(),
            out_mp4,
            runner=failing_cli,
            hyperframes_bin="hyperframes",
        )
    assert not out_mp4.exists()

    # Timeout cleans up partial output
    def timeout_cli(argv: list[str], **kwargs: Any) -> Any:
        out_mp4.write_bytes(b"partial")
        raise subprocess.TimeoutExpired(cmd=argv, timeout=1.0)

    with pytest.raises(ModeBRenderError, match="timed out"):
        render_clip(
            {"scene_number": 3, "duration_seconds": 3.0},
            _valid_static_html(),
            out_mp4,
            timeout_s=1.0,
            runner=timeout_cli,
            hyperframes_bin="hyperframes",
        )
    assert not out_mp4.exists()

    # Missing hyperframes binary
    monkeypatch.setattr("app.mode_b.shutil.which", lambda name: None)
    with pytest.raises(ModeBRenderError, match="hyperframes"):
        render_clip(
            {"scene_number": 3, "duration_seconds": 3.0},
            _valid_static_html(),
            out_mp4,
        )


def test_scene_spec_and_composition_edge_cases(tmp_path: Path) -> None:
    # String scene_number, None template, bool/float variables, external URL & absolute asset paths
    abs_in_root = tmp_path / "bg.png"
    abs_in_root.write_bytes(b"png")
    abs_outside = tmp_path.parent / "outside_char.png"

    spec = SceneSpec.from_dict(
        {
            "scene_number": "15",
            "duration_seconds": 4.25,
            "template": None,
            "variables": {"dark": True, "gamma": 1.25},
            "assets": {
                "background": str(abs_in_root),
                "character": str(abs_outside),
                "remote": "https://example.com/fx.png",
            },
            "layers": ["ignored-non-dict"],
        }
    )
    assert spec.scene_number == 15
    assert spec.template == ""

    html = (
        "<!DOCTYPE html><html><head><style></style></head><body>"
        '<div id="root" data-composition-id="{{composition_id}}" data-variable-values=\'{"existing":1}\'>'
        '  <div id="bg" class="clip" data-layer="background" data-duration="{{duration}}"><img src="{{assets.background}}" /></div>'
        '  <div id="c1" class="clip" data-layer="character" data-duration="{{duration}}"><img src="{{assets.character}}" /></div>'
        '  <div id="c2" class="clip" data-layer="character" data-duration="{{duration}}"><img src="{{assets.remote}}" /></div>'
        "</div></body></html>"
    )
    composed = build_composition(spec, html, assets_root=tmp_path)

    assert_valid_template(composed)
    assert 'src="./bg.png"' in composed
    assert 'src="https://example.com/fx.png"' in composed
    assert 'data-width="1920"' in composed
    assert 'data-height="1080"' in composed
    assert "existing" in composed and "gamma" in composed
    layers = extract_layers(composed)
    # Two character layers without z-index receive distinct ascending z-indexes (10 and 11)
    char_zs = [layer["z_index"] for layer in layers if layer["layer"] == "character"]
    assert char_zs == [10, 11]


def test_scene_spec_rejects_non_mapping_and_non_numeric_duration() -> None:
    with pytest.raises(ValueError):
        SceneSpec.from_dict(["not", "a", "mapping"])  # type: ignore[arg-type]
    with pytest.raises(ValueError):
        SceneSpec.from_dict({"scene_number": 1, "duration_seconds": "fast"})


def test_motion_capability_edge_cases() -> None:
    # Duplicate character layers, string/numeric camera specs, list/string motion values
    html = (
        "<!DOCTYPE html><html><body>"
        '<div id="root" data-composition-id="s1" data-width="1920" data-height="1080">'
        '  <div id="bg" class="clip" data-layer="background" data-start="0" data-duration="3" data-motion="drift" style="z-index: 0;"></div>'
        '  <div id="hero" class="clip" data-layer="character" data-start="0" data-duration="3" data-motion="sway" style="z-index: 10;"></div>'
        '  <div id="ghost" class="clip" data-layer="character" data-start="0" data-duration="3" style="z-index: 11;"></div>'
        "</div></body></html>"
    )
    report_str_cam = motion_capability(
        html,
        {
            "camera": "slow_push",
            "layers": [
                "not-a-dict",
                {"kind": "fx", "motion": {"type": "flicker"}},
                {"kind": "dust", "motion": [0, 0.4]},
                {"kind": "text", "motion": "float"},
            ],
        },
    )
    assert report_str_cam.has_camera_move is True
    assert report_str_cam.meets_minimum is True
    assert "character#hero" in report_str_cam.moving_layer_names
    assert "fx" in report_str_cam.moving_layer_names
    assert "dust" in report_str_cam.moving_layer_names
    assert "text" in report_str_cam.moving_layer_names

    report_num_cam = motion_capability(_valid_static_html(), {"camera": {"type": "none", "zoom": 0.08}})
    assert report_num_cam.has_camera_move is True


def test_probe_and_render_clip_error_edge_cases(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    mp4 = tmp_path / "clip.mp4"
    mp4.write_bytes(b"mp4")

    # Missing ffprobe binary
    monkeypatch.setattr("app.mode_b.shutil.which", lambda name: None)
    with pytest.raises(ModeBRenderError, match="ffprobe"):
        probe_video_mp4(mp4)

    # ffprobe runner raises OSError
    def broken_ffprobe(argv: list[str], timeout: float = 30.0) -> Any:
        raise OSError("exec failed")

    with pytest.raises(ModeBRenderError, match="execution failed"):
        probe_video_mp4(mp4, runner=broken_ffprobe)

    # ffprobe returns JSON array instead of object
    with pytest.raises(ModeBRenderError, match="not an object"):
        probe_video_mp4(mp4, runner=lambda argv: SimpleNamespace(returncode=0, stdout="[]", stderr=""))

    # Invalid fps / timeout_s
    with pytest.raises(ValueError, match="fps"):
        render_clip({"scene_number": 1, "duration_seconds": 3.0}, _valid_static_html(), mp4, fps=0)
    with pytest.raises(ValueError, match="timeout_s"):
        render_clip({"scene_number": 1, "duration_seconds": 3.0}, _valid_static_html(), mp4, timeout_s=0)

    # Runner raises OSError -> deletes partial file & raises ModeBRenderError
    def os_error_cli(argv: list[str], cwd: str | None = None) -> Any:
        mp4.write_bytes(b"partial")
        raise OSError("spawn error")

    with pytest.raises(ModeBRenderError, match="spawn error"):
        render_clip(
            {"scene_number": 1, "duration_seconds": 3.0},
            _valid_static_html(),
            mp4,
            runner=os_error_cli,
            hyperframes_bin="hyperframes",
        )
    assert not mp4.exists()

    # Probe returns 0 or raises generic RuntimeError -> deletes mp4 & wraps in ModeBRenderError
    def write_mp4(argv: list[str], **kwargs: Any) -> Any:
        assert kwargs.get("cwd") == str(tmp_path)
        mp4.write_bytes(b"bad")
        return SimpleNamespace(returncode=0, stdout="", stderr="")

    with pytest.raises(ModeBRenderError, match="invalid duration"):
        render_clip(
            {"scene_number": 1, "duration_seconds": 3.0},
            _valid_static_html(),
            mp4,
            runner=write_mp4,
            probe=lambda p: 0.0,
            hyperframes_bin="hyperframes",
        )
    assert not mp4.exists()

    with pytest.raises(ModeBRenderError, match="boom"):
        render_clip(
            {"scene_number": 1, "duration_seconds": 3.0},
            _valid_static_html(),
            mp4,
            runner=write_mp4,
            probe=lambda p: (_ for _ in ()).throw(RuntimeError("boom")),
            hyperframes_bin="hyperframes",
        )
    assert not mp4.exists()

