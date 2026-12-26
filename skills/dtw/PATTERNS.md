# Interaction patterns

Use `exec({app,source})` to run the JavaScript examples. Copy `app` from `apps`
and pass the example’s JavaScript body as `source`.
Settlement leaves foreground, focus and pointer changes in place.

[Visual fallback](#visual-fallback) · [Editing](#replace-a-value-or-trigger-typing-behavior) ·
[Reading text](#relevant-content-and-full-text) · [Menus](#native-app-menus-on-macos-and-windows) ·
[New windows](#new-document-windows) · [Recovery](#errors-and-interruption)

## Observe when needed and batch known actions

A script does not need an initial look when its next action is already known:

```javascript
await app.click({selector:{role:'button',text:'Continue'}});
```

Use `look()` for native elements or `capture()` for pixels when choosing unknown
actions or verifying effects. App context persists across exec calls. Input
normally gets an automatic readback in the outer `view`.

During navigation the first window may still be untitled. Wait for the
expected title in one call and check for any extra windows before editing.

```javascript
await app.wait({title:'Report',window:'stable',timeout_ms:10000});
```

For discovery use `await app.look({interactive:true,limit:20})`. If the view
omits a status message, read it with `await app.look({text:'Saved'})`.

Each action is sent once. DTW handles short native readiness checks and routes
within the authorized app; script completion returns the latest view. UI work
can settle asynchronously: perform another look when the expected change has
not appeared. A successful native dispatch alone does not prove the result.
If `observation.status` is `partial` or `failed`, the automatic follow-up read
was incomplete. Check `effects.dispatch` and the readable parts of the view.
Observe again if the requested effect is still unclear.

`click({target:id})` can focus an editable text control when it advertises `press`.
On macOS and Windows `focused:true` is a hint about the current receiver. To focus a field
without `press`, use a coordinate click from the current capture.
A proven undelivered semantic rejection can return an image for this fallback.
Check dispatch before choosing another action.

## Match a native name and wait for state

```javascript
const note = app.getByRole('text_field',{name:'Note',exact:true});
await note.setValue('Ready');
await note.waitFor({value:'Ready',timeout:2000});
const save = app.getByRole('button',{name:'Save',exact:true});
await save.waitFor({state:'enabled',timeout:2000});
await save.click();
```

Each use resolves the query again. `Save` excludes `Save As` here. Two
`Save` buttons are still ambiguous. Check the application's confirmation
or persisted result separately from the field value.

## Resolve repeated controls safely

Use a business key. Discard row positions after a reorder. Inspect groups
with `await app.look({full:true,role:'group'})` and follow `semantics.next`.
Duplicate names or incomplete evidence cannot identify a unique parent.

For an approved macOS edit, bind the document title and the exact group.

```javascript
const summary = app.getByRole('text_field',{name:'Summary',exact:true,
  inWindow:{title:'Ledger desk'},within:{role:'group',name:'Ledger 137'}});
await summary.setValue('Reviewed locally');
return (await summary.waitFor({value:'Reviewed locally'})).element.value;
```

For a single press, use the [verified example](SKILL.md#act-on-a-known-target)
when the platform and app expose the receipt. A compact return keeps
`effects.verifications` and omits the full view on success. If the title,
parent, control or receipt cannot be proven, keep every constraint and stop.

### Recover a lost reply

Record the intended change before submitting. After a disconnect, reacquire
the original app, document and key. Discard old IDs and frames. Start with
`await app.look({full:true})`. Check the durable record or history. A button
that remains available does not authorize another press.

In the owned Ledger fixture, `Check receipt` queries history without submitting
a review. It still requires permission for a click. When that inspection is
authorized, use a separate call on the original record.

```javascript
await app.getByRole('button',{name:'Check receipt',exact:true}).click();
return (await app.getByRole('static_text',{name:'Confirmed · 137',exact:true})
  .waitFor({state:'attached',timeout:2000})).element.name;
```

Report any unresolved intent and preserve the original dispatch evidence.

## Replace a value or trigger typing behavior

Identify the field and its actions with `look()`. For a field advertising
`setValue`, replace its native value and read it back.

```javascript
const field = {role:'text_field',text:'Name'};
await app.setValue({selector:field,value:'Updated name'});
await app.look(field);
```

Compare the control's `value` in the outer `view` with the requested value.
Verify a save from the application's confirmation or persisted content.

For typing events on macOS, click an editor and type in one script. To
replace the existing selection with a full-field edit, select all first.

```javascript
const field = app.getByRole('text_field',{name:'Search',exact:true});
await field.click();
await app.keypress('META+A');
await app.typeText('example');
await field.waitFor({value:'example'});
```

When the click confirms editor focus, DTW checks the same editor during
select-all and typing. For an already focused field on macOS or Windows
you can also pass its observed ID to `app.typeText({target,text})`.

Inspect completion/results or the Submit state before continuing. A setter can
read back the correct value while those application behaviors never ran.
Targets in examples stand for IDs from the actual observation. Build the
`exec` argument object with a JSON serializer when embedding user text in
`source`; do not interpolate unescaped text into JavaScript.

## Visual fallback

Use the current PNG when the target is distinct and has a clear interior
point. Start with a pixel-only capture when you need a screenshot.

```javascript
await app.capture();
```

If needed, crop to the bottom-right quarter. DTW may resize the PNG.

```javascript
await app.capture({region:{x:0.5,y:0.5,width:0.5,height:0.5}});
```

For [guarded input](API.md#guarded-images) on macOS, use an already focused
window. Request `await app.capture({semantics:true,boxes:true})`. Inspect the matching
PNG. Only use validated regions. Pass the exact frame string and the chosen
PNG pixel coordinates as literal data in the next `exec` on this connection.
Use `await app.click({x,y,frame,guard:'unchanged_patch'})`. A refusal
consumes the frame. Stop and reobserve, keeping the guard.

For an ordinary visual click, if the point lies at the center of the
current crop, use `await app.click({x:0.5,y:0.5,unit:'fraction'})`.

Fractional points use the returned image or crop, excluding margins around a
preview. For raw pixels use `image.width` and `image.height`. DTW maps the point
through crop and scaling. For unguarded clicks reuse this PNG only while its
content and coordinate mapping still apply. Each new crop uses the full
canvas as its reference.
Use `capture()` for a full image again, or `look()` to switch the automatic
readback back to native elements when available.

Inspect the automatic image after input before choosing a newly revealed
control. Use the new mapping when `image.coordinate_reset:true` appears.
Unrelated changes, such as new messages away from a fixed composer button, do
not require a new point. If the control itself moves within the app, locate it
again from the updated image. A complete semantic query can miss self-drawn
controls. Use a visual read to check them.

## Relevant content and full text

On a crowded page, narrow the native traversal instead of repeating the same
bounded preview:

```javascript
await app.look({role:'static_text',text:'order number'});
```

Inspect the returned targets, then request only the text the task needs:

```javascript
return await app.readText({target:'w1.e12'});
```

A page returns `text`, `next_offset`, `total_length` and `unit:'utf16'`. Continue
with `{target:'w1.e12',offset:page.next_offset}` while it is non-null; do not insert
a new look between pages of one revision. A fresh look establishes new content.
Keep reads bounded by the task and return/print the relevant part rather than
collecting a whole document into the tool output. A field's truncation marker or
revision is not proof of its omitted text. Unsupported text can still use images;
permission/identity failures require recovery before more work.

## Native app menus on macOS and Windows

```javascript
await app.look({scope:'menu',text:'File'});
```

On macOS and Windows, menu inspection reads native menus without preparing input. Filter
by menu/command name, then click a freshly returned exact ID. Normal actions
prepare the authorized destination automatically. A command still needs a live,
enabled, app-owned target; incomplete discovery does not prove uniqueness.
Windowless menu extras and Dock roots are separate capabilities.

For a known native menu path on macOS, call e.g.
`await app.invokeMenu({path:['File','Export','PDF']})`. This distinguishes two
commands named `PDF` under different parents. To open a control's context menu,
use `await app.showMenu({target:id})` only on a control advertising `showMenu`;
inspect the actual menu before choosing an item. For a native popup use
`await app.selectOption({target:id,option:'Finance'})` and verify the new choice.
Neither action substitutes a coordinate gesture for a stale or unsupported control.

## Dialogs and application lifecycle

A look starts a stopped installed app on supported providers and waits briefly
for a window. A running app can legitimately have no visible window. This is an
observable state, not proof of a ready editing target. Look again if startup is
still settling; avoid repeated typing into unproven targets.

Popovers, menus and save sheets may appear as app scene layers. Use their current
semantic target or capture coordinates. On macOS and Windows, normal quit can
leave a save sheet. On Linux X11, use the app’s ordinary close UI or its
close-window chord when appropriate.
Do not repeat an action with unknown effects.

## Input readiness

Keep related input in one script. Normal actions prepare the authorized
app/window automatically. Use `app.focus()` only when explicit focus is part of
the task. macOS prefers working background capabilities; when needed it uses
the foreground/real mouse directly. Windows and X11 use foreground input.
Foreground, focus and pointer changes stay in place. Verify menu and receiver state
before further input.

On a shared Mac, prefer `setValue` and native actions. Keep a field edit and
its verification in one script. DTW handles routing automatically.
After opening a new form, observe its own controls before typing.

DTW checks identity, destination and input cleanup internally. If the user
switches the selected app/window during a script, further input stops. Inspect
the new state in a later execution; never replay an unknown input. A confirmed
quit or current-window closure ends that script's input scope; an unresolved
save prompt does not establish termination.

## Errors and interruption

Read `failure.call`, `failure.operation` and `failure.dispatch` when present.
Aggregate `effects.dispatch` can also count earlier actions in the same script.
After an interruption or an unknown dispatch, observe the UI before issuing a
new action. A new MCP request executes new work.

| Result | Next observation |
| --- | --- |
| `capture_required`, `stale_scene`, `outside_app` | Inspect the attached image if available. Otherwise capture again. Choose a point from the current image. |
| `view.image.error` | The read produced no usable coordinate binding. Resolve the reported capture problem, or use a proven native control from `look()`. |
| `target_changed`, `selector_ambiguous`, `selector_unproven` | Use a targeted `look()` to find the current control. Inspect role, name, and scope before choosing an ID or locator. |
| `condition_already_true`, `condition_unproven` | The verified click stopped before dispatch. Check the original receipt and document. |
| `verification_unknown`, `verification_unsatisfied` | Stop writes and [inspect the original record](#recover-a-lost-reply). |
| `text_delivery_unconfirmed` | Inspect the intended field by value or screenshot before typing again or submitting. |
| `focus_changed`, `element_not_editable` | Read the intended field, focus and value. Account for any partial text before deciding how to continue. |
| `native_input_busy` | Let the other operation settle. Read the app again before deciding whether the change is still needed. |
| `screen_locked`, `desktop_unavailable` | Stop until the desktop is available. Inspect the current app and outstanding effects before resuming. |
| `wait_timeout` after New/Open | Continue observing for the destination without repeating the action. |
| `observation.status` is `partial` or `failed` | Check dispatch evidence. Read again if the returned view cannot verify the requested effect. |

See [execution results](API.md#run-app-javascript) for receipt and cancellation
details, and [provider boundaries](API.md#provider-boundaries) for permissions
or platform-specific capture and input errors.

## Hover and content drag

Use `app.move({x,y})` with current image pixels to reveal hover UI; inspect its
returned observation before choosing another action. A drag is one transaction:

```javascript
await app.drag({path:[{x:120,y:180},{x:360,y:240}]});
```

No down/up state is managed by the script. The current path must stay within one
window on one display, avoiding overlays and transparent gaps. Cancellation or a new obstruction
releases the button and reports uncertainty; inspect before new input. A second
coordinate action can use the same image mapping when its target remains valid;
DTW refreshes and checks the relevant pixels internally. Inspect a new capture
when hover reveals a control you have not yet seen or the returned view reports
changed targets/geometry.

## Script snapshots and scrolling

```javascript
const view = await app.capture({});
print(view.windows.map(w => ({id:w.id, bounds:w.bounds})));
```

`look()` also returns all current metadata inside the script, even when its tool
message is `{kind:"unchanged"}`. Request `full:true` only to republish a tool baseline.

```javascript
await app.scroll({delta_y:80});
```

DTW captures and uses the active surface's center when no anchor is supplied.
For a nested scroll pane, first inspect a capture and provide its x/y. Deltas
are integer wheel steps between -100 and 100, not pixel distances.

A standard macOS/Windows title-bar drag uses native window position when proven and
writable. Use a current image, start in empty title-bar space away from buttons,
and keep the supplied path inside that window. The destination must fit one
display. Inspect fresh bounds/image afterward; moving a window resets coordinates.

## New document windows

Wait for a new window after an input that should create one. A delivered chord
alone does not prove that the app has finished creating the window.

```javascript
// Use the application’s New shortcut (CTRL+N here, commonly META+N on macOS).
await app.keypress({keys:['CTRL','N']});
await app.waitForNewWindow({});
await app.typeText({text:'New document text'});
```

The wait also works in the next exec. A timeout stops with the latest view;
it does not resend the shortcut.
