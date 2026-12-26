# Harness integration

Configure `dtw mcp` as a standard local stdio server with the bundled Agent Skill.
It exposes `apps` and `exec({app, source})`. See the [installation guide](install.md)
and [app API](../skills/dtw/API.md).

## Explicit target for policy inspection

Every `exec` request contains the exact `app` identity returned by `apps`. The result echoes it. Harness policy can inspect this ordinary string before dispatching the tool call. Do not assume all identities are bundle IDs: discovery can distinguish duplicate installed applications with explicit paths. DTW owns startup where supported, instance/window routing and native references; the script uses the documented app methods rather than process IDs or a public `window_ref` argument.

The Harness is responsible for any approval, allow/deny policy or persistence of decisions. DTW does not accept approval assertions, create grants, request approval callbacks or renew authorization. The app ID is target identity rather than a secret or a permission token. DTW's capability description reports implementation support and execution conditions.

## Standard client behavior

Each `exec` waits for its execution result. Clients do not need to implement a custom submit/poll state machine. They can send standard MCP `notifications/cancelled` for an in-flight request and close stdin when disposing of the server. The response's `execution_id` identifies the execution. The JSON-RPC request ID belongs to the transport, not to app-operation arguments.

Preserve returned action receipts, including uncertainty. An exception after an action may leave the action applied. A lost connection cannot prove that an action did not occur. There is no public `result` or polling tool. An identical retransmission of a retained MCP request ID refers to its existing execution; a new request ID executes new work. Do not retry uncertain input as a new call. The server does not claim that a successful MCP response means a business task was completed.

The [MCP cancellation specification](https://modelcontextprotocol.io/specification/2025-06-18/basic/utilities/cancellation) defines the standard notification and request-ID relationship. Annotations are presentation hints; use the Harness's existing policy mechanisms if a policy is required.

Each call settles its own focus/input scope. Keep explicit focus and follow-up
input in one `exec`; on Windows, opening a native menu and choosing its item must
also share that boundary to preserve the checked input scope.

## Background delivery and verification

Use the same `dtw mcp` entry point for discovery and actions. DTW chooses
delivery for each operation. Native reads and proven background actions
avoid taking focus when possible. Some operations require the foreground
or can move the pointer. For a running check, use `apps` with
`state:"running"` and stop. A general `exec` may launch its target.

Ship the executable with its bundled Skill. Bind approval to the document,
fields, business key and operation. On refusal keep all [locator and frame
constraints](../skills/dtw/API.md#locators). On reconnect discard frame
tokens and element IDs. [Retain pending intent](next-agent-tasks.md)
through cancellation or a lost reply. Check dispatch, the observed UI
transition and durable state independently. The [integration probe](next-validation.md)
checks the same staged files through standard MCP and a temporary Caelis install.

## Session and operating-system boundaries

One MCP connection owns multiple app contexts. A→B→A preserves each app's committed
state and still-valid references. Separate connections isolate state and receipts;
Agents sharing a connection also share that state. The current connection executes
app executions sequentially. Native resource coordination remains inside DTW; clients do
not implement private grants, callbacks, renewal or a submit/poll state machine.

On macOS, Accessibility and Screen Recording permissions are OS prerequisites,
not Harness approvals. On Windows, host execution/file policy and desktop access
also constrain the launched process; see [DSH compatibility](install-dsh.md#windows-host-execution-and-storage).
Use only supported and authorized host execution paths. A denied operation must
follow the host's normal authorization process, not a sandbox-policy or ACL change. A returned app ID is target identity, never proof of user consent.
Parent exit, broken output and stdin EOF close native resources. Cancellation
cannot undo already delivered input; preserve uncertain receipts and independently
observe before deciding whether another action is appropriate.

Use ordinary tool discovery and load detailed schemas only when needed. The Skill
is a general operation/capability manual: reusable guidance for file pickers, forms,
dynamic controls and large trees belongs there; task-specific application recipes
do not. Use the [host installation routes](install.md) for Caelis, DSH, agy,
OpenCode, Pi and Grok Build. Pi packages register the MCP server through the
host's `registerMcpServer` API and declare the canonical Skill in `package.json`;
Grok Build consumes the existing compatible plugin, while OpenCode uses its
native MCP/Skill configuration. The [new-host acceptance](agent-install-acceptance-2026-11-17.md)
records the tested package and platform boundaries.

## Sharing a Mac

Use a separate MCP connection per agent. Keep each dependent sequence of
edits and readbacks in one `exec`. From the first attempted window or app
mutation through script cleanup, DTW reserves that process instance against
competing DTW writers under the same macOS user. A competing write can return
`native_input_busy` before dispatch. Reads can see intermediate state. Different
applications still share the physical desktop and any foreground resources.
This does not coordinate older builds, other automation or human input.

The standard `dtw mcp` launch needs no desktop policy settings. DTW prefers
native and window-directed input. It can prepare the foreground or use the
physical pointer when necessary. A script can therefore affect the shared
desktop. Applications can also raise windows themselves.

On macOS a worker can temporarily prevent idle display sleep during input.
The request ends at script settlement or worker exit, with a system timeout
of 120 seconds per worker as a backstop. Idle connections and read-only
observations do not keep the display awake. No request spans model turns.
DTW never wakes or unlocks the Mac. On `screen_locked` or `desktop_unavailable`,
suspend work and refresh the view once the session is active again.
