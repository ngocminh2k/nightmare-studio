"""Machine-readable form of the PO-approved creative-quality rubric (QC role).

Source of truth: ``docs/product/agents/qc.md`` §4 (D-75, D-92, R-QC-01).
The agent role QC scores an episode against this rubric; the studio validates
the submitted verdict with :func:`validate_verdict`.

This module is NOT the studio's blind mechanical heuristic (``app/quality_gate.py``):
that one produces the 5-dimension score that is INPUT to the QC agent, whereas
this module encodes the rubric and the verdict contract itself.

Note (D-66/D-67): the 30% re-render ratio is a baseline for comparison, never a
gate — no ratio check exists here.
"""

from __future__ import annotations

import re
from dataclasses import dataclass
from enum import Enum
from typing import Any, Mapping

PASS_THRESHOLD: float = 8.0

#: Below this score an axis MUST cite concrete evidence (qc.md §4.3).
EVIDENCE_THRESHOLD: float = 8.0

#: Smallest score step allowed by qc.md §4.1 ("integer or half").
SCORE_STEP: float = 0.5

#: The score bounds of a single axis (qc.md §4.1).
MIN_SCORE: float = 0.0
MAX_SCORE: float = 10.0


class RubricAxis(str, Enum):
    """The five creative axes of the rubric (qc.md §4.2)."""

    HOOK = "hook"
    CONSISTENCY = "consistency"
    VISUAL = "visual"
    PACING = "pacing"
    RETENTION = "retention"


class Verdict(str, Enum):
    """The only two verdicts the QC role may issue (qc.md §4.4)."""

    PASS = "pass"
    FAIL = "fail"


@dataclass(frozen=True)
class Axis:
    """One rubric axis: its question and the 10/7/4/0 anchor descriptions."""

    key: str
    name: str
    question: str
    anchors: dict[int, str]


# The five axes in the order of qc.md §4.2. Names, questions and anchors are
# transcribed verbatim from that table.
AXES: tuple[Axis, ...] = (
    Axis(
        key="hook",
        name="Hook (3 giây đầu)",
        question="3 giây đầu có khiến người xem dừng lại không?",
        anchors={
            10: "lời mở đầu tạo ra một câu hỏi/không khí cụ thể ngay lập tức",
            7: "có hook nhưng chung chung",
            4: "mở đầu lơ lửng, phải đợi 10s mới có gì",
            0: "không có gì",
        },
    ),
    Axis(
        key="consistency",
        name="Nhất quán & trí nhớ",
        question=(
            "Tập này có mâu thuẫn với canon/digest của các tập trước không? "
            "Nhân vật có hành xử đúng với những gì đã trải qua không?"
        ),
        anchors={
            10: 'không mâu thuẫn, có cảm giác "nhân vật này đã sống qua những chuyện đó"',
            7: "1 chi tiết lệch nhẹ",
            4: "1 sự kiện đã xảy ra bị phủ nhận/vô lý",
            0: "mâu thuẫn nặng",
        },
    ),
    Axis(
        key="visual",
        name="Hình ảnh & sự rõ",
        question=(
            "Người xem có hiểu đang xem gì không? "
            "Nhân vật có đúng như bộ nhân vật Project không? "
            "Khung hình có bị rối không?"
        ),
        anchors={
            10: "rõ, đúng nhân vật, có chiều sâu",
            7: "rõ nhưng generic",
            4: "khó đọc hoặc sai ngoại hình",
            0: "không hiểu đang xem gì",
        },
    ),
    Axis(
        key="pacing",
        name="Nhịp (pacing)",
        question=(
            "Có nhịp thở không? "
            "Có cảnh tĩnh lặng cần thiết không, hay tất cả đều ồn ào?"
        ),
        anchors={
            10: "nhịp đúng, có khoảng lặng đúng chỗ, không cảnh nào bị cắt vội",
            7: "nhịp ổn nhưng đều đều",
            4: "hoặc quá nhanh hoặc nhàm",
            0: "lộn xộn",
        },
    ),
    Axis(
        key="retention",
        name="Khả năng giữ chân",
        question=(
            "Người xem có lý do ở lại tới cuối không? "
            "Có đoạn nào thừa không? "
            "Kết có closure hoặc dangling hook đủ mạnh không?"
        ),
        anchors={
            10: "muốn xem tiếp, kết đắt",
            7: "ổn, kết hơi nhạt",
            4: "có đoạn thừa rõ",
            0: "bỏ dở không tiếc",
        },
    ),
)

