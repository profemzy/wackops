# Ìṣàkóso Design System, UX Information Architecture, and Accessibility Specification

## 1. Product Identity and Visual Direction

Ìṣàkóso is a Windows desktop Kubernetes operations console whose official display title string is `Ìṣàkóso — Management / Operations`.
The Yoruba word Ìṣàkóso carries the meaning of governance, management, and disciplined operational stewardship.
The visual language is named **Warm Precision**.
Warm Precision pairs tactile architectural calm with high-density engineering clarity so on-call operators can inspect complex clusters for hours without glare, visual fatigue, or ambiguous state signals.

Core visual principles govern every screen and component:

- **Warm surfaces, never stark white or pure black**: Light mode uses warm porcelain (`#F7F5F0`) and elevated parchment (`#FCFBF8`), while dark mode uses deep blue-green ink (`#0E1518`) and warm off-white ink (`#F2EFE9`).
- **No generic blue SaaS styling, cyberpunk neon, or blurry glassmorphism**: Surfaces rely on crisp 1px borders, clear tonal elevation, and disciplined copper-brass accents (`#9E5522`, `#B86B35`, `#D68C50`, `#E09A60`).
- **Truthful operational reporting**: Every metric, badge, status indicator, and resource count binds directly to a typed `RequestState` and never fabricates zero counts or optimistic success states during failure or disconnection.
- **Accessible by construction**: Every surface pair exceeds WCAG 2.2 AA contrast thresholds, every status combines an explicit icon with text, and every operational workflow functions end-to-end from a keyboard.

## 2. Brand Mark Specification

The canonical geometric brand mark lives at `assets/brand/isakoso-mark.svg` using a `512x512` `viewBox`.
The mark depicts a precision operations dial and compass encircled by four structured cardinal control nodes inside a rounded deep teal-navy (`#122630`) instrument housing framed by a warm copper-brass (`#E09A60` to `#B86B35`) bezel.
The North control node is anchored in warm brass (`#D68C50`) with a warm porcelain center, while the East, South, and West control nodes use crisp warm porcelain (`#F7F5F0`) squares with recessed sockets.
A faceted compass pointer aligns to the 45-degree North-East calibration index to signify active directional stewardship rather than passive monitoring.

| Usage Context | Minimum Size | Silhouette Contrast Check | Notes |
| --- | --- | --- | --- |
| Windows Taskbar / Titlebar Icon | 16px x 16px | `#122630` housing on `#F3F3F3` light taskbar = 14.06:1; `#D68C50` rim on `#202020` dark taskbar = 5.99:1 | Export clean `.ico` mipmaps at 16, 24, 32, 48, 64, 128, and 256px |
| Left Navigation Rail Lockup | 28px x 28px | `#D68C50` rim on `#10232C` rail = 5.95:1 | Pair with `Ìṣàkóso` wordmark in `#F2EFE9` with 10px gap |
| Start Menu / Installer / About | 64px to 256px | `#122630` on `#F7F5F0` canvas = 14.32:1; `#D68C50` on `#0E1518` canvas = 6.78:1 | Maintain minimum clearspace equal to 12.5% of mark width on all sides |

Do not apply drop shadows, neon outer glows, perspective skews, or text overlays on top of the brand mark.

## 3. Color System and Verified WCAG 2.2 AA Contrast

Pure `#FFFFFF` and pure `#000000` are prohibited across the entire design system.
All contrast ratios below are calculated using the WCAG 2.2 relative luminance formula and meet or exceed 4.5:1 for normal text and 3.0:1 for large text, icons, and interactive component boundaries.

### 3.1 Light Theme ("Warm Porcelain")

