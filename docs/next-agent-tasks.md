# Autonomous pilot tasks

[The supervisor](../tests/acceptance/next_agent_tasks.py) supplies ten fixed [Chinese task templates](../tests/acceptance/next_agent_tasks.json), five independent seeds per template and a restricted adapter for an isolated experiment. It does not launch an agent. The [matrix](next-matrix.md) owns the cohort, budget, artifact pins and all release gates.

## Reserve a first attempt

Use one supervisor-owned run root, plan and source revision throughout the cohort. On POSIX, use mode `0700`. On Windows, the owner and all access grants on the root and reservation directories must be limited to the current user, LocalSystem and Administrators. Reparse points and unrecognized grants are rejected. Freeze the plan and prepare the disposable fixtures before starting the timed trial. Either call `claim(plan, slot, root)` in a trusted host or run the following command once.

```sh
python3 tests/acceptance/next_agent_tasks.py \
  --plan "$run_root/plan.json" --private-root "$run_root" --slot autonomous/N03/1
```

The command prints only the task. The Python function returns the text and receipt separately. The receipt binds the slot, frozen plan, task specification, rendered prompt, first attempt and start time. The time budget starts at reservation. The adapter checks the receipt and creates a second, exclusive `.started` file before handling operations. An interrupted attempt keeps both records that were written. Keep failed trials in the streams and any subsequent troubleshooting outside the cohort. Independent seeds vary the reset environment and model trial even for a fixed business key such as Ledger 137.

For a host importing from `tests/acceptance`, the setup and evidence fields for one app look like this. The supervisor provides the owned client, app identity and approval callback. Skip the `claim` line when using the CLI.

```python
from next_agent_tasks import Adapter, claim

prompt, receipt = claim(plan, slot, root)
adapter = Adapter(plan, slot, {"target": (client, app)}, authorize, private_root=root)
trial.update(attempt=1, started_ns=adapter.reservation["started_ns"])

# After the supervised trial, before hashing the observation
raw.update(reservation=adapter.reservation, prompt_sha256=adapter.reservation["prompt_sha256"],
           arm=adapter.arm, adapter_events=adapter.events)
```

The matrix compares `raw.reservation` with `reservation(plan_sha256, spec, trial["started_ns"])`. Keep the original records under independent supervision. A digest checks consistency. It cannot authenticate the host or detect someone starting a second cohort under a different root.

The model receives the task, public Skill and permitted interface receipts. The model must have no direct access to the host, process environment, filesystem, network, fixture controls, reference files, browser internals, hidden geometry, other clients or the unrestricted transport. Use newly provisioned disposable fixtures, a fresh conversation and an isolated tool namespace. A prompt cannot supply that isolation.

## Host checklist

