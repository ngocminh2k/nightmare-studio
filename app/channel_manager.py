"""Agent #8 Channel Manager: adversarial pre-publish packaging critic & 12h/24h/48h
YouTube performance diagnostic evaluator (D-96, D-125).

All thresholds and thumbnail/title rules live in ``config/prompt/channel_manager.yaml``.
This module is pure evaluation logic — zero hardcoded topic strings and zero in-place
mutations of caller inputs.
"""

from __future__ import annotations

import copy
from pathlib import Path
from typing import Any

import yaml

REPO_ROOT = Path(__file__).resolve().parents[1]
DEFAULT_POLICY_PATH = REPO_ROOT / "config" / "prompt" / "channel_manager.yaml"


def load_channel_manager_policy(path: Path | None = None) -> dict[str, Any]:
    """Load and return a fresh copy of the YAML channel manager policy."""
    target = path or DEFAULT_POLICY_PATH
    loaded = yaml.safe_load(target.read_text(encoding="utf-8"))
    if not isinstance(loaded, dict):
        raise ValueError(f"Channel manager policy must be a YAML mapping: {target}")
    return copy.deepcopy(loaded)


def _add_violation(violations: list[dict[str, str]], code: str, message: str) -> None:
    violations.append({"code": code, "message": message})


def _validate_thumbnail(thumb: dict[str, Any], rules: dict[str, Any], violations: list[dict[str, str]]) -> None:
    layout = str(thumb.get("layout", "")).strip()
    aesthetic = str(thumb.get("aesthetic", "")).strip()
    text = str(thumb.get("text", "")).strip()
    words = [w for w in text.split() if w]

    if layout != rules.get("required_layout"):
        _add_violation(
            violations,
            "invalid_thumbnail_layout",
            f"Thumbnail layout must be {rules.get('required_layout')!r} (got {layout!r}).",
        )
    if aesthetic in set(rules.get("forbidden_aesthetics") or []):
        _add_violation(
            violations,
            "forbidden_thumbnail_aesthetic",
            f"Thumbnail aesthetic {aesthetic!r} is banned; use one of {rules.get('allowed_aesthetics')}.",
        )
    elif aesthetic not in set(rules.get("allowed_aesthetics") or []):
        _add_violation(
            violations,
            "unapproved_thumbnail_aesthetic",
            f"Thumbnail aesthetic {aesthetic!r} is not in allowed_aesthetics.",
        )
    max_words = int(rules.get("max_words", 4))
    if len(words) > max_words:
        _add_violation(
            violations,
            "thumbnail_too_many_words",
            f"Thumbnail text has {len(words)} words (max {max_words} for mobile legibility).",
        )
    if int(thumb.get("width", 0)) != int(rules.get("required_width", 1280)) or int(thumb.get("height", 0)) != int(
        rules.get("required_height", 720)
    ):
        _add_violation(violations, "invalid_thumbnail_dimensions", "Thumbnail must be exactly 1280x720.")
    if int(thumb.get("file_size_bytes", 0)) > int(rules.get("max_bytes", 2_000_000)):
        _add_violation(violations, "thumbnail_too_large", "Thumbnail exceeds YouTube 2 MB limit.")


