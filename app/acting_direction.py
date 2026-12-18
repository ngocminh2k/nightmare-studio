"""Acting Direction policy loader and scene-level validator (D-96, D-124).

All acting/rigging rules live in ``config/prompt/acting_direction.yaml`` so
creative boundaries (human restraint vs. uncanny horror entity rigging, required
story motivation, and bespoke action-asset requirements) stay data-driven.
"""

from __future__ import annotations

from dataclasses import dataclass
from pathlib import Path
from typing import Any, Mapping, Sequence

import yaml

DEFAULT_ACTING_POLICY_PATH = (
    Path(__file__).resolve().parents[1] / "config" / "prompt" / "acting_direction.yaml"
)


class ActingDirectionError(ValueError):
    """Raised when an acting direction plan violates acting_direction.yaml policy."""


@dataclass(frozen=True)
class RigModeRule:
    name: str
    description: str
    requires_motivation: bool
    requires_action_asset: bool
    allowed_subjects: frozenset[str]
    allowed_joints: frozenset[str]
    forbidden_motions: frozenset[str]
    forbidden_motions_for_human: frozenset[str]
    #: Joint dùng khi LLM **không** chỉ định (hoặc chỉ định sai) (D-154).
    #: Không có mặc định ⇒ validate fail ⇒ vứt cả lời gọi 5 phút.
    default_joints: tuple[str, ...] = ()


@dataclass(frozen=True)
class ActingPolicy:
    subject_types: frozenset[str]
    rig_modes: dict[str, RigModeRule]
    reference_patterns: dict[str, dict[str, Any]]
    camera_motions: frozenset[str] = frozenset(
        {"static", "slow_drift", "slow_push", "handheld_shake", "jolt"}
    )
    tension_levels: frozenset[str] = frozenset({"calm", "uneasy", "dread", "climax"})
    voice_directions: dict[str, dict[str, Any]] = None  # type: ignore[assignment]

    def __post_init__(self) -> None:
        if self.voice_directions is None:
            object.__setattr__(self, "voice_directions", {})


def load_acting_policy(path: Path | None = None) -> ActingPolicy:
    """Load declarative acting direction rules from YAML."""
    policy_path = path or DEFAULT_ACTING_POLICY_PATH
    raw = yaml.safe_load(policy_path.read_text(encoding="utf-8"))
    if not isinstance(raw, Mapping):
        raise ActingDirectionError(f"Invalid acting policy YAML at {policy_path}")

    subjects = frozenset(str(s).strip() for s in raw.get("subject_types", ()) if str(s).strip())
    raw_cam = raw.get("camera_motions")
    if isinstance(raw_cam, Mapping):
        camera_motions = frozenset(str(k).strip() for k in raw_cam.keys() if str(k).strip())
    else:
        camera_motions = frozenset(
            str(x).strip() for x in (raw_cam or ()) if str(x).strip()
        ) or frozenset({"static", "slow_drift", "slow_push", "handheld_shake", "jolt"})
    tension_levels = frozenset(
        str(x).strip() for x in (raw.get("tension_levels") or ()) if str(x).strip()
    ) or frozenset({"calm", "uneasy", "dread", "climax"})
    rig_modes: dict[str, RigModeRule] = {}
    for name, cfg in (raw.get("rig_modes") or {}).items():
        if not isinstance(cfg, Mapping):
            continue
        rig_modes[str(name)] = RigModeRule(
            name=str(name),
            description=str(cfg.get("description") or ""),
            requires_motivation=bool(cfg.get("requires_motivation", False)),
            requires_action_asset=bool(cfg.get("requires_action_asset", False)),
            allowed_subjects=frozenset(str(x) for x in cfg.get("allowed_subjects", ())),
            allowed_joints=frozenset(str(x) for x in cfg.get("allowed_joints", ())),
            forbidden_motions=frozenset(str(x).lower() for x in cfg.get("forbidden_motions", ())),
            forbidden_motions_for_human=frozenset(
                str(x).lower() for x in cfg.get("forbidden_motions_for_human", ())
            ),
            default_joints=tuple(
                str(x).strip() for x in cfg.get("default_joints", ()) if str(x).strip()
            ),
        )

    patterns = {
        str(k): dict(v)
        for k, v in (raw.get("reference_patterns") or {}).items()
        if isinstance(v, Mapping)
    }
    voice_directions = {
        str(k).strip().lower(): dict(v)
        for k, v in (raw.get("voice_directions") or {}).items()
        if isinstance(v, Mapping)
    }
    return ActingPolicy(
        subject_types=subjects,
        rig_modes=rig_modes,
        reference_patterns=patterns,
        camera_motions=camera_motions,
        tension_levels=tension_levels,
        voice_directions=voice_directions,
    )


