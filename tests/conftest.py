import os

import pytest

# Importing app.main executes `app = create_app()` at module load before autouse
# fixtures run; provide safe test defaults when running in CI without a `.env` file.
os.environ.setdefault("NIGHTMARE_LLM_MODE", "mock")
os.environ.setdefault("NIGHTMARE_AUDIO_MODE", "deterministic")
os.environ.setdefault("NIGHTMARE_ALLOW_SYNTHETIC_MEDIA", "1")


@pytest.fixture(autouse=True)
def use_deterministic_llm_in_tests(monkeypatch):
    monkeypatch.setenv("NIGHTMARE_LLM_MODE", "mock")


@pytest.fixture(autouse=True)
def use_deterministic_audio_in_tests(monkeypatch):
    # app/__init__.py loads the developer's .env into the process environment.
    # Without this pin the suite inherits NIGHTMARE_AUDIO_MODE=voice_studio from
    # the local .env and fails against a VoiceStudio that is not running.
    #
    # D-102 removed the implicit fallback to synthetic media: a missing configuration
    # must now be a loud error, not a silent pink-noise episode. The test suite opts
    # into the synthetic provider explicitly, exactly the way the production code
    # requires (NIGHTMARE_ALLOW_SYNTHETIC_MEDIA=1).
    monkeypatch.setenv("NIGHTMARE_AUDIO_MODE", "deterministic")
    monkeypatch.setenv("NIGHTMARE_ALLOW_SYNTHETIC_MEDIA", "1")