AXIS_KEYS: tuple[str, ...] = tuple(axis.key for axis in AXES)

# ---------------------------------------------------------------------------
# Rubric THEO PROJECT (D-149)
# ---------------------------------------------------------------------------
#
# PO chốt 2026-12-17: *"Rubric chấm lại bài đã viết cũng theo project luôn"*.
# Rubric mặc định ở trên là **phần mềm**; mỗi project có thể đổi câu hỏi và
# mốc neo của từng trục (kênh khác nhau thì tiêu chí khác nhau).
#
# Nơi lưu: `project_strategy.strategy_json.qc_rubric` — cùng chỗ với
# `art_direction` (một project = một bộ tiêu chí).
#
# ```json
# {"qc_rubric": {"axes": {"hook": {"question": "...", "anchors": {"10": "..."}}}}}
# ```
#
# Quy tắc: trục không khai báo ⇒ lấy trục mặc định. Không khai báo trục lạ ⇒
# báo lỗi (không âm thầm bỏ qua — cùng nguyên tắc với rules engine).


def project_axes(strategy: Mapping[str, Any] | None) -> tuple[Axis, ...]:
    """Rubric của project: ghi đè trục nào có khai báo, còn lại lấy mặc định.

    Raises:
        ValueError: khi khai báo trục không có trong rubric mặc định.
    """
    if not isinstance(strategy, Mapping):
        return AXES
    override = strategy.get("qc_rubric")
    if not isinstance(override, Mapping):
        return AXES
    axes_block = override.get("axes")
    if not isinstance(axes_block, Mapping):
        return AXES

    default_by_key = {axis.key: axis for axis in AXES}
    unknown = [key for key in axes_block if key not in default_by_key]
    if unknown:
        raise ValueError(
            f"qc_rubric của project khai báo trục không có: {sorted(unknown)}. "
            f"Trục hợp lệ: {sorted(default_by_key)}."
        )

    resolved: list[Axis] = []
    for axis in AXES:
        block = axes_block.get(axis.key)
        if not isinstance(block, Mapping):
            resolved.append(axis)
            continue
        anchors_raw = block.get("anchors")
        anchors = dict(axis.anchors)
        if isinstance(anchors_raw, Mapping):
            for score, text in anchors_raw.items():
                try:
                    anchors[int(score)] = str(text)
                except (TypeError, ValueError):
                    continue
        resolved.append(
            Axis(
                key=axis.key,
                name=str(block.get("name") or axis.name),
                question=str(block.get("question") or axis.question),
                anchors=anchors,
            )
        )
    return tuple(resolved)


def project_axis_keys(strategy: Mapping[str, Any] | None) -> tuple[str, ...]:
    """Tên các trục của rubric project (dùng để validate verdict)."""
    return tuple(axis.key for axis in project_axes(strategy))


def project_axis_anchors(strategy: Mapping[str, Any] | None) -> dict[str, dict[int, str]]:
    """Mốc neo của từng trục trong rubric project."""
    return {axis.key: dict(axis.anchors) for axis in project_axes(strategy)}

# ---------------------------------------------------------------------------
# Routing (qc.md §4.5, D-90) — the single source of truth.
# A failing dimension goes back to the role that owns the error, never to the
# orchestrator.
# ---------------------------------------------------------------------------

