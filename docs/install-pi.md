# Install DTW in Pi

Start with the [common setup entry](../install.md). Use this guide only for
host-specific registration, reload, or recovery steps. Use the receipt's
`install.package_path` for registration.

## Native Pi package contract

The Pi (**1.5.2**) integration uses Pi's native Package mechanism so one package
supplies both the MCP extension and the `dtw` Skill. Each verified package
declares:

```json
{
  "keywords": ["pi-package"],
  "pi": {
    "extensions": ["./pi/index.mjs"],
    "skills": ["./skills/dtw"]
  }
}
```

Its `pi/index.mjs` uses Pi's built-in `registerMcpServer` to register `dtw` from
that package's `bin/dtw mcp` with no external runtime dependencies; Pi owns the
MCP server lifecycle. Do not modify an immutable managed package.

## Install and load the native Package

For Pi 1.5.2 in the supported personal scope, setup calls
`pi install "<install.package_path>"` on a first install and checks the
resulting registration. On macOS/Linux, setup can upgrade a single matching
managed entry by replacing its path under Pi's settings lock. It backs up
the original file and preserves unrelated settings and package entries.

Pi stores packages in `~/.pi/agent/settings.json` (often as a path relative to
that directory). Preserve all existing packages, model, provider, and
authentication settings. Do not add a separate manual MCP entry, copy/link the
Skill into another discovery directory, or install an extra MCP bridge.

Follow the receipt. Use one `/reload` in the intended Pi session or start a
new session when registration changed. If the intended session already loads
the selected package, go directly to verification. Check live `apps` and
`exec` tools, the matching `dtw` Skill, and the running executable path.

Use `pi list` for uncertain registration and in-session `/mcp` for
connection diagnosis. `pi mcp list` does not load extensions.

Complete the [first-execution check](../install.md#check-the-installation),
including read-only observation and a screenshot of an authorized test window,
and grant macOS Accessibility and Screen Recording permissions if prompted.
Then [confirm the setup receipt](../install.md#use-the-setup-receipt).
Confirmation rechecks the recorded settings file and checks for scope conflicts
in the workspace recorded during preparation.

## Permissions

Prepare may need authorization to run Pi and access
`~/.pi/agent/settings.json`, its lock and the managed DTW store. Keep any
project trust decision in Pi's normal approval flow. Final confirmation needs
DTW store access. For automatic registration it also reads the recorded
settings and workspace and takes Pi's temporary `settings.json.lock`.
macOS Accessibility and Screen Recording apply to the launching host.

## Upgrade or remove

Finish active DTW operations and prepare the same profile. If setup requests a
manual replacement, identify the previous local DTW package by its path and
use Pi's package manager in that scope. Pi identifies local packages by path,
so installing the new path while the old entry remains creates two
registrations. Keep the prior verified source available until the replacement
loads. If a command's outcome is unclear, check registration before retrying.
Reload only after the intended scope has exactly one DTW package, then verify
and confirm the saved receipt.

For removal, run `pi remove "<package_path>"` and `/reload` to stop the
extension-owned MCP process. Then
[unbind the receipt's profile in its original store](package-management.md#remove-a-host-installation).
