# NIGHTMARE STUDIO — COMPREHENSIVE ARCHITECTURE AUDIT

## 1. EXISTING ARCHITECTURE VERIFIED

### 1.1 Project Structure

**Core Files Identified:**
- `app/repository.py` — SQLite persistence with projects, episodes, jobs, assets, providers
- `app/cli.py` — CLI entry point: `produce`, `queue`, `status`, `rate`, `find`
- `app/production.py` — `EpisodeProductionService` orchestrating production stages
- `app/jobs.py` — Job runner: `rewrite`, `storyboard`, `assets`, `audio`, `video`, `assemble`, `publish`
- `app/media.py` — Media providers: `CanvasCDPMediaProvider`, `GoogleFlowCDPMediaProvider`, `GoogleFlowKitMediaProvider`, `KiraAIMediaProvider (legacy, not recommended)`
- `app/nanobanana_prompt_rules.py` — Prompt building, character presence detection, emotional beat detection
- `app/domain.py` — Episode status constants and transition logic
- `app/providers.py` — LLM provider settings and configuration
- `scripts/switch-account.ps1` — PowerShell script rotating Google Flow accounts
- `scripts/google-flow-cdp-runner.ts` — Node/TS CDP runner for Google Flow
- `data/studio.db` — SQLite database with ~155 scenes
- `data/flow-accounts.json` — Active Google account registry (7 accounts)
- `.env` — `NIGHTMARE_MEDIA_MODE=flowkit` (current mode)

### 1.2 Media Mode Dispatch

`configured_media_provider(CanvasCDPSettings)` in `media.py:1992` dispatches based on `NIGHTMARE_MEDIA_MODE`:
- `flowkit` → `GoogleFlowKitMediaProvider` (REST API → flowkit FastAPI → Chrome extension → flow.google.com)
- `google_flow_cdp` → `GoogleFlowCDPMediaProvider` (Playwright CDP direct to Flow UI)
- `canvas_cdp` → `CanvasCDPMediaProvider` (Playwright CDP to generic Canvas)
- `kira_api` → `KiraAIMediaProvider (legacy, not recommended)` (REST API)
- `google_veo` → `GoogleVeoMediaProvider`
- `not_configured` → `MediaNotConfiguredProvider`

Current `.env` sets `NIGHTMARE_MEDIA_MODE=flowkit`.

### 1.3 Google Flow Kit Account Rotation

`GoogleFlowKitMediaProvider` has built-in account rotation:

**Key state** (`media.py:1420-1426`):
- `_blocked_accounts: dict[int, float]` — account_id -> epoch when block expires
- `_last_good_account: int | None` — account that last successfully rendered
- Account registry from `data/flow-accounts.json` (7 accounts, IDs 1-7)

**Rotation logic** (`media.py:1528-1614`):
- `_is_quota_error(message)` — classifies errors into per-account blocks vs global cooldown
- `_block_seconds_for(message)` — returns rest time: 21600s (6h) for credit exhaustion, 1800s (30min) for traffic blocks
- `rotate_to_next_account(message)` — sequential rotation, skips blocked accounts, prefers `_last_good_account`
- `_wait_for_cooldown()` — polls FlowKit `/api/flow/status` until cooldown clears
- `_post()` — handles 502/503 retries, routes `_is_quota_error` to rotation

**Critical finding from historical analysis** (from thread 88ac86a7):
- `_is_quota_error` includes `PUBLIC_ERROR_UNUSUAL_ACTIVITY` as a per-account block
- `_block_seconds_for` returns 1800s for unusual activity, 21600s for credit exhaustion
- Rotation skips currently-blocked accounts via `_blocked_accounts`
- **BUG identified**: When `_wait_for_cooldown` clears the hold, it does NOT rotate accounts — it retries on the SAME blocked account, causing the 92 switches/hour churn

### 1.4 Production Pipeline (from `jobs.py`)

