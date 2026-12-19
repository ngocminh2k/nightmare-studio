"""Session manager bridging Nightmare Studio UI (REST + SSE) to `agy acp` Orchestrator sessions."""

from __future__ import annotations

import asyncio
import logging
import uuid
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any, AsyncIterator, Callable

from ..repository import StudioRepository
from .process import AcpTransport, SubprocessAcpTransport, resolve_agy_binary
from .protocol import (
    build_initialize,
    build_permission_reply,
    build_session_cancel,
    build_session_new,
    build_session_prompt,
    normalize_session_update,
    pick_option_id,
    should_auto_approve,
)

LOGGER = logging.getLogger("nightmare_studio.acp")

TransportFactory = Callable[[], AcpTransport]


@dataclass
class _LiveSession:
    session_id: str
    acp_session_id: str
    approval_policy: str
    transport: AcpTransport
    next_req_id: int = 10
    active_turn_id: str = ""
    turn_task: asyncio.Task[None] | None = None
    subscribers: set[asyncio.Queue[dict[str, Any]]] = field(default_factory=set)
    pending_permissions: dict[str, tuple[asyncio.Future[str | None], list[dict[str, Any]]]] = field(
        default_factory=dict
    )

    def alloc_id(self) -> int:
        val = self.next_req_id
        self.next_req_id += 1
        return val


def _orchestrator_preamble(repo: StudioRepository, *, project_id: str | None, episode_id: str | None) -> str:
    """Build compact initial context pointer so Orchestrator stays grounded in Mode B v2."""
    lines = [
        "Bạn đang chạy trong Nightmare Studio Mode B v2 với vai trò Orchestrator duy nhất.",
        "Đọc `.agents/agents/orchestrator.md` và tự điều phối 7 subagent trong `.agents/agents/*.md` qua `invoke_subagent`.",
        "Mọi dữ liệu studio đi qua MCP `nightmare-studio` (`http://127.0.0.1:8200/mcp`).",
    ]
    if project_id:
        proj = repo.get_project(project_id)
        if proj:
            lines.append(f"Project đang chọn: {proj['name']} (`project_id={project_id}`).")
    if episode_id:
        ep = repo.get_episode(episode_id)
        if ep:
            lines.append(
                f"Episode đang chọn: {ep['title']} (`episode_id={episode_id}`, mode={ep.get('production_mode')}, status={ep.get('status')})."
            )
    return "\n".join(lines)