DIMENSION_ROUTES: dict[str, str] = {
    # Narrative-side failures: wrong line, canon contradiction, weak hook, weak ending.
    "hook": "narrator",
    "consistency": "narrator",
    "retention": "narrator",
    "narrative": "narrator",
    "canon": "narrator",
    "ending": "narrator",
    # Director-side failures: scene rhythm, shot_type, framing.
    "pacing": "director",
    "shot_type": "director",
    "framing": "director",
    # Artist-side failures: wrong look, blurry image, bad composition.
    "visual": "artist",
    "image": "artist",
}

ROUTE_ROLES: tuple[str, ...] = ("narrator", "director", "artist")

_EVIDENCE_TAG = re.compile(r"^\s*([a-z_]+)\s*:\s*")


def route_for_dimension(dimension: str) -> str:
    """Return the role owning a failing dimension (qc.md §4.5).

    Raises:
        ValueError: if the dimension is not part of the routing table.
    """
    role = DIMENSION_ROUTES.get(dimension)
    if role is None:
        raise ValueError(
            f"unknown dimension {dimension!r}; expected one of {sorted(DIMENSION_ROUTES)}"
        )
    return role


def _is_number(value: Any) -> bool:
    """True for real numbers (booleans are not accepted as scores)."""
    return isinstance(value, (int, float)) and not isinstance(value, bool)


def _is_half_step(value: float) -> bool:
    """True when the value is an integer or a half (qc.md §4.1)."""
    doubled = value * 2
    return abs(doubled - round(doubled)) < 1e-9


def overall_score(
    scores: dict[str, float],
    *,
    axis_keys: tuple[str, ...] | None = None,
) -> float:
    """Return the plain average of the five axes, rounded to 2 decimals.

    Args:
        scores: điểm từng trục.
        axis_keys: trục áp dụng — mặc định rubric phần mềm (D-149).

    Raises:
        ValueError: if one of the rubric axes is missing from ``scores``.
    """
    keys = tuple(axis_keys) if axis_keys else AXIS_KEYS
    missing = [key for key in keys if key not in scores]
    if missing:
        raise ValueError(f"missing axis score(s): {', '.join(missing)}")
    total = sum(float(scores[key]) for key in keys)
    return round(total / len(keys), 2)


def _evidence_by_axis(evidence: list[str]) -> tuple[list[str], dict[str, list[str]]]:
    """Split evidence into untagged items and items tagged with an axis key.

    An item tagged as ``"<axis>: ..."`` only supports that axis; an untagged
    item (e.g. ``"scene 47 — ..."``) may support any axis.
    """
    untagged: list[str] = []
    tagged: dict[str, list[str]] = {}
    for raw in evidence:
        item = str(raw)
        match = _EVIDENCE_TAG.match(item)
        if match and match.group(1) in AXIS_KEYS:
            tagged.setdefault(match.group(1), []).append(item)
        else:
            untagged.append(item)
    return untagged, tagged


def missing_evidence_requirements(
    scores: dict[str, float], evidence: list[str]
) -> list[str]:
    """Return the axes scoring below 8 that have no supporting evidence.

    Implements the mandatory Evidence Rule of qc.md §4.3: "no evidence ⇒ the
    axis may not be scored below 8".
    """
    untagged, tagged = _evidence_by_axis(list(evidence or []))
    missing: list[str] = []
    for axis in AXES:
        if axis.key not in scores:
            continue
        score = float(scores[axis.key])
        if score >= EVIDENCE_THRESHOLD:
            continue
        if untagged or tagged.get(axis.key):
            continue
        missing.append(axis.key)
    return missing


