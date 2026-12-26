---
name: dtw
description: Use when a task requires inspecting or operating an app through its desktop interface.
---

# DTW

Use `apps({query})` from the desktop-world plugin. Copy the matching `app`
into `exec({app,source})`. Write `source` as an async JavaScript function body.
Await each step. Keep related actions in one script. Omit `return` for the
updated view or return a small answer.

Serialize apps and exec on the same connection, including read-only calls.
Connection busy means nothing was queued. Wait for the previous call to settle.
Never replay an action with unknown dispatch. Inspect its effects first.

## Act

Start directly when the control is known. Replace a field and check its value
before continuing.

```javascript
const note = app.getByRole('text_field',{name:'Note',exact:true});
await note.setValue('Ready');
await note.waitFor({value:'Ready'});
```

For typing events on macOS use `await note.click(); await app.typeText('text');`
in one script. DTW checks the confirmed editor again and handles foreground
routing. Typing inserts at the current selection.

On Linux X11, typeText preflights the whole string against keyboard group zero.
It can temporarily borrow unused, non-modifier keycodes for Unicode insertion.
Keep the desktop idle and verify the inserted text. If no spare is available,
stop. Only use an advertised setValue when full replacement is intended.

## Inspect

- Use `await app.look()` to inspect, `look({text:'Receipt'})` for specific
  content or `look({interactive:true})` for controls. The controls view hides
  passive text. Follow `semantics.next` with `app.look({cursor})` if needed.
- For repeated names, scope to a proven parent when supported. If the match is uncertain, inspect again and stop before writing.
- Copy an Elements ID with the right label, context and action in brackets.
  Use `await app.click(id)` for `press`. Check disabled or unknown state.
- For visual targets use `await app.capture()`. Click inside the target using
  coordinates from the latest returned PNG. DTW handles resizing and mapping.

## Verify

Use `waitForNewWindow()` after opening a new window. Check the resulting
field, confirmation or saved content. Inspect errors and action issues.
Dispatch alone cannot verify success. If focus changes, input is interrupted
or delivery is uncertain, read the current state before further action.
Wait for a busy app or locked desktop to become available. Never replay
uncertain input.

[Examples and recovery](PATTERNS.md) · [Exact arguments](API.md#methods)
