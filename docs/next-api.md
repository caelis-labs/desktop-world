## Candidate API for supervised tests

Use this section only with the matching local `next-native` build. The validation supervisor checks the executable, Skill, API and examples together before opening MCP. The version string alone does not identify support. The tested fixture uses macOS AppKit. A provider may refuse a combination. Keep every constraint on refusal and stop. The two tools remain `apps` and `exec`.

### Locators and preconditions

The automatic read after a scoped action stays semantic even if an earlier
turn returned an image. Empty semantics do not trigger an implicit image on
a restricted connection or while a verification remains unresolved.

`app.getByRole(role, {name, exact, inWindow, within})` accepts an exact window title in `inWindow: {title}` and one exact named ancestor in `within: {role, name}`. Both are optional. A child uses ordinary name matching. Specify `exact: true` for the business key. Roles allow 1–64 characters. Parent names, window titles and verification names allow 1–256 characters. Empty, NUL and whitespace-only constraints are invalid. Use plain data objects.

- `locator.click({timeout, verify})` and `locator.setValue(text, {timeout})` wait only before a single attempted write. `timeout` is an integer from 0 through 10000 ms, bounded by the remaining execution time. Zero requests a single check. A dispatch, an uncertain result or a changed receiver ends the attempt.
- On AppKit, passing an explicit action timeout (including zero) requests a fresh check of the underlying control even without a title or parent. Scoped setters recheck the original accessibility root and control after dispatch and compare the exact UTF-8 bytes returned by that control. A value normalized by the application may produce `value_mismatch`. Inspect the result before considering another write.
- `locator.waitFor({state, value, timeout})` requires a state or a value. States are `attached`, `detached`, `enabled` and `disabled`. The maximum read timeout is 30000 ms. Reuse the locator recipe, never an element ID from another connection.
- An explicit window title requires a complete inventory and a fresh check of the app's running instances. A change of membership stops the call. A scoped wait binds the observed group and the control whose state it is waiting for. Replacing either object with a namesake cannot satisfy the same wait.
- All relevant pages must establish the unique receiver. A duplicate title, group or target stops the action. Inspect `failure.diagnostics.stage`, `failure.diagnostics.selector`, coverage and any candidate context. A context string is a hint for a fresh query. It confers no permission.
- `selector_not_found` requires a complete search. `selector_unproven` means proof was incomplete. `selector_ambiguous` means multiple matches. `wait_timeout` can result from an unmet condition. Keep unsupported constraints intact on `unsupported_capability`. Never retry a mutation by dropping the parent, title, guard or verification.

### Checking a transition

Only a locator click accepts `verify: {role, name, transition: "appeared", timeout}`. The predicate is an exact name and role in the selected window. Use a record-specific receipt. Its timeout defaults to 2000 ms, accepts 0–10000 ms and shares the script deadline. A complete pre-action observation must prove absence. A pre-existing receipt yields `condition_already_true`. Insufficient baseline evidence yields `condition_unproven`. Neither authorizes a click. Both samples must remain on the original window and document. On macOS each page must match the retained accessibility root, title and any published `AXDocument` value. A different document under the same title invalidates the comparison. The worker keeps the identifier private. If the app exposes no document identity, an undetectable in-place replacement remains possible. Check a durable, record-specific result separately.

The AppKit provider checks absence again after preparing input. It then checks the input target and modal state immediately before the press. No OS transaction joins these checks with dispatch.

A positive result reports `verification` and `effects.verifications`. The latter keeps up to eight entries and an optional `verifications_omitted` count. Each entry identifies the call, predicate, before, after and status. For host display use the MCP result's `_meta["dev.caelis.dtw/action-summary"]`, tied to the corresponding execution. Never take an action count from JavaScript return data. `failure.dispatch` describes only the failed action. Successful dispatch proves delivery to a route. A visible transition establishes the observed predicate. Confirm durable state separately for consequential tasks.

On `verification_unsatisfied`, `verification_unknown`, unknown dispatch, cancellation or a lost reply, stop all related writes. An unresolved verification restricts subsequent operations in the same script to passive reads, including after `catch` or `finally`. The supervisor must retain unresolved intents across calls and reconnects. Inspect the original record through an approved read path before deciding what remains unknown.

### Images

Request `app.capture({semantics:true, boxes:true})` and omit `return` to publish the image. A crop uses `region:{x,y,width,height}` in fractions of the captured area. Use only the matching PNG and `view.image`. `alignment:"validated"` describes agreement at observation time. Missing, unknown or unsupported alignment provides no usable boxes. An omitted region can indicate clipping, ambiguity or occlusion.

For a low-risk authorized click use the published `frame` and PNG pixel coordinates on the same connection and application. `guard:"unchanged_patch"` additionally checks a full 32 by 32 opaque pixel patch. The match uses a single fresh private capture. DTW rejects a detected geometry change even if the window could return to its earlier position. It uses the center of the requested PNG sample when mapping the point back to the native image. A changed window, layout, stack, display, unavailable sample or stale token can yield `stale_scene`. A denied attempt also consumes the match. A refusal before dispatch leaves the automatic follow-up semantic. Obtain a fresh view and reconsider the task. Never remove the guard to force the click. Avoid pixel input when a business locator can express the target.

### Host limits

The host may launch `dtw mcp --observe-only` or `dtw mcp --no-foreground`. Both prohibit implicit launches. The former rejects mutations with `observation_only`. The latter returns `foreground_required` when the route lacks a proven passive implementation. The candidate has no approved write routes under this flag. Combining flags enforces both. An active session cannot loosen the limits. A passive read still requires an approved data scope. Never request access to other windows, credentials or personal content to resolve a failed check.