@dataclass(frozen=True)
class FailingScene:
    """A scene marked as failing, routed to the role that owns the error."""

    scene_number: int
    dimension: str
    score: float
    reason: str
    route_to: str

    def to_dict(self) -> dict[str, Any]:
        """Return the JSON shape of qc.md §4.4."""
        return {
            "scene_number": self.scene_number,
            "dimension": self.dimension,
            "score": self.score,
            "reason": self.reason,
            "route_to": self.route_to,
        }

    @classmethod
    def from_dict(cls, payload: dict[str, Any]) -> "FailingScene":
        """Build a failing scene from its JSON shape."""
        try:
            return cls(
                scene_number=int(payload["scene_number"]),
                dimension=str(payload["dimension"]),
                score=float(payload["score"]),
                reason=str(payload["reason"]),
                route_to=str(payload["route_to"]),
            )
        except (KeyError, TypeError, ValueError) as exc:
            raise ValueError(f"invalid failing scene {payload!r}: {exc}") from exc


@dataclass(frozen=True)
class RubricVerdict:
    """A QC verdict on one episode (qc.md §4.4)."""

    episode_id: str
    scores: dict[str, float]
    overall: float
    verdict: str
    failing_scenes: tuple[FailingScene, ...]
    evidence: tuple[str, ...]

    def to_dict(self) -> dict[str, Any]:
        """Return the JSON shape of qc.md §4.4."""
        return {
            "episode_id": self.episode_id,
            "scores": dict(self.scores),
            "overall": self.overall,
            "verdict": self.verdict,
            "failing_scenes": [scene.to_dict() for scene in self.failing_scenes],
            "evidence": list(self.evidence),
        }

    @classmethod
    def from_dict(cls, payload: dict[str, Any]) -> "RubricVerdict":
        """Parse and validate a verdict payload.

        Raises:
            ValueError: if the payload violates the rubric.
        """
        violations = validate_verdict(payload)
        if violations:
            raise ValueError(
                "invalid QC verdict: " + "; ".join(violations)
            )
        scores = {key: float(payload["scores"][key]) for key in AXIS_KEYS}
        scenes = tuple(
            FailingScene.from_dict(item) for item in payload.get("failing_scenes") or []
        )
        return cls(
            episode_id=str(payload["episode_id"]),
            scores=scores,
            overall=float(payload["overall"]),
            verdict=str(payload["verdict"]),
            failing_scenes=scenes,
            evidence=tuple(str(item) for item in payload.get("evidence") or []),
        )


