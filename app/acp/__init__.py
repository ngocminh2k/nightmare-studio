"""ACP UI Host layer for Nightmare Studio Mode B v2.

Strictly isolated from Studio Core (`app/jobs.py`, `app/mode_b.py`,
`app/mode_c_pipeline.py`, `app/production.py` must NEVER import `app.acp`).
Serves the local interactive `/studio` Split-View UI over REST + SSE while
driving the unmodified `agy acp` CLI via stdio JSON-RPC 2.0.
"""

from .manager import AcpSessionManager
from .router import create_acp_router

__all__ = ["AcpSessionManager", "create_acp_router"]
