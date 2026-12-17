"""Tests for Mode B v2 story-first templates and Victor Kane narrator YAML policy (D-121, D-122)."""

from __future__ import annotations

from pathlib import Path

import yaml

from app.mode_b import SceneSpec, build_composition, motion_capability, resolve_template
from app.mode_b_contract import assert_valid_template

REPO_ROOT = Path(__file__).resolve().parents[1]


def test_narrator_victor_kane_yaml_codifies_first_person_five_part_flow() -> None:
    """Cấu trúc 5 phần + persona theo HƯỚNG DẪN GỐC của kênh (D-145).

    Trước D-145 file này mô tả Victor là **thám tử lý trí** với 6 giai đoạn
    (contrarian thesis → coda). Nhân vật thật là **The Narcissistic Manipulator**
    với cấu trúc Hook → Bridge → Twist → Escalation → Ironic Lesson.
    """
    cfg_path = REPO_ROOT / "config" / "prompt" / "narrator_victor_kane.yaml"
    data = yaml.safe_load(cfg_path.read_text(encoding="utf-8"))
    assert data["protagonist"]["name"] == "Victor Kane"
    assert data["protagonist"]["pov"] == "first_person_strict"
    assert "third_person_reddit_recap" in data["protagonist"]["forbidden_modes"]
    # Cấu trúc 5 phần của guide gốc.
    stages = [row["stage"] for row in data["narrative_flow"]]
    assert stages == [
        "1_hook",
        "2_bridge",
        "3_twist",
        "4_escalation",
        "5_ironic_lesson",
    ]
    # Nhân vật thật: kẻ thao túng, không phải thám tử lý trí.
    assert data["protagonist"]["archetype"] == "The Narcissistic Manipulator"
    assert data["performance_of_superiority"]["statement"]
    assert set(data["creative_toolkit"]) == {
        "forensic_dwell",
        "explicit_internal_analysis",
        "narrated_tactical_awareness",
        "deconstructed_dialogue",
        "explicit_emotional_anchors",
    }
    assert data["ai_proofing"]["rule"]
    # PO đổi độ dài: 8.000–10.000 ký tự → 2.500–3.500 TỪ (D-147).
    assert data["technical"]["length_words_min"] == 2500
    assert data["technical"]["length_words_max"] == 3500
    # Con số ký tự của guide gốc vẫn giữ để đối chiếu.
    assert data["technical"]["source_guide_length_characters_min"] == 8000
    policy = data["mode_b_visual_v2_policy"]
    assert policy["max_consecutive_same_background"] <= 2
    assert policy["min_unique_backgrounds_short_episode"] >= 12
    assert policy["forbid_off_universe_background_reuse"] is True


def test_original_authoring_guide_is_the_source_of_truth() -> None:
    """Guide gốc phải có trong repo — thiếu thì pipeline viết sai nhân vật (D-145)."""
    guide_path = REPO_ROOT / "config" / "prompt" / "victor_kane_authoring_guide.md"
    assert guide_path.is_file(), "Thiếu hướng dẫn viết gốc của kênh (D-145)."
    text = guide_path.read_text(encoding="utf-8")
    for marker in (
        "Performance of Superiority",
        "Forensic Dwell",
        "Deconstructed Dialogue",
        "AI-Proofing",
        "Ironic Lesson",
        "Narcissistic Manipulator",
        "8,000 to 10,000",
    ):
        assert marker in text, f"Guide gốc thiếu: {marker}"


