"""Async stdio JSON-RPC 2.0 subprocess transport for unmodified `agy acp`."""

from __future__ import annotations

import asyncio
import json
import logging
import shutil
from pathlib import Path
from typing import Any, Awaitable, Callable, Protocol

LOGGER = logging.getLogger("nightmare_studio.acp")

NotificationHandler = Callable[[str, dict[str, Any]], Awaitable[None]]
RequestHandler = Callable[[Any, str, dict[str, Any]], Awaitable[dict[str, Any]]]


class AcpTransport(Protocol):
    """Minimal transport interface shared by live `agy acp` subprocesses and test fakes."""

    async def start(
        self,
        *,
        on_notification: NotificationHandler,
        on_request: RequestHandler,
        on_exit: Callable[[int | None], Awaitable[None]],
    ) -> None: ...

    async def send_request(
        self, method: str, message: dict[str, Any], *, timeout_s: float = 120.0
    ) -> dict[str, Any]: ...

    async def send_notification(self, message: dict[str, Any]) -> None: ...

    async def close(self) -> None: ...


def resolve_agy_binary() -> str | None:
    """Locate the installed unmodified `agy` CLI binary on PATH."""
    return shutil.which("agy") or shutil.which("agy.exe")


class SubprocessAcpTransport:
    """Drives unmodified `agy acp --stdio` via newline-delimited JSON-RPC over stdin/stdout."""

    def __init__(
        self,
        *,
        workspace_root: Path,
        agy_binary: str | None = None,
        extra_args: tuple[str, ...] = (),
    ) -> None:
        self.workspace_root = workspace_root
        self.agy_binary = agy_binary or resolve_agy_binary() or "agy"
        self.extra_args = extra_args
        self._proc: asyncio.subprocess.Process | None = None
        self._reader_task: asyncio.Task[None] | None = None
        self._stderr_task: asyncio.Task[None] | None = None
        self._pending: dict[Any, asyncio.Future[dict[str, Any]]] = {}
        self._write_lock = asyncio.Lock()
        self._on_notification: NotificationHandler | None = None
        self._on_request: RequestHandler | None = None
        self._on_exit: Callable[[int | None], Awaitable[None]] | None = None
        self._closed = False

    async def start(
        self,
        *,
        on_notification: NotificationHandler,
        on_request: RequestHandler,
        on_exit: Callable[[int | None], Awaitable[None]],
    ) -> None:
        self._on_notification = on_notification
        self._on_request = on_request
        self._on_exit = on_exit
        argv = [
            self.agy_binary,
            "acp",
            "--stdio",
            "--add-dir",
            str(self.workspace_root),
            *self.extra_args,
        ]
        self._proc = await asyncio.create_subprocess_exec(
            *argv,
            cwd=str(self.workspace_root),
            stdin=asyncio.subprocess.PIPE,
            stdout=asyncio.subprocess.PIPE,
            stderr=asyncio.subprocess.PIPE,
            limit=4 * 1024 * 1024,
        )
        self._reader_task = asyncio.create_task(self._read_stdout_loop())
        self._stderr_task = asyncio.create_task(self._drain_stderr_loop())

    async def _write_json(self, message: dict[str, Any]) -> None:
        if not self._proc or not self._proc.stdin:
            raise RuntimeError("ACP subprocess is not running")
        line = (json.dumps(message, ensure_ascii=False) + "\n").encode("utf-8")
        async with self._write_lock:
            self._proc.stdin.write(line)
            await self._proc.stdin.drain()

    async def send_request(self, method: str, message: dict[str, Any], *, timeout_s: float = 300.0) -> dict[str, Any]:
        req_id = message.get("id")
        if req_id is None:
            raise ValueError(f"JSON-RPC request for {method} must include an 'id'")
        loop = asyncio.get_running_loop()
        fut: asyncio.Future[dict[str, Any]] = loop.create_future()
        self._pending[req_id] = fut
        try:
            await self._write_json(message)
            return await asyncio.wait_for(fut, timeout=timeout_s)
        finally:
            self._pending.pop(req_id, None)

    async def send_notification(self, message: dict[str, Any]) -> None:
        await self._write_json(message)

    async def _read_stdout_loop(self) -> None:
        assert self._proc is not None and self._proc.stdout is not None
        try:
            while True:
                raw = await self._proc.stdout.readline()
                if not raw:
                    break
                line = raw.decode("utf-8", errors="replace").strip()
                if not line or not line.startswith("{"):
                    continue
                try:
                    msg = json.loads(line)
                except json.JSONDecodeError:
                    LOGGER.debug("Ignoring non-JSON line from agy acp: %s", line[:120])
                    continue
                await self._handle_incoming(msg)
        finally:
            rc = await self._proc.wait()
            for fut in list(self._pending.values()):
                if not fut.done():
                    fut.set_exception(RuntimeError(f"agy acp exited with code {rc}"))
            self._pending.clear()
            if self._on_exit and not self._closed:
                await self._on_exit(rc)

    async def _drain_stderr_loop(self) -> None:
        assert self._proc is not None and self._proc.stderr is not None
        while True:
            raw = await self._proc.stderr.readline()
            if not raw:
                break
            LOGGER.debug("agy acp stderr: %s", raw.decode("utf-8", errors="replace").rstrip())

    async def _handle_incoming(self, msg: dict[str, Any]) -> None:
        has_method = "method" in msg
        has_id = "id" in msg and msg["id"] is not None

        if has_id and not has_method:
            fut = self._pending.get(msg["id"])
            if fut and not fut.done():
                if "error" in msg:
                    err = msg["error"]
                    fut.set_exception(RuntimeError(f"ACP error {err.get('code')}: {err.get('message')}"))
                else:
                    fut.set_result(dict(msg.get("result") or {}))
            return

        if has_method and has_id and self._on_request:
            reply = await self._on_request(msg["id"], str(msg["method"]), dict(msg.get("params") or {}))
            await self._write_json(reply)
            return

        if has_method and not has_id and self._on_notification:
            await self._on_notification(str(msg["method"]), dict(msg.get("params") or {}))

    async def close(self) -> None:
        self._closed = True
        if self._proc:
            if self._proc.stdin:
                try:
                    self._proc.stdin.close()
                except Exception:
                    pass
            try:
                await asyncio.wait_for(self._proc.wait(), timeout=3.0)
            except asyncio.TimeoutError:
                self._proc.terminate()
                try:
                    await asyncio.wait_for(self._proc.wait(), timeout=2.0)
                except asyncio.TimeoutError:
                    self._proc.kill()
        for task in (self._reader_task, self._stderr_task):
            if task and not task.done():
                task.cancel()
