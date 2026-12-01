# Install DTW in Grok Build

Start with the [common setup entry](../install.md). Use this guide only for
host-specific registration, inspection, or recovery steps. Use the receipt's
`install.package_path` for registration.

## Install the native plugin

Grok Build (**1.0.77**) installs DTW through its plugin layout
(`.claude-plugin/plugin.json`, `.mcp.json`, and bundled `skills/dtw`), exposing
plugin ID `desktop-world`, MCP server `dtw`, and Skill `dtw`:

When the receipt asks to install into the empty slot, run
`grok plugin validate "<install.package_path>"`. After the user approves
trusting this package, run `grok plugin install "<install.package_path>" --trust`
once. Run `setup resume` once to verify the copied bytes and the discovered Skill
and MCP entries. Its `registration.copy_path` identifies the copy under
`~/.grok/installed-plugins/<key>`. A `verify` receipt already contains this
check.

For a failed or ambiguous check, use `grok plugin details desktop-world` or
`grok mcp doctor dtw --json` as appropriate. Grok owns its installed copy and
loads plugin-provided MCP servers outside `grok mcp list`.

## Permissions

Use the shell's normal authorization for Grok commands that need access to
its user profile, plugin copies or sessions. `--trust` is a separate user
decision about the plugin. Final confirmation needs access to the DTW managed
store.

## Load and verify

Start a new Grok session to load the installed plugin; external CLI plugin
commands do not refresh an existing session's snapshot, and shared host
processes must not be killed to force reload.

In the new session, confirm live `apps` and `exec` tools, matching plugin Skill
`dtw`, and running executable path under `~/.grok/installed-plugins/<key>`.
Complete the [first-execution check](../install.md#check-the-installation),
including read-only observation and a screenshot of an authorized test window,
and follow macOS Accessibility and Screen Recording guidance.

After those live checks pass,
[confirm the setup receipt](../install.md#use-the-setup-receipt).

## Upgrade or remove

If the receipt identifies one verified previous copy, validate the destination
package and obtain trust approval before removing the old registration. Finish
active DTW operations, run `grok plugin uninstall desktop-world --keep-data`,
then install the new path with `--trust`. A different path can install a second
copy even with the same plugin name. Duplicate, disabled or unknown copies
require review in the intended profile.

If either mutation has an uncertain outcome, inspect the slot first. Keep
`registration.previous_source` available for recovery until the replacement
passes verification. Run one `setup resume`, then start a new session, verify
the live tools and Skill, and confirm. Grok owns cleanup of its plugin copies.

For removal, uninstall the plugin through Grok's plugin manager. After the
connections stop,
[unbind the receipt's profile in its original store](package-management.md#remove-a-host-installation).
