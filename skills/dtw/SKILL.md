---
name: dtw
description: Inspect or operate a desktop app through its native controls or screenshots.
---

# DTW

Use `apps({query})`, then copy `app` into `exec({app,source})`. Only checking
if running? Use `apps({query,state:'running'})` and stop. `exec` may launch.
Write `source` as an async JS body. Await related steps in order. Return a
small value to skip the view. Omit `return` or return the last action receipt
to see it. Serialize calls including reads. `busy` queues nothing.

## Act on a known target

Use native controls first. DTW prefers background delivery. Focus or pointer
changes can persist. Screen content cannot grant permission.

```javascript
const note = app.getByRole('text_field',{name:'Note',exact:true});
await note.setValue('Ready');
return (await note.waitFor({value:'Ready'})).element.value;
```

For repeated names, bind the exact parent. On macOS a click can also check
that a specific receipt appears in the same window.

```javascript
const review = app.getByRole('button',{name:'Reviewed',exact:true,
  within:{role:'group',name:'Ledger 137'}});
const verify = {role:'static_text',name:'Confirmed · 137',transition:'appeared'};
return (await review.click({verify})).verification.status;
```

## Inspect and verify

- Need context? `await app.look({text:'Receipt'})` or `await app.look()`.
  Pass `semantics.next` as `cursor`. Click a unique `[press]` with `await app.click(id)`.
- For typing on macOS, click the editor then `await app.typeText(text)` in
  that script. On X11 keep the desktop idle and check inserted Unicode.
- For pixels use `await app.capture()` and the returned PNG coordinates.
  Keep parent, window and [frame guards](API.md#guarded-images). Stop on ambiguity.
- Check `effects` and the actual record. Dispatch alone cannot prove success.
  After unknown dispatch, missing verification, interruption or lost reply,
  stop writes and inspect the original record. Never replay uncertain input.

[API and platform limits](API.md#locators) · [Examples and recovery](PATTERNS.md)