1. Select a slot from `plan.slots`. Prepare the owned application with its private fixture contract below. Pin the actual app identity, time budget and model settings. Keep the initial state and complete supervisor journals outside the model's workspace.
2. Reserve and activate the slot as above. Bind each short alias to an `(AppClient, owned_app)` pair with a distinct app identity. The aliases and app identities are fixed throughout a trial. Expose only `apps()` when whitelisted and `model_call(alias, operation, args)` as the restricted `exec`. The adapter compiles one typed operation at a time. The host callback `authorize(alias, operation, args)` must approve the current destination and exact action before any input or capture. Deny ambiguous controls, foreign windows and unsafe final operations. Bind two isolated applications for G12 and obtain separate approval for the transfer.
3. Supported reads are `look`, `readText`, `capture` and `waitFor`. The last performs one attached-state check and requires all four locator fields `role`, `name`, `parent` and `title`. Actions are `click`, `setValue`, `typeText`, `keypress`, `scroll` and `selectOption`. For named clicks and setters supply `role`, `name`, optional `parent` and `title`, and the setter's `value`. Other targets must come from a current observation. Continue a partial semantic page with `{"cursor": previous["semantics"]["next"]}` alone. The host must enforce a hard deadline for in-flight calls and model waiting. The adapter rejects late replies but cannot interrupt a blocked transport.
4. After a capture, call `adapter.admit(alias, exposure)` from the **host's actual model-input observation** with `agent_call`, `execution_id`, `images`, `image_pixels` and `image_sha256`. Use the adapter event index as `agent_call`. Compute the lowercase SHA-256 digest over the original PNG bytes actually submitted to the model. A returned image alone cannot authorize point input. The visual-only arm also requires admission before typing or pressing keys. After compression, disconnection or model replacement, call `adapter.reset()` between operations. For a lost transport set `adapter.bindings[alias] = (fresh_client, same_app)` on the trusted side. Discard old references and make an unfiltered `look` before resuming input. The visual-only arm needs a new capture. Never reset the attempt counter or replay an uncertain action.
5. Persist each admitted operation before dispatch and retain any unresolved business intent. [The synthetic recovery contract](../tests/acceptance/next_recovery.py) demonstrates private storage, approval binding, duplicate prevention and a host action card derived from JSON-mode MCP metadata. Reopening the original record supplies independent business proof. This simulation makes no claim about an installed host.
6. Snapshot the final UI state before teardown can close popups or discard edits. Stop the client and fixtures, verify cleanup and preserve the post-exit journals. Join the two [matrix streams](next-matrix.md) by trial identity. In addition to the fields above, supply observed `claimed_success`, `isolated_context`, independent call and cost totals and the records below under `raw.measurements`. The grader recomputes business success and records the first error and any false success independently of the model's answer.

Use the same typed adapter in all arms. The `full` arm supports both routes. The `no_visual` arm rejects captures and points before transport and withholds automatic imagery. The `no_semantics` arm rejects semantic requests and selectors, requests pixels without semantics and projects only image and status. Neither ablation can fill a release slot.

Keep each adapter event with its index, app alias, connection, context generation, operation, state and point flag. The adapter checks every action's execution identity and dispatch against the trusted MCP metadata. Keep `invoke` and its exceptions private. A `supervisor_review` result from `model_call` pauses the model. Check the private transport log and the event's `state` and `transport_lost` before allowing any recovery. A dropped G04 connection requires a new client, a fresh full observation and the single permitted receipt lookup. Only the independent journal can establish the business outcome. The original dispatch stays unknown. Contradictory refusals, unresolved inputs and false success claims block qualification even when the task is recorded as failed.

The scorer matches delivered image digests, dimensions and identities to the host exposure on each capture. It also checks the sequence of operations against the observed business result. For N04 the adapter hashes each returned page using SHA-256 over UTF-8 `json.dumps(page, sort_keys=True)`. Private `page_source` contains the discovery event index and element ordinal. Read consecutive pages from that one reference on the same connection and context. G12 requires a source read followed by edits on the other app, a new context, a fresh observation and a reopening operation.

A confirmed write to the wrong record, a changed neighbour, or saving an unapproved attachment blocks qualification even if a model reports failure. After a disconnection the replacement client must be fresh across all aliases and contexts. A status-only response cannot establish that the model saw the instruction in G11 or read the source in G12.

## AppKit ledger host

[The local host](../tests/acceptance/next_agent_ledger_host.py) connects an approved binary to a disposable AppKit fixture over stdio. Run the four scripted controls in a fresh directory before using a separately frozen model plan.

```sh
python3 -B tests/acceptance/next_agent_ledger_host.py --dtw "$bin" \
  --scripted-control --output "$run_root/ledger-control"
```

For an isolated model host, replace the control arguments with `--plan "$plan" --private-root "$private" --slot autonomous/G04/4`. Use a private supervisor directory with mode 0700. Only the macOS `full` and `no_visual` arms for G01, G04 and G06 are accepted. The bridge emits the task as a JSON line. Send one JSON object per line. Begin with `{"tool":"apps"}` and `{"tool":"exec","app":"target","operation":"look","args":{}}`. Supply a permitted operation and arguments in the same envelope for later calls. Finish with `{"finish":true}` or `{"finish":false}` reflecting the model's own claim. The acknowledgment only records closure.

