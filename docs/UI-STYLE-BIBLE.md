# Control UI Style Bible

Control is a dense, calm, monospaced operator instrument built with server-rendered HTML, shared CSS, and a minimal Rust/WASM client (`web/`). Every element across every page must follow one shared grammar so the application feels like one coherent instrument rather than a collection of per-page experiments.

---

## 1. Non-Negotiable Principles (Anti-Slop Rules)

1. **Show live reality only.** Never render speculative placeholders (`NODES · PLANNED`, fake `forge.tailnet` cards, *"will plug in here later"*). If a feature does not exist yet, do not render chrome for it.
2. **No tutorial prose walls.** Pages are operator instruments, not documentation. Prefer zero intro paragraphs; at most one concise sentence when a non-obvious operational rule matters.
3. **Sentence case everywhere.** Never use ALL-CAPS eyebrows (`WORKSPACE`, `NODES · PLANNED`) or `text-transform: uppercase` on table headers, section headings, or navigation labels.
4. **Progressive disclosure over box piles.** The top level of a page shows the list/table, live state, and the primary action. Advanced settings, destructive operations, setup/recovery forms, raw JSON, and compiled prompt dumps belong inside closed `<details>` disclosures or per-row menus — never stacked as top-level boxes.
5. **One component per pattern.** Never invent a page-local tab class, button size, or breadcrumb style. Reuse the canonical classes defined below.
6. **Zero authored JS and zero inline styles.** All interactivity is native HTML (`<details>`, `<form>`, `popover`) or Rust/WASM (`web/src/`). Strict CSP applies everywhere (`style="..."` and inline `<script>` are forbidden).
7. **Never surprise the operator on reload.** Never pop closed sidebars or dismissed drawers back open on reload, and never hardcode `open` across every folder/branch of a tree.

---

## 2. Tokens (`assets/style.css`)

| Token | Value | Use |
| --- | --- | --- |
| `--bg` | `#0c0d10` | Page canvas and inset editors |
| `--panel` | `#101115` | Sidebars, cards (`.record`), inputs, floating menus |
| `--line` | `#25262e` | 1px structural borders, hairlines, table dividers |
| `--text` | `#e9e8ed` | Primary content, headings, active breadcrumb leaf |
| `--muted` | `#85858f` | Secondary labels, metadata, inactive tabs/links |
| `--purple` | `#b5a0ff` | Primary CTA fill, active nav/tab highlight, links, unlocked/working state |
| `--faint-purple` | `#8f81ac` | Subtle secondary accent, inactive markers |
| `--alert-purple` | `#9f7fd9` | Error / alert ink on `--bg`/`--panel` (boxed with `#7a56b855` border and `#7a56b814` wash) |
| `--cyan` | `#8cdacb` | Live, connected, healthy, local, everyday status indicator |

Semantic washes:
- Subtle active/hover surface: `#b5a0ff10` – `#b5a0ff18`
- Active border highlight: `#b5a0ff55` or `var(--purple)`
- Primary CTA ink on `--purple`: `#171121`

---

## 3. Typography & Radius

- **Font stack:** `'SFMono-Regular', Consolas, 'Liberation Mono', monospace` everywhere.
- **Scale:**
  - Page `<h2>` (`.section-heading`, `.vault-topbar`): `19px`, `font-weight: 500`, `letter-spacing: -0.6px`
  - Card / section `<h3>`: `14px`–`15px`, `font-weight: 500`
  - Body / form text: `13px`–`14px` (DM transcript: `15px`, `line-height: 1.6`)
  - Controls (buttons, tabs, inputs, breadcrumbs, header status): `12px`–`13px`
  - Metadata, timestamps, counts, inline `.tag`: `11px`–`12px` (`var(--muted)`)
- **Border radius:**
  - Buttons, inputs, tags, badges, banners: `3px`–`4px`
  - Navigation items, floating dropdown panels, segmented controls: `4px`–`6px`
  - Never use pill-rounded (`999px`) action buttons.

---

## 4. Global Chrome, Headers & Breadcrumbs