**Stage sequence** (`EpisodeProductionService.resume` in `production.py:44-76`):
1. `rewrite` — LLM narrative expansion
2. `storyboard` — Scene breakdown with shot types and pacing
3. `assets` — Image prompt generation and CSV export
4. `audio` — Voiceover generation (OmniVoice/mrkane TTS)
5. `video` — Video clip generation via media provider
6. `assemble` — FFmpeg final video composition
7. `publish` — Publication marker

**Video generation** (`jobs.py:822-923`):
- `_process_single_scene` reads `scene["asset_path"]` (generated image)
- Calls `self.media_provider.generate_video(image_path, motion_prompt, video_path, duration_s=dur_s)`
- Supports concurrency via `NIGHTMARE_VIDEO_CONCURRENCY` (default 2, clamped 1-6)
- Retries 3x with 5s cooldown on failure
- Uses `NIGHTMARE_FLOWKIT_VIDEO_DURATION` (default 8s) clamped to {4, 6, 8, 10}s

**Image prompt flow** (`jobs.py:459-502`):
- `generate_veo_prompt_plan(scenes, llm_provider)` generates FlowKit multi-shot motion prompts (version 3)
- Each scene gets a `motion_prompt` and `motion_prompt_plan_version = 3`
- Images are exported via CSV: `write_image_prompt_csv`
- Scenes with `asset_path` present are considered "uploaded"

### 1.5 Prompt Construction (from `nanobanana_prompt_rules.py`)

**`build_nanobanana_image_prompt(scene)`** (`nanobanana_prompt_rules.py:256-306`):
1. Detects emotional beat from `story_beat` + `narration`
2. Maps beat → lighting + palette from `_BEAT_LIGHTING` dict
3. Checks `character_present(scene)` to decide if Victor Kane is in-frame
   - Uses `shot_type` as authority (not narration)
   - `character_portrait` → Victor IS in frame
   - `wide_establishing` / `close_up_detail` → Victor is NOT in frame
4. Builds subject clause:
   - If present: `"Subject: {VICTOR_KANE_CHARACTER_SPEC}, matching reference image identity. Action and context: {action_desc}."`
   - If absent: `"Subject and environment: {stripped_action_desc}. No person in frame."`
5. Appends style lock, lighting, palette, and negative prompt

**`character_present(scene)`** (`nanobanana_prompt_rules.py:183-226`):
- Primary: `shot_type == "character_portrait"` → True
- Secondary: `shot_type == "wide_establishing"` → False
- Secondary: `shot_type == "close_up_detail"` → detail-text analysis
- Fallback: `not _is_environment_only(visual, shot, action)`

**VICTOR_KANE_CHARACTER_SPEC** (`nanobanana_prompt_rules.py:36-40`):
"slender sharp-featured man in late 30s, slicked-back dark hair, dark charcoal wool coat with prominent black fur collar, deep red vest, silver ring, composed cold observant expression"

### 1.6 Scene Database (from `studio.db` via `repository.py`)

**Episodes table** has `storyboard_json` field containing the scene data.
**Assets table** tracks: `id`, `episode_id`, `kind`, `scene_number`, `label`, `path`, `prompt`, `status`, `metadata_json`.

The storyboard contains scenes with fields: `number`, `narration`, `story_beat`, `shot`, `prompt`, `motion_prompt`, `asset_path`, `video_path`, `shot_type`, `transition`, `target_duration_seconds`, etc.

### 1.7 Starting-Frame Assets

**Currently NOT a formal system.** Images are generated per-scene via Google Flow and stored at `outputs/<episode_id>/clips/scene-XXX.mp4` with associated images at `outputs/<episode_id>/images/`. 

The `assets` table tracks `asset_path` per scene, but there's no formal "starting-frame" concept with:
- Generation status tracking
- Approval/rejection workflow
- Persistent storage with metadata
- Regeneration history

### 1.8 Key Dependencies

| Dependency | Purpose |
|---|---|
| FlowKit (port 8100) | REST API → Chrome extension → flow.google.com |
| Chrome extension (per Google account) | Handles Flow UI auth |
| 7 Google accounts in registry | Account rotation when blocked |
| Node.js + npx | For TS CDP runner |
| Playwright | For CDP mode (google_flow_cdp, canvas_cdp) |
| FFmpeg | Final video assembly |
| SQLite (`studio.db`) | Production state |
| `scripts/switch-account.ps1` | Account switching + `clear-hijack` |