def validate_scene_acting(
    scene: Mapping[str, Any],
    *,
    policy: ActingPolicy | None = None,
) -> dict[str, Any]:
    """Validate and return a normalized copy of a single scene's acting directive."""
    active_policy = policy or load_acting_policy()
    if not isinstance(scene, Mapping):
        raise ActingDirectionError("Each acting directive must be an object.")

    raw_num = scene.get("scene_number")
    if isinstance(raw_num, bool) or not isinstance(raw_num, int) or raw_num < 1:
        raise ActingDirectionError(f"Invalid scene_number {raw_num!r}: expected integer >= 1.")

    subject_type = str(scene.get("subject_type") or "").strip()
    if subject_type not in active_policy.subject_types:
        raise ActingDirectionError(
            f"Scene {raw_num}: unknown subject_type {subject_type!r}. "
            f"Allowed: {sorted(active_policy.subject_types)}"
        )

    rig_mode = str(scene.get("rig_mode") or "").strip()
    rule = active_policy.rig_modes.get(rig_mode)
    if rule is None:
        raise ActingDirectionError(
            f"Scene {raw_num}: unknown rig_mode {rig_mode!r}. "
            f"Allowed: {sorted(active_policy.rig_modes)}"
        )

    if subject_type not in rule.allowed_subjects:
        raise ActingDirectionError(
            f"Scene {raw_num}: rig_mode {rig_mode!r} is not allowed for subject_type {subject_type!r} "
            f"(allowed subjects: {sorted(rule.allowed_subjects)})."
        )

    motivation = str(scene.get("motivation") or "").strip()
    if rule.requires_motivation and not motivation:
        raise ActingDirectionError(
            f"Scene {raw_num}: rig_mode {rig_mode!r} requires a non-empty story 'motivation' "
            "(never rig without clear narrative purpose)."
        )

    required_asset = str(scene.get("required_action_asset") or "").strip()
    if rule.requires_action_asset and not required_asset:
        raise ActingDirectionError(
            f"Scene {raw_num}: rig_mode {rig_mode!r} requires 'required_action_asset' "
            "describing the bespoke prop/pose Artist must create."
        )

    raw_joints = scene.get("active_joints") or ()
    joints = [str(j).strip() for j in raw_joints if str(j).strip()]
    if rule.requires_action_asset and not joints:
        raise ActingDirectionError(
            f"Scene {raw_num}: rig_mode {rig_mode!r} must specify 'active_joints' to animate."
        )
    if rule.allowed_joints:
        invalid_joints = [j for j in joints if j not in rule.allowed_joints]
        if invalid_joints:
            raise ActingDirectionError(
                f"Scene {raw_num}: invalid joints {invalid_joints} for rig_mode {rig_mode!r} "
                f"(allowed: {sorted(rule.allowed_joints)})."
            )

    raw_motions = scene.get("motions") or ()
    motions = [str(m).strip().lower() for m in raw_motions if str(m).strip()]
    forbidden = set(rule.forbidden_motions)
    if subject_type == "human":
        forbidden |= set(rule.forbidden_motions_for_human)
    violating = [m for m in motions if m in forbidden]
    if violating:
        raise ActingDirectionError(
            f"Scene {raw_num}: motion(s) {violating} forbidden for subject_type {subject_type!r} "
            f"in rig_mode {rig_mode!r}."
        )

    normalized: dict[str, Any] = {
        "scene_number": raw_num,
        "subject_type": subject_type,
        "rig_mode": rig_mode,
        "motivation": motivation,
        "active_joints": joints,
        "motions": motions,
        "required_action_asset": required_asset,
    }
    if scene.get("template_hint"):
        normalized["template_hint"] = str(scene["template_hint"]).strip()
    if scene.get("notes"):
        normalized["notes"] = str(scene["notes"]).strip()
    raw_cam = str(scene.get("camera_motion") or "").strip().lower()
    if raw_cam:
        if active_policy.camera_motions and raw_cam not in active_policy.camera_motions:
            raise ActingDirectionError(
                f"Scene {raw_num}: unknown camera_motion {raw_cam!r}. "
                f"Allowed: {sorted(active_policy.camera_motions)}"
            )
        normalized["camera_motion"] = raw_cam
    raw_tension = str(scene.get("tension_level") or "").strip().lower()
    if raw_tension:
        if active_policy.tension_levels and raw_tension not in active_policy.tension_levels:
            raise ActingDirectionError(
                f"Scene {raw_num}: unknown tension_level {raw_tension!r}. "
                f"Allowed: {sorted(active_policy.tension_levels)}"
            )
        normalized["tension_level"] = raw_tension
    raw_voice_dir = str(scene.get("voice_direction") or "").strip()
    if raw_voice_dir:
        normalized["voice_direction"] = raw_voice_dir[:260]
    return normalized


def validate_acting_plan(
    scenes: Sequence[Mapping[str, Any]],
    *,
    policy: ActingPolicy | None = None,
) -> list[dict[str, Any]]:
    """Validate a full episode acting direction plan and return normalized scene dicts."""
    if not scenes:
        raise ActingDirectionError("Acting direction plan must contain at least one scene.")
    active_policy = policy or load_acting_policy()
    seen: set[int] = set()
    validated: list[dict[str, Any]] = []
    for item in scenes:
        clean = validate_scene_acting(item, policy=active_policy)
        num = clean["scene_number"]
        if num in seen:
            raise ActingDirectionError(f"Duplicate scene_number {num} in acting direction plan.")
        seen.add(num)
        validated.append(clean)
    return sorted(validated, key=lambda row: row["scene_number"])