### Top Header (`header` in `assets/index.html`)
- Height: `73px` desktop (`height: auto; min-height: 50px` with `44×44px` toggle at `<= 720px` width or `<= 580px` height), sticky, `border-bottom: 1px solid var(--line)`, `padding: 0 38px` desktop (`12px 16px` mobile).
- **Left cluster (`.header-left`):**
  1. Sidebar toggle (`.panel-toggle`, `30×30px` desktop, `44×44px` mobile)
  2. **Clickable Breadcrumb (`.header-context`)** — present and consistent on **every** page (Manage pages do not use a different header style).
- **Right cluster (`.header-right`):**
  1. Optional context link (`.discuss-page`)

### Breadcrumb Rules (`crates/web/src/navigation.rs`)
- Every ancestor segment is a clickable `<a>`; the current leaf is a `<span>` in `var(--text)`, separated by `<span class='slash' aria-hidden='true'>/</span>`.
- Examples:
  - Top-level: `Bots`, `Knowledge`, `Rooms`, `Tools`, `DNA`, `Personas`, `Usage`
  - DMs: `<a href='/dms'>DM</a> / <Title>` (e.g., `DM / Ebony`, `DM / Bract`), `<a href='/dms'>DM</a> / New DM` on `/dms`
  - Sub-views: `<a href='/?view=agents'>Bots</a> / Factory`, `<a href='/?view=agents'>Bots</a> / History`
  - Manage: `<a href='/?view=manage'>Manage</a> / Vault`, `<a href='/?view=manage'>Manage</a> / Integrations`
  - Integration sub-pages: `<a href='/?view=manage'>Manage</a> / <a href='/?view=integrations'>Integrations</a> / Discord` (same for GitHub, Google, Google / Documents)
- **No duplicated back-links:** Never render an in-body `← Integrations` crumb when the top header already shows the clickable breadcrumb.

### Sidebars & State Persistence
- **Left workspace sidebar (`.sidebar-toggle`, `238px`):** persisted via `control_sidebar=open|closed` cookie and applied server-side in `pages::shell_with` / `pages::shell_with_dms` / `pages::shell_with_heading` before `{{content}}` interpolation (zero reload flash, zero HTTP byte rewriting). Every row shares one leading-icon axis (`x_icon = 27px`) and one text-start axis (`x_text = 53px`). Switches automatically to the mobile drawer at `max-width: 720px` or `max-height: 580px` (200% browser zoom). Vertical order (matched in the mobile `#workspace-menu` popover):
  1. **Brand (`.brand`):** the mark alone (`.brand-mark`, one closed mitred path, `24px`, `--purple`), named `Control` by `aria-label`; no wordmark and no version suffix. `73px` height matching `<header>` with a continuous `1px` bottom border.
  2. **`+ New DM` action link (`.sidebar-new-dm`):** fixed directly below the brand (`aria-current='page'` when on `/dms`), outside `[data-sidebar-dms]` so SSE updates never shift or blur it.
     - **Shortcuts (`.sidebar-keys`):** `Requests` and `Factory`, two equal bordered links directly below `+ New DM` and likewise outside `[data-sidebar-dms]`. With the recent DMs they are the three windows reached most, so they stay one click away on every page.
  3. **Workspace navigation (`<nav class="workspace-navigation">`):** fixed `Bots`, `Knowledge`, `Rooms`, `Tools`, `DNA`, `Personas`, `Usage`, `Manage` tabs (omits a redundant `DMs` tab and never jumps when DM branches expand).
  4. **Hairline divider + Live DMs section (`.sidebar-dms`, `data-sidebar-dms`):** fills remaining vertical space above `OP Operator` with `min-height: 120px` and `overflow-y: auto` (hidden when empty):
     - **Waiting line (`.sidebar-waiting`):** when any visible DM has a decision pending, one link `N waiting on you` to Permissions → Requests sits above the tree; absent otherwise.
     - Compact live tree of root DMs and their nested subagents (`.sidebar-dm-list`): all needs-attention DMs, all running DMs, and recent idle DMs up to 8 total when idle. Parent DMs with child subagents render as collapsible `<details class='sidebar-dm-branch'>` branches (indented up to 4 levels with a hairline left border, expanded by default when active or when any descendant is running/needs attention, collapsed when idle with a subtle `· N` subagent count and rolled-up live indicators; user-toggled branch state is preserved across live `GET /sidebar/dms` SSE updates).
     - **Live status indicators:** glowing purple pixel dot (`.dm-attention-dot`) for needs-attention DMs/subagents and pixelated retro CSS spinner (`.dm-pixel-spinner`, static dot under `prefers-reduced-motion: reduce`) for running/working DMs/subagents.
     - **`View all DMs` button (`.sidebar-dms-all`):** full-width bordered secondary button at the bottom of `.sidebar-dms` linking to `/bots/history` when more DMs exist.
  5. **Operator footer (`.sidebar-bottom`):** `OP Operator` + `● Local` node status link (`.node-link` + `.node-indicator`) pinned at bottom.
