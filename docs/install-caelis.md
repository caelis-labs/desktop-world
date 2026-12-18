# Install DTW in Caelis

Start with the [common setup entry](../install.md). Use this guide only for
host-specific registration or recovery steps. Use the receipt's
`install.package_path` for registration.

## Install the native plugin

Each complete package includes Agent Plugins 1.0 metadata and bundles both the
`dtw` MCP server and the `dtw` Skill (`skills/dtw`), exposed under plugin ID
`desktop-world` and Skill identity `desktop-world:dtw`. Caelis supports this
layout directly through its
[plugin manager](https://github.com/caelis-labs/caelis/blob/main/docs/plugins.md):

```sh
caelis plugin install /absolute/managed/package --json
caelis plugin status desktop-world --json
```

Or enter `/plugin install /absolute/managed/package` in the Caelis TUI. Start
a new Session to load the MCP and Skill snapshot, complete the
[first-execution check](../install.md#check-the-installation), and
[confirm the setup receipt](../install.md#use-the-setup-receipt). Do not
separately register a second copy of the MCP server or standalone Skill.

**Compatibility and approval:** use a Caelis Core build that supports Agent
Plugins 1.0 identity (`desktop-world`) and `pairedSkill` routing between MCP
server `dtw` and Skill `desktop-world:dtw`. Core requests approval on first
use of each `exec.app` in a Session and reuses that approval within that
Session; a new app or new Session requires its own approval.

## Linux Host started from a TTY

For the built-in Linux service, use a Caelis Host that
[forwards the session selector](https://github.com/caelis-labs/caelis/pull/433)
and embeds a DTW version with explicit X11 selection. The original 0.7.2
binary needs the normal graphical launch. After [checking the selected
local login](linux-x11-validation.md#launch-from-a-graphical-terminal-or-a-tty),
start the owning Host with `DTW_X11_SESSION="$id" caelis`. Connecting
to an existing Host leaves its original environment in effect. Restart that
Host and start a new Session when changing the selection. A separately
installed plugin can have a different clean environment. Check the selected
package and its launch configuration before relying on selector forwarding.

## Upgrade or remove

Finish active operations before changing the registration. Caelis binds a local
plugin registration to its canonical package directory; to switch packages:

```sh
caelis plugin remove desktop-world --json
caelis plugin install /absolute/managed/new-package --json
```

Preserve unrelated plugins, start a new Session, verify the live `dtw`
connection and bundled Skill, and confirm the setup receipt. To remove DTW,
remove the plugin through Caelis, let its connections exit, then
[unbind the receipt's profile in its original store](package-management.md#remove-a-host-installation).

For macOS permissions, follow
[the common installation check](../install.md#check-the-installation).