| Token | Hex | Role | Verified Foreground / Background Pair | Contrast Ratio | WCAG 2.2 AA Status |
| --- | --- | --- | --- | --- | --- |
| `--isakoso-bg-canvas` | `#F7F5F0` | Primary workspace canvas | `#181C1E` on `#F7F5F0` | 15.75:1 | Pass (AAA) |
| `--isakoso-bg-surface` | `#FCFBF8` | Elevated card, table, and inspector surface | `#181C1E` on `#FCFBF8` | 16.58:1 | Pass (AAA) |
| `--isakoso-bg-sunken` | `#EFECE5` | Sunken toolbar wells, code blocks, filter trays | `#181C1E` on `#EFECE5` | 14.55:1 | Pass (AAA) |
| `--isakoso-ink-primary` | `#181C1E` | Primary body text, headings, table cells | `#181C1E` on `#FCFBF8` | 16.58:1 | Pass (AAA) |
| `--isakoso-ink-muted` | `#4B555B` | Secondary labels, timestamps, metadata | `#4B555B` on `#F7F5F0` / `#FCFBF8` / `#EFECE5` | 7.01:1 / 7.38:1 / 6.47:1 | Pass (AA+) |
| `--isakoso-brand-text` | `#9E5522` | Accessible copper links, active tabs, primary button fill | `#9E5522` on `#F7F5F0` / `#FCFBF8` / `#EFECE5` | 5.10:1 / 5.37:1 / 4.71:1 | Pass (AA) |
| `--isakoso-brand-on-fill` | `#FCFBF8` | Text and icons on primary `#9E5522` buttons | `#FCFBF8` on `#9E5522` | 5.37:1 | Pass (AA) |
| `--isakoso-brand-accent` | `#B86B35` | Decorative brand rules, active indicator bars, icons (non-body-text) | `#B86B35` on `#F7F5F0` / `#FCFBF8` | 3.71:1 / 3.91:1 | Pass (3:1 UI/Graphic) |
| `--isakoso-border-subtle` | `#DDD8CE` | Non-interactive structural dividers and table row hairlines | Decorative only | 1.37:1 | N/A (Decorative) |
| `--isakoso-border-control` | `#78736A` | Interactive input, checkbox, select, and button boundaries | `#78736A` on `#F7F5F0` / `#FCFBF8` | 4.32:1 / 4.55:1 | Pass (3:1 UI) |
| `--isakoso-focus-ring` | `#0E6B74` | Keyboard `:focus-visible` 2px outline with 2px offset | `#0E6B74` on `#F7F5F0` / `#FCFBF8` | 5.71:1 / 6.01:1 | Pass (3:1 Focus) |

### 3.2 Navigation Rail Chrome

The left navigation rail anchors the shell in deep teal-navy in light mode and shifts slightly deeper in dark mode to preserve clear separation from the workspace canvas.

| Token | Light Hex | Dark Hex | Verified Pair | Contrast Ratio | WCAG 2.2 AA Status |
| --- | --- | --- | --- | --- | --- |
| `--isakoso-rail-bg` | `#10232C` | `#0B161C` | `#F2EFE9` on `#10232C` / `#0B161C` | 14.09:1 / 15.97:1 | Pass (AAA) |
| `--isakoso-rail-ink` | `#F2EFE9` | `#F2EFE9` | Active and default navigation item labels | 14.09:1 / 15.97:1 | Pass (AAA) |
| `--isakoso-rail-muted` | `#A3B4BC` | `#9FB0B8` | Section headings (`Observe`, `Resources`, `Utilities`) | 7.55:1 / 8.18:1 | Pass (AAA) |
| `--isakoso-rail-active-bg` | `#1B3642` | `#162933` | `#F2EFE9` on `#1B3642` | 11.07:1 | Pass (AAA) |
| `--isakoso-rail-accent` | `#E09A60` | `#E09A60` | 3px active rail bar and keyboard focus ring on `#10232C` | 6.90:1 | Pass (AA+) |

### 3.3 Dark Theme ("Deep Ink")

| Token | Hex | Role | Verified Foreground / Background Pair | Contrast Ratio | WCAG 2.2 AA Status |
| --- | --- | --- | --- | --- | --- |
| `--isakoso-bg-canvas` | `#0E1518` | Primary workspace canvas | `#F2EFE9` on `#0E1518` | 16.06:1 | Pass (AAA) |
| `--isakoso-bg-surface` | `#141E22` | Card, table, and inspector surface | `#F2EFE9` on `#141E22` | 14.77:1 | Pass (AAA) |
| `--isakoso-bg-raised` | `#1B282E` | Raised popovers, command palette, hover rows | `#F2EFE9` on `#1B282E` | 13.17:1 | Pass (AAA) |
| `--isakoso-bg-sunken` | `#0A1013` | Sunken code/YAML panes, log streams, input wells | `#F2EFE9` on `#0A1013` | 16.69:1 | Pass (AAA) |
| `--isakoso-ink-primary` | `#F2EFE9` | Primary warm off-white text | `#F2EFE9` on `#141E22` | 14.77:1 | Pass (AAA) |
| `--isakoso-ink-muted` | `#A7B4B9` | Secondary labels, timestamps, metadata | `#A7B4B9` on `#0E1518` / `#141E22` / `#1B282E` | 8.67:1 / 7.97:1 / 7.10:1 | Pass (AAA) |
| `--isakoso-brand-text` | `#E09A60` | Warm brass links, active tabs, primary button fill | `#E09A60` on `#0E1518` / `#141E22` / `#1B282E` | 7.87:1 / 7.23:1 / 6.45:1 | Pass (AA+) |
| `--isakoso-brand-on-fill` | `#101619` | Text and icons on primary `#E09A60` buttons | `#101619` on `#E09A60` | 7.79:1 | Pass (AAA) |
| `--isakoso-brand-accent` | `#D68C50` | Decorative brand rules and geometric icons | `#D68C50` on `#0E1518` | 6.78:1 | Pass (AA+) |
| `--isakoso-border-subtle` | `#26363D` | Non-interactive structural dividers | Decorative only | 1.35:1 | N/A (Decorative) |
| `--isakoso-border-control` | `#6A7D85` | Interactive input, checkbox, select, and button boundaries | `#6A7D85` on `#141E22` | 3.94:1 | Pass (3:1 UI) |
| `--isakoso-focus-ring` | `#5EC2CC` | Keyboard `:focus-visible` 2px outline with 2px offset | `#5EC2CC` on `#141E22` | 8.13:1 | Pass (3:1 Focus) |