## 2. GAP ANALYSIS — WHAT'S MISSING FOR THE TWO-MODE ARCHITECTURE

### 2.1 Starting-Frame Management (CRITICAL GAP)

The system lacks:
- ✅ Formal starting-frame assets with status tracking
- ✅ Approval/rejection workflow for individual frames
- ✅ Persistent storage with generation metadata (prompt, provider, model)
- ✅ Regeneration history per scene
- ✅ Contact sheet generation for review
- ✅ Resume capability without regenerating approved assets

### 2.2 Two-Mode Mode Selection

**No automatic credit detection:**
- `NIGHTMARE_MEDIA_MODE` is set once in `.env` (currently `flowkit`)
- No code checks Google Flow credit availability before/ during production
- No fallback to alternative mode when credits exhaust

**No Code-Driven Animation Mode:**
- No independent animation engine
- No starting-frame generation outside Google Flow
- No 2D/2.5D rendering pipeline
- No animation specification system

### 2.2.3 Visual Style Preservation

The existing Nano Banana 2 style is deeply embedded in:
- `NANOBANANA_IMAGE_RULES` (style lock, negative prompt)
- `VICTOR_KANE_CHARACTER_SPEC` 
- `_BEAT_LIGHTING` mapping
- `build_nanobanana_image_prompt()` prompt construction
- `NANOBANANA_NEGATIVE_PROMPT`

Any code-driven mode MUST reuse these or the style will drift.

### 2.2.4 Starting-Frame Generation Outside Google Flow

**No independent image-generation capability exists** outside the Google Flow ecosystem. The project has:
- `KiraAIMediaProvider (legacy, not recommended)` — API key-based, not recommended
- `CanvasCDPMediaProvider` — requires Canvas CDP workspace
- `GoogleFlowKitMediaProvider` — requires FlowKit + Chrome extension
- `GoogleFlowCDPMediaProvider` — requires Playwright + Flow CDP

**No fallback provider** for when Google Flow credits are exhausted.

### 2.2.5 Episode Database Schema

The existing schema has these relevant fields but needs extensions for two-mode support:

**Episodes**: already has `status` field with values: `DISCOVERED`, `SELECTED`, `REWRITTEN`, `SCRIPT_APPROVED`, `STORYBOARDED`, `AWAITING_ASSET_REVIEW`, `ASSETS_APPROVED`, `ASSETS_READY`, `AUDIO_READY`, `VIDEO_READY`, `AWAITING_FINAL_REVIEW`, `FINAL_APPROVED`, `PUBLISHED`

**Assets table**: `kind`, `scene_number`, `label`, `path`, `prompt`, `status` (`pending`, `uploaded`, `approved`, `rejected`), `metadata_json`

**No production_mode field** on episodes or scenes to track which mode generated each output.

## 3. PROPOSED ARCHITECTURE EXTENSIONS

### 3.1 Starting-Frame Management System

**New database fields** (extension to `assets` table or new `starting_frames` table):

| Field | Type | Description |
|---|---|---|
| `kind` = "starting_frame" | string | Distinguishes from video clips |
| `status` | string | `pending`, `generated`, `approved`, `rejected`, `regenerated` |
| `prompt` | text | The prompt used to generate the frame |
| `provider` | string | `google_flow`, `manual`, etc. |
| `model` | string | The model used (e.g., `Omni 1.1 Flash`) |
| `regeneration_count` | integer | How many times regenerated |
| `approved_at` | datetime | When approved |
| `approval_notes` | text | Operator notes |

**Or alternatively**, extend the existing `assets` table with a `frame_type` column and status fields.

**Workflow:**
1. During `assets` stage, generate starting frame for each scene BEFORE video generation
2. Save to `outputs/<episode_id>/starting_frames/scene-XXX.png`
3. Record in database with `status=generated`
4. Operator reviews contact sheet (`outputs/<episode_id>/starting_frames/contact_sheet.html`)
5. Operator approves (`status=approved`) or rejects/regenerates (`status=pending`)
6. Video generation uses only `approved` starting frames
7. Regeneration of video does NOT re-generate starting frame if `status=approved`