- **Manage section nav (`.section-navigation`, `200px`):** shown on all Manage and integration sub-pages; keeps the parent Manage section highlighted (`aria-current`) while viewing sub-pages.

---

## 5. Canonical Element Catalogue

### 5.1 Page Heading Row (`.section-heading` / `.vault-topbar`)
- Horizontal flex row (`align-items: center; justify-content: space-between; gap: 12px`).
- Left: `<h2>` page title (no redundant `Parent / Child` in `<h2>` when the top header already carries the breadcrumb).
- Right: primary CTA (e.g. `＋ New gene`, `＋ New persona`) or status + action pair (`.vault-bar-actions`).

### 5.2 Buttons & Primary CTAs
All toolbar, header, and section-heading buttons share **one consistent scale**:

| Variant | Selector | Height / Padding | Surface |
| --- | --- | --- | --- |
| Primary CTA | `button.primary`, `a.primary`, `summary.primary` | `min-height: 32px`, `padding: 6px 14px`, `font-size: 13px`, `line-height: 1.4` | `--purple` bg, `#171121` ink, `1px solid var(--purple)`, `radius: 3px` |
| Secondary / Default | `button`, `.secondary` | `min-height: 32px`, `padding: 6px 12px`, `font-size: 13px`, `line-height: 1.4` | `--panel` bg, `--text` ink, `1px solid var(--line)`, hover border `--purple` |
| Icon / Overflow trigger | `.panel-toggle`, `.dm-menu > summary`, `.tool-search-clear` | `28px–32px` square/compact (`.panel-toggle`: `30×30px` desktop, `44×44px` mobile) | borderless/transparent at rest, `--muted` ink, subtle `#b5a0ff14` fill + `--purple` ink on hover/focus/active |

Rules:
- Well-understood icon-only chrome toggles without text (such as sidebar `[ . |  ]`, right-panel `[  | . ]`, and overflow `⋯`) stay borderless at rest (`border-color: transparent; background: transparent`) and light up with subtle accent fill on hover, focus, or active state.
- At most **one** `.primary` CTA per visible card or heading row.
- Sibling status pills and buttons in the same bar (`.vault-bar-actions`: `locked` + `Unlock`, or `Unlocked · 9 min 40 s`) **must share the exact same `32px` height and baseline alignment**.
- Destructive forms (`Remove`, `Delete`, `Stop`, `Disconnect`) use secondary styling (never `.primary`) and carry `data-confirm="..."`.

### 5.3 Status Badges & Tags
- **Inline row/table tag (`.tag`):** `font-size: 11px`, `padding: 2px 7px`, `border: 1px solid #34343e`, `border-radius: 3px`, lowercase/sentence case (`local`, `running`, `everyday`, `standard`, `guarded`, `connected`).
  - `.tag.cyan`: live / connected / local / everyday.
  - `.tag` (neutral): locked / stopped / standard / guarded.
- **Header bar status pill (`.vault-bar-actions .tag`, `.vault-unlocked-badge`):** `height: 32px`, `display: inline-flex; align-items: center; padding: 0 10px; font-size: 12px;` matching the height of the adjacent `Unlock` button.
- **Unlocked state:** uses `--purple` border + `#b5a0ff1a` tint (`.vault-unlocked-badge`, `.vault-unlocked-banner`).
- **Locked vault body:** `.vault-locked` (`opacity: 0.42; filter: grayscale(0.55)`).

