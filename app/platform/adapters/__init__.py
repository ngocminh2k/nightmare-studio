"""Adapter kinds (D-101).

Code has exactly **three** adapter kinds.  A new vendor is a YAML block, never a
class:

``openai_compatible``
    POST JSON → bytes.  The most common shape (VoiceStudio, OpenAI, LM Studio…).
``http_json``
    POST JSON → JSON, read the result through a JSON pointer, optionally
    submit/poll for asynchronous services.
``command``
    Local CLI: an argv list with placeholders, **never** a shell string.
``gemini``
    Gemini API **trực tiếp** (Mode C): Interactions API + JSON theo schema + ảnh base64.
``router_text``
    LLM **text** qua 9Router (OpenAI-compatible): text thuần + JSON ép bằng prompt.
"""

from .command import CommandAdapter
from .gemini import GeminiAdapter
from .http_json import HttpJsonAdapter
from .openai_compatible import OpenAICompatibleAdapter
from .router_text import RouterTextAdapter

#: kind → adapter class
ADAPTER_CLASSES = {
    "openai_compatible": OpenAICompatibleAdapter,
    "http_json": HttpJsonAdapter,
    "command": CommandAdapter,
    "gemini": GeminiAdapter,
    "router_text": RouterTextAdapter,
}

__all__ = [
    "ADAPTER_CLASSES",
    "CommandAdapter",
    "GeminiAdapter",
    "HttpJsonAdapter",
    "OpenAICompatibleAdapter",
    "RouterTextAdapter",
]
