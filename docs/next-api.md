# Native actions and verification

Launch `dtw mcp`. The two tools are `apps` and `exec({app,source})`. The
[bundled API](../skills/dtw/API.md#locators) is the reference for supported
providers, exact names, titles, timeouts and waits. Use the [Skill](../skills/dtw/SKILL.md)
for the shortest examples. The [supervisor](next-validation.md) checks the
executable, Skill and references together before opening MCP.

## Locators and preconditions

The host approves the app, document, record and operation. DTW tries
background delivery when it can establish the receiver. The OS or app can
still bring a window forward. A running-state check ends with `apps`.
A general `exec` may launch an app. Do not depend on a startup flag to enforce
a host approval decision.

- A title requires a fresh inventory of running instances. A change in
  membership stops the attempt. A scoped wait binds the observed parent
  and control. Replacing either object with a namesake cannot satisfy it.
- All relevant pages must support the selection. Candidate context helps
  form a new query. It grants no authority. Preserve the parent, title,
  frame and verification requirements after any refusal.
- A scoped action requests semantic follow-up even after an earlier image.
  While verification is unresolved, an empty tree cannot trigger an
  implicit image. Explicit capture still needs an authorized data scope.

## Checking a transition

For a [verified press](../skills/dtw/API.md#verify-a-click), AppKit rechecks
absence after input preparation, then the receiver and modal state just
before dispatch. The OS provides no transaction around those checks. Where
available, the provider checks `AXDocument` privately. An app without a
document identifier can replace content invisibly under the same title.

For host display use `_meta["dev.caelis.dtw/action-summary"]` and correlate
its execution ID. Script return values are untrusted. `failure.dispatch`
describes the failed action only. Check `effects` for earlier calls, including
caught errors. Track input delivery, observed transition and persistence
separately. Preserve the pending intent after a timeout, interruption or
lost reply. The host owns that state across calls and reconnects.

## Images

Follow the [frame contract](../skills/dtw/API.md#guarded-images). A validated
box describes the published PNG at observation time. A patch match checks
visible pixels. Neither proves the business identity of the record. A guarded
left click requires the exact receiving window to be focused already. A refused
frame check must leave input undispatched and the follow-up semantic. Obtain
new evidence before deciding whether the original action is still needed.
