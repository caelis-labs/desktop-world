# Install DTW in DeepSeek Harness

Start with the [common setup entry](../install.md). Run the verified bootstrap once.
On the default Desktop profile use `HOST=dsh-desktop` and `PROFILE=desktop`.
For an existing native setup binding, keep the profile in its receipt
(`desktop` or `dsh-desktop`). If the receipt is missing, inspect only those two
binding records under the original store's `hosts/`. A legacy
`dsh-desktop.json` without `setup_host` can coexist with the native `desktop`
binding. Use the live patch to identify the registered executable when setting
`INSTALLED_DTW`.

This guide covers DSH Desktop's `cordis.patch.yml` file-URL plugin format, where
the bundled Cordis adapter mounts both the `dtw` stdio MCP client and the
`desktop-world` Skill provider from one verified package. Other DSH versions
should use their supported MCP client and Skill provider schemas.

## Permissions

In DSH's workspace-write mode, reading the registration and receipt and
downloading and checking files under an allowed temporary directory can use the
normal shell. On macOS the bootstrap needs an approved shell for managed DTW
execution and access to `~/Library/Application Support/DesktopWorld`.
Even a legacy managed binary's `--help` can need write access to its store locks.
The bootstrap's native setup also needs permission to write the active patch
when it registers automatically.

If setup returns a manual registration step, request one-time authorization
for the backup and update of `~/.dsh/profiles/desktop/cordis.patch.yml`. Save
the pending receipt in the workspace. After restart, use the live MCP tools in
DSH. The final `setup confirm` needs store access to commit and collect.
For a recorded automatic registration on macOS/Linux it also needs to read
the active patch and lock its directory. If the lock is busy, retry
confirmation after the profile operation finishes.
The permission for shell commands is separate from the macOS Accessibility
and Screen Recording grants for DeepSeek Harness.

## Windows host execution and storage

Use the host's supported executable-launch path and permissions for both
installation and the later MCP process. On Windows, extract and launch bootstrap
from an approved external directory **outside the session workspace** (and
outside any source checkout)—the common guide uses `%LOCALAPPDATA%\dtw-stage`,
or a host-approved `DTW_STAGING_DIR`.

Before installation, verify that the host permits both execution from that
staging directory and access to `%LOCALAPPDATA%\DesktopWorld` (or an explicitly
authorized `--store` directory). If the host denies either path, stop and use
its normal authorization flow; never alter sandbox policies, disable
protections, elevate opportunistically, or modify filesystem ACLs to force
access. Always register the immutable store payload (`install.executable`,
`install.package_path`, and `install.cordis_url`), never a temporary staging
copy. Keep the MCP executable and bundled Skill on the same verified package.

If a store or package command reports access denied, retain the exact error (note
that `package --help` and CLI argument validation run before opening the store,
so argument errors do not indicate corrupt archives) and obtain normal host
authorization before retrying.

## Bundled Cordis plugin

### DSH Desktop: one file-URL row

On macOS/Linux, setup automatically updates the default profile's patch when it
recognizes its structure and the existing DTW registration matches a verified
managed package in the selected binding or a compatible legacy pin. It
preserves unrelated YAML bytes and saves a private backup. An already matching
patch goes directly to live verification. For a custom DSH home, an ambiguous
overlay, complex YAML or unknown binding, follow the receipt's host action.

For manual registration, back up the active `cordis.patch.yml` (default
`~/.dsh/profiles/desktop/cordis.patch.yml`). Update the `name` of the single
inserted `desktop-world-plugin` row to the receipt's `install.cordis_url`
and validate the result. Insert a row only when the profile has no DTW
registration.

```yaml
- insert:
    - id: desktop-world-plugin
      name: 'file:///C:/Tools/desktop-world/cordis/index.mjs'
```

Keep the complete package at its immutable store path. If the profile has
competing DTW entries, identify the previous DTW-only route before changing
it. Preserve unrelated providers, settings and Skill roots. Retain the first
loader diagnostic if loading fails.

Editing `cordis.patch.yml` is **not** a live reload in DSH Desktop: the running
application keeps its earlier plugin instance active, and neither the Plugins
refresh action nor a new conversation reloads an external patch. Save the patch
once, record the completed patch update beside the pending receipt, report
**prepared; waiting for DSH restart**, and ask the user for one normal
quit/reopen after saving work. Never probe private RPCs, scan host binaries,
toggle unrelated plugins, kill shared bridges, or spawn repeated verifiers to
bypass that restart.

