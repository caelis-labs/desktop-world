# Linux X11 acceptance

DTW discovers running applications with an attributable X11 window and a subset
of installed XDG desktop entries. It reads window metadata and unobstructed client
pixels, and uses XTest for foreground focus, coordinate click, hover, same-window
content drag, wheel steps and mapped keyboard input. With a proven single window,
AT-SPI supports semantic inspection, UTF-16 text pages, native button activation
and editable text replacement.

The release matrix builds Linux x86_64 and arm64 natively on Ubuntu 24.04 with
glibc 2.39. A local Fedora candidate records its own distro, libc and ELF
requirements. An ELF architecture check or cross-build does not establish GUI
coverage. A local X11 server with EWMH, XRes 1.2, XInput 2 and XTest is required.
Wayland and XWayland are unsupported.

The native Linux `x86_64` CI lane runs source tests and headless MCP/worker
controls on `ubuntu-24.04`. It selects package-upgrade and private Xvfb/Openbox
GUI probes by changed path. CI also builds and imports a native `x86_64`
candidate for changes to archive construction, verification, managed import
or the workflows that call the Linux builder. The candidate runs
headless MCP/worker controls on the imported executable. When CI selects GUI
probes alongside the candidate, the Tk, GTK/AT-SPI and lifecycle probes run once
on that executable.
Release construction verifies both native `x86_64` and `arm64` archives on
Ubuntu 24.04 (`ubuntu-24.04` and `ubuntu-24.04-arm`), running the full private
Xvfb/Openbox GUI probes on each architecture and retaining the transcripts,
fixture readbacks and PNGs in Actions.

## Launch from a graphical terminal or a TTY

Run `caelis` as usual. For standalone use run `dtw app catalog` or
start `dtw mcp` over stdio. Catalog output may contain private app names.
These paths use the desktop of the machine **running DTW**, including
when launched by a background worker. Keep that desktop unlocked and idle
during input. Pointer, keyboard and focus are shared with its user.
Discovery does not approve applications or expand an app's scope.

With an inherited native X11 display, DTW verifies that exact local
display independently of the user's default. Without a display, DTW
follows logind's `User.Display` for its own UID. This is a session ID
and object path. DTW gets the X11 address separately from the session's
`Display` property. It checks that the session is local, active, unlocked,
belongs to the user and matches its own seat's `ActiveSession`.

Even with multiple desktops, only a verified default is used for a clean
launch. The user manager's login ID, native type and display must agree
before DTW uses the existing X11 authority. A TTY login ID does not identify
a desktop. Catalog and app workers stay on the same login.

### Diagnosing a failed launch

- For `display_unavailable`, sign in or unlock X11 on the DTW machine.
  A missing, locked, stale or unauthorized default stops discovery. DTW
  never tries a secondary login. Start from a native graphical terminal
  to use its display directly. Reconnect SSH without X forwarding.
- Check local system and user bus access, the manager's matching desktop
  metadata and the private, user-owned authority file. A matching X11
  record must be accepted by the local server. Never guess a display,
  copy cookies, dump the manager environment or loosen access controls.
  An isolated inherited Xvfb can run without a logind record.
- Restart the owning Host or MCP and start a new Session after an initial
  discovery failure, login change or authorization replacement. Reconnecting
  to an existing Host can reuse its old process. DTW pins login start,
  display and authority file. At native request, input and capture
  boundaries it rechecks these, seat activity and the default reference
  for automatically attached workers. Lock detection relies on logind's
  `LockedHint`.
  X11 cannot make a lock transition atomic with input. Inspect the outcome
  of interrupted actions before trying again.
- For `wayland_unsupported`, use native X11. Both session metadata and
  the XWAYLAND server extension are checked. A working catalog alone
  does not verify input, capture or AT-SPI.

## Build, extract and import

Use a clean checkout on a native host. This example builds the x86_64 candidate,
verifies and extracts the final archive, imports it into a new package store and
runs the headless `apps`/`exec`, worker and retired-flag controls on the managed
executable. For an arm64 host, select `aarch64-unknown-linux-gnu`.

```sh
run=$(mktemp -d)
python3 scripts/build-rewrite-candidate.py \
  --target x86_64-unknown-linux-gnu --output "$run/candidate"
python3 scripts/check-linux-candidate.py \
  --candidate "$run/candidate" --output "$run/installed"
```

Use `package import`'s returned `executable` and the matching Skill from its
package directory. The candidate reader and `SHA256SUMS` bind the bytes tested
to the archive. Linux discovery reports partial coverage and falls back to running
windows when there are no eligible entries.

## Desktop fixture

The fixture runner needs Python 3, Tcl/Tk `wish` and `loginctl` for the real
session check. The isolated run additionally needs Xvfb, `openbox` (or
`kwin_x11`), `dbus-run-session` and `xprop`. The real run checks the selected logind session
and uses the active foreground on an unlocked local X11 desktop. Run it during
a quiet interval. DTW does not restore the prior focus or pointer. Only the newly
created fixture is selected, and only its client pixels are retained.