def validate_verdict(
    payload: dict[str, Any],
    *,
    axis_keys: tuple[str, ...] | None = None,
    anchors: Mapping[str, Mapping[int, str]] | None = None,
) -> list[str]:
    """Return the list of rubric violations of a verdict payload (empty == valid).

    Args:
        payload: verdict cần kiểm.
        axis_keys: trục áp dụng — mặc định rubric phần mềm. Truyền
            `qc_rubric.project_axis_keys(strategy)` để chấm theo rubric của
            project (D-149).
        anchors: mốc neo theo trục (dùng để kiểm evidence).
    """
    violations: list[str] = []
    keys = tuple(axis_keys) if axis_keys else AXIS_KEYS

    if not isinstance(payload, dict):
        return ["verdict payload must be a JSON object"]

    episode_id = payload.get("episode_id")
    if not isinstance(episode_id, str) or not episode_id.strip():
        violations.append("episode_id is required and must be a non-empty string")

    scores = payload.get("scores")
    if not isinstance(scores, dict):
        violations.append("scores is required and must be an object of the 5 axis keys")
        scores = {}

    for key in scores:
        if key not in keys:
            violations.append(
                f"unknown axis {key!r}; expected one of {', '.join(keys)}"
            )
    for key in keys:
        if key not in scores:
            violations.append(f"missing axis {key!r} in scores")

    usable_scores: dict[str, float] = {}
    for key in keys:
        if key not in scores:
            continue
        value = scores[key]
        if not _is_number(value):
            violations.append(f"score for axis {key!r} must be a number")
            continue
        score = float(value)
        usable_scores[key] = score
        if score < MIN_SCORE or score > MAX_SCORE:
            violations.append(
                f"score for axis {key!r} must be within {MIN_SCORE:g}-{MAX_SCORE:g}"
            )
        elif not _is_half_step(score):
            violations.append(
                f"score for axis {key!r} must be an integer or a multiple of 0.5"
            )

    overall = payload.get("overall")
    if not _is_number(overall):
        violations.append("overall is required and must be a number")
    elif len(usable_scores) == len(keys):
        expected = overall_score(usable_scores, axis_keys=keys)
        if abs(round(float(overall), 2) - expected) > 1e-9:
            violations.append(
                f"overall {float(overall):g} does not match the average "
                f"of the 5 axes ({expected:g})"
            )

    verdict = payload.get("verdict")
    if not isinstance(verdict, str) or verdict not in {item.value for item in Verdict}:
        violations.append(
            f"verdict must be one of {', '.join(item.value for item in Verdict)}"
        )
    elif _is_number(overall):
        expected_verdict = Verdict.PASS if float(overall) >= PASS_THRESHOLD else Verdict.FAIL
        if verdict != expected_verdict.value:
            violations.append(
                f"verdict {verdict!r} is inconsistent with overall {float(overall):g} "
                f"(pass requires overall >= {PASS_THRESHOLD:g})"
            )

    failing_scenes = payload.get("failing_scenes")
    if not isinstance(failing_scenes, list):
        violations.append("failing_scenes is required and must be a list")
        failing_scenes = []

    for index, scene in enumerate(failing_scenes):
        if not isinstance(scene, dict):
            violations.append(f"failing_scenes[{index}] must be an object")
            continue
        dimension = scene.get("dimension")
        if not isinstance(dimension, str) or dimension not in keys:
            violations.append(
                f"failing_scenes[{index}].dimension {dimension!r} is not one of the 5 rubric axes"
            )
        route_to = scene.get("route_to")
        if not isinstance(route_to, str) or route_to not in ROUTE_ROLES:
            violations.append(
                f"failing_scenes[{index}].route_to {route_to!r} must be one of "
                f"{', '.join(ROUTE_ROLES)}"
            )
        if not _is_number(scene.get("score")):
            violations.append(f"failing_scenes[{index}].score must be a number")
        if not isinstance(scene.get("scene_number"), int) or isinstance(
            scene.get("scene_number"), bool
        ):
            violations.append(f"failing_scenes[{index}].scene_number must be an integer")
        if not isinstance(scene.get("reason"), str) or not scene.get("reason", "").strip():
            violations.append(f"failing_scenes[{index}].reason is required")

    evidence = payload.get("evidence")
    if not isinstance(evidence, list) or any(
        not isinstance(item, str) for item in evidence
    ):
        violations.append("evidence is required and must be a list of strings")
        evidence = []

    for key in missing_evidence_requirements(usable_scores, list(evidence)):
        violations.append(
            f"axis {key!r} is scored below {EVIDENCE_THRESHOLD:g} but has no supporting evidence"
        )

    if verdict == Verdict.FAIL.value and not failing_scenes:
        violations.append(
            "a 'fail' verdict must name at least one failing scene in failing_scenes"
        )
    if verdict == Verdict.PASS.value:
        for index, scene in enumerate(failing_scenes):
            if isinstance(scene, dict) and _is_number(scene.get("score")):
                if float(scene["score"]) < EVIDENCE_THRESHOLD:
                    violations.append(
                        f"a 'pass' verdict must not list failing_scenes[{index}] "
                        f"scored below {EVIDENCE_THRESHOLD:g}"
                    )

    return violations


def assert_valid_verdict(payload: dict[str, Any]) -> None:
    """Raise ``ValueError`` listing every violation of a verdict payload."""
    violations = validate_verdict(payload)
    if violations:
        raise ValueError("invalid QC verdict: " + "; ".join(violations))