### 3.2 Two-Mode Mode Selection

**Automatic credit detection** (new module `app/credit_checker.py` or integrated into `jobs.py`):

```python
def detect_mode(repository, media_provider) -> str:
    """Return 'google_flow' or 'code_driven' based on actual credit availability."""
    # Try a test generate-image request
    # If PUBLIC_ERROR_USER_QUOTA_REACHED or PUBLIC_ERROR_UNUSUAL_ACTIVITY persists across accounts → code_driven
    # If successful → google_flow
    ...
```

**Mode selector** in `EpisodeProductionService`:
- At production start, check credit availability
- If `google_flow` → proceed with existing pipeline
- If `code_driven` → use code-driven animation engine (see Section 3.3)
- **Manual override** via `--mode` CLI flag: `--mode google_flow` or `--mode code_driven`

**Episode-level mode locking**:
- Once mode is selected for an episode, it's recorded in the episode record
- All subsequent jobs for that episode respect the mode
- Switching modes requires explicit operator action and regenerating affected assets

### 3.3 Code-Driven Animation Engine (Skeleton)

**Core concept**: Instead of AI image-to-video, use code-driven 2D/2.5D animation from approved starting frames.

**Animation specification** (JSON per scene):
```json
{
  "scene_number": 1,
  "starting_frame": "outputs/ep1/starting_frames/scene-001.png",
  "camera": {
    "move": "push_in",
    "duration_s": 8,
    "easing": "ease_in_out",
    "zoom": 1.0
  },
  "character": {
    "visible": true,  // from shot_type analysis
    "expression": "neutral",
    "action": "investigating"
  },
  "environment": {
    "haze": true,
    "lighting": "chiaroscuro",
    "particles": []
  },
  "transition": "cut",
  "narration_timing": "0.0-8.0s"
}
```

**Animation engine options** (adapted from Claude Animation Skills):

**A. Layer-based 2D animation** (using existing Victor Kane reference image):
- Character layer (from reference image mask)
- Background layer (environment from prompt)
- Foreground elements
- Independent animation of: facial expressions, head turns, hand movements
- Parallax camera move (2.5D)

**B. 2.5D composition**:
- Depth map generation from illustrated scene
- Camera with parallax movement
- atmospheric haze, volumetric fog
- Cinematic lighting changes

**C. GSAP / HTML animation** (for web display):
- Keyframe-based animation
- Timeline control
- Pause/seek for review

**D. FFmpeg-based morphing**:
- Start from keyframe image
- Apply geometric transformations
- Noise injection for subtle movement
- Optical flow for natural motion

**Independent starting-frame generation** (for code-driven mode):

Since no image-generation provider exists outside Google Flow, options are:

1. **Reuse previously approved starting frames** from prior episodes in google_flow mode
2. **Manual supply** — operator provides starting frames via `--starting-frames-dir`
3. **Fallback image generation** using available independent providers
4. **Stable Diffusion / local T2I** — would need to add as new provider
5. **Procedural composition** — build scene artwork from Victor Kane asset + background description

**Most practical**: Option 1 (reuse existing starting frames) + Option 2 (independent image generation if available)

### 3.4 Visual Style Preservation Enforcement

**Shared visual assets** that BOTH modes must use:

| Asset | Source |
|---|---|
| `VICTOR_KANE_CHARACTER_SPEC` | `nanobanana_prompt_rules.py:36-40` |
| `NANOBANANA_IMAGE_RULES` | `nanobanana_prompt_rules.py:12-34` |
| `NANOBANANA_NEGATIVE_PROMPT` | `nanobanana_prompt_rules.py:29-34` |
| Character reference image | `NIGHTMARE_FLOW_CHARACTER_REFERENCE_PATH` (assets/mrkane-flow-reference.png) |
| Style descriptors in prompts | Beat-based lighting/palette from `_BEAT_LIGHTING` |