```sh
binary=$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["executable"])' "$run/installed/import.json")
sha=$(sha256sum "$binary" | cut -d ' ' -f 1)
python3 tests/acceptance/linux_x11_probe.py \
  --real-session "$XDG_SESSION_ID" --binary "$binary" --sha256 "$sha" \
  --artifacts "$run/real" > "$run/real.jsonl"
python3 tests/acceptance/linux_x11_probe.py \
  --isolated --binary "$binary" --sha256 "$sha" \
  --artifacts "$run/xvfb" > "$run/xvfb.jsonl"
```

Add `--tty-parent` to the real-session invocation from a terminal to keep
the fixture on the verified desktop and launch the actual MCP subprocess
with a clean TTY environment and no session ID, display, authority or bus
variables. The test harness alone checks the ID to protect the fixture.
Use a fresh artifacts directory for each run. This exercises the
TTY handoff on the physical desktop without creating an SSH login.

For a physical display, run the probe in the same PID namespace as the
X server. A mismatched namespace fails
XRes identity proof even when `xdpyinfo` can read the display.

Both runs check the authorized window title and screenshot geometry, reject
invalid coordinates, read back button, entry, wheel, hover and drag events from
Tk, and require clean MCP EOF. Initial and final PNG hashes record the visual
change. Xvfb exercises the actual X11 protocol on a private virtual display.
This evidence applies to the tested architecture and private display. Physical
desktop, lock-screen and Wayland behavior require separate evidence.

## Semantics and application startup

Run the probes on the managed executable. Use the Python interpreter with the
distribution's GTK 3 GI bindings. AT-SPI also needs D-Bus, its activation
environment helper and the installed registry. Install xmodmap for the private
Unicode insertion, spare exhaustion and keyboard restoration checks. The
lifecycle probe uses a C compiler and libc headers to build a small native
X11 fixture and registers it in a private XDG directory. Both use
private Xvfb/Openbox (or KWin) displays.

```sh
python3 tests/acceptance/linux_atspi_probe.py \
  --binary "$binary" --output "$run/atspi" > "$run/atspi.jsonl"
python3 tests/acceptance/linux_atspi_probe.py --scoped-refusal-only \
  --binary "$binary" --output "$run/refusal" > "$run/refusal.jsonl"
python3 tests/acceptance/linux_lifecycle_probe.py \
  --binary "$binary" --artifacts "$run/lifecycle" > "$run/lifecycle.jsonl"
```

The separate `--scoped-refusal-only` experiment uses one GTK document and
then opens a second owned document with identical button and editor names.
In the default build the two-window observation must retain
`atspi_window_unproven` with no eligible elements. On each layout, group and named-window click/setValue
must return `unsupported_capability` before preparation or delivery. The GTK
loop publishes independent counters for changes to either editor, key events
and clicks. A changed X11 keymap also fails this experiment. A pass records
refusal on the private Xvfb instance. It leaves native grouped writes, real
KDE layouts and physical input isolation unverified.

Run the paired read experiment against **both** binaries. Set `candidate`
to the isolated `next-native` build. Select the expected behavior before
launching the probe. The opt-in GTK read must identify each sibling by its
own title and geometry, expose no actions and reject ambiguous pairings.
Both roots must still correspond to the original X11 inventory. The proof
compares both XIDs and lifetimes, the owning process instance, exact titles
and client geometry. An internally consistent later pair cannot replace the
original binding. The probe audits each request and its receipt, including
the warm-up, readback and expected refusal. An unknown outcome fails the run.

Try a plain button locator and a field locator while both windows are open.
Both writes must stop before dispatch. A selector write on the experimental
provider requires the same single window at the initial inventory and on
both sides of each read. If one window goes away, a pending selector cannot
switch to the remaining window. A fresh call after a new observation may
use the single-window contract. The provider checks the original ancestry
and the X11 inventory again after the metadata reads and before mutation.
These checks do not make separate D-Bus and X11 calls atomic. Neither flag
nor a successful read enables group or window scoped writes.

```sh
python3 tests/acceptance/linux_atspi_pair_probe.py --disabled --repeat 20 \
  --binary "$binary" --output "$run/pair-default"
python3 tests/acceptance/linux_atspi_pair_probe.py --repeat 20 \
  --binary "$candidate" --output "$run/pair"
python3 tests/acceptance/linux_atspi_probe.py --next-native --scoped-refusal-only \
  --binary "$candidate" --output "$run/refusal-next"
```

`--repeat` is the total count. Each trial gets a new Xvfb display, D-Bus
session, GTK fixture and MCP connection. A warm trial makes an extra
read-only query on its own connection after discovery. The OS cache is
unchanged. Check `summary.json` for all twenty trials, ten of each start.
Both builds must leave the editors, keymap and click counts unchanged.
The two-trial CI check covers one of each start.

The AT-SPI probe checks native reads, editable text readback and button events.
It exercises split-surrogate offsets, protected fields and multiple-window
ambiguity. The lifecycle probe verifies stopped discovery through launch and
running state, duplicate avoidance, registration loss and unsupported quit.
Running applications stay available when desktop-entry discovery is partial.
