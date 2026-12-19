"""TDD tests for Dynamic Novel Action Template Synthesis (D-128)."""

from __future__ import annotations

from pathlib import Path

import pytest

from app.mcp_agent_tools import dispatch_agent_tool
from app.mode_b import (
    build_composition,
    build_dynamic_scene_spec,
    discover_action_templates,
    register_novel_action_template,
)
from app.mode_b_contract import TemplateContractError
from app.repository import StudioRepository

VALID_NOVEL_ACTION_HTML = """<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8" />
<style>
  * { margin: 0; padding: 0; box-sizing: border-box; }
  body { width: 1920px; height: 1080px; overflow: hidden; background: #000; }
  .layer { position: absolute; inset: 0; }
  .bg { z-index: 1; background: url('{{asset:background}}') center/cover no-repeat; }
  .hand { z-index: 5; background: url('{{asset:grabbing_hand}}') center/contain no-repeat;
          animation: lunging var(--dur) ease-out forwards; }
  @keyframes lunging {
    0% { transform: translateY(240px) rotate({{var:start_angle}}); }
    100% { transform: translateY(0px) rotate(0deg); }
  }
</style>
</head>
<body>
  <div id="scene" data-composition-id="novel-underbed-grab" data-width="1920" data-height="1080" data-duration="{{duration}}" style="--dur: {{duration}}s;">
    <div class="layer bg" data-layer="background" data-start="0" data-duration="{{duration}}" style="z-index: 1;"></div>
    <div class="layer hand" data-layer="character" data-start="0" data-duration="{{duration}}" style="z-index: 5;"></div>
  </div>
</body>
</html>
"""


def test_register_and_discover_novel_action_template_dynamically(tmp_path: Path) -> None:
    saved = register_novel_action_template(
        "underbed_ankle_grab",
        VALID_NOVEL_ACTION_HTML,
        templates_dir=tmp_path,
    )
    assert saved.name == "action_underbed_ankle_grab.html"
    assert saved.is_file()

    found = discover_action_templates(tmp_path)
    assert "action_underbed_ankle_grab.html" in found

    # Dynamic spec builder works with ZERO hardcoded if/else per template!
    spec = build_dynamic_scene_spec(
        {
            "scene_number": 7,
            "template": "action_underbed_ankle_grab.html",
            "assets": {"background": "bg_bedroom.png", "grabbing_hand": "hand_claw.png"},
            "variables": {"start_angle": "-18deg"},
        },
        duration_seconds=6.4,
        templates_dir=tmp_path,
    )
    assert spec["template"] == "action_underbed_ankle_grab.html"
    assert spec["assets"]["grabbing_hand"] == "hand_claw.png"
    html = build_composition(spec, saved.read_text(encoding="utf-8"))
    assert "hand_claw.png" in html
    assert "-18deg" in html


def test_register_novel_action_template_rejects_broken_contract(tmp_path: Path) -> None:
    with pytest.raises(TemplateContractError):
        register_novel_action_template(
            "bad_tpl", "<html><body>No composition root</body></html>", templates_dir=tmp_path
        )


def test_build_dynamic_scene_spec_fails_fast_on_missing_asset(tmp_path: Path) -> None:
    register_novel_action_template("underbed_ankle_grab", VALID_NOVEL_ACTION_HTML, templates_dir=tmp_path)
    with pytest.raises(ValueError, match="grabbing_hand"):
        build_dynamic_scene_spec(
            {
                "scene_number": 7,
                "template": "action_underbed_ankle_grab.html",
                "assets": {"background": "bg_bedroom.png"},
                "variables": {"start_angle": "-18deg"},
            },
            duration_seconds=5.0,
            templates_dir=tmp_path,
        )


def test_mcp_list_and_register_action_template_tools(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    import app.mode_b as mode_b_mod

    monkeypatch.setattr(mode_b_mod, "DEFAULT_TEMPLATES_DIR", tmp_path)
    repo = StudioRepository(tmp_path / "studio.db")

    # Narrator cannot register templates
    with pytest.raises(PermissionError):
        dispatch_agent_tool(
            repo,
            "register_action_template",
            {"slug": "axe_smash", "html": VALID_NOVEL_ACTION_HTML, "role": "narrator"},
        )

    reg = dispatch_agent_tool(
        repo,
        "register_action_template",
        {"slug": "axe_smash", "html": VALID_NOVEL_ACTION_HTML, "role": "artist"},
    )
    assert reg["template"] == "action_axe_smash.html"
    assert "grabbing_hand" in reg["asset_placeholders"]

    listed = dispatch_agent_tool(repo, "list_mode_b_templates", {})
    names = [t["template"] for t in listed["templates"]]
    assert "action_axe_smash.html" in names