def _validate_title_and_metadata(
    package: dict[str, Any],
    policy: dict[str, Any],
    violations: list[dict[str, str]],
    warnings: list[str],
) -> None:
    t_rules = policy.get("title_rules") or {}
    p_rules = policy.get("packaging_rules") or {}
    title = str(package.get("title", "")).strip()
    desc = str(package.get("description", "")).strip()
    tags = [str(t).strip() for t in (package.get("tags") or []) if str(t).strip()]

    if not (int(t_rules.get("min_chars", 22)) <= len(title) <= int(t_rules.get("max_chars", 78))):
        _add_violation(
            violations,
            "invalid_title_length",
            f"Title length {len(title)} outside [{t_rules.get('min_chars')}, {t_rules.get('max_chars')}].",
        )
    upper_title = title.upper()
    for bad in t_rules.get("forbidden_substrings") or []:
        if str(bad).upper() in upper_title:
            _add_violation(violations, "forbidden_title_clickbait", f"Title contains banned phrase {bad!r}.")
    if title.count("|") > int(t_rules.get("max_pipe_separators", 1)):
        _add_violation(violations, "excessive_title_pipes", "Title uses too many '|' separators.")

    if p_rules.get("require_chapters_start_zero") and "00:00" not in desc:
        _add_violation(violations, "missing_chapters_zero", "Description must include chapters starting at 00:00.")
    if len(tags) < int(p_rules.get("min_tags", 8)):
        _add_violation(violations, "too_few_tags", f"Provide at least {p_rules.get('min_tags', 8)} relevant tags.")
    if sum(len(t) for t in tags) > int(p_rules.get("max_tags_total_chars", 500)):
        _add_violation(violations, "tags_exceed_500_chars", "Combined tag characters exceed YouTube's 500-char limit.")

    audited = [str(c).strip() for c in (package.get("benchmark_channels_audited") or []) if str(c).strip()]
    if p_rules.get("require_benchmark_audit") and not audited:
        _add_violation(
            violations, "missing_benchmark_audit", "Channel Manager must audit benchmark channels before approval."
        )
    if p_rules.get("require_backup_thumbnail_for_ab") and not str(package.get("backup_thumbnail_path", "")).strip():
        warnings.append("No backup thumbnail attached for 12h/24h A/B CTR swap.")


def validate_packaging_submission(
    package: dict[str, Any],
    *,
    policy: dict[str, Any] | None = None,
) -> dict[str, Any]:
    """Adversarially validate a YouTube packaging bundle before upload."""
    pol = copy.deepcopy(policy) if policy is not None else load_channel_manager_policy()
    violations: list[dict[str, str]] = []
    warnings: list[str] = []

    thumb = package.get("thumbnail")
    if not isinstance(thumb, dict):
        _add_violation(violations, "missing_thumbnail", "Package must include a thumbnail metadata dict.")
    else:
        _validate_thumbnail(thumb, pol.get("thumbnail_rules") or {}, violations)

    _validate_title_and_metadata(package, pol, violations, warnings)

    score = max(1.0, round(10.0 - 1.5 * len(violations) - 0.3 * len(warnings), 2))
    verdict = "approve" if not violations else "reject"
    return {
        "verdict": verdict,
        "score": score,
        "violations": violations,
        "warnings": warnings,
        "critique_notes": str(package.get("critique_notes", "")).strip(),
    }


