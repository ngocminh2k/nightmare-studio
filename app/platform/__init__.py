"""Platform layer (v2 architecture): config-as-data, rules engine, providers, scheduler.

`config/` is the source of truth for content policy; code only evaluates it (D-96).
"""

from .config_loader import (
    ADAPTER_KINDS,
    RULE_OPS,
    SEVERITIES,
    ConfigError,
    ProviderSpec,
    RuleSpec,
    StudioConfig,
    clear_config_cache,
    default_config_root,
    load_config,
)
from .contracts import (
    ImageProvider,
    Publisher,
    TtsProvider,
    VideoProvider,
)
from .health import CircuitBreaker, cooldown_seconds_for, probe
from .registry import ProviderRegistry, ResolvedRoute
from .rules import Decision, Finding, Policy, RuleSet
from .tts import (
    Chunker,
    PostProcessor,
    TtsCache,
    TtsRequest,
    TtsService,
    VoiceRegistry,
    VoiceSpec,
)

__all__ = [
    "ADAPTER_KINDS",
    "RULE_OPS",
    "SEVERITIES",
    "Chunker",
    "CircuitBreaker",
    "ConfigError",
    "Decision",
    "Finding",
    "ImageProvider",
    "Policy",
    "PostProcessor",
    "ProviderRegistry",
    "ProviderSpec",
    "Publisher",
    "ResolvedRoute",
    "RuleSet",
    "RuleSpec",
    "StudioConfig",
    "TtsCache",
    "TtsProvider",
    "TtsRequest",
    "TtsService",
    "VideoProvider",
    "VoiceRegistry",
    "VoiceSpec",
    "clear_config_cache",
    "cooldown_seconds_for",
    "default_config_root",
    "load_config",
    "probe",
]