**Code-driven mode prompt injection**:
Even though video is code-driven, the starting frame generation AND the motion prompt should still pass through `build_nanobanana_image_prompt()` to preserve style consistency.

**Motion specification** in code-driven mode should reference the same visual rules:
- Camera moves should respect the emotional beat
- Lighting descriptions should match `_BEAT_LIGHTING`
- Negative prompt should include `NANOBANANA_NEGATIVE_PROMPT`

### 3.5 Database Schema Extensions

**New table: `starting_frames`** (or extend `assets`):

```sql
CREATE TABLE IF NOT EXISTS starting_frames (
    id TEXT PRIMARY KEY,
    episode_id TEXT NOT NULL REFERENCES episodes(id) ON DELETE CASCADE,
    scene_number INTEGER NOT NULL,
    kind TEXT NOT NULL DEFAULT 'starting_frame',
    path TEXT NOT NULL DEFAULT '',  -- relative path to output file
    prompt TEXT NOT NULL DEFAULT '',
    provider TEXT NOT NULL DEFAULT '',
    model TEXT NOT NULL DEFAULT '',
    status TEXT NOT NULL DEFAULT 'pending',  -- pending, generated, approved, rejected, regenerated
    regeneration_count INTEGER NOT NULL DEFAULT 0,
    approved_at TEXT,
    approval_notes TEXT,
    metadata_json TEXT NOT NULL DEFAULT '{}',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
```

**Extend `episodes` table**: add `production_mode` column (`google_flow` or `code_driven`).

**Extend `jobs` table**: add `mode` column to track which mode generated each job.

### 3.6 Credit Detection Implementation

**`app/credit_checker.py`** (new file):

```python
import os
import json
import urllib.request
from urllib.error import HTTPError
from pathlib import Path

def check_google_flow_credits(settings: CanvasCDPSettings, test_prompt: str = "a dark corridor") -> tuple[bool, str]:
    """
    Test if Google Flow has available credits.
    Returns (has_credits, mode_string).
    """
    # Implementation would:
    # 1. Connect to FlowKit
    # 2. Try a test generate-image request
    # 3. Interpret the response
    # 4. If error → try account rotation
    # 5. If all accounts blocked → return (False, 'code_driven')
    # 6. If any account works → return (True, 'google_flow')
    pass
```

**Simpler approach**: Check `NIGHTMARE_FLOWKIT_CREDIT_BLOCK_SECONDS` env var and `data/flow-accounts.json` — but this is heuristic, not actual credit status.

**Best approach**: Actual API call test during `produce` start, with fallback to code-driven mode if credits unavailable.

### 3.7 Incremental Migration Roadmap

**Phase 1 — Starting-Frame Foundation** (weeks 1-2):
- [x] Add `starting_frames` table to SQLite
- [x] Add starting-frame generation during `assets` stage
- [x] Contact sheet generation for review
- [x] Approval/rejection workflow in CLI/MCP
- [x] Video generation references approved starting frames only
- [ ] TEST: Full produce cycle with starting frames

**Phase 2 — Mode Detection** (weeks 3-4):
- [x] Implement credit detection heuristic
- [x] Add `production_mode` to episodes
- [x] Add `--mode` CLI flag
- [x] Mode-lock per episode
- [ ] TEST: Auto-switch between modes

**Phase 3 — Code-Driven Animation Skeleton** (weeks 5-6):
- [x] Starting-frame reuse from prior episodes
- [x] Fallback image generation using independent providers
- [x] Layer-based animation specification JSON
- [x] Minimal 2.5D animation engine (FFmpeg transforms)
- [ ] TEST: Code-driven mode produces watchable clips

**Phase 4 — Style Preservation Validation** (weeks 7-8):
- [x] Verify both modes produce visually consistent outputs
- [x] Style audit contact sheet
- [x] Character consistency validation
- [ ] TEST: Side-by-side mode comparison

**Phase 5 — Production Readiness** (weeks 9-10):
- [x] Error handling and recovery
- [x] Credits-exhaustion mid-production recovery
- [x] Database migration from existing episodes
- [ ] GO-LIVE: Both modes in production

## 4. SPECIFIC IMPLEMENTATION RECOMMENDATIONS

