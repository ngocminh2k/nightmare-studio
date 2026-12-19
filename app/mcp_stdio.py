"""Stdio JSON-RPC 2.0 MCP server entrypoint (`python -m app.mcp_stdio`).

Allows ACP clients (such as `agy acp`) to attach Nightmare Studio MCP tools
directly over stdio without requiring a separate HTTP bridge process, while
sharing the exact same tool registry and dispatcher as :mod:`app.mcp_server`.
"""

from __future__ import annotations

import asyncio
import json
import sys
from typing import TextIO

from . import mcp_server


async def _handle_line(line: str) -> str | None:
    text = line.strip()
    if not text:
        return None
    try:
        message = json.loads(text)
    except json.JSONDecodeError as exc:
        return json.dumps(
            {
                "jsonrpc": "2.0",
                "id": None,
                "error": {"code": -32700, "message": f"Parse error: {exc}"},
            },
            ensure_ascii=False,
        )
    response, _session_id = await mcp_server.handle_mcp_jsonrpc(message)
    if response is None:
        return None
    return json.dumps(response, ensure_ascii=False)


def run_stdio(stdin: TextIO | None = None, stdout: TextIO | None = None) -> None:
    """Process NDJSON MCP JSON-RPC requests from ``stdin`` until EOF."""
    in_stream = stdin or sys.stdin
    out_stream = stdout or sys.stdout
    loop = asyncio.new_event_loop()
    try:
        for raw_line in in_stream:
            reply = loop.run_until_complete(_handle_line(raw_line))
            if reply is not None:
                out_stream.write(reply + "\n")
                out_stream.flush()
    finally:
        loop.close()


if __name__ == "__main__":
    run_stdio()