### 3.4 Semantic State Colors and Mandatory Non-Color Pairing

Color must never be the sole carrier of operational meaning.
Every semantic badge, status dot replacement, and alert banner must render both a distinct geometric icon shape and an explicit text label.

| Semantic State | Required Icon Shape | Light Text / Badge Bg (Ratio) | Light Icon & Border on `#FCFBF8` (Ratio) | Dark Text / Badge Bg (Ratio) | Dark Icon & Border on `#141E22` (Ratio) |
| --- | --- | --- | --- | --- | --- |
| `healthy` | Filled circle check (`CheckCircle2`) | `#146347` on `#E6F3ED` (6.34:1); on `#FCFBF8` (6.98:1) | `#1D7A58` (5.10:1) | `#6AD9AD` on `#122B24` (8.69:1); `#5CD1A3` on `#141E22` (8.97:1) | `#3FA87F` (5.75:1) |
| `warning` | Triangle exclamation (`AlertTriangle`) | `#8A4F08` on `#FAF0DC` (5.80:1); on `#FCFBF8` (6.34:1) | `#A6600A` (4.72:1) | `#F0BA62` on `#2D2312` (8.75:1); `#EBB152` on `#141E22` (8.84:1) | `#C98D2E` (5.92:1) |
| `danger` | Octagon alert (`OctagonAlert`) | `#A32626` on `#FCEAE8` (6.31:1); on `#FCFBF8` (7.09:1) | `#C23232` (5.35:1) | `#F7948B` on `#311818` (7.50:1); `#F28379` on `#141E22` (6.70:1) | `#D95D53` (4.55:1) |
| `info` | Square info (`Info`) | `#165A7D` on `#E6F1F7` (6.55:1); on `#FCFBF8` (7.27:1) | `#1D709B` (5.28:1) | `#7ECAF0` on `#132632` (8.58:1); `#6FC2E8` on `#141E22` (8.52:1) | `#469EC7` (5.63:1) |
| `stale` | Clock / dashed ring (`ClockAlert`) | `#565B5E` on `#ECEBE7` (5.76:1); on `#FCFBF8` (6.65:1) | `#6D7377` (4.64:1) | `#B5C0C4` on `#212A2E` (7.87:1); `#A9B5BA` on `#141E22` (8.08:1) | `#7E8C91` (4.88:1) |

### 3.5 Safety Mode Pill Tokens (`Read-Only` vs `Write Mode`)

The Read-Only and Write Mode switch in the top command bar is a primary operational safety boundary.

| Safety Mode | Required Icon | Light Mode Pair (Ratio) | Dark Mode Pair (Ratio) | Additional Spatial Cue |
| --- | --- | --- | --- | --- |
| `Read-Only` (default) | Closed padlock (`Lock`) | `#1D4454` text on `#E4EEF2` pill (8.87:1) with `#1D4454` 1px border | `#B5D5E2` text on `#162A33` pill (9.61:1) with `#469EC7` 1px border | Neutral command bar top border; mutating actions visibly disabled with reason tooltip |
| `Write Mode` (armed) | Unlocked shield (`ShieldAlert`) | `#FCFBF8` text on `#9E3B16` filled pill (6.57:1) | `#14100C` text on `#E88B52` filled pill (7.43:1) | 2px continuous copper-rust accent rule along the bottom edge of the top command bar while armed, plus explicit confirmation modal on entry |

## 4. Typography and Yoruba Diacritic Fidelity

All fonts are bundled locally inside the Windows desktop application using `@fontsource` packages licensed under the SIL Open Font License 1.1 so the interface renders identically on air-gapped networks with zero remote CDN fetches.