class AcpSessionManager:
    """Manages local interactive Orchestrator ACP sessions backed by SQLite event logs."""

    def __init__(
        self,
        repository: StudioRepository,
        *,
        workspace_root: Path | None = None,
        mcp_url: str = "http://127.0.0.1:8200/mcp",
        transport_factory: TransportFactory | None = None,
    ) -> None:
        self.repository = repository
        self.workspace_root = (workspace_root or Path(__file__).resolve().parents[2]).resolve()
        self.mcp_url = mcp_url
        self._transport_factory = transport_factory or (
            lambda: SubprocessAcpTransport(workspace_root=self.workspace_root)
        )
        self._live: dict[str, _LiveSession] = {}

    def health(self) -> dict[str, Any]:
        agy_path = resolve_agy_binary()
        agents_dir = self.workspace_root / ".agents" / "agents"
        discovered = sorted(p.stem for p in agents_dir.glob("*.md")) if agents_dir.is_dir() else []
        return {
            "agy_installed": bool(agy_path),
            "agy_path": agy_path or "",
            "mcp_url": self.mcp_url,
            "agents_discovered": discovered,
            "active_sessions": len(self._live),
            "live_session_ids": sorted(self._live.keys()),
        }

    def _emit(self, session_id: str, event_type: str, payload: dict[str, Any], *, turn_id: str = "") -> dict[str, Any]:
        event = self.repository.append_acp_event(session_id, event_type, payload, turn_id=turn_id)
        live = self._live.get(session_id)
        if live:
            for queue in list(live.subscribers):
                try:
                    queue.put_nowait(event)
                except asyncio.QueueFull:
                    pass
        return event

    async def create_session(
        self,
        *,
        project_id: str | None = None,
        episode_id: str | None = None,
        title: str = "Orchestrator — Mode B v2",
        model: str = "",
        approval_policy: str = "trusted_studio",
    ) -> dict[str, Any]:
        record = self.repository.create_acp_session(
            project_id=project_id,
            episode_id=episode_id,
            role="orchestrator",
            title=title,
            model=model,
            approval_policy=approval_policy,
        )
        sid = str(record["id"])
        transport = self._transport_factory()
        live = _LiveSession(
            session_id=sid,
            acp_session_id="",
            approval_policy=str(record["approval_policy"]),
            transport=transport,
        )
        self._live[sid] = live

        async def _on_notification(method: str, params: dict[str, Any]) -> None:
            if method == "session/update":
                ev_type, ev_payload = normalize_session_update(params)
                self._emit(sid, ev_type, ev_payload, turn_id=live.active_turn_id)

        async def _on_request(req_id: Any, method: str, params: dict[str, Any]) -> dict[str, Any]:
            if method != "session/request_permission":
                return {
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "error": {"code": -32601, "message": f"Unsupported client method: {method}"},
                }
            auto_opt = should_auto_approve(params, live.approval_policy, workspace_root=self.workspace_root)
            if auto_opt:
                self._emit(
                    sid,
                    "permission.resolved",
                    {
                        "request_id": str(req_id),
                        "decision": "auto_approved",
                        "option_id": auto_opt,
                        "policy": live.approval_policy,
                    },
                    turn_id=live.active_turn_id,
                )
                return build_permission_reply(req_id, auto_opt)

            perm_id = str(req_id)
            options = [dict(o) for o in (params.get("options") or []) if isinstance(o, dict)]
            loop = asyncio.get_running_loop()
            fut: asyncio.Future[str | None] = loop.create_future()
            live.pending_permissions[perm_id] = (fut, options)
            tool_call = params.get("toolCall") if isinstance(params.get("toolCall"), dict) else {}
            self._emit(
                sid,
                "permission.requested",
                {
                    "request_id": perm_id,
                    "title": str(tool_call.get("title") or params.get("title") or "Tool approval"),
                    "kind": str(tool_call.get("kind") or "other"),
                    "options": options,
                    "details": tool_call,
                },
                turn_id=live.active_turn_id,
            )
            try:
                chosen = await fut
            finally:
                live.pending_permissions.pop(perm_id, None)
            return build_permission_reply(req_id, chosen)

        async def _on_exit(code: int | None) -> None:
            self.repository.update_acp_session(sid, status="closed")
            self._emit(sid, "session.closed", {"reason": "process_exited", "exit_code": code})
            self._live.pop(sid, None)

        try:
            await transport.start(on_notification=_on_notification, on_request=_on_request, on_exit=_on_exit)
            await transport.send_request("initialize", build_initialize(1), timeout_s=30.0)
            sess_res = await transport.send_request(
                "session/new",
                build_session_new(2, cwd=str(self.workspace_root), mcp_url=self.mcp_url),
                timeout_s=90.0,
            )
            acp_sid = str(sess_res.get("sessionId") or sess_res.get("session_id") or "")
            live.acp_session_id = acp_sid
            updated = self.repository.update_acp_session(sid, acp_session_id=acp_sid, status="ready")
            self._emit(
                sid,
                "session.ready",
                {
                    "acp_session_id": acp_sid,
                    "role": "orchestrator",
                    "episode_id": episode_id or "",
                    "project_id": project_id or "",
                    "approval_policy": live.approval_policy,
                    "mcp_servers": ["nightmare-studio"],
                },
            )
            return updated or record
        except Exception as exc:
            self.repository.update_acp_session(sid, status="error")
            self._emit(sid, "session.error", {"code": "INIT_FAILED", "message": str(exc), "recoverable": False})
            self._live.pop(sid, None)
            await transport.close()
            raise

    async def send_prompt(self, session_id: str, text: str, *, include_context: bool = False) -> dict[str, Any]:
        live = self._live.get(session_id)
        if not live:
            raise ValueError(f"ACP session {session_id!r} is not live; create a new session first")
        if live.turn_task and not live.turn_task.done():
            raise RuntimeError(f"ACP session {session_id!r} already has a running turn")

        cleaned = str(text or "").strip()
        if not cleaned:
            raise ValueError("Prompt text cannot be empty")

        session_row = self.repository.get_acp_session(session_id) or {}
        final_prompt = cleaned
        if include_context:
            preamble = _orchestrator_preamble(
                self.repository,
                project_id=session_row.get("project_id"),
                episode_id=session_row.get("episode_id"),
            )
            final_prompt = f"{preamble}\n\n---\nYêu cầu của PO:\n{cleaned}"

        turn_id = f"turn_{uuid.uuid4().hex[:10]}"
        live.active_turn_id = turn_id
        self.repository.update_acp_session(session_id, status="running")
        self._emit(session_id, "turn.started", {"turn_id": turn_id, "user_text": cleaned}, turn_id=turn_id)

        async def _run_turn() -> None:
            try:
                res = await live.transport.send_request(
                    "session/prompt",
                    build_session_prompt(live.alloc_id(), live.acp_session_id, final_prompt),
                    timeout_s=1800.0,
                )
                stop_reason = str(res.get("stopReason") or res.get("stop_reason") or "end_turn")
                self.repository.update_acp_session(session_id, status="ready")
                self._emit(
                    session_id,
                    "turn.completed",
                    {"turn_id": turn_id, "stop_reason": stop_reason},
                    turn_id=turn_id,
                )
            except asyncio.CancelledError:
                self.repository.update_acp_session(session_id, status="ready")
                self._emit(
                    session_id,
                    "turn.completed",
                    {"turn_id": turn_id, "stop_reason": "cancelled"},
                    turn_id=turn_id,
                )
            except Exception as exc:
                self.repository.update_acp_session(session_id, status="ready")
                self._emit(
                    session_id,
                    "session.error",
                    {"code": "TURN_FAILED", "message": str(exc), "recoverable": True},
                    turn_id=turn_id,
                )
            finally:
                if live.active_turn_id == turn_id:
                    live.active_turn_id = ""

        live.turn_task = asyncio.create_task(_run_turn())
        return {"session_id": session_id, "turn_id": turn_id, "status": "running"}

    def respond_permission(self, session_id: str, request_id: str, decision: str) -> dict[str, Any]:
        live = self._live.get(session_id)
        if not live:
            raise ValueError(f"ACP session {session_id!r} is not live")
        entry = live.pending_permissions.get(str(request_id))
        if not entry:
            raise ValueError(f"No pending permission request {request_id!r}")
        fut, options = entry
        option_id = pick_option_id(options, decision)
        if not fut.done():
            fut.set_result(option_id)
        self._emit(
            session_id,
            "permission.resolved",
            {"request_id": str(request_id), "decision": decision, "option_id": option_id or "", "resolved_by": "user"},
            turn_id=live.active_turn_id,
        )
        return {"ok": True, "request_id": str(request_id), "decision": decision}

    async def cancel_turn(self, session_id: str) -> dict[str, Any]:
        live = self._live.get(session_id)
        if not live:
            raise ValueError(f"ACP session {session_id!r} is not live")
        await live.transport.send_notification(build_session_cancel(live.acp_session_id))
        if live.turn_task and not live.turn_task.done():
            live.turn_task.cancel()
        return {"session_id": session_id, "cancelled": True}

    async def close_session(self, session_id: str) -> dict[str, Any]:
        live = self._live.pop(session_id, None)
        if live:
            if live.turn_task and not live.turn_task.done():
                live.turn_task.cancel()
            for fut, _opts in list(live.pending_permissions.values()):
                if not fut.done():
                    fut.set_result(None)
            await live.transport.close()
        self.repository.update_acp_session(session_id, status="closed")
        self._emit(session_id, "session.closed", {"reason": "user_closed"})
        return {"session_id": session_id, "closed": True}

    async def shutdown_all(self) -> None:
        for sid in list(self._live.keys()):
            await self.close_session(sid)

    async def stream_events(
        self,
        session_id: str,
        *,
        after_seq: int = 0,
        heartbeat_seconds: float = 15.0,
        max_events: int | None = None,
    ) -> AsyncIterator[dict[str, Any]]:
        """Yield historical events after ``after_seq`` then live events until closed."""
        emitted = 0
        last_seq = max(0, int(after_seq))
        history = self.repository.list_acp_events(session_id, after_seq=last_seq)
        for ev in history:
            last_seq = max(last_seq, int(ev["seq"]))
            yield ev
            emitted += 1
            if max_events is not None and emitted >= max_events:
                return

        live = self._live.get(session_id)
        if not live:
            return

        queue: asyncio.Queue[dict[str, Any]] = asyncio.Queue(maxsize=256)
        live.subscribers.add(queue)
        try:
            while session_id in self._live:
                try:
                    ev = await asyncio.wait_for(queue.get(), timeout=heartbeat_seconds)
                except asyncio.TimeoutError:
                    yield {"type": "heartbeat", "seq": last_seq, "payload": {}}
                    continue
                if int(ev["seq"]) <= last_seq:
                    continue
                last_seq = int(ev["seq"])
                yield ev
                emitted += 1
                if max_events is not None and emitted >= max_events:
                    return
                if ev.get("type") == "session.closed":
                    return
        finally:
            live.subscribers.discard(queue)
