# Desktop World (DTW)

[![Release](https://img.shields.io/github/v/release/caelis-labs/desktop-world)](https://github.com/caelis-labs/desktop-world/releases)
[![CI](https://github.com/caelis-labs/desktop-world/actions/workflows/ci.yml/badge.svg)](https://github.com/caelis-labs/desktop-world/actions/workflows/ci.yml)
[![Platforms](https://img.shields.io/badge/platforms-macOS%20%7C%20Windows%20%7C%20Linux%20X11-blue)](docs/product-matrix.md)
[![MCP](https://img.shields.io/badge/protocol-MCP%20%2B%20Agent%20Skill-6f42c1)](skills/dtw/API.md)
[![License: MIT](https://img.shields.io/badge/license-MIT-green.svg)](LICENSE)

**Reliable, native desktop control for AI Agents — through just two MCP tools.**

Desktop World (**DTW**) is a single-binary native runtime that gives **any AI Agent supporting MCP and Agent Skills** direct, dependable control over the desktop applications already on your machine — across native, web-based, and custom-drawn interfaces.

With just **`apps`** and app-scoped **`exec({ app, source })`**, DTW combines native accessibility semantics, Playwright-style strict locators, cropped visual fallback, compact scene deltas, and honest execution receipts.

---

## Install with your Agent

DTW works with **any Agent supporting MCP and Agent Skills**. For hosts with built-in installer integration (**Caelis, DSH, agy, OpenCode, Pi, Grok Build**), paste this single prompt:

> Install or update Desktop World for this Agent using https://raw.githubusercontent.com/caelis-labs/desktop-world/main/install.md

The [installer guide](install.md) handles the full `prepare → verify → confirm` transaction automatically:
- Selects the official latest stable package for your OS and verifies SHA-256 checksums before use.
- Binds one immutable package containing both MCP server **`dtw`** and bundled Skill **`dtw`** (`skills/dtw`, Caelis identity `desktop-world:dtw`) under plugin/install ID **`desktop-world`**. After live verification, setup collects unused packages and its verified backups.
- Requires no development toolchain, manual version selection, or second MCP registration. If a host cannot hot-reload plugins, save your work, restart that host once, and resume verification without reinstalling. System permissions and host approvals still apply.

Host-specific setup details:
[Caelis](docs/install-caelis.md) · [DSH Desktop](docs/install-dsh.md) · [Antigravity (agy)](docs/install-agy.md) · [OpenCode](docs/install-opencode.md) · [Pi](docs/install-pi.md) · [Grok Build](docs/install-grok-build.md)

<details>
<summary>Using another standard stdio MCP client?</summary>

Register the verified `dtw` executable from an official release package with argument `mcp` (see [docs/examples/mcp.json](docs/examples/mcp.json)) and pair it with the matching `skills/dtw` Skill from the **same** package:

```json
{
  "mcpServers": {
    "dtw": {
      "command": "/absolute/path/to/dtw",
      "args": ["mcp"]
    }
  }
}
```

Never mix a runtime binary and Skill from different packages, and do not register both a plugin and a manual MCP entry in the same host. See [Package management](docs/package-management.md).

</details>

---

## See It in Action

Open any application you want to work with (or let DTW launch it on supported platforms), and describe the task in plain language:

| Scenario | Ask your Agent | How DTW handles it |
| --- | --- | --- |
| **Edit & save a document** | *"Use Desktop World to update this document, save it under a new name, then reopen it and check the changes."* | Resolves unique native controls (`getByRole`), batches `setValue` → `waitFor` → `click` or `invokeMenu`, waits for dialogs (`waitForNewWindow`), and verifies the saved result separately from the click receipt. |
| **Cross-app form filling** | *"Read the action items from my notes app, fill out the form in the browser, and stop before submitting."* | Narrows large trees with filtered `look()` and paginated `readText()`, keeps per-app state across `App A → App B` on one MCP connection, and passes an explicit `app` ID per call for Harness approval. |
| **Click a small control inside a canvas** | *"Zoom into the toolbar inside the canvas and toggle the snap-to-grid icon."* | Falls back cleanly when accessibility semantics are absent: zooms into the target area with `capture({ region })` and clicks with crop-relative `unit: 'fraction'` coordinates mapped across crop, scale, and DPI. |

### What DTW runs inside `exec({ app, source })`

**1. Edit & save a document** — strict native locators, state waits, and exact macOS menu paths without blind sleeps:

```javascript
const note = app.getByRole('text_field', { name: 'Note', exact: true });
await note.setValue('Q4 release checklist verified');
await note.waitFor({ value: 'Q4 release checklist verified', timeout: 2000 });

const save = app.getByRole('button', { name: 'Save', exact: true });
await save.waitFor({ state: 'enabled', timeout: 2000 });
await save.click();
// On macOS, invoke nested menu commands directly when needed:
// await app.invokeMenu({ path: ['File', 'Export', 'PDF'] });
// await app.waitForNewWindow({ timeout_ms: 3000 });
// Verify the saved state from the returned outer `view` or reopened content,
// not from the click dispatch receipt alone.
```

**2. Cross-app form filling** — filtered native reading in one app, then targeted input in another:

```javascript
// In the source app (e.g., notes): filter the native tree and read paginated UTF-16 text
const found = await app.look({ role: 'static_text', text: 'Action items' });
return found.elements[0] ? await app.readText({ target: found.elements[0].id }) : null;

// In the destination app (separate exec with the target app's ID):
// click the editable control and type so web/app input handlers run normally
await app.getByRole('text_field', { name: 'Summary', exact: true }).click();
await app.typeText({ text: 'Ship release checklist' });
```

**3. Click a small control inside a canvas** — zoom into a dense or custom-drawn region and click with crop-relative fractions:

```javascript
// Inspect the bottom-right quadrant of the app canvas
await app.capture({ region: { x: 0.6, y: 0.75, width: 0.4, height: 0.25 } });

// Next exec: click the center of the returned crop (DTW maps crop, scale, and DPI)
await app.click({ x: 0.5, y: 0.5, unit: 'fraction' });
```

See the full [App API Reference](skills/dtw/API.md#methods) and [Interaction Patterns](skills/dtw/PATTERNS.md) for editing, dialogs, drag/scroll, and error recovery.

---

## Why Desktop World?

- **Two MCP tools, batched multi-step execution.** `apps` discovers running and installed applications; `exec({ app, source })` runs an async JavaScript body inside an embedded QuickJS sandbox (no arbitrary filesystem, network, or subprocess escape). Agents batch known steps (`setValue` → `waitFor` → `click`) and wait for native state transitions inside one tool call.
- **Native semantics first, seamless visual fallback.** Use Playwright-style strict locators (`app.getByRole('button', { name: 'Save', exact: true })`), filtered native queries (`look({ role, text, scope: 'menu' })`), UTF-16 paginated `readText()`, and macOS native actions (`invokeMenu`, `showMenu`, `selectOption`, element-anchored `scroll`). When an interface is canvas-drawn or low-AX, drop straight into app-composed PNGs (`capture()`) and fractional cropped zoom (`capture({ region })`) with automatic crop, scale, and DPI mapping.
- **Token-efficient scene deltas.** Use `await app.look({interactive:true,limit:20})` to find controls without requesting a screenshot. Use a text or role query for a receipt or specific field. Tool responses publish compact `delta` and `unchanged` views against each app's last baseline (bounded to 80 semantic elements / 24 KiB and ≤1600 px app-scoped PNGs) to keep context lean across multi-step tasks.
- **Explicit app-scoped authorization.** Every `exec` carries the exact target `app` identity returned by `apps`, letting Harnesses apply clear allow/deny policies and approval prompts without exposing raw PIDs, window handles, or whole-desktop input.
- **Honest receipts, zero silent retries.** DTW separates input dispatch (`dispatched`, `not_dispatched`, `unknown`) from verified UI effects. Ambiguous selectors fail loudly instead of clicking the first match; uncertain or interrupted actions are never silently replayed; user window switches stop remaining input and release held keys and buttons cleanly.
- **Less desktop disruption.** On macOS, DTW prefers working background accessibility and window-targeted delivery (including non-activating launch) and only uses foreground or the real pointer when necessary. On a [shared Mac](docs/harness-integration.md#sharing-a-mac), keep dependent edits in one script. DTW coordinates writers and checks the confirmed editor before typing automatically. See [macOS tests and limits](docs/macos-cua-optimization-2026-12-12.md). Subtle session-colored visual cues (virtual cursor / hollow target rings on macOS and Windows) show where the Agent is acting and hide automatically when idle.
- **Single native binary.** Built in Rust with native OS providers (Swift/AppKit/AX/ScreenCaptureKit on macOS, Win32/UIA/DWM on Windows, X11/XRes/XTest/AT-SPI on Linux). Runs directly on your local desktop with no Python, Node, or container runtime required.

---

## Architecture

Harnesses own task planning and user approval policies. DTW owns target identity, ownership proof, native routing, resource leases, and honest effect reporting:

```text
AI Agent / Harness (approval policy · planning · bundled Skill `dtw`)
  │
  ▼  standard local stdio MCP: apps() · exec({ app, source })
┌──────────────────────────────────────────────────────────────────────────┐
│  App Facade (embedded QuickJS sandbox · no fs/net/subprocess escape)     │
│  · Strict locators, filtered semantic queries & UTF-16 text pagination   │
│  · Compact scene deltas (full / delta / unchanged) & cropped PNG mapping │
│  · Honest dispatch receipts, cancellation & paired input cleanup         │
├──────────────────────────────────────────────────────────────────────────┤
│  Computer Core (typed ops · ownership checks · per-app state & leases)   │
├───────────────────────────┬──────────────────────────┬───────────────────┤
│  macOS (arm64)            │  Windows (x64)           │  Linux X11        │
│  Swift/AppKit · AX        │  Win32 · UIA · DWM       │  x86_64 & arm64   │
│  ScreenCaptureKit         │  Adaptive detail sizing  │  XRes · XInput 2  │
│  Background-first routing │  Verified foreground     │  XTest · AT-SPI   │
└───────────────────────────┴──────────────────────────┴───────────────────┘
```

One MCP connection preserves independent per-app observation baselines and valid references across multi-app (`App A → App B → App A`) conversations. Standard MCP `notifications/cancelled`, stdin EOF, and parent-process exit trigger clean native worker and input teardown. See [Architecture](docs/architecture.md) and [Harness Integration](docs/harness-integration.md).

---

## Platform Support

Official release archives cover four native targets:

| Platform | Discovery & Lifecycle | Semantics & Native Actions | Visual Capture & Input | Requirements |
| --- | --- | --- | --- | --- |
| **macOS** `arm64` | Running + installed bundles; non-activating launch & normal quit | AX `look`, filtered queries, `readText`, targeted `typeText`, `getByRole`, `invokeMenu`, `showMenu`, `selectOption`, element-anchored `scroll` | ScreenCaptureKit app composition, cropped capture; prefers working background input, uses foreground/real pointer directly when needed; visual target cues | macOS 14.2+; requires **Accessibility** and **Screen Recording** permissions on the launching host |
| **Windows** `x64` | Running apps + Start Menu, App Paths, AppsFolder (`win:<AUMID>`); launch & normal quit | UIA `look`, `getByRole`, native Win32/WinForms `readText`, targeted `typeText`, element-anchored `scroll`, window menus | DWM-cropped desktop capture with adaptive detail sizing & hit-test verification; foreground input by default; session visual cues | Windows x64; verifies foreground target windows and preserves save dialogs |
| **Linux** `x86_64` & `arm64` | Running X11 windows + eligible XDG desktop entries; launch supported | Bounded AT-SPI on a proven single window (`look`, `readText`, `click`, `setValue`) | Unobstructed client capture, cropped capture; XTest foreground input (click, hover, same-window drag, wheel, mapped keys and Unicode text via temporary spare keycodes) | glibc 2.39+ (Ubuntu 24.04 baseline); local native X11 session (EWMH, XRes 1.2, XInput 2, XTest) |

For detailed platform capabilities and validation coverage, see [Capabilities and Limits](docs/product-matrix.md) and [Linux X11 Validation](docs/linux-x11-validation.md).

---

## Building from Source

With Rust 1.98.0 (including `rustfmt`) and Python 3.11+:

```sh
sh scripts/check-source.sh
cargo +1.98.0 test --release --manifest-path cmd/dtw/Cargo.toml --locked
cargo +1.98.0 build --release --manifest-path cmd/dtw/Cargo.toml --locked --bin dtw
```

See [Building and Acceptance](docs/building.md) for platform prerequisites, native worker checks, and the [Computer Use Acceptance Workbench](tests/fixtures/computer-use-app/README.md).

---

## Documentation

| Topic | Guide |
| --- | --- |
| **Install & Manage** | [Agent Installer](install.md) · [Host Guides](docs/install.md) · [Package Lifecycle](docs/package-management.md) |
| **Agent Contract** | [Bundled Skill](skills/dtw/SKILL.md) · [App API Reference](skills/dtw/API.md) · [Interaction Patterns](skills/dtw/PATTERNS.md) |
| **Design & Integration** | [Architecture](docs/architecture.md) · [Harness Integration](docs/harness-integration.md) · [macOS Input Routing](docs/macos-input-routing.md) |
| **Support & Releases** | [Capabilities & Limits](docs/product-matrix.md) · [Linux X11 Validation](docs/linux-x11-validation.md) · [Building & Acceptance](docs/building.md) · [Changelog](CHANGELOG.md) |

---

## License

Desktop World is licensed under the [MIT License](LICENSE). See [NOTICE](NOTICE) and [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) for attribution details.
