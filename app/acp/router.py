"""FastAPI router exposing the local-only Orchestrator ACP Workspace API (`/api/acp/*`)."""

from __future__ import annotations

import json
from typing import Any, Callable

from fastapi import APIRouter, HTTPException, Query, Request
from fastapi.responses import StreamingResponse
from pydantic import BaseModel, Field

from .manager import AcpSessionManager


class CreateSessionInput(BaseModel):
    project_id: str | None = None
    episode_id: str | None = None
    title: str = "Orchestrator — Mode B v2"
    model: str = ""
    approval_policy: str = "trusted_studio"


class PromptInput(BaseModel):
    text: str = Field(..., min_length=1)
    include_context: bool = True


class PermissionReplyInput(BaseModel):
    request_id: str = Field(..., min_length=1)
    decision: str = Field(..., pattern="^(allow_once|allow_session|deny)$")


def _sse_frame(event: str, data: dict[str, Any], *, event_id: int | None = None) -> str:
    lines: list[str] = []
    if event_id is not None:
        lines.append(f"id: {event_id}")
    lines.append(f"event: {event}")
    lines.append(f"data: {json.dumps(data, ensure_ascii=False, default=str)}")
    return "\n".join(lines) + "\n\n"


def create_acp_router(get_manager: Callable[[], AcpSessionManager]) -> APIRouter:
    router = APIRouter(prefix="/api/acp", tags=["acp"])

    @router.get("/health")
    async def acp_health() -> dict[str, Any]:
        return get_manager().health()

    @router.get("/sessions")
    async def list_sessions(
        episode_id: str | None = Query(default=None),
        status: str | None = Query(default=None),
        limit: int = Query(default=30, ge=1, le=200),
    ) -> dict[str, Any]:
        mgr = get_manager()
        items = mgr.repository.list_acp_sessions(episode_id=episode_id, status=status, limit=limit)
        live_ids = set(mgr.health()["live_session_ids"])
        return {
            "sessions": [{**item, "live": item["id"] in live_ids} for item in items],
            "total": len(items),
        }

    @router.post("/sessions", status_code=201)
    async def create_session(payload: CreateSessionInput) -> dict[str, Any]:
        mgr = get_manager()
        try:
            session = await mgr.create_session(
                project_id=payload.project_id,
                episode_id=payload.episode_id,
                title=payload.title,
                model=payload.model,
                approval_policy=payload.approval_policy,
            )
            return {"session": {**session, "live": True}}
        except ValueError as exc:
            raise HTTPException(status_code=422, detail=str(exc)) from exc
        except Exception as exc:
            raise HTTPException(status_code=503, detail=f"Failed to start agy acp session: {exc}") from exc

    @router.get("/sessions/{session_id}")
    async def get_session(session_id: str) -> dict[str, Any]:
        mgr = get_manager()
        session = mgr.repository.get_acp_session(session_id)
        if not session:
            raise HTTPException(status_code=404, detail="ACP session not found")
        live_ids = set(mgr.health()["live_session_ids"])
        events = mgr.repository.list_acp_events(session_id, after_seq=0, limit=500)
        return {"session": {**session, "live": session_id in live_ids}, "events": events}

    @router.get("/sessions/{session_id}/events")
    async def stream_session_events(
        session_id: str,
        request: Request,
        after_seq: int = Query(default=0, ge=0),
        max_events: int | None = Query(default=None, ge=1, le=1000),
    ) -> StreamingResponse:
        mgr = get_manager()
        if not mgr.repository.get_acp_session(session_id):
            raise HTTPException(status_code=404, detail="ACP session not found")
        cursor = after_seq
        last_id = request.headers.get("last-event-id", "").strip()
        if last_id.isdigit():
            cursor = max(cursor, int(last_id))

        async def _generate():
            async for ev in mgr.stream_events(session_id, after_seq=cursor, max_events=max_events):
                if ev.get("type") == "heartbeat":
                    yield ": keep-alive\n\n"
                    continue
                yield _sse_frame(str(ev["type"]), ev, event_id=int(ev["seq"]))

        return StreamingResponse(
            _generate(),
            media_type="text/event-stream",
            headers={"Cache-Control": "no-cache", "X-Accel-Buffering": "no"},
        )

    @router.post("/sessions/{session_id}/prompt", status_code=202)
    async def send_prompt(session_id: str, payload: PromptInput) -> dict[str, Any]:
        mgr = get_manager()
        try:
            return await mgr.send_prompt(session_id, payload.text, include_context=payload.include_context)
        except ValueError as exc:
            raise HTTPException(status_code=404, detail=str(exc)) from exc
        except RuntimeError as exc:
            raise HTTPException(status_code=409, detail=str(exc)) from exc

    @router.post("/sessions/{session_id}/permission")
    async def reply_permission(session_id: str, payload: PermissionReplyInput) -> dict[str, Any]:
        mgr = get_manager()
        try:
            return mgr.respond_permission(session_id, payload.request_id, payload.decision)
        except ValueError as exc:
            raise HTTPException(status_code=404, detail=str(exc)) from exc

    @router.post("/sessions/{session_id}/cancel")
    async def cancel_turn(session_id: str) -> dict[str, Any]:
        mgr = get_manager()
        try:
            return await mgr.cancel_turn(session_id)
        except ValueError as exc:
            raise HTTPException(status_code=404, detail=str(exc)) from exc

    @router.delete("/sessions/{session_id}")
    async def close_session(session_id: str) -> dict[str, Any]:
        return await get_manager().close_session(session_id)

    return router