def test_all_v2_action_templates_pass_contract_and_motion_capability() -> None:
    specs = [
        {
            "scene_number": 1,
            "template": "action_note_reveal.html",
            "duration_seconds": 6.0,
            "assets": {"background": "bg_living.png"},
            "variables": {
                "note_label": "CLUE #1",
                "note_text": "Look behind you.",
                "note_subtext": "Not his handwriting.",
                "danger_tint": "1",
            },
        },
        {
            "scene_number": 2,
            "template": "action_flashlight_sweep.html",
            "duration_seconds": 6.2,
            "assets": {"background": "bg_basement.png", "character": "char_overall.png"},
            "variables": {
                "char_align": "flex-end",
                "char_height": "90%",
                "char_opacity": "0.96",
                "beam_target_x": "220px",
                "beam_target_y": "-10px",
            },
        },
        {
            "scene_number": 3,
            "template": "action_door_pounding.html",
            "duration_seconds": 6.0,
            "assets": {"background": "bg_basement.png", "character": "door_oak.png"},
        },
        {
            "scene_number": 4,
            "template": "action_pov_open.html",
            "duration_seconds": 6.0,
            "assets": {"background": "bg_fridge.png", "character": "door_oak.png"},
            "variables": {
                "hinge_origin": "12% 50%",
                "object_height": "94%",
                "swing_angle": "-68deg",
                "swing_shift_x": "-260px",
                "swing_angle_end": "-82deg",
                "swing_shift_end": "-340px",
                "end_opacity": "0.18",
            },
        },
        {
            "scene_number": 5,
            "template": "action_phone_screen.html",
            "duration_seconds": 5.8,
            "assets": {"background": "bg_basement.png"},
            "variables": {
                "signal_label": "NO SERVICE",
                "clock_time": "11:47 PM",
                "battery_pct": "1%",
                "avatar_initial": "S",
                "caller_name": "Sam",
                "status_initial": "Calling...",
                "status_final": "VOICEMAIL",
                "screen_note": "Zero bars.",
            },
        },
        {
            "scene_number": 6,
            "template": "action_dialogue_duel.html",
            "duration_seconds": 6.4,
            "assets": {
                "background": "bg_porch.png",
                "character": "victor_closed.png",
                "character_open": "victor_open.png",
                "character_blink": "victor_blink.png",
                "other_character": "char_sam.png",
            },
            "variables": {
                "left_brightness": "1.0",
                "right_brightness": "0.85",
                "camera_pan_x": "14px",
                "mouth_keyframes": "0% { opacity: 0; } 30% { opacity: 1; } 100% { opacity: 0; }",
            },
        },
        {
            "scene_number": 7,
            "template": "character_rigged_acting.html",
            "duration_seconds": 6.5,
            "assets": {
                "background": "bg.png",
                "character": "torso.png",
                "head_closed": "h_c.png",
                "head_open": "h_o.png",
                "head_blink": "h_b.png",
                "arm_left": "al.png",
                "arm_right": "ar.png",
                "leg_left": "ll.png",
                "leg_right": "lr.png",
            },
            "variables": {
                "char_align": "flex-start",
                "char_height": "124%",
                "char_offset_y": "20%",
                "l_shoulder_origin": "37% 25%",
                "r_shoulder_origin": "63% 25%",
                "l_hip_origin": "44% 58%",
                "r_hip_origin": "56% 58%",
                "neck_origin": "50% 20%",
                "beam_origin_x": "29%",
                "beam_origin_y": "49%",
                "beam_base_angle": "-14deg",
                "torch_opacity": "0.85",
                "mouth_keyframes": "0% { opacity: 0; } 25% { opacity: 1; } 100% { opacity: 0; }",
            },
        },
        {
            "scene_number": 8,
            "template": "character_rigged_walk.html",
            "duration_seconds": 6.5,
            "assets": {
                "background": "bg.png",
                "character": "torso.png",
                "head": "head.png",
                "arm_left": "al.png",
                "arm_right": "ar.png",
                "leg_left": "ll.png",
                "leg_right": "lr.png",
            },
            "variables": {
                "bg_brightness": "0.68",
                "char_height": "88%",
                "step_cycle_s": "1.30",
                "l_shoulder_origin": "38% 18%",
                "r_shoulder_origin": "61% 18%",
                "l_hip_origin": "44% 53%",
                "r_hip_origin": "56% 53%",
                "neck_origin": "53% 14%",
                "cam_drift_x": "14px",
                "walk_start_transform": "translate3d(-120px, 24px, 0px) scale(0.76)",
                "walk_end_transform": "translate3d(40px, 8px, 0px) scale(1.06)",
                "head_tilt_end": "-10deg",
            },
        },
        {
            "scene_number": 9,
            "template": "action_flashlight_confrontation.html",
            "duration_seconds": 8.0,
            "assets": {
                "background": "bg.png",
                "character": "v_body.png",
                "victor_torch_arm": "v_arm.png",
                "monster_torso": "m_t.png",
                "monster_head": "m_h.png",
                "monster_arm_l": "m_al.png",
                "monster_arm_r": "m_ar.png",
            },
            "variables": {
                "v_shoulder_origin": "38% 34%",
                "lens_x": "88%",
                "lens_y": "36%",
                "m_l_shoulder": "34% 30%",
                "m_r_shoulder": "66% 30%",
                "m_neck": "50% 24%",
            },
        },
    ]

    for raw in specs:
        spec = SceneSpec.from_dict(raw)
        html = build_composition(spec, resolve_template(spec.template))
        assert_valid_template(html)
        cap = motion_capability(html)
        assert cap.meets_minimum is True, f"{spec.template} failed motion_capability: {cap}"
        assert cap.warnings == (), f"{spec.template} emitted warnings: {cap.warnings}"
