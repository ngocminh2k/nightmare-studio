"""`command` adapter — run a local CLI with an argv list.

`argv` is a **list**, never a shell string: every element is passed straight to
`subprocess.run` without a shell, so a narration containing `"`, `$` or `%` can
never be interpreted by a shell (TTS_PROVIDER_SPEC §4.3).

Placeholders (`{text}`, `{voice}`, `{out}`, …) are substituted per argv element.
`stdin` is an optional template piped into the process.
"""

from __future__ import annotations

import subprocess
from pathlib import Path
from typing import Any, Callable, Mapping, Sequence

from ..contracts import ProviderBadOutput, ProviderUnavailable
from .base import render_template


class CommandAdapter:
    """Runs a local command line tool and collects the artifact it writes."""

    kind = "command"

    def __init__(
        self,
        provider_id: str,
        *,
        argv: Sequence[str] = (),
        stdin: str | None = None,
        timeout_s: float = 120.0,
        response: Mapping[str, Any] | None = None,
        limits: Mapping[str, Any] | None = None,
        runner: Callable[..., subprocess.CompletedProcess] = subprocess.run,
        cwd: str | Path | None = None,
    ) -> None:
        self.provider_id = provider_id
        self.argv = tuple(argv)
        self.stdin = stdin
        self.timeout_s = float(timeout_s)
        self.response = dict(response or {})
        self.limits = dict(limits or {})
        self._run = runner
        self.cwd = str(cwd) if cwd else None

    # -- introspection ----------------------------------------------------

    @property
    def endpoint(self) -> str:
        """A printable description of the command (never executed as a shell)."""
        return " ".join(self.argv)

    # -- request building -------------------------------------------------

    def build_argv(self, context: Mapping[str, Any]) -> list[str]:
        """Render the argv template into the exact argument list to execute."""
        return [str(render_template(item, context)) for item in self.argv]

    def build_stdin(self, context: Mapping[str, Any]) -> str | None:
        """Render the stdin template, or ``None`` when the adapter declares none."""
        if self.stdin is None:
            return None
        rendered = render_template(self.stdin, context)
        return rendered if isinstance(rendered, str) else str(rendered)

    # -- the one operation an adapter has ---------------------------------

    def fetch(self, context: Mapping[str, Any]) -> bytes:
        """Run the command and return the bytes of the file it produced."""
        out_path = Path(str(context.get("out", "")))
        argv = self.build_argv(context)
        if not argv:
            raise ProviderBadOutput(
                f"{self.provider_id}: argv rỗng — không có lệnh nào để chạy.",
                provider_id=self.provider_id,
            )
        try:
            completed = self._run(
                argv,
                input=self.build_stdin(context),
                capture_output=True,
                text=True,
                timeout=self.timeout_s,
                cwd=self.cwd,
            )
        except FileNotFoundError as exc:
            raise ProviderUnavailable(
                f"{self.provider_id}: không tìm thấy lệnh {argv[0]!r} ({exc}). "
                "Cách sửa: cài lệnh hoặc sửa `argv` trong config.",
                provider_id=self.provider_id,
            ) from exc
        except subprocess.TimeoutExpired as exc:
            raise ProviderUnavailable(
                f"{self.provider_id}: lệnh {argv[0]!r} hết thời gian sau {self.timeout_s:.0f}s.",
                provider_id=self.provider_id,
            ) from exc
        except OSError as exc:
            raise ProviderUnavailable(
                f"{self.provider_id}: không chạy được lệnh {argv[0]!r} ({exc}).",
                provider_id=self.provider_id,
            ) from exc
        if completed.returncode != 0:
            detail = (completed.stderr or "").strip()[-500:]
            raise ProviderBadOutput(
                f"{self.provider_id}: lệnh {argv[0]!r} thất bại (exit {completed.returncode}). {detail}",
                provider_id=self.provider_id,
            )
        if not out_path.is_file():
            raise ProviderBadOutput(
                f"{self.provider_id}: lệnh không tạo ra file {out_path}.",
                provider_id=self.provider_id,
            )
        return out_path.read_bytes()

    def fetch_to_file(self, context: Mapping[str, Any], out_path: Path) -> Path:
        """Run the command, then make sure the artifact is where it belongs."""
        context = {**context, "out": str(out_path)}
        payload = self.fetch(context)
        out_path.parent.mkdir(parents=True, exist_ok=True)
        if not out_path.is_file():
            out_path.write_bytes(payload)
        return out_path


__all__ = ["CommandAdapter"]
