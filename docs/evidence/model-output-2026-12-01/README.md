# DTW tool output experiment, 2026-12-01

Two independent model operators used DTW against fresh copies of the owned macOS GUI fixture. One received the canonical JSON receipt, the other the default model presentation. Both identified the two identically named buttons (`w1.e3`, `w1.e4`), the window title and the initially disabled `Native note` field with value `initial`. Each then used one additional `exec`, clicking `Schedule enable` once and waiting for the field's enabled state. The application journal recorded one Save and one enable transition in each trial. The final native value was still `initial`.

| Tool result | JSON tokens | Default tokens | Reduction |
|---|---:|---:|---:|
| Single running app | 112 | 106 | 5.4% |
| Save receipt with 53 AX elements | 1,881 | 1,051 | 44.1% |
| Condition wait result | 108 | 103 | 4.6% |
| All three live results | 2,101 | 1,260 | 40.0% |
| Archived 80-element page | 2,326 | 1,341 | 42.3% |

The table uses `o200k_base`. In the text trial, the harness requested both formats under the same MCP request ID and verified that each pair of execution IDs matched. Only the assigned representation was shown to the operator. The app journal independently checked that reading both formats did not duplicate an action. Discovery was part of the harness setup. The model saw the Save receipt and the subsequent wait result. Counts cover one copy of each tool's text payload, excluding MCP envelopes, tool definitions, prompts and images.

The 80-element sample uses the first successful [archived native observation](../direct-input-policy-2026-11-17/receipts.json). Its full rows omit absent names and values as in the current canonical JSON projection. The production Rust renderer produced its model text. The page is a replay for measuring size. The live accuracy result covers one task, two runs, and macOS.

[Measurements](measurements.json) contains the exact strings, both native event sequences, the agents' action scripts and the counts for `o200k_base` and `cl100k_base`. To reproduce a count with tiktoken, encode the corresponding `samples[case].json` or `samples[case].model` string directly as ordinary text. Count each result separately before summing the three live calls.

A third fresh macOS window exercised the host action-summary contract through the public MCP transport. For five executions, both presentations returned identical action metadata. Save had a dispatch count, setting the native field had a confirmed `element_value_set` acknowledgement, and a missing target had a `not_dispatched` issue. A script returning its own `effects` object produced no host summary. The fixture independently reported the new field value and a single Save event. The recorded metadata is under `host_action_summary_probe`. Token counts above cover the model content blocks and exclude host metadata.