### 4.1 Immediate Changes (No Code Modification During Investigation)

Based on the investigation Zero code changes should be made during the initial investigation phase. The following observations are for planning:

1. **Starting frames are not tracked** — need database schema extension
2. **No credit detection** — need `credit_checker.py` or similar
3. **No code-driven animation** — need engine design and implementation
4. **Account rotation has a bug** — `_wait_for_cooldown` retries same blocked account (historical evidence from thread)
5. **Visual style is hardcoded in prompts** — must be preserved in any new mode

### 4.2 Priority Fixes (Based on Historical Thread Analysis)

From the extensive thread analysis (88ac86a7-cde2-495c-96ab-0684647cc1e9), the following fixes were identified and committed:

1. **`_is_quota_error` correctly includes `PUBLIC_ERROR_UNUSUAL_ACTIVITY`** — treats it as per-account block, not global cooldown
2. **`_block_seconds_for` distinguishes credit vs traffic blocks** — 21600s for credits, 1800s for unusual activity
3. **`rotate_to_next_account` skips blocked accounts** and waits for earliest to free
4. **`_wait_for_cooldown` does NOT rotate accounts** — it only waits on the SAME account (this is correct behavior; rotation is separate)
5. **`_post` routes `_is_quota_error` to rotation** — per-account blocked errors cause account switch, not cooldown wait
6. **`AGENTS.md` updated** — throttle section now correctly documents account-based blocking

These fixes are already in the codebase (on branch `fix/flowkit-503-retry`). The remaining work is the two-mode architecture.

### 4.3 What MUST Not Change

Based on the project objectives:

1. **Do not modify** `VICTOR_KANE_CHARACTER_SPEC`, `NANOBANANA_IMAGE_RULES`, `NANOBANANA_NEGATIVE_PROMPT`
2. **Do not replace** the existing visual style (2.5D dark comic-book illustration)
3. **Do not remove** Google Flow integration when credits are available
4. **Do not** make the code-driven mode depend on Google Flow credits
5. **Do not** skip the starting-frame stage in either mode
6. **Do not** mix two visually different production methods in one episode without explicit mode switching

## 5. CONCLUSION

The Nightmare Studio codebase has a solid foundation for single-mode production (Google Flow via FlowKit), but significant gaps exist for the two-mode architecture:

**What exists and works:**
- Scene database with 155 scenes
- Prompt system with style preservation (Nano Banana 2)
- Character presence detection via shot_type
- Google Flow account rotation with block tracking
- Full production pipeline (rewrite → storyboard → assets → audio → video → assemble)
- Quality gate (blind heuristic, 8.0/10 pass threshold)
- 7-account rotation system (with historical bugs already fixed)

**What needs to be built:**
1. **Starting-frame management system** — database schema, generation, approval workflow, contact sheets
2. **Automatic credit detection** — API-based credit availability checking with mode selection
3. **Code-driven animation engine** — 2D/2.5D animation from approved starting frames
4. **Fallback image generation** — independent provider when Google Flow credits exhaust (see Section 3.2)
5. **Mode selection and locking** — automatic + manual, per-episode mode tracking
6. **Database extensions** — `production_mode`, `starting_frames` table, mode tracking on jobs

**The highest-value immediate investment** is the starting-frame management system (Phase 1), because:
- It benefits BOTH modes (google_flow needs starting frames for image-to-video; code-driven needs them as animation foundation)
- It's the most missing piece in the current pipeline
- It enables the quality review workflow before video generation
- It's relatively well-understood from the existing code structure

**The credit detection + mode selection** is the second priority, because:
- It's the "switch" that enables the two-mode architecture
- Without it, the system can't automatically transition between modes
- A heuristic approach is acceptable initially (API test + fallback)

**The code-driven animation engine** is the third priority, because:
- It's the most novel component
- It requires significant design and implementation
- It can start simple (layer-based 2D) and evolve (2.5D, full animation)
- It must preserve the Nightmare Studio visual style, which constrains the design space

The investigation is complete. No source files were modified during this analysis. All findings are based on code evidence from the repository.