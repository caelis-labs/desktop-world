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

For normal use, start the host or `dtw mcp` in the native X11 desktop.
This uses the inherited X11 environment. A missing `DISPLAY` or a TTY
launch never triggers automatic selection, even with only one desktop.
The host may omit desktop variables when starting a clean MCP subprocess.

On a systemd host, an operator who wants to allow Computer Use on a specific
desktop from a TTY or SSH terminal can select **one logind session ID**.
This shares the real foreground, pointer and keyboard with that user.
Keep the desktop unlocked and idle during input. Application approvals still
apply. Never take the selector from model output, a project or tool arguments.

```sh
id -u
loginctl list-sessions
# Set id to the chosen graphical login ID from that list, e.g. 17.
id=17
loginctl show-session "$id" -p User -p Seat -p Type -p Class -p Active \
    -p State -p Remote -p LockedHint -p Display
```

Check for your UID, a local seat, `Type=x11`, `Class=user`, `Active=yes`,
`State=active`, `Remote=no`, `LockedHint=no` and a local display. If there
is no such session, sign in graphically first. A TTY session ID or display
number will not select the desktop. With multiple logins, choose the intended
one explicitly. Only a login matching the user manager can be attached.

```sh
# Use the session-aware binary. Catalog output can include private app names.
DTW_X11_SESSION="$id" /absolute/path/to/dtw app catalog
# For a stdio client set the same variable on its server command.
DTW_X11_SESSION="$id" /absolute/path/to/dtw mcp
```

The selector is a process launch option. All app workers and the catalog on
that connection share the selection. Stop the old MCP server and start a
new one after a login change, an initial attachment failure or an authority
change. If the host owns that process, restart the host with the new
environment and start a fresh agent session. Remove the selector on restart
to return to ordinary graphical launch. See [Caelis](install-caelis.md)
for the built-in service.

### Diagnosing a failed launch

- If the desktop terminal works and the TTY reports `display_unavailable`,
  check which environment the **MCP process** inherited. A clean host must
  forward `DTW_X11_SESSION` explicitly. A TTY with an inherited or forwarded
  `DISPLAY` alone is insufficient. Conflicting display or authority values
  cause rejection. Use a clean non-forwarded terminal.
- The selected path needs the system bus, the user's local systemd bus at
  `/run/user/<uid>/bus`, and the X server's PID namespace. Compare the
  manager's login metadata using
  `systemctl --user show-environment | grep -E '^(DISPLAY|XDG_SESSION_ID|XDG_SESSION_TYPE|WAYLAND_DISPLAY)='`.
  The ID, native type and local display must match logind. A missing,
  stale or ambiguous manager environment requires a fresh graphical login
  or launching directly there. DTW never switches to another session.
- The manager must name a private, regular, user-owned `XAUTHORITY` file
  with a matching local record accepted by X11. Check its permissions from
  the desktop terminal. Never copy or print cookies, dump the full
  environment, guess a display or loosen access controls.
- Explicit attachment pins the login start, display and authority file.
  DTW rechecks logind including `LockedHint` on each native request and at
  capture and input boundaries. This depends on the desktop reporting
  lock state promptly. X11 input and a lock transition cannot be atomic.
  After interruption inspect the fixture before sending further input.
- `wayland_unsupported` requires a native X11 login. Both the session
  environment and the X server's XWAYLAND extension are checked.
  A successful catalog alone does not verify focus, XTest, capture or
  toolkit support for AT-SPI.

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
loginctl list-sessions
session=$XDG_SESSION_ID
python3 tests/acceptance/linux_x11_probe.py \
  --real-session "$session" --binary "$binary" --sha256 "$sha" \
  --artifacts "$run/real" > "$run/real.jsonl"
python3 tests/acceptance/linux_x11_probe.py \
  --isolated --binary "$binary" --sha256 "$sha" \
  --artifacts "$run/xvfb" > "$run/xvfb.jsonl"
```

Add `--tty-parent` to the real-session invocation from a terminal to keep
the fixture on the verified desktop and launch the actual MCP subprocess
with a clean TTY environment, the selector and no display, authority or bus
variables. Use a fresh artifacts directory for each run. This exercises the
TTY handoff on the physical desktop without creating an SSH login.

Set `session` to the matching active session ID. For a physical display, run the
probe in the same PID namespace as the X server. A mismatched namespace fails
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
environment helper and the installed registry. The lifecycle probe compiles a
small native X11 fixture and registers it in a private XDG directory. Both use
private Xvfb/Openbox (or KWin) displays.

```sh
python3 tests/acceptance/linux_atspi_probe.py \
  --binary "$binary" --output "$run/atspi" > "$run/atspi.jsonl"
python3 tests/acceptance/linux_lifecycle_probe.py \
  --binary "$binary" --artifacts "$run/lifecycle" > "$run/lifecycle.jsonl"
```

The AT-SPI probe checks native reads, editable text readback and button events.
It exercises split-surrogate offsets, protected fields and multiple-window
ambiguity. The lifecycle probe verifies stopped discovery through launch and
running state, duplicate avoidance, registration loss and unsupported quit.
Running applications stay available when desktop-entry discovery is partial.