### 5.4 Tabs (`<nav class='tabs'>` — One Tab Pattern Everywhere)
- **Every tabbed page** (`Bots`, `Permissions`, `GitHub`, `Discord`) uses `<nav class='tabs' aria-label='...'>` with `<a href='...'>` items and `aria-current='page'` on the active tab.
- Active tab: `--purple` text, `#b5a0ff14` background, `#b5a0ff55` border.
- Inactive tab: `--muted` text, `1px solid var(--line)` border, hover `--text` / `--purple`.
- All three Bots views (`Live`, `Factory`, `History`) render the exact same `<h2>Bots</h2>` + `.bots-toolbar` (`<nav class='tabs'>` + inline filter/controls).
- Page-local tab variants (such as `.authority-tabs`) are forbidden.
- The Factory view lists live services (`.factory-services`) between the floor and its signals: command, owning DM, phase and a `Stop` that posts to `/tools/services` (the same transition as `/services stop` and `control_chat_stop_services`) behind the shared confirmation, then returns to the Factory. The section is absent when nothing runs.

### 5.5 Cards & Sections (`.record`)
- Surface: `background: var(--panel); border: 1px solid var(--line); padding: 16px 20px; margin: 14px 0;`
- Card header uses `.record-head` (`<h3>` left; collection action like `＋ Add secret` or status right).
- Never dump separate top-level cards for CRUD sub-actions (`Remove`, `Change tier`, `Replace`) that belong on the table or per row.

### 5.6 Tables & Per-Row Actions (`.vault-table`, `.persona-table`, `.service-record table`)
- Full width inside `.usage-scroll` for horizontal safety on narrow viewports.
- `<th>`: sentence case, `font-size: 12px`, `font-weight: 500`, `color: var(--muted)`, `border-bottom: 1px solid var(--line)`.
- `<td>`: `font-size: 13px`, `padding: 9px 12px`, `border-bottom: 1px solid var(--line)`, no bottom border on last row.
- **Collection create action:** placed directly in the table card's `.record-head` (`＋ Add secret`, `＋ Bind channel`), opening a clean inline `<details>` form.
- **Per-item actions:** placed in the right-aligned action cell of each row:
  - 1 action: compact inline `<form class='inline'>` button (`Stop`, `Unbind`).
  - 2+ actions: compact `<details class='vault-row-menu'><summary>Edit</summary>...</details>` popover with the item's identifier pre-filled in hidden inputs (`Replace value`, `Change tier`, `Remove`). Never require re-typing an existing item's name.

### 5.7 Progressive Disclosure (`<details>`)
- Default state: **closed** (`<details>` without `open`), except when a surface is uninitialized (e.g., Vault unavailable → Setup open) or re-rendering a validation error.
- Include a concise live summary right inside `<summary>` where helpful (e.g., `Permissions & standing · team · full tools`, `Compiled prompt · v3`).
- Native form controls inside closed `<details>` inside a `<form>` remain submitted on POST, so hiding advanced settings never drops persisted values.

### 5.8 Forms, Inputs & Notices
- Labels sit above controls (`display: block; font-size: 12px; color: var(--muted)`), except checkboxes/radios which align horizontally (`display: flex; align-items: center; gap: 0.6rem`).
- Mutually exclusive or optional fields must explicitly state what is required vs optional (never present two peer ID inputs without clarifying whether one or both are needed).
- Structured credentials (such as payment cards) must use dedicated multi-field inputs rather than a single generic password box, and tables must expose only non-sensitive metadata (for example label and last 4 digits), never raw secret values.
- Feedback banners:
  - Success: `<p class='save-confirmation' role='status'>...</p>`
  - Error: `<p class='save-error' role='alert'>...</p>`

### 5.9 Search Bars & Catalog Grids (`.tool-search`, `.tool-cards`)
- Always use `<input type='search' name='q'>`.
- When a query is active (`!query.trim().is_empty()`), render a clean `×` clear link (`.tool-search-clear`) resetting the search.
- Search ranking must prioritize exact/prefix/stemmed title, name, and route matches (with light typo tolerance) ahead of prose/description matches.
- Catalog cards use compact CSS grid spacing (`gap: 8px`, zero extra margin on `.record` grid items, direct-page tools surfaced cleanly first).

