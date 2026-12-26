# Windows desktop acceptance

These opt-in diagnostics exercise the current `apps` / `exec({app,source})`
protocol. CI compilation and MCP metadata checks do not establish GUI acceptance.
Record the exact binary, source and shipped Skill with each run; results for one
build, application or DPI layout do not establish another one's behavior.

Use an unlocked ordinary Windows desktop, Windows PowerShell 5.1/.NET Framework
and Python 3. Run probes sequentially and avoid concurrent physical input. The
feature audit additionally requires Pillow for independent PNG pixel checks.
No Rust toolchain, CUA runtime, administrator access or clipboard is required by
the installed probes. Use a **new output directory** for every attempt.

From this directory in an extracted package, or its corresponding source folder:

```powershell
python -X utf8 .\app_protocol_probe.py `
  --dtw '<package>\bin\dtw.exe' --installed-package '<package>' `
  --output '<new-baseline-directory>'

python -X utf8 .\app_protocol_probe.py `
  --dtw '<package>\bin\dtw.exe' --installed-package '<package>' `
  --scoped-refusal-only --output '<new-scoped-refusal-directory>'

python -X utf8 .\feature_audit.py `
  --dtw '<package>\bin\dtw.exe' --installed-package '<package>' `
  --output '<new-feature-directory>'

python -X utf8 .\browser_feature_audit.py `
  --dtw '<package>\bin\dtw.exe' `
  --chrome 'C:\Program Files\Google\Chrome\Application\chrome.exe' `
  --output '<new-browser-directory>'
```

For a development binary, omit `--installed-package`. The historical `--chrome`
argument also accepts an installed Edge executable. Browser tests use a temporary
guest profile and a loopback page; they check the owned top window before input.
They do not automate an existing user's browser document.

The optional `--scoped-refusal-only` run verifies the capability boundary on
one disposable WinForms process. It uses the real Increment and Message
controls, requesting `within` and `inWindow` for click and setValue. On
the default Windows build each attempt must return
`unsupported_capability` at the window stage, with exactly one
`not_dispatched`, no focus preparation, unchanged independently published state
and no input or mutation events through shutdown. Success establishes only
these refusals. Grouped UIA writes, document identity, mixed DPI and
physical-input interruption each require independent native acceptance.

### Owned grouped-button experiment

From this directory in a source checkout, compare the default executable
and a separate build compiled with `--features next-windows-uia`. Keep both
folders private. The fixture requires the .NET Framework compiler, creates
its own controls and writes a local event journal. No browser is involved.
The `--compile-only --output <directory>` CI run builds the fixture,
leaves the executable and compiler logs, and produces no GUI report.

```powershell
python -X utf8 .\ledger_probe.py --dtw '<default>\dtw.exe' --repeat 10 `
  --output '<new-ledger-refusal-directory>'
python -X utf8 .\ledger_probe.py --dtw '<candidate>\dtw.exe' --repeat 10 `
  --next-windows-uia --output '<new-ledger-candidate-directory>'
python -X utf8 .\ledger_probe.py --dtw '<candidate>\dtw.exe' --repeat 10 `
  --next-windows-uia --rebind-during-read --output '<new-in-flight-directory>'
python -X utf8 .\capture_preparation_probe.py --dtw '<default>\dtw.exe' `
  --check-limits --output '<new-occlusion-directory>'