def diagnose_checkpoint(
    checkpoint_hours: int,
    metrics: dict[str, Any],
    *,
    policy: dict[str, Any] | None = None,
) -> dict[str, Any]:
    """Diagnose 12h / 24h / 48h YouTube performance and prescribe next action."""
    pol = copy.deepcopy(policy) if policy is not None else load_channel_manager_policy()
    schedule = [int(h) for h in (pol.get("checkpoint_schedule_hours") or [12, 24, 48])]
    if int(checkpoint_hours) not in schedule:
        raise ValueError(f"checkpoint_hours must be one of {schedule}, got {checkpoint_hours!r}.")

    th = pol.get("diagnostic_thresholds") or {}
    views = int(metrics.get("views", 0) or 0)
    impressions = int(metrics.get("impressions", 0) or 0)
    ctr_pct = metrics.get("ctr_pct")
    avg_view_pct = metrics.get("avg_view_pct")

    reasons: list[str] = []
    min_imp_ctr = int(th.get("min_impressions_for_ctr_verdict", 200))
    min_ctr = float(th.get("min_ctr_pct", 4.0))
    healthy_ctr = float(th.get("healthy_ctr_pct", 6.0))
    min_views_ret = int(th.get("min_views_for_retention_verdict", 50))
    min_ret = float(th.get("min_avg_view_pct", 35.0))
    healthy_ret = float(th.get("healthy_avg_view_pct", 45.0))
    min_dist = int(th.get("min_12h_impressions_distribution", 100))

    if impressions >= min_imp_ctr and ctr_pct is not None and float(ctr_pct) < min_ctr:
        reasons.append(f"CTR {float(ctr_pct):.2f}% < {min_ctr:.1f}% across {impressions} impressions.")
        return {
            "checkpoint_hours": int(checkpoint_hours),
            "health": "needs_packaging_swap",
            "recommended_action": "swap_thumbnail_and_title",
            "reasons": reasons,
            "learning_summary": f"At {checkpoint_hours}h, CTR underperformed ({float(ctr_pct):.2f}%) -> trigger Variant B thumbnail/title swap.",
        }

    if views >= min_views_ret and avg_view_pct is not None and float(avg_view_pct) < min_ret:
        reasons.append(f"Avg view percentage {float(avg_view_pct):.1f}% < {min_ret:.1f}% across {views} views.")
        return {
            "checkpoint_hours": int(checkpoint_hours),
            "health": "needs_hook_fix",
            "recommended_action": "audit_opening_hook_30s",
            "reasons": reasons,
            "learning_summary": f"At {checkpoint_hours}h, retention dropped ({float(avg_view_pct):.1f}%) -> tighten first 30s hook & pacing in Narrator/Director.",
        }

    if impressions > 0 and impressions < min_dist:
        reasons.append(f"Impressions ({impressions}) below distribution floor ({min_dist}).")
        return {
            "checkpoint_hours": int(checkpoint_hours),
            "health": "low_distribution",
            "recommended_action": "check_seo_tags_and_topic_demand",
            "reasons": reasons,
            "learning_summary": f"At {checkpoint_hours}h, impressions stalled ({impressions}) -> refresh tags/title topic keywords against benchmark channels.",
        }

    if (ctr_pct is not None and float(ctr_pct) >= healthy_ctr) and (
        avg_view_pct is not None and float(avg_view_pct) >= healthy_ret
    ):
        reasons.append(f"Strong CTR ({float(ctr_pct):.2f}%) and retention ({float(avg_view_pct):.1f}%).")
        return {
            "checkpoint_hours": int(checkpoint_hours),
            "health": "healthy",
            "recommended_action": "scale_winning_format",
            "reasons": reasons,
            "learning_summary": f"At {checkpoint_hours}h, winning combo (CTR {float(ctr_pct):.2f}%, AVP {float(avg_view_pct):.1f}%) -> replicate packaging & topic pattern.",
        }

    reasons.append(
        f"Checkpoint {checkpoint_hours}h captured ({views} views; waiting for full Analytics CTR/retention window)."
    )
    return {
        "checkpoint_hours": int(checkpoint_hours),
        "health": "monitoring",
        "recommended_action": "continue_monitoring_next_checkpoint",
        "reasons": reasons,
        "learning_summary": f"At {checkpoint_hours}h, collected baseline metrics ({views} views); re-evaluate at next checkpoint.",
    }


def _find_scene_at_time(timeline: list[dict[str, Any]], ts_seconds: float) -> dict[str, Any] | None:
    if not timeline:
        return None
    for scene in timeline:
        start = float(scene.get("start_time", 0.0) or 0.0)
        end = float(scene.get("end_time", start + float(scene.get("clip_duration", 0.0) or 0.0)))
        if start <= ts_seconds <= end:
            return scene
    return timeline[-1]


def _directives_for_drop(drop: dict[str, Any]) -> list[dict[str, Any]]:
    scene_num = int(drop["scene_number"])
    drop_ts = float(drop.get("timestamp_seconds", drop.get("start_time", 0.0)))
    tpl = str(drop.get("template", ""))
    drop_pct = float(drop["drop_pct"])
    directives: list[dict[str, Any]] = []

    if drop_ts <= 35.0:
        directives.append(
            {
                "target_role": "narrator",
                "priority": "high",
                "scene_ref": scene_num,
                "instruction": (
                    f"Opening drop (-{drop_pct:.1f}% at {drop_ts:.0f}s, scene {scene_num}): cut background exposition; "
                    "open Scene 1 immediately with an eerie sensory anomaly or ominous question within the first 10 seconds."
                ),
            }
        )
        directives.append(
            {
                "target_role": "director",
                "priority": "high",
                "scene_ref": scene_num,
                "instruction": (
                    f"Opening visual drop (scene {scene_num}, template={tpl}): place a strong visual angle cut or prop reveal "
                    "inside the first 15 seconds rather than holding a static talking frame."
                ),
            }
        )
    elif tpl in ("talking_character_v1.html", "comic_parallax_v1.html", ""):
        directives.append(
            {
                "target_role": "narrator",
                "priority": "medium",
                "scene_ref": scene_num,
                "instruction": (
                    f"Mid-episode pacing drop (-{drop_pct:.1f}% at {drop_ts:.0f}s, scene {scene_num}): tighten transitional "
                    "narration and add a micro-cliffhanger or rising threat cue before moving to the next location."
                ),
            }
        )
        directives.append(
            {
                "target_role": "acting_director",
                "priority": "medium",
                "scene_ref": scene_num,
                "instruction": (
                    f"Viewer drop on static scene {scene_num} ({tpl}): inject a purposeful_prop_action or novel action "
                    "template (pattern interrupt) whenever tension plateaus for >25 seconds."
                ),
            }
        )
    else:
        directives.append(
            {
                "target_role": "acting_director",
                "priority": "medium",
                "scene_ref": scene_num,
                "instruction": (
                    f"Drop (-{drop_pct:.1f}%) during action scene {scene_num} ({tpl}): inspect motion pacing and visual "
                    "clarity so the action reads unmistakably within 2 seconds."
                ),
            }
        )
    return directives


