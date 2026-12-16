# Design System: Nightmare Studio Control Desk

Generated following Google Labs `taste-design` (`google-labs-code/stitch-skills`).

## 1. Visual Theme & Atmosphere
A calibrated, cockpit-dense broadcast production studio interface (Density 7/10, Variance 5/10, Motion 4/10). The atmosphere is restrained, clinical darkroom editing desk — crisp dark Zinc-Charcoal surfaces, sharp hairline dividers, tactile controls, and zero distracting clutter so video masters, thumbnails, QC frames, and long-form scripts take center stage.

## 2. Color Palette & Roles
- **Darkroom Charcoal** (`#0D0E11`) — Primary viewport canvas (never pure `#000000`)
- **Editing Surface** (`#14161B`) — Primary panel & workspace container fill
- **Elevated Slate** (`#1B1E26`) — Interactive controls, active tabs, script reader & inset blocks
- **Hairline Border** (`#282D3A`) — 1px structural dividers and subtle surface containment
- **Crisp Alabaster** (`#F1F3F7`) — Primary text and display headings
- **Cool Ash** (`#9299A8`) — Secondary metadata, labels, timestamps, muted captions
- **Lantern Amber** (`#D89A48`) — Single calibrated primary accent (saturation < 70%) for primary CTAs, active tabs, focus rings, and review indicators
- **Signal Emerald** (`#4FB57E`) — Verified/submitted/published positive states only
- **Signal Crimson** (`#DF6B63`) — Failed/rejected/error states only

## 3. Typography Rules
- **Display & UI Body**: `Be Vietnam Pro` (`latin` + `vietnamese` subsets) — crisp native Vietnamese diacritic rendering across all weights (`400`, `500`, `600`, `700`). Tight heading tracking (`-0.02em`), relaxed body leading (`1.55`).
- **Monospace Data**: `JetBrains Mono` (`latin` + `vietnamese` subsets) — tabular numbers (`font-variant-numeric: tabular-nums`), scene counts, durations, timestamps, scores, and file paths.
- **Banned**: `Georgia`, `Times New Roman`, `Inter`, generic unsubsetted system serifs (serifs are strictly banned in this dashboard UI).

## 4. Component Stylings
- **Buttons**: Flat, tactile `translateY(1px)` active feedback, zero neon outer glow, minimum `36px` desktop / `44px` mobile height.
- **Tabs**: Horizontal segmented underline/pill bar used to eliminate vertical scroll bloat; only one detailed workspace panel mounts at a time.
- **Script Reader**: Dedicated generous reading surface (`min-height: 440px`, `max-width: 74ch` prose line length, `1.75` line-height, copy-to-clipboard action) — never a cramped 3-line `<textarea>`.
- **Media Cards**: Strictly constrained `aspect-ratio: 16/9` with `object-fit: cover`, `min-width: 0` on every grid child to guarantee zero horizontal overflow.

## 5. Layout Principles
- Max container width `1440px`, centered with responsive padding (`16px` to `32px`).
- Asymmetric Split Workspace (`1.45fr : 1fr`) above the fold on `/review` so video playback, thumbnails, QC score, and Acting Director summary are all visible immediately without scrolling.
- Strict `min-width: 0` on all grid/flex descendants and `max-width: 100%` on all `<select>`, `<img>`, `<video>`, and `<code>` elements.
- Single-column collapse below `960px`. Zero horizontal scroll at any viewport width.

## 6. Motion & Interaction
- Hardware-accelerated `transform` and `opacity` transitions only (`140ms cubic-bezier(0.2, 0.8, 0.2, 1)`).
- Subtle focus rings (`2px solid #D89A48`, `outline-offset: 2px`).

## 7. Anti-Patterns (Banned)
- No Georgia / Times New Roman serif fonts on Vietnamese text.
- No pure black `#000000`, no neon purple glows, no emojis in UI chrome.
- No 3-line `<textarea>` for 3,000-word scripts.
- No endless 7-panel vertical stacking when tabbed panels organize the workflow cleanly.
- No fabricated metrics or stub "unavailable" panels where real data exists.
