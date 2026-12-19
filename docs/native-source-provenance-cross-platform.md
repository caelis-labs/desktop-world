# Windows and experimental Linux source adaptation

Source baseline: [Cua Driver 0.38.0](https://github.com/trycua/cua/tree/85e2b1318bd77ccf3cfa88ccdf875a4bb7eaed19), commit `85e2b1318bd77ccf3cfa88ccdf875a4bb7eaed19`.
Original file hashes below were read from that exact checkout for the 2026-10-28
inventory; the foreground attachment reference was verified on 2026-10-31.
This is a source record, not a Windows/Linux runtime or release acceptance claim.

| Original repository path | SHA-256 | Adaptation/reference |
| --- | --- | --- |
| `libs/cua-driver/rust/crates/platform-windows/src/win32/apps.rs` | `3842a32c1c98bb286c33c958a907dc8b003bb4a8d5940e441cec915bbf847413` | ToolHelp process/parent enumeration |
| `libs/cua-driver/rust/crates/platform-windows/src/win32/windows.rs` | `0e4013949b10a5c991ae7245fe1250fb9249682ad23e894c2f62d2bd91e1e3b0` | exact HWND/PID checks and window enumeration |
| `libs/cua-driver/rust/crates/platform-windows/src/uia/mod.rs` | `90361fbcd469c2f26eccd129232d6959ceccc7b3a8bb044988d3d808839c5bcc` | UIA native properties and Invoke/Toggle/Selection/Value patterns |
| `libs/cua-driver/rust/crates/platform-windows/src/input/keyboard.rs` | `bc9aa34e811505fc75a34b1e36f6879e73a5e9dcfad4582253d2e7fe2996d5c8` | UTF-16 SendInput pairs and virtual-key transactions |
| `libs/cua-driver/rust/crates/platform-windows/src/input/mouse.rs` | `1f4b77b21183636425b353a9b0f225fe5c9961f9a228a27925dfdbac1ca66971` | Win32 pointer/button input primitives |
| `libs/cua-driver/rust/crates/platform-windows/src/input/inject.rs` | `3898a9154fa79467bde340bd69fa655b88bc81f20390819964b04cf983c70859` | Scoped foreground-thread attachment; DTW also attaches the target queue, creates the worker queue, pairs detaches and bounds exact-HWND confirmation |
| `libs/cua-driver/rust/crates/platform-windows/src/capture.rs` | `480e7715c970df0d32459e3ac97fe13911f20f79d01d76f08f75c7fdc0fc8b98` | Exact-window PrintWindow/GDI rendering, physical frame cropping and blank-render detection; no desktop-copy or WGC fallback |
| `libs/cua-driver/rust/crates/platform-linux/src/x11_client_pid.rs` | `9af4e64b32c04e65215d2ad1d08987a9ec2d93e89361adb8c8b7441546560ef4` | verbatim pure XRes ownership selection and eight tests |
| `libs/cua-driver/rust/crates/platform-linux/src/x11/mod.rs` | `66aac02e51b1e0d161846910910cf4b1031df0f28127223cd1c4df12f8cabda3` | XRes calls, X11 window discovery and input primitives |
| `libs/cua-driver/rust/crates/platform-linux/src/capture.rs` | `c1eaf2046fd49af871e77ad460d2e71e4a46d70fcbb68ad12c362700bbc74306` | XGetImage native frame/pixel layout validation |
| `libs/cua-driver/rust/crates/platform-linux/src/input/foreground.rs` | `ab66a0922e0f0389c774500c0be3377108627216916c9b3188720dc553a4567c` | foreground target guard boundary |
| `LICENSE.md` | `c0779290c1d4783169aa3dbfb55feb505e563ef8a004bbf55298ceffcfbda8d9` | CUA MIT license |
| `libs/cua-driver/rust/THIRD_PARTY_NOTICES.md` | `82470c85cb48dd084fccbf192d4a9f0b9d0afe614ab9b63e0fceac0eb315f412` | upstream Windows source notices |

## Implemented source boundaries

- `backends/windows`: native Win32 process creation stamp and executable app ID;
  EnumWindows inventory independent of UIA; UIA lazy child/sibling traversal,
  role/text filtering and retained element actions; exact-window rendered GDI PNG;
  foreground UTF-16 text and keyboard chords; targeted client-area mouse messages
  where supported, with automatic foreground left/right/double/wheel fallback.
- `backends/linux`: experimental local X11/EWMH inventory and XRes 1.2 process
  proof, `/proc` process birth, unoccluded XGetImage client PNG, XTest clicks,
  focus, mapped text, chords and scroll. Wayland and XWayland are explicitly
  rejected. The Unicode follow-up below extends the original mapped-text path.
- The pure `linux/client_pid.rs` is copied intact, including its eight ownership
  tests. Other files adapt the donor mechanisms into DTW's contracts; they are
  not wholesale copies of upstream tools or a claim of upstream behavior parity.
- No SDK, upstream worker, ToolRegistry, browser/DOM, keyring, clipboard,
  Wayland helper or complete platform crate is imported. Runtime dependencies are
  the target-specific `windows 0.58.0`, `x11rb 0.13.2`, PNG encoder and libc, plus
  the existing DTW protocol dependencies. Actual package dependency notices are
  still a release-candidate responsibility.

## Windows session cursor follow-up (2026-10-31)

The Windows-only presentation worker additionally adapts CUA commit
`b38360443960a6540685a9a5eb5407f10fe3d03b`:
`platform-windows/src/overlay.rs` (SHA-256
`cb3cac0b729d0dd7ee88d6887eb18b76fd6aa62ebb05ab9eb4e380e6b6f40b4a`),
shared `overlay/theme.rs` (`08e04ecab19be1d9cdf5beaa2564e9855457f3b50dd2b7d38e9487214b51bc77`)
and `build_default_theme.py` (`caa536a26215e51d0d1cc9e05f632ffc9f2b1a60b696cbe497af20c0f49d0b1c`).
Full donor paths, current upstream comparison, behavioral differences and
verification are recorded in
[the Windows port record](https://github.com/caelis-labs/desktop-world/blob/main/docs/windows-cursor-port.md).
The full MIT license is retained in
`packaging/third-party/cua-background-input/LICENSE`. No upstream registry,
image/font asset, SDK or renderer dependency is imported. Additional windows
crate feature flags are Windows-target-only; locked dependency versions remain
unchanged. Session wiring in common source is conditional on Windows.

## Windows inventory and discovery hardening (2026-11-01)

The current comparison used CUA commit
[`8db684185a93e854bb7811189d69f933bb15f55d`](https://github.com/trycua/cua/blob/8db684185a93e854bb7811189d69f933bb15f55d/libs/cua-driver/rust/crates/platform-windows/src/win32/windows.rs).
Its Win32 z-order plus UIA extra-window union was reviewed, not copied into
DTW's inventory or capture ordering. DTW does not copy its ignored enumeration
error path: it retains the raw `EnumWindows` BOOL, LastError, callback count and
its own explicit budget stop before classifying a failure. A successful empty
inventory is scoped to the worker's desktop. An unspecified `FALSE`/error-0
result remains unproven and includes bounded read-only worker context; no
desktop switch, permission change or sandbox-escape mechanism is added.

The new traversal scheduler, diagnostic adapter and per-node UIA cache request
are DTW-owned implementations of the native API contracts. The cache uses only
`TreeScope_Element` metadata and native pattern-availability booleans, refreshed
at each node's admission. It never eagerly reads password/value contents,
expands a subtree through `FindAll`, caches an action pattern or replaces fresh
ancestry/action proofs. Missing or malformed cached metadata uses the original
live getter path, preserving its failures. A role mismatch can skip unnecessary
name/pattern reads only after scheduling descendants; it never prunes that
branch. Unreadable structural nodes retain a coverage gap while independently
provable descendants/siblings can continue within the existing query budgets.

Only explicit Windows occlusion errors can request one ordinary coordinated
focus preparation and a fresh capture in the script layer. Blank native renders,
geometry failure and foreign topmost overlays remain errors. No foreign cursor
window receives a new capture exemption. These changes do not modify the macOS
runtime or add a CUA runtime dependency.

## Deliberate DTW behavior

Each provider is a private process of the installed DTW executable. Native UIA
objects and X11 state never cross IPC. The common adapter binds each response to
its original request ID and exact app/window generations; transport interruption
is never replayed. Windows monitors a held parent-process handle and a cooperative
stop event; Linux monitors parent reparenting and SIGTERM. Both also close input
admission on pipe EOF. An admitted transaction gets at most 400 ms to drain; the
supervisor's existing 500 ms grace and exit 74 cleanup failure remain authoritative.
Generic Windows subprocess transports retain their prior termination behavior;
native adapters explicitly choose cooperative shutdown.

Window incarnation is an opaque nonzero 64-bit OS-window property, not a UIA
runtime ID, PID alone, title or geometry guess. It is preserved across DTW owners
and automatically lost when the OS destroys the window. Inventory may install the
property; it does not remove a marker still used by another live session. A race
creating a marker can invalidate a newly observed reference but cannot validate
an old incarnation. These markers are not authorization or security tokens.

Windows semantic queries retain a lazy DFS frontier, native runtime-ID visited
set, root, matched elements and at most one pending output row. Limits are eight
queries, 8192 visited nodes, 4096 retained matches, depth 64, 256 page steps,
750 ms cooperative page time, 100 output matches and 12 KiB element JSON per page.
No whole-tree discovery occurs before filtering. The original 15-second query
lifetime does not renew on continuation; earlier page elements remain usable.
Missing/changing native reads are partial coverage, never proof of absence. UIA
calls can still block: the supervising process deadline is the final bound.

Input uses one full transaction lease across DTW processes: a Windows named mutex
for the login session, or the validated same-UID `/tmp/dev.caelis.dtw-input-UID.lock`
on X11, independent of each host's `TMPDIR`. Preconditions read real held
keys/buttons, including the full XInput 2 button mask for horizontal wheel buttons;
an unlocked OS lease never proves a previous input was released.
Geometry/DPI and point ownership are checked after focus and pointer placement.
Text scalars, complete chords, click pairs and wheel steps pass through the same
small sequence runner, which rechecks exact target/focus before every segment.
Text accepts at most 16 KiB UTF-8 and 48 KiB JSON-encoded data, folds CRLF to LF,
and has no extra 8192-character limit. Scroll uses signed wheel steps within
-100..100: Windows uses 120 wheel units per step, X11 one button pair per step.

Partial injection is never replayed. Windows releases only the held inserted
prefix reported by SendInput. X11 acknowledges each native event and releases only
confirmed remaining downs on a definite protocol failure. A missing up
acknowledgement is never retried; uncertain held state becomes separate sticky
`shutdown_error` without replacing the primary native result. Failed cleanup keeps
the global lease owned until its worker process exits. Only actual mutations and
paired cleanup enter the cancellation gate; waiting and read-only readiness do
not fabricate a cleanup failure. Cancellation rejects new segments and lets an
admitted pair finish releasing. A forced termination cannot prove late remote
application effects were undone.

Windows capture retains the **visible, fully unobstructed window** admission
boundary. It renders the exact HWND with `PrintWindow/PW_RENDERFULLCONTENT` into
a zero-initialized GDI DIB. Maximized captures crop the raw physical window
rectangle to a proven contained DWM visible frame; retained regions and pixel
input use that same origin. Compositor fences and root-window hit checks
supplement the existing z-order and before/after identity/geometry checks.
Blank or unsupported native rendering fails explicitly. There is no desktop
BitBlt fallback: Win32 geometry and hit tests can already report maximized bounds
while desktop pixels still contain other applications during an animation.
This is independent of UIA, not a WGC or occluded/background surface promise.
Pixel clicks bind captured physical bounds and DPI and reject changed geometry
and foreign-process hit targets. Foreground activation briefly attaches the worker's
message queue to the current foreground and target threads, detaches both,
and observes one activation request for at most 200 ms. Unproven activation
dispatches no target keystrokes; failed detach preserves cleanup failure. The
upstream reserved-key foreground assistance is not transplanted.
X11 requires native local X11,
XInput 2, 32-bit little-endian TrueColor pixels and proven ownership from XRes (not merely
_NET_WM_PID).
Only keyboard group zero is accepted for text; active alternate groups or
modifiers and unsupported characters are rejected before injection.

## X11 Unicode insertion

Copyright (c) 2026 Cua AI, Inc., MIT, commit 124394a63e809437434c0d48977e9e2dca89b39e.
Files under libs/cua-driver/rust/crates/platform-linux and SHA-256 digests:

- src/input/mod.rs — db49934b0989eafa2b7787e02c7b7708b58e65677bfe02ff6bcfd888f9b11010
- tests/key_input_x11.rs — 3fee90bac700e65ef153f5bf87f58d4f50c047b74c5494800bd590cc28ddf530

The adaptation follows type_text_in_spare_batches, text_keycode and
reserve_spare_keycode for high-to-low empty rows above code 8, all-level
Unicode bindings, repeated characters and batch boundaries. The isolated
GTK probe adapts the restoration and exhaustion cases. DTW retains its own
XTest segment accounting, foreground validation and per-user input lease.
It excludes modifier rows and plans the entire string before activation.
A separate process running the same image holds the lease and restores on
socket EOF. A short server grab protects compare/change only.

Qt did not reliably return observable _NET_WM_PING replies in the isolated
KWin fixture. DTW allows 40 ms for mapping propagation and keeps the donor's
150 ms idle grace before restoration. These delays cannot guarantee lookup
by a stalled client. A normal dispatch still needs content readback.

## Windows keyboard queue follow-up (2026-11-01)

The Windows keyboard path additionally adapts the input-queue attachment and
read-tail marker mechanisms from CUA commit
[`8db684185a93e854bb7811189d69f933bb15f55d`](https://github.com/trycua/cua/tree/8db684185a93e854bb7811189d69f933bb15f55d),
[`libs/cua-driver/rust/crates/platform-windows/src/input/keyboard.rs`](https://github.com/trycua/cua/blob/8db684185a93e854bb7811189d69f933bb15f55d/libs/cua-driver/rust/crates/platform-windows/src/input/keyboard.rs#L637).
The donor is MIT licensed; the full CUA copyright and license are retained in
[`packaging/third-party/cua-background-input/LICENSE`](../packaging/third-party/cua-background-input/LICENSE).
This is a narrow mechanism adaptation, not an import of the upstream worker or
a change to macOS input.

After ordinary foreground preparation, DTW attaches the worker queue for each
keyboard segment to the selected window's top-level thread and, when ownership
is proven, its focused child thread. The marker baseline is read only after
attachment, because attachment resets shared keyboard state. A paired unassigned
virtual key (`0xE8`) follows the original payload in the same `SendInput` batch.
Complete chords remain one batch with their original virtual-key encodings;
supplementary Unicode retains DTW's existing scalar segmentation and delivery
proof. A target-layout scan-code experiment did not resolve the live Notepad
failure and is not part of this implementation.

For Unicode segments, DTW waits for the attached queue's marker state to change
and return to key-up. For a fully inserted complete named chord, it latches the
marker toggle change within the original attachment, proving that the preceding
payload was read. It then independently requires every business virtual key to
be released in both synchronous `GetKeyState` and global `GetAsyncKeyState`, and
the marker to be released globally. The marker's synchronous key-up is recorded
separately as `sentinel_release_read`; named completion does not pretend that
this otherwise unassigned marker-up was consumed. This is stricter than the
donor's named-key toggle-only drain and does not weaken Unicode's flip-plus-up
boundary. Neither policy reattaches, resets state, sends an extra release or
replays a payload to manufacture confirmation.

This is a queue-consumption and release boundary, not proof that an
application saved a file or otherwise completed the requested action. Dispatch
receipts remain unverified; native readback and independent disk or application
observations establish business effects. DTW bounds the read wait by the original
deadline and two seconds, with at most 250 ms for an already inserted pair when
cancellation arrives. It does not adopt an ignored timeout, fixed-delay fallback,
automatic input replay, or restoration of a previous foreground window.

Only the successful read and explicit detach of one complete named-key chord
produce a Windows terminal completion token. Its final boundary still checks
deadline, cancellation, cleanup and held keys, but allows that chord to close its
original HWND or open a new foreground window. Text scalar and mouse segments
retain their exact-target tail checks. This does not prove the new window is an
owned modal or broaden `waitForWindow`'s existing modal ownership requirements.

The existing single global input lease remains held during the read-only wait;
the mutation gate is released while waiting. Preflight refreshes deadline,
cancellation and cleanup checks immediately before insertion. Partial insertion
cleans only confirmed held events, including a partially inserted marker, and
does not count marker events as accepted text. Detach is explicit and attempted
once before any subsequent UIA read. Unconfirmed delivery or detach preserves
unknown effects and sticky cleanup failure; uncertain detach also prohibits the
per-scalar and final UIA delivery reads. None of this changes mouse delivery,
host authorization, public Agent parameters or sandbox boundaries.

The opt-in Notepad probe records each original shortcut result separately from
cleanup and compares native text with the owned document on disk. Its instructions
and scope are in the [Windows acceptance matrix](../tests/acceptance/windows/README.md).
An earlier candidate retained an intermittent Notepad marker-up timeout despite
full insertion: the original attachment had observed marker-down, while the
later independent snapshot showed global release. That failed attempt and its
unknown receipt remain separate from cleanup and later passing diagnostics.
The final named-versus-Unicode boundary above was then exercised on candidate
`e946c689d29b673cb8f73b36bd242bdd2ce137082c18bea2a15e93d8b07e8fae`:
three independent owned Notepad documents passed 27/27 cases, including 58 named
completions with business releases proven before synchronous marker-up was read;
all 210 Unicode segment confirmations retained strict marker-up. Each owned tab
closed, each MCP exited normally and protected documents' hashes were unchanged.
A separate one-shot Alt+F4 check retained unverified dispatch and independently
proved the owned Chrome process exited normally. These scoped results do not
erase earlier failures or establish arbitrary-application parity; see the
[host acceptance report](windows-host-acceptance-2026-11-01.md).

## Verification boundaries

Provider source/tests can be type-checked with
`python3 tests/native/check_provider_types.py --target TARGET`. This isolated
checker uses actual SDK crates without cross-compiling QuickJS or CUA. Source
checks and shared sequencing controls do not replace native platform execution.
Windows needs linked-package, normal-user desktop, DPI/geometry, modal/focus,
cancellation/parent-exit and independent-effect checks. Linux desktop combinations
remain experimental and gain no support commitment from successful compilation.
See [building and acceptance](building.md) and the
[Windows matrix](../tests/acceptance/windows/README.md).

## Source notices

The full CUA MIT copyright/license is retained in
[native-source-provenance.md](native-source-provenance.md).
The pinned donor attributes the reused Windows groups to:

- trope-cua: Copyright (c) 2026 Victor Vannara.
- Interface-Agent: Copyright (c) 2024 Francesco Bonacci.

The donor's T3 Code Linux notice names Wayland/helper/SDK source groups, which are
not imported here. This scope record does not replace the candidate's dependency
license inventory. The applicable upstream MIT license text follows:

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.

## Linux login selection review

Reviewed [CUA platform-linux at afa160b](https://github.com/trycua/cua/tree/afa160b60648a5f5bca5a78b4eff3ad8cdb3ad99/libs/cua-driver/rust/crates/platform-linux/src)
for [#160](https://github.com/caelis-labs/desktop-world/issues/160).
The comparison uses the upstream named in DTW's NOTICE. The supplied
`trucua/cua` URL returned 404.

- `xauth.rs::ensure_xauthority_discovered` and
  `session_bus.rs::ensure_session_bus_discovered` cover missing SSH launch
  state. DTW avoids scanning X server arguments or process environments.
  It verifies an inherited local display or follows logind’s same-user
  `User.Display` reference, validating `Seat.ActiveSession` and matching
  user manager metadata before using the X11 authority. DTW passes only
  the needed desktop fields to its own native workers and uses the
  existing authority file via x11rb-protocol. No global environment mutation
  or XWayland fallback is involved.
- `x11/mod.rs::get_window_pid`, `input/foreground.rs::confirmed`,
  `capture.rs::capture_window_with_backends` and
  `atspi/mod.rs::require_window_element` informed the boundary review.
  DTW retains XRes PID attribution, exact focus, unobstructed client pixels
  and single-window AT-SPI proof. Session checks supplement those checks.
  No new donor code or upstream worker is included.