```

The default must refuse the constrained click. The candidate tests unscoped
ambiguity, the unique group, duplicate and missing groups, a missing child
with a matching neighbor, a disabled control and a reordered list. Each
trial checks the original control handles and the final state after quit.
Reorder rebinds the original controls before a new lookup.

The separate `--rebind-during-read` control exchanges 137 and 139 on the
fourth armed button name read. This is the final UIA proof on the tested
WinForms provider. A different provider may make a different number of
reads. Require the recorded rebind, `scope_changed` at the target stage,
one `not_dispatched` and zero writes. A missing injection cannot pass.

`--check-limits` checks both restricted MCP launches with the owned cover
in front. Require an explicit preparation refusal and no PNG or foreground
change, then run the ordinary capture and masked-pixel controls.

Each mode alternates ten fresh fixtures, starting cold. The supervisor
observes the original groups and buttons before arranging any change. For
a cold start it closes the observer and uses a fresh MCP connection whose
first `exec` is the tested action. For a warm start the action follows those
two reads on the same connection. The runner stops on a failure and retains
the partial report. Unrun cases remain gaps.

The experimental route requires a retained UIA group and button whose
native HWND captions exactly match their UIA names. Missing or divergent
captions fail closed. After the last potentially blocking UIA checks it rechecks
the foreground root, owner PID, generations of all three handles, enabled
state, group ancestry and both captions before Invoke. This reduces the dispatch race.
Timing, unresponsive applications, foreground changes, native handle reuse
and competing desktop input still need Windows evidence.

| Entry | Independently checked contracts |
| --- | --- |
| `app_protocol_probe.py` | App admission, current app methods and compact observation, complete fixture semantics, returned-view deduplication, bounded unchanged delta, semantic action, Unicode/keyboard/save bytes, native modal bounds/order and foreground capture |
| `execution_scope_probe.py` | Retained target foreground and pointer, OS-owned window stacking, sticky external away-and-return refusal, and recovery in a fresh execution |
| `feature_audit.py` | Installed/running discovery and coverage, semantic IDs and selectors, clicks and pointer gestures, wheel effects, stale geometry, menus and modals, instance routing, composed layered pixels and automatic per-pixel tooltip readback, closing and starting apps, cancellation and retransmission |
| `browser_feature_audit.py` | Delayed navigation readback, element IDs across filters, guarded typing, empty-field Unicode, selection replacement, terminal caret, literal label/U+FFFC content, multiline text, semantic save/click, both wheel axes, independently owned native Open dialog, Escape and normal browser quit |

The WinForms fixture publishes atomic state and an event journal. For live
inspection, `windows.transport.read` opens `state.json` with `FILE_SHARE_DELETE`.
Other readers can block the fixture's next atomic replacement if they omit
that sharing mode. Business effects are checked against counters, exact UTF-8
saved bytes, physical foreground flags and screenshot pixels.
For the two-instance stacking check the foreground
fixture can activate its peer after verifying the peer's executable and title.
Both foreground flags must agree before checking the reported order and pixels.
Browser effects come from the page's independent HTTP
journal, with a read-only Win32 proof for its native file dialog. Dispatch or an
image signature alone never passes an effect assertion.

`report.json` records pass/failure, the first blocked stage and cleanup. Preserve
all failed attempts and wire frames. No failed input is automatically replayed;
read-only readiness/effect polling is bounded. A retransmission of the identical
MCP request ID inspects its retained execution. Forced termination of an exact
owned test process is recorded as cleanup failure, never an ordinary passing run.
Normal cleanup requests close only the fixtures/profiles created by that run.

## Shared workbench and development diagnostics

The source checkout also contains the Windows native shell of the shared
[Computer Use workbench](../../fixtures/computer-use-app/README.md). It reuses
`Fixture.cs`, the portable Web/Canvas servers, the 42-scenario manifest and owned
lifecycle. `computer_use_probe.py` checks cold input, dense focused discovery,
Unicode commit, exact long-text UTF-16 paging, stale reads, checkbox, read-only
menu, same-instance modal sequences and real Open/Save/overwrite cancellation.
N04 replaces the read-only text field's HWND after paging while retaining its
name and text. The new observation must return a new ID and reject the old one.
Unselected scenarios remain `not_run`; this is a direct-script core, not the
complete macOS benchmark or model image-channel acceptance.

```powershell
powershell.exe -NoProfile -ExecutionPolicy Bypass -File tests/acceptance/windows/compile-cursor.ps1 -OutputDirectory C:\Temp\dtw-observer-new
python -X utf8 tests/acceptance/windows/observe_run.py --observer C:\Temp\dtw-observer-new\CursorObserver.exe --output C:\Temp\dtw-observed-new -- python -X utf8 tests/acceptance/windows/computer_use_probe.py --dtw '<candidate>\dtw.exe' --fixture-binary C:\Temp\dtw-observer-new\Fixture.exe --output C:\Temp\dtw-core-new
```

Use `computer_use_probe.py --protocol-only` for the delayed native form.
Repeated dense views may change only the traversal cursor. A repeated complete
query must return `unchanged`. The probe also checks reuse of IDs after filtered
reads, delayed readback, a title wait with an owned titleless overlay, and one
independent submission. Separate
wrong-field and dropped-character cases must both stop before Enter. A fixture
checkbox verifies image fractions through physical
pointer input. The same fixture and scripts run under DSH ACP with
`dsh_native_probe.py --mode protocol-script`. Use `--mode protocol-goal` for
a fresh session with only the business goal. Keep both reports and classify tool
failures alongside the independent form journal.

Run `powershell.exe -NoProfile -File tests/acceptance/windows/bootstrap_probe.ps1`
(or use `pwsh`) to check Windows bootstrap ordering, release integrity, and staging
cleanup with local fixtures. The probe makes no network requests or host changes.

`observe_run.py` uses a separate native process to retain foreground HWND/PID,
real cursor position and global held-key samples. Business probe exit determines
`functional_status`; cursor/focus assertions and sampling quality are separate.
Actual maximum gaps are retained as diagnostics, with no 50ms failure gate.
With `--metrics-root`, every recorded MCP call (and interrupted execution through
worker exit) requires bracketing samples and a valid clock. Missing boundaries
remain `unknown`, not a claim of zero interference. A sampled cursor excursion
or foreign foreground still fails its experience assertion even when endpoints
match. `passed` remains the aggregate of business, observation and normal cleanup;
sampling insufficiency does not rewrite `functional_status`. The
observer primes CLR serialization before publishing readiness; the probe starts
only after its first flushed sample. Sampling records Windows
foreground input honestly; it does not grant the macOS pointer-borrow policy to
Windows or prove zero interference for foreground routes.

`input_desktop_probe.py` launches an owned fixture and the actual native worker
on an invisible, non-input desktop. It checks nine new-input admission refusals,
unchanged business state and normal process/desktop cleanup without switching
desktops, locking Windows or changing ACLs. It is a native-boundary diagnostic;
it does not claim to induce secure-desktop or mid-dispatch desktop loss.
`interruption_probe.py --mode cancel|eof|host-death|deadline` requires an actually
observed held drag, exactly one paired up, no suffix, and worker shutdown. Each
attempt needs a fresh output directory. These development-only probes require the
source tree and are not installed-package entrypoints.

The browser audit no longer parks the pointer before opening a chooser. It
verifies exact selected Unicode file contents through the independent page.
`--review-chooser-hover` additionally publishes `hover-request.json` with the
actual PNG/hash and waits for `hover-answer.json` (`sha256`, image-pixel `x`, `y`).
The reviewer must inspect that PNG; the probe then hovers the visible file and
requires a real `tooltips_class32`/`SysShadow` before capturing and selecting it.
No unknown popup or menu is excluded by this diagnostic.

The browser audit launches a second owned profile of the same executable with
duplicate controls and an independent input journal; it must remain unchanged.
`--allow-decoration-image-limit` permits only the documented
`windows_surface_unsupported` tooltip/shadow image subcase, retaining its original
error and `strict_s03_capture_passed:false`. Fresh semantic receiver proof, exact
selected contents and a fresh post-tooltip image are still required. See the
[pinned upstream investigation](../../../docs/windows-tooltip-upstream-research-2026-11-04.md).

Windows capture crops the composed desktop to the foreground window's DWM
bounds. Native popups visible inside those bounds appear in the PNG, including
per-pixel layered tooltips. Input independently verifies the point's window and
process. GUI coverage does not extend to locked,
elevated or secure desktops, every display layout, every UIA provider or arbitrary
cross-process system helpers.

Current user-facing arguments and platform conditions are defined by the bundled
`skills/dtw/API.md`. Dated evidence and the earlier failure matrix are
available in the repository's
[Windows audit](https://github.com/caelis-labs/desktop-world/blob/main/docs/windows-feature-audit-2026-11-03.md)
and [host acceptance history](https://github.com/caelis-labs/desktop-world/blob/main/docs/windows-host-acceptance-2026-11-01.md).
Historical atomic probes used `result`, window references and a different script
surface. They are retained as source history/regression specifications and are not
current package entrypoints or commands to run against the public two-tool API.

From a source checkout, run the adaptive capture probe against a local build.
It compares equally sized windows, checks exact screen coordinates from
whole-window and region PNGs, and records the fixture's mouse releases.
The 4K-sized window may be partly off-screen. Display topology and DPI cases
that require unavailable hardware are listed in the report.

~~~powershell
python -X utf8 tests/acceptance/windows/adaptive_capture_probe.py --dtw cmd/dtw/target/release/dtw.exe --output artifacts/adaptive-capture
~~~