- UI Sans: `@fontsource/ibm-plex-sans` paired with `@fontsource/noto-sans` fallback for complete precomposed NFC Yoruba glyph coverage (`Ì`, `à`, `ó`, `ṣ`, `Ṣ`, `ọ`, `ẹ`, combining dot below `U+0323`).
- Monospace: `@fontsource/jetbrains-mono` for YAML manifests, container logs, names, and digests.
- Normalize Yoruba strings to Unicode NFC (`Ìṣàkóso`), enforce `line-height >= 1.35`, and apply `font-variant-numeric: tabular-nums` on counts, ages, and numeric columns.

## 5. Desktop Shell Information Architecture (IA)

The shell uses a four-region desktop layout: Left Navigation Rail (`236px`), Top Command Bar (`48px`), Main Workspace with query-scoped counts, and Resizable Right Inspector (`380px` to `480px`).
Switching context clears the inspector immediately; switching namespace clears the inspector when the selected namespaced resource falls outside the new scope and announces the clear via an `aria-live="polite"` region.

## 6. Truthful State Machine and Complete `RequestState` Copy Table

Zero (`0`) is strictly forbidden unless `RequestState` is `live` (or `refreshing` displaying a verified cached `0` clearly labeled as refreshing) and the Kubernetes API explicitly returned an empty list.

| `RequestState` | Semantic Token & Icon | Top Bar Sync Indicator | Count / KPI Display Rule | Main View / Table Body Copy & Recovery Action | `aria-live` Policy |
| --- | --- | --- | --- | --- | --- |
| `idle` | `stale` (`CircleDot`) | `Idle - Select context` | `--` (`Not loaded`) | `No cluster query has been run yet. Select a kubeconfig context to inspect resources.` Action: `Select context`. | `off` |
| `loading` | `info` (`Loader2`) | `Loading...` | `--` (`Loading...`) | Structured skeleton rows matching table column geometry plus `Loading <Resource> in <Scope>...` | `polite` |
| `live` | `healthy` (`CheckCircle2`) | `Live - Synced <rel time>` | Exact verified integer (including `0` when truly empty) | Render live rows or `No <Resource> found in <Scope>.` with filter-clear action if filtered. | `polite` |
| `refreshing` | `info` (`RefreshCw`) | `Refreshing...` | Verified cached integer with `Refreshing` badge | Keep verified rows readable with non-blocking `Refreshing data...` strip. | `polite` |
| `stale` | `stale` (`ClockAlert`) | `Stale - Last synced <rel time>` | Verified cached integer marked `Stale` | Persistent strip: `Showing cached data from <timestamp>. Live updates paused or delayed.` Action: `Retry now`. | `polite` |
| `offline` | `danger` (`WifiOff`) | `Offline - Cluster unreachable` | `--` (`Offline`) - NEVER `0` | `Cannot reach cluster "<context>". Check VPN, kubeconfig endpoint, or network connectivity.` Actions: `Retry connection`, `Open Diagnostics`. | `assertive` |
| `unauthorized` | `warning` (`ShieldBan`) | `No access (401/403)` | `--` (`No access`) - NEVER `0` | `Access denied for <verb> <resource> in <scope>. Check your kubeconfig credentials or cluster RBAC bindings.` Actions: `Inspect Access/RBAC`, `Retry`. | `assertive` |
| `not_found` | `warning` (`FileQuestion`) | `Resource not found (404)` | `--` (`Not found`) - NEVER `0` | `<Resource or API group> was not found in <scope>.` Actions: `Return to list`, `Refresh scope`. | `polite` |
| `error` | `danger` (`OctagonAlert`) | `Sync error` | `--` (`Error`) - NEVER `0` | `Failed to load <Resource> in <Scope>: <sanitized error summary>.` Actions: `Retry`, `Copy diagnostic summary`. | `assertive` |

## 7. WCAG 2.2 AA Accessibility and Windows Desktop Ergonomics

- Keyboard shortcuts: `Tab`/`Shift+Tab`, `F6` landmark cycling, `Ctrl+K` command palette, `Ctrl+F` in-view filter/search, `?` shortcut help, `Esc` layered dismissal, Arrow keys + `Enter`/`Space` for grids/tabs/menus.
- Reduced motion (`@media (prefers-reduced-motion: reduce)`) disables transitions and replaces spinners with static indicators.
- Windows High Contrast (`@media (forced-colors: active)`) preserves visible borders and selection states via system colors.
- Supports 100%, 125%, 150%, 175%, and 200% Windows scaling with responsive icon-rail collapse and overlay inspector below 1120px effective width.
