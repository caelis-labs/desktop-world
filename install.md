# Install or update Desktop World for this Agent

**User prompt:** Install or update Desktop World for this Agent using https://raw.githubusercontent.com/caelis-labs/desktop-world/main/install.md

**Installer Agent:** the normal path is **prepare → verify in the host → confirm**. Use the current harness and its existing setup receipt or store binding. For a first default install, use the harness name for both host and profile (`caelis`, `opencode`, `pi`, `grok-build`). DSH Desktop uses host `dsh-desktop` and profile `desktop`, with support for existing `dsh-desktop` setup receipts. Antigravity App and CLI use host `agy-app` or `agy-cli` and share profile `agy`. Keep the original host, profile and store for an existing transaction. Inspect only the requested host's DTW registration.

## Prepare the selected host

After a restart, [use the saved setup receipt](#use-the-setup-receipt) and continue at its next action without downloading again.

Otherwise run **one** of the following blocks using the host's approved shell. Supply `HOST` and `PROFILE` for this invocation; when updating, also supply `INSTALLED_DTW`, the absolute executable from that host's actual DTW registration, **not** a `dtw` found on PATH. Run from the intended host workspace so the runtime can detect a conflicting project configuration. Stage all downloads outside that workspace and the source checkout. If overriding `DTW_STAGING_DIR`, supply an existing, host-approved absolute directory outside both. The download below is repository source pinned by exact blob and SHA-256, not an extra Release asset. Never pipe an unchecked response to a shell.

**macOS Apple Silicon / Linux x86_64 or arm64** (set the three shell variables above in this invocation; omit `INSTALLED_DTW` on a first install):

```sh
set -eu
launcher=$(mktemp "${DTW_STAGING_DIR:-/tmp}/dtw-bootstrap.XXXXXXXX")
trap 'rm -f "$launcher"' EXIT
curl --disable --fail --silent --show-error --location --proto '=https' --proto-redir '=https' -H 'Accept: application/vnd.github.raw+json' 'https://api.github.com/repos/caelis-labs/desktop-world/git/blobs/1e785113adf11ac9937a61c1f40a0326974a4cf0' -o "$launcher"
if [ "$(uname -s)" = Darwin ]; then hash=$(shasum -a 256 "$launcher"); else hash=$(sha256sum "$launcher"); fi
[ "${hash%% *}" = '3d9477fb8f9cbe825a3acba26a810bb0ed0ca21333140359c413627c844dbc1d' ] || { echo 'Bootstrap checksum mismatch' >&2; exit 1; }
set -- "$HOST" "$PROFILE"; if [ -n "${INSTALLED_DTW:-}" ]; then set -- "$@" "$INSTALLED_DTW"; fi
sh "$launcher" "$@"
```

**Windows x64 / PowerShell 5.1 or 7** (set `$DtwHost`, `$DtwProfile` and optional `$InstalledDtw`; do not use PowerShell's reserved `$Host` variable):

```powershell
$ErrorActionPreference = 'Stop'
$dir = if ($env:DTW_STAGING_DIR) { $env:DTW_STAGING_DIR } else { [Environment]::GetFolderPath('LocalApplicationData') }
$file = Join-Path $dir ('dtw-bootstrap-' + [guid]::NewGuid().ToString('N') + '.ps1')
try {
  Invoke-WebRequest -UseBasicParsing -Headers @{Accept='application/vnd.github.raw+json'} -Uri 'https://api.github.com/repos/caelis-labs/desktop-world/git/blobs/f46170e823718ecbf38ca1f6d48152d7c062079a' -OutFile $file
  if ((Get-FileHash -LiteralPath $file -Algorithm SHA256).Hash -ne 'd57c350faff0b963b8c888ec65b9785c28250cb7a6e6931a28b820a704256c27') { throw 'Bootstrap checksum mismatch' }
  $argv = @($DtwHost, $DtwProfile); if ($InstalledDtw) { $argv += $InstalledDtw }
  & $file @argv
} finally { if (Test-Path -LiteralPath $file) { Remove-Item -LiteralPath $file } }
```

Linux uses Python 3 from the standard Ubuntu Desktop installation for JSON decoding; macOS uses system `plutil`. The bootstrap resolves the official latest stable release once. The authenticated release manifest names one platform archive and its complete `package_id`; the native manager verifies the inventory before using it. A verified cached/current package needs no archive download. Host registration, package bindings and activation belong to the binary, not the download scripts.

Download and checksum verification can use the normal shell when network access and the temporary directory are allowed. Use the harness's one-time authorization for a command that needs to run managed executables, write the package store, or access a host's settings, logs or locks outside the workspace. See the host's guide for those paths and its separate trust or platform approval.

## Check the installation

Act on the JSON `state`; do not probe several routes in parallel:

| State | Next action |
| --- | --- |
| `verify` | Follow the receipt's `next` and any `next_action` for a host reload or fresh session. Use the **actual host connection**. Match the loaded Skill and running executable to `install` (for a host-managed copy, use its recorded identity). Call `apps` once, targeting an authorized test app or listing running apps. Use an unchanged returned ID in one `exec` with `await app.look(); await app.capture();` and check the result and image. Do not send test input or capture a user's unrelated documents. |
| `restart_required` | Save the receipt, report **prepared, waiting for restart**, and ask for one normal restart after the user saves work. Follow the host's next action after reopening. DSH Desktop goes directly to live verification. |
| `host_action_required` | Follow `next` and any returned `next_action` using the matching host guide. Keep the pending pin. If `registration.state` is `reconciling`, run `setup resume` after resolving the blocker. For a DSH receipt with `registration.state` set to `manual`, record the completed patch update, request one restart, then go directly to live verification. |

## Use the setup receipt

Save the receipt and the absolute store root before a host action or restart. Run the following commands with `receipt.install.executable`. Use `receipt.host`, `receipt.profile`, and `receipt.package_id` for `HOST`, `PROFILE`, and `PACKAGE_ID` respectively. Keep the original host even if you resume from another surface.

Pass `--store` with `receipt.store_root` so all commands use the original store. For an older receipt without this field, derive it from `receipt.install.package_path` of the form `<store>/packages/<package_id>/payload`.

- Run `setup resume HOST PROFILE` when the host guide calls for registration reconciliation or when recovering an interrupted or uncertain setup. For OpenCode and Pi, resume from the original workspace. Check the returned host, profile and package ID against the saved receipt. For a known DSH registration, start with live verification after reopening.
- Run `setup confirm HOST PROFILE PACKAGE_ID` once after successful **live** verification. Confirmation commits the pin, cleans up verified automatic backups and collects unused managed packages. Report `install.version`, the final state and any collection errors. If live verification fails, leave the transaction pending. Use package inventory or additional probes only when diagnosing a specific failure.

## Host-specific guides

[Caelis](docs/install-caelis.md) · [DSH Desktop](docs/install-dsh.md) · [Antigravity App / CLI](docs/install-agy.md) · [OpenCode](docs/install-opencode.md) · [Pi](docs/install-pi.md) · [Grok Build](docs/install-grok-build.md). After preparation, use the guide under `install.package_path/docs/` for the exact installed version. These guides describe the host integration points, version gates and supported reloads. On macOS, Accessibility and Screen Recording must apply to the launching host. Linux desktop operations require a supported unlocked native X11 session; see [platform limits](docs/product-matrix.md).

Other standard MCP clients can register the verified `install.executable` with argument `mcp` and the matching bundled `skills/dtw` Skill from the same package (see [package lifecycle](docs/package-management.md)); use one route only and never combine runtime and Skill from different packages. A denied execution or store path needs normal host authorization, not an ACL or execution-policy change.