After reopening DSH, [perform one live check](#verify-the-running-installation).
If an existing chat retains an old tool snapshot, use a fresh chat in the
reopened app for the check.

The Cordis adapter delegates to DSH's `@deepseek-ai/dsh-mcp-client` and
`@deepseek-ai/dsh-skill-filesystem` plugins, mounting one `dtw` MCP connection
and a Skill provider named `desktop-world` scoped only to the package's `skills/`
directory. Child plugins are disposed cleanly by Cordis when the parent stops.

### Other local-package routes

For host versions supporting direct local package installation, install the
complete immutable directory from `install.package_path` and enable
`@caelis-labs/desktop-world` (which is a local package identifier, not an npm
package). Direct `file:///...` URLs with spaces and non-ASCII characters
properly escaped also work on macOS, Linux, and Windows; the adapter resolves
`bin/dtw` and `skills/dtw` relative to its own location. After host
reload/restart, run [the live checks](#verify-the-running-installation).

## Manual fallback: register the MCP server

Only if your DSH build lacks the Cordis plugin interface, add this row to
`cordis.patch.yml` in the running Desktop profile without replacing existing
entries (back up first):

```yaml
- insert:
    - id: mcp-desktop-world
      name: '@deepseek-ai/dsh-mcp-client'
      config:
        serverName: dtw
        transport: stdio
        command: '/absolute/managed/package/bin/dtw'
        args: ['mcp']
```

On Windows, use single quotes such as
`command: 'C:\Tools\desktop-world\bin\dtw.exe'` so backslashes stay literal. Put
`mcp` in `args`, never in `command`. **New rows require `insert`**; a bare
`id:` entry only overrides an already-existing row and is ignored otherwise. Keep
server names unique. Because DSH keeps running if this optional bridge fails,
verify tools directly rather than assuming chat availability implies DTW
loaded.

## Make the Skill discoverable

When using the manual fallback above, expose the matching `skills/` directory
through `@deepseek-ai/dsh-skill-filesystem`:

- For one workspace, copy the package's `skills/dtw` directory into
  `<workspace>/.agents/skills/dtw`.
- For all workspaces in that profile, add the package's parent `skills`
  directory (not `skills/dtw`) to `customSkillDirs` on the existing provider
  while preserving all other configuration and Skill roots.

## Verify the running installation

Run these checks after DSH has restarted and loaded the updated registration.
Keep the transaction pending until the live connection and `dtw` Skill match the
intended package.

In a DSH session:

1. Load the `dtw` Skill and match its base directory to `install.skills_path`.
   Check that the DSH-managed `dtw mcp` process uses `install.executable`
   (process listing on macOS/Linux, Task Manager on Windows). Use
   `install.version` to report the version.
2. Call `apps` once, with a query for an authorized test app when known.
   Use the returned ID for one `exec` with
   `source: "await app.look(); await app.capture();"`. Check the observation
   and that the image reaches the model. Some platforms can launch a stopped
   app on `look()`. Only close the test app if this check launched it.
3. After the live check passes, run `setup confirm` for the saved package.
   If the connection, Skill or capture fails, keep the transaction pending.

**Desktop is managed by the Electron app:** do not run
`dsh --profile desktop --dump-config` (DSH rejects it for the Electron-managed
`desktop` profile) and never boot a parallel CLI host or paste profile dumps
containing credentials.

## macOS permissions

GUI observation and input require **Accessibility** and **Screen Recording**
grants under **System Settings → Privacy & Security** for **DeepSeek Harness**
(the launching host application; shell-launched runs attribute to the terminal).

After granting Screen Recording, save active work and fully quit and reopen
DeepSeek Harness if macOS requests a restart or capture remains denied. Repeat
read-only `apps`, `app.look()`, and `app.capture()` before attempting input,
and check both permissions separately if either fails instead of toggling
settings repeatedly.

## Multiple Agents, upgrades and troubleshooting

All DSH Agents can reference the same immutable DTW package and Skill. Separate
stdio connections run independent execution state while still acting on the same
desktop applications; DSH decides connection sharing.

- Missing DTW tools: check the active profile, `insert` syntax, unique server
  name, executable path, and DSH bridge diagnostics before restarting.
- Tool errors on capture/input: inspect TCC/native diagnostics rather than
  reinstalling.
- Upgrades: finish active operations, update the existing registration once,
  restart DSH once, then verify and confirm.
- Removal: remove DTW's inserted entry and any manual Skill registration. After
  the connections exit,
  [unbind the receipt's profile in its original store](package-management.md#remove-a-host-installation).

## Resume after restart and finish cleanup

Save the receipt before restart. If the patch step succeeded, reopen DSH,
verify the live connection and Skill, then
[confirm the saved receipt](../install.md#use-the-setup-receipt).
Use `setup resume` only to recover an interrupted or uncertain preparation.
For a patch recorded by automatic registration, confirmation rechecks its DTW
row before promoting the pending package.

For upstream details, see DSH's
[MCP client](https://github.com/deepseek-ai/deepseek-harness/tree/master/packages/mcp/mcp-client)
and [managed package lifecycle](package-management.md).