def analyze_retention_dropoffs(
    retention_curve: list[tuple[float, float]],
    timeline: list[dict[str, Any]],
    *,
    drop_threshold: float = 0.08,
    top_k: int = 3,
) -> dict[str, Any]:
    """Map YouTube audienceWatchRatio cliffs back to exact scenes & role directives (D-127)."""
    if not retention_curve or not timeline:
        return {
            "hook_30s_retention": None,
            "cliff_drops": [],
            "content_directives": [],
        }

    ordered = sorted((float(r), float(w)) for r, w in retention_curve)
    total_dur = max(
        1.0,
        max(float(s.get("end_time", 0.0) or 0.0) for s in timeline),
    )

    # Estimate retention right around the critical 30-second hook mark
    target_30_ratio = min(1.0, 30.0 / total_dur)
    closest_30 = min(ordered, key=lambda pt: abs(pt[0] - target_30_ratio))
    hook_30 = round(closest_30[1], 4)

    raw_drops: list[dict[str, Any]] = []
    for (r_prev, w_prev), (r_curr, w_curr) in zip(ordered, ordered[1:]):
        delta = w_prev - w_curr
        if delta >= drop_threshold:
            ts_sec = round(r_curr * total_dur, 2)
            scene = _find_scene_at_time(timeline, ts_sec)
            if scene is None:
                continue
            raw_drops.append(
                {
                    "elapsed_ratio": round(r_curr, 4),
                    "timestamp_seconds": ts_sec,
                    "drop_pct": round(delta * 100.0, 2),
                    "retention_before": round(w_prev, 4),
                    "retention_after": round(w_curr, 4),
                    "scene_number": int(scene.get("scene_number", 0)),
                    "start_time": float(scene.get("start_time", 0.0)),
                    "beat": str(scene.get("beat", "")),
                    "template": str(scene.get("template", "")),
                    "background": str(scene.get("background", "")),
                    "narration_excerpt": str(scene.get("narration", ""))[:140],
                }
            )

    # Rank sharpest cliffs first, deduplicating by scene_number
    seen_scenes: set[int] = set()
    cliff_drops: list[dict[str, Any]] = []
    for item in sorted(raw_drops, key=lambda d: d["drop_pct"], reverse=True):
        if item["scene_number"] in seen_scenes:
            continue
        seen_scenes.add(item["scene_number"])
        cliff_drops.append(item)
        if len(cliff_drops) >= top_k:
            break

    directives: list[dict[str, Any]] = []
    for drop in cliff_drops:
        directives.extend(_directives_for_drop(drop))

    return {
        "hook_30s_retention": hook_30,
        "cliff_drops": cliff_drops,
        "content_directives": directives,
    }


def build_strategy_patch_from_retention(
    episode_id: str,
    video_id: str,
    retention_analysis: dict[str, Any],
    *,
    existing_strategy: dict[str, Any] | None = None,
) -> dict[str, Any]:
    """Immutably merge retention-driven content rewrite directives into project strategy."""
    merged = copy.deepcopy(existing_strategy) if isinstance(existing_strategy, dict) else {}
    merged["retention_feedback"] = {
        "last_episode_id": str(episode_id),
        "last_video_id": str(video_id),
        "hook_30s_retention": retention_analysis.get("hook_30s_retention"),
        "drop_scenes": copy.deepcopy(retention_analysis.get("cliff_drops") or []),
        "content_directives": copy.deepcopy(retention_analysis.get("content_directives") or []),
    }
    return merged
