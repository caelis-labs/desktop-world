# Managed package lifecycle

The installer owns this CLI. Agent desktop tasks still use only `apps` and
`exec({app,source})`; no package/session management appears in those tools.

Packages expose MCP server `dtw` and bundle Skill `dtw` at `skills/dtw`, under
plugin/install ID `desktop-world` (Caelis Skill identity `desktop-world:dtw`),
with `store_schema: 1`. Update one host/profile at a time through the standard
`dtw setup` transaction below; never edit or rename files inside an immutable
store package.

## Installer Agent update workflow

Use the [single Agent entry](../install.md). The native `setup` command
coordinates the immutable store and **one** host/profile:

- `setup prepare HOST PROFILE PACKAGE_ID [SOURCE]` reconciles/imports the
  selected verified package and registers or stages the host update.
- `setup resume HOST PROFILE` reconciles an interrupted or pending registration
  without network access. A known DSH registration proceeds directly to live
  verification after reopening.
  Resume an interrupted OpenCode or Pi setup from its original workspace.
- After live verification passes, `setup confirm HOST PROFILE PACKAGE_ID`
  promotes `pending → current`. It removes verified backups from this
  transaction, including automatic DSH Desktop, OpenCode and Pi config backups, and
  immediately collects eligible packages and temporary entries from the store.
  A pending transaction needs a completed registration record or an explicit
  manual handoff. An interrupted or older pending setup without that record
  must be reconciled with `setup resume`. Confirmation checks the recorded
  DSH, OpenCode or Pi configuration before it promotes the pin. OpenCode and Pi
  checks use the workspace recorded during preparation.
  A downgrade uses the verified package from the corresponding GitHub Release.

[Use the setup receipt](../install.md#use-the-setup-receipt) for resume and
confirmation. Keep the original store, even if the host's default has changed.

- Wait for the host's supported reload or restart before confirming. External
  configuration edits, inventory refreshes, and new conversations leave a
  running parent plugin loaded. Use the supported reload where available.
  Otherwise keep `pending` and request a normal host restart.
- Antigravity setup can populate an empty global slot. Automatic live replacement
  on Unix requires a slot matching the previous managed pin and `"agy_live_swap": 2`
  in the verified **destination** package. An unmodified managed v0.6.1 can
  upgrade in place; disable and re-enable Desktop World once in the App rather
  than restarting the entire host.
  For ineligible occupied slots, [replace the slot offline](install-agy.md#replace-offline)
  with both App and CLI stopped and the old tree backed up outside discovery
  through live verification and confirmation. Never run `agy plugin install`
  on an occupied slot. A successful swap reports `registration.backup`, which
  confirmation checks and removes automatically. If the exchange is uncertain,
  keep the backup and avoid a second swap.
- After host reload, a running installation conversation with a stale tool
  snapshot can invoke one fresh verifier context (e.g., `self` subagent in
  Antigravity App) to verify live `apps`, `exec`, `look()`, `capture()`, and the
  matching `dtw` Skill before confirming.

## Store verification, paths, and low-level package commands

The low-level `package` subcommands below document the store internals; installers
use `dtw setup` instead.

A distribution package is immutable and addressed by SHA-256 of its complete
`SHA256SUMS`. The package lives at `<store>/packages/<package_id>/payload`, and
`BUILD.json` records the release version and target. Hosts such as DSH Desktop
and OpenCode switch their configuration to the new package path. Hosts that
load a plugin from their own directory receive a verified copy.

Import verifies every member, `BUILD.json` binary/Skill identity, and all
plugin versions before publishing a staged copy. Links/reparse points, unsafe
paths, case collisions, unlisted files, and unsupported store formats are
rejected. Import never executes imported content and does not edit host
configurations.

Default stores are `~/Library/Application Support/DesktopWorld` on macOS,
`%LOCALAPPDATA%\DesktopWorld` on Windows, and
`$XDG_DATA_HOME/desktop-world` on Linux (default `~/.local/share/desktop-world`).
`--store` accepts an absolute dedicated directory; existing nonempty unmanaged
directories are refused. Paths may contain spaces or Unicode; use the
returned encoded `cordis_url`, never a hand-built file URL. See
[DSH Windows compatibility](install-dsh.md#windows-host-execution-and-storage)
for external staging and authorization requirements.

`dtw package --help` (also `-h`, or no package subcommand) returns JSON with
`usage`, `manager_version`, and `store_schema` without opening the store.
Invalid syntax, host/profile names, and package IDs also fail before store
initialization with `package_error` on stderr (exit code 2).

```sh
dtw package import "/absolute/verified/package"
dtw package bind PROFILE PACKAGE_ID
dtw package activate PROFILE
```

Host/profile names use lowercase ASCII letters, digits, dot, dash, or
underscore (Windows reserved device names rejected). Activation promotes
`pending → current` and collects eligible packages older than seven days. `package status`
re-verifies every managed package on disk and is for diagnostics only.

```sh
dtw package gc             # preview
dtw package gc --apply     # collect only owned, unreferenced, old packages
```

Collection retains `current` and `pending` references for every
host and uses cross-process locks (`leases/`) to retain live managed runtimes and
their native workers, including a worker that outlives its supervisor. It never
kills a consumer; locked removals (such as active Windows executables) are
reported as `blocked` and preserved. A later collection can remove a package
whose lease has ended. A standalone `package import` reserves the package
against automatic confirmation GC until it is bound or seven days have elapsed.
Explicit `package gc` and low-level
activation use a seven-day retention window for owned staging and trash
entries. A damaged temporary ownership marker blocks collection of its own
entry. A later setup confirmation can retry blocked cleanup of verified
registration backups.

## Remove a host installation

Remove the host's DTW plugin or MCP and Skill registration and let its
connections exit. Run `package unbind PROFILE` with the managed executable from
that installation's receipt, using `receipt.profile` and the
[original store](../install.md#use-the-setup-receipt). The command removes the
profile's store binding so later GC can collect unreferenced payloads. If the
binding may have changed, use `package status` in the original store to check
that the profile still belongs to the host and package in the receipt before
unbinding. The host owns its plugin directory.
