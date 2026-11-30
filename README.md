# Desktop World (DTW)

[![Release](https://img.shields.io/github/v/release/caelis-labs/desktop-world)](https://github.com/caelis-labs/desktop-world/releases)
[![CI](https://github.com/caelis-labs/desktop-world/actions/workflows/ci.yml/badge.svg)](https://github.com/caelis-labs/desktop-world/actions/workflows/ci.yml)
[![Platforms](https://img.shields.io/badge/platforms-macOS%20%7C%20Windows%20%7C%20Linux%20X11-blue)](docs/product-matrix.md)
[![MCP](https://img.shields.io/badge/protocol-MCP%20%2B%20Agent%20Skill-6f42c1)](skills/dtw/API.md)
[![License: MIT](https://img.shields.io/badge/license-MIT-green.svg)](LICENSE)

**Reliable, native desktop control for AI Agents — through just two MCP tools.**

Desktop World (**DTW**) is a single-binary native runtime that gives **any AI Agent supporting MCP and Agent Skills** direct, dependable control over the desktop applications already on your machine — across native, web-based, and custom-drawn interfaces.

Instead of flooding the model with 20+ brittle screen-coordinate tools or forcing a full screenshot on every click, DTW exposes **`apps`** and app-scoped **`exec({ app, source })`** — pairing native accessibility semantics and Playwright-style strict locators with cropped visual fallback, compact scene deltas, and honest execution receipts.

---

## Install with your Agent

DTW works with **any Agent supporting MCP and Agent Skills**. For hosts with built-in installer integration (**Caelis, DSH, agy, OpenCode, Pi, Grok Build**), paste this single prompt:

> Install or update Desktop World for this Agent using https://raw.githubusercontent.com/caelis-labs/desktop-world/main/install.md

The [installer guide](install.md) handles the full `prepare → verify → confirm` transaction automatically:
- Selects the official latest stable package for your OS and verifies SHA-256 checksums before use.
- Binds one immutable package containing both MCP server **`dtw`** and bundled Skill **`dtw`** (`skills/dtw`, Caelis identity `desktop-world:dtw`) under plugin/install ID **`desktop-world`**, keeping rollback history intact.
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

## Why Desktop World?

- **Two MCP tools, batched multi-step execution.** `apps` discovers running and installed applications; `exec({ app, source })` runs an async JavaScript body inside an embedded QuickJS sandbox (no arbitrary filesystem, network, or subprocess escape). Agents batch known steps (`setValue` → `waitFor` → `click`) in one tool call instead of burning a model turn per click.
- **Native semantics first, seamless visual fallback.** Use Playwright-style strict locators (`app.getByRole('button', { name: 'Save', exact: true })`), filtered native queries (`look({ role, text, scope: 'menu' })`), UTF-16 paginated `readText()`, and macOS native actions (`invokeMenu`, `showMenu`, `selectOption`, element-anchored `scroll`). When an app is canvas-drawn or low-AX, drop straight into app-composed PNGs (`capture()`) and fractional cropped zoom (`capture({ region })`) with automatic crop, scale, and DPI mapping.
- **Token-efficient scene deltas.** Tool responses publish compact `delta` and `unchanged` views against the app's last baseline (bounded to 80 semantic elements / 24 KiB and ≤1600 px PNGs) instead of dumping full trees or full-screen screenshots every turn.
- **Explicit app-scoped authorization.** Every `exec` carries the exact target `app` identity returned by `apps`, letting Harnesses apply clear allow/deny policies and approval prompts without exposing raw PIDs, window handles, or whole-desktop input.
- **Honest receipts, zero silent retries.** DTW separates input dispatch (`dispatched`, `not_dispatched`, `unknown`) from verified UI effects. Ambiguous selectors fail loudly instead of clicking the first match; uncertain or interrupted actions are never silently replayed; user window switches stop remaining input and release held keys and buttons cleanly.
- **Less desktop disruption.** On macOS, DTW prefers working background accessibility and window-targeted delivery (including non-activating launch) and only uses foreground or the real pointer when necessary. Subtle session-colored visual cues (virtual cursor / hollow target rings on macOS and Windows) show where the Agent is acting and hide automatically when idle.
- **Single native binary.** Built in Rust with native OS providers (Swift/AppKit/AX/ScreenCaptureKit on macOS, Win32/UIA/DWM on Windows, X11/XRes/XTest/AT-SPI on Linux). No VM, Docker container, Python, or Node runtime is required to run `dtw mcp`.

### How DTW Compares

| Dimension | Screenshot-Only Computer Use | Flat Multi-Tool Desktop MCPs | **Desktop World (DTW)** |
| --- | --- | --- | --- |
| **MCP tool surface** | Screen-wide click/type/screenshot tools | 15–30+ atomic tool schemas loaded every turn | **2 tools** (`apps`, `exec`) + bundled Skill |
| **Multi-step workflows** | 1 LLM round-trip per click or keystroke | 1 LLM round-trip per atomic call | **Batched async JS** + native condition waits |
| **Targeting accuracy** | Full-screen pixel guessing | Raw coordinates or fragile handles | **Strict native locators** + **cropped app-scoped PNG fallback** |
| **Context / token overhead** | Full-screen image every turn | Repeated tree dumps or full captures | **Compact view deltas**, filtered `look()`, paginated `readText()` |
| **Authorization boundary** | Whole desktop | Often global or raw PID/window refs | **Explicit per-call `app` identity** for Harness policy |
| **Failure & safety contract** | Blind retry or silent misclick | Dispatch often conflated with UI effect | **Honest receipts**, no silent replay, user-switch stop & key release |
| **Runtime footprint** | VM / container / heavy scripting stack | External helper daemons & runtimes | **Single native binary** with SHA-256 verified store |

---

## See It in Action

### Ask your Agent in plain language

Open any application you want to work with (or let DTW launch it on supported platforms), then ask:

> Use Desktop World to inspect my open windows and show me a screenshot of the active browser window.

> Use Desktop World to update this document, save it under a new name, then reopen it and check the changes.

> Read the action items from my notes app, fill out the form in the browser, and stop before submitting.

### What DTW runs inside `exec({ app, source })`

**1. Strict native locators & state waits** — resolve unique controls, replace values, wait for native state transitions, and verify results without blind sleeps:

```javascript
const note = app.getByRole('text_field', { name: 'Note', exact: true });
await note.setValue('Q4 release checklist verified');
await note.waitFor({ value: 'Q4 release checklist verified', timeout: 2000 });

const save = app.getByRole('button', { name: 'Save', exact: true });
await save.waitFor({ state: 'enabled', timeout: 2000 });
await save.click();
// Verify the saved state from the returned outer `view` or app confirmation,
// not from the click dispatch receipt alone.
```

**2. Native menus & paginated text** — invoke exact menu paths on macOS or read long native documents in UTF-16 pages without bloating the context:

```javascript
await app.invokeMenu({ path: ['File', 'Export', 'PDF'] });
await app.waitForNewWindow({ timeout_ms: 3000 });
```

**3. Cropped visual fallback** — zoom into a small or self-drawn area and click with crop-relative fractions (DTW handles crop, scaling, and desktop coordinate mapping):

```javascript
// Inspect the bottom-right quadrant of the app canvas
await app.capture({ region: { x: 0.6, y: 0.75, width: 0.4, height: 0.25 } });

// Next exec: click the center of the returned crop
await app.click({ x: 0.5, y: 0.5, unit: 'fraction' });
```

See the full [App API Reference](skills/dtw/API.md#methods) and [Interaction Patterns](skills/dtw/PATTERNS.md) for editing, dialogs, drag/scroll, and error recovery.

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
| **macOS** `arm64` | Running + installed bundles; non-activating launch & normal quit | AX `look`, filtered queries, `readText`, `getByRole`, `invokeMenu`, `showMenu`, `selectOption`, element-anchored `scroll` | ScreenCaptureKit app composition, cropped capture; prefers working background input, uses foreground/real pointer directly when needed; visual target cues | macOS 14.2+; requires **Accessibility** and **Screen Recording** permissions on the launching host |
| **Windows** `x64` | Running apps + Start Menu, App Paths, AppsFolder (`win:<AUMID>`); launch & normal quit | UIA `look`, `getByRole`, native Win32/WinForms `readText`, targeted `typeText`, element-anchored `scroll`, window menus | DWM-cropped desktop capture with adaptive detail sizing & hit-test verification; foreground input by default; session visual cues | Windows x64; verifies foreground target windows and preserves save dialogs |
| **Linux** `x86_64` & `arm64` | Running X11 windows + eligible XDG desktop entries; launch supported | Bounded AT-SPI on a proven single window (`look`, `readText`, `click`, `setValue`) | Unobstructed client capture, cropped capture; XTest foreground input (click, hover, same-window drag, wheel, mapped keys) | glibc 2.39+ (Ubuntu 24.04 baseline); local native X11 session (EWMH, XRes 1.2, XInput 2, XTest) |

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