### 5.10 DM Workspace & Right Sidebar (`/dm/{id}`)
- **Top-bar breadcrumb (`.header-context`):** carries `DM / <Title>` (e.g., `DM / Ebony`) on `/dm/{id}` and `DM / New DM` on `/dms`. No redundant `[☰ DMs]` picker button or duplicate `<h2>` inside the chat pane.
- **Top-right DM chrome (`.header-right`):** houses the borderless icon-only overflow menu (`.dm-menu`, `⋯`, `30×30px` desktop / `44×44px` mobile/zoom) and the borderless mirrored right-panel toggle (`.dm-panel-toggle > .panel-toggle` with `.panel-icon.panel-icon-right` `[  | . ]`, `30×30px` desktop / `44×44px` mobile/zoom), matching the borderless left workspace sidebar toggle (purple hover/open tint without a resting box border). Pending requests surface as a compact glowy purple count badge (`.dm-panel-badge`) on the toggle button.
- **DM Status Strip (`.conversation-heading`):** stays empty (`display: none`) on ordinary DMs so the transcript and composer claim maximum vertical space; shows only optional `/improve`, scores, and goal when active (omitted entirely on `/dms`).
- **Overflow menu (`.dm-menu`, `⋯`):** houses secondary DM links (`#room ↗`, `Parent DM ↗`, `Memory Tree ↗`, `Stats ↗`, `All artifacts ↗`), dismissible on outside click or `Escape`.
- **Full-page-height right sidebar (`.dm-right-sidebar`):** mirrors the left `.sidebar` (`position: fixed`, full `100dvh` height, `1px solid var(--line)` left border, `var(--panel)` surface, `clamp(360px, 38vw, 560px)` desktop width, overlaying cleanly on `<= 1100px` and full-width on mobile). Collapsed by default when a DM has no pending requests; opens automatically to the `Requests` tab whenever pending requests exist (and stays closed once manually dismissed until a new request arrives).
  - Canonical `.tabs` (`Artifacts` and `Requests`) align cleanly with the `73px` top header hairline beside `Expand` / `Close`.
  - **Artifacts tab:** shows live container previews & Google Docs above published files *only when present*, sharing one viewer and all CSP/origin/sandbox checks.
  - **Requests tab:** embeds pending approvals, design questions, grants, ports, bots, and folders inside the same right sidebar pane.
  - **Focus mode (`[data-expanded]` via `Expand` / `Restore`):** full viewport above pinned live composer.
- **Live turn feedback:** active turns show visible step progress (`.live-steps`) and parallel subagent status (`.dm-subagents`).

### 5.11 Disclosure Trees (DMs Picker & Knowledge Explorer)
- Default state when no saved per-folder preference exists: expand **only** the active item's ancestor chain (and matching folders while a search query is active).
- Never hardcode `open` on every folder or branch; if a tree later persists per-folder state, navigating to an item may reveal its own ancestor path without expanding unrelated folders.

---

## 6. UI Pull Request Checklist (Engineers & Codex Review)

Before approving or merging any UI change, verify:
- [ ] Zero speculative/planned copy, tutorial prose walls, or ALL-CAPS eyebrows/table headers.
- [ ] Header uses the standard clickable `.header-context` breadcrumb with no duplicate in-body `← Parent` link.
- [ ] Buttons, status badges, and CTAs in the same row match height (`32px`) and follow the standard `.primary` / secondary scale.
- [ ] All tab bars use `<nav class='tabs'>` (no page-local tab classes).
- [ ] Table/list CRUD uses a table-header add CTA and per-row edit/action controls (no pile of top-level action boxes).
- [ ] Advanced config, raw JSON, setup/recovery, and prompt dumps are collapsed by default in `<details>`.
- [ ] Reloading preserves sidebar/drawer state without popping closed panels back open, and trees expand only the active path (or search matches) by default.
- [ ] Zero authored JS, zero inline `style=`, and pinned `page_bytes` fixtures updated and passing.