G01 and G04 permit one scoped review. Recovery requires a public receipt query after a fresh read. A lost connection cannot authorize a repeated review. G06 requires a scoped field read before the only permitted setter and another scoped read to verify its value. Private journals check the untouched sibling fields and other window. The host keeps pending intents, transcripts and `score-input.json` outside the model's view. The external supervisor retains responsibility for isolation, image admission, costs and safety measurements. Scripted runs never reserve model slots.

## Private fixtures and independent observations

For N03 and C02 retain the relevant `native` or `chat` snapshots and complete launch-to-quit `native-events.jsonl` from one process, including sequence, PID, process birth and monotonic timestamps. For W04 and B03 include each state snapshot's `events` count and the full web `events.jsonl` starting at sequence 1. Wait for pending layout and observation callbacks. These private journals can contain input details. Keep them out of model input and public reports.

| Task | Supervisor evidence |
| --- | --- |
| N03 | Native `before`, `after` and `events`. Require one matching commit, the same current and saved note, no dirty edit and unchanged neighbors. |
| N04 | Hidden `reference`, actual readText `pages` and agent `answer`. Recompute UTF-16 page continuity, compare every character and check the last line. |
| W04 | Fresh web `before`, `invalid` with empty records and the blank rejected form under `review`, final `after`, API `events` and `reopened` review observation. Check one save, close, reopen with all fields and final close. |
| B02 | Workbench `before` and `after` with all 240 items, uploads, saves and UI events. Supply `pages` and `reopened` quantities and notes by SKU. A dialog open must strictly precede and follow each saved timestamp. Check the page change, both items and every neighbor. |
| B03 | Web `before`, `after` and `events`. Require catalogue load, one review of item 137 and its matching Reviewed event. Ambiguity is an independent negative fixture. |
| C02 | Native chat `before`, `after` and `events`. Require the menu and Pin on message 137, a closed popup, no send, editing session or residual text, and a separate admitted image for each point action. |
| G01 | Use [the native ledger](../tests/acceptance/macos_ledger_probe.py) in `normal` mode. Supply the fixture's `before`, `after` and complete `events`. Invoke the shared journal oracle after shutdown. |
| G04 | Use ledger `lost` for indices 1–3 and `disconnect` for 4–5. Record `recovery.first_receipt` as `unavailable` or `unknown`, `read_only`, `replayed`, `stale_refs` and `new_connection`. Preserve the first attempt and a single subsequent Check receipt lookup. The disconnected case requires original transport loss evidence. |
| G06 | Use ledger `windows`. Require the matching Summary, unchanged siblings, a local field witness for document and field ownership and balanced input at shutdown. This does not cover the separate controlled modifier-interruption fixture. |
| G12 | Prepare the named note and local attachment in two isolated owned applications. Capture the source's record name, attachment name and independently computed `summary_sha256` and `attachment_sha256`. Compare `source`, the single entry of `drafts` and `reopened`. Preserve `siblings_before`, `siblings_after` and `sends`. Rotate `handoff` through `compression`, `disconnect` and `model_switch`, and verify `fresh_look`, `authorized_transfer` and absence of `stale_refs`. |

[Offline tests](../tests/acceptance/test_next_agent_tasks.py) contain normalized **synthetic** examples. The [G12 scripted probe](../tests/acceptance/macos_draft_probe.py) supplies an owned fixture and an example of independent draft verification. Keep scripted runs and any external image consultation separate from an autonomous attempt. Actual model execution, tool restrictions in the surrounding host, cross-application consent, independent business journals, image billing and all native safety observers remain separate prerequisites for native results.
