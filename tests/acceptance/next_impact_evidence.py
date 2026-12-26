"""Portable, offline G08 witness and single-counter proof. No GUI imports."""
import hashlib
import json

from execution_evidence import check, identifier, natural, read_rows

CLICK = "await app.click({selector:{role:'button',text:'Increment counter'}});"
CLICK_SHA256 = hashlib.sha256(CLICK.encode()).hexdigest()
WARMUP = "await app.look({full:true,role:'button'});"
WARMUP_SHA256 = hashlib.sha256(WARMUP.encode()).hexdigest()


def identity(state):
    pid, birth = state['pid'], state['process_birth']
    check(all(natural(i) and i > 0 for i in (pid, birth)), 'missing process identity')
    return pid, birth


def check_event_focus(samples, owner, increments, inputs):
    """The target observes the foreground at delivery, including between observer samples."""
    pid, _ = identity(owner)
    check(isinstance(samples, list) and len(samples) == len(increments) + len(inputs)
          and all(natural(r['at_us']) and natural(r.get('frontmost_pid')) and r['frontmost_pid'] == pid
                  for r in samples)
          and all(a['at_us'] <= b['at_us'] for a, b in zip(samples, samples[1:]))
          and [r['at_us'] for r in samples if r['kind'] == 'increment'] == increments
          and [r['at_us'] for r in samples if r['kind'] == 'input'] == inputs,
          'missing or conflicting foreground witness at input or increment')


def background_action(trace, execution_id):
    actions = [r for r in trace if r['phase'] in ('prepare', 'dispatch')]
    check(len(actions) == 1 and actions[0]['execution_id'] == execution_id
          and actions[0]['phase'] == 'dispatch' and actions[0]['operation'] == 'scene.click'
          and actions[0]['native_operation'] in ('click', 'press') and actions[0]['target_verified'] is True
          and actions[0]['route'] in ('semantic', 'addressed') and actions[0]['dispatch'] == 'dispatched',
          'expected one verified background click without preparation')
    return actions[0]


def check_probe(probe, audit):
    check(probe['passed'] is True and probe['cleanup']['passed'] is True
          and audit['foreground_allowed'] is True
          and identifier(probe['run_id']) and probe['run_id'] == audit['run_id']
          and natural(probe['counter_delta']) and probe['counter_delta'] == 1,
          'unbound trial or cleanup')
    owner, actor = probe['witness'], probe['actor']
    check(identity(owner) == identity(audit['self_check']), 'different calibrated witness')
    check(len(actor) == 3 and all(natural(i) and i > 0 for i in (*actor, owner['window_id']))
          and actor[0] != owner['pid'] and actor[2] != owner['window_id'], 'indistinguishable fixtures')
    warm = probe['start'] == 'warm'
    calls = audit['calls']
    check(probe['start'] in ('cold', 'warm') and len(calls) == 1 + int(warm)
          and natural(audit['probe_returncode']) and audit['probe_returncode'] == 0, 'incomplete workload')
    call = calls[-1]
    check(identifier(probe['execution_id']) and call['execution_id'] == probe['execution_id']
          and call['source_sha256'] == CLICK_SHA256 and call['dispatch'] == {'dispatched': 1}
          and natural(call['dispatch']['dispatched']), 'unexpected click receipt')
    for row in calls:
        check([row['target_pid'], row['target_birth']] == list(actor[:2])
              and row['status'] == 'completed' and row['is_error'] is False and row['error_code'] is None
              and row['interrupted'] is False and not any(row['preparation'].values())
              and natural(row['mcp_image_count']) and not row['mcp_image_count'], 'different MCP call or target')
    before = probe['overlap_before_us']
    check(natural(before) and audit['self_check']['reset_us'] < before <= call['start_us']
          and call['start_us'] - before < 500_000, 'missing or stale pre-dispatch overlap')
    after = probe['overlap_after_us']
    check(natural(after) and call['end_us'] <= after < audit['measurement_end_us']
          and after - call['end_us'] < 500_000, 'missing or stale post-dispatch overlap')
    if warm:
        read = calls[0]
        eid = read['execution_id']
        check(identifier(eid) and eid == probe['warmup_execution_id'] and eid != probe['execution_id']
              and read['connection'] == call['connection'] and read['transcript'] == call['transcript']
              and read['request_id'] != call['request_id'] and read['end_us'] < before
              and read['source_sha256'] == WARMUP_SHA256 and not read['dispatch'] and not read['target_events']
              and [r['operation'] for r in audit['trace'] if r['phase'] == 'call' and r['execution_id'] == eid]
              == ['scene.look'], 'invalid warmup observation')
    else:
        check('warmup_execution_id' not in probe, 'unexpected warmup')
    check({r['execution_id'] for r in audit['trace']} == {c['execution_id'] for c in calls},
          'other or missing execution')
    check(all(row['status'] == 'ok' for row in audit['trace'] if row['phase'] in ('complete', 'call')),
          'unsuccessful click or readback')
    return background_action(audit['trace'], probe['execution_id'])


def check_overlap_evidence(audit, start):
    """Reconcile the supervisor journal, two window identities, trace and original call."""
    proof = audit['overlap']
    check(proof['start'] == start, 'unexpected start condition')
    action = check_probe(proof, audit)
    check(len(audit['owned_inputs']) == 1, 'expected exactly one target')
    journal = audit['owned_inputs'][0]
    call = audit['calls'][-1]
    check([journal['pid'], journal['birth']] == proof['actor'][:2]
          and journal['launch_us'] < proof['overlap_before_us'] <= call['start_us']
          and call['end_us'] <= proof['overlap_after_us'] < journal['quit_us'],
          'overlap outside the owned lifetime')
    increments = proof['increments']
    check(len(increments) == 1 and all(natural(t) and action['start_us'] <= t <= call['end_us']
          for t in increments), 'unbound or repeated increment')
    inputs = journal['events']
    check_event_focus(proof['event_focus'], proof['witness'], increments, [e['at_us'] for e in inputs])
    # General P02 permits multiple pairs (e.g. double-click). G08 attempts a
    # single primary click. OS focus records are distinct from pointer input.
    # The compact journal uses local tokens. journal_summary checks the raw
    # window number and primary button before the lifetime evidence is reduced.
    for focus in (True, False):
        group = [r for r in inputs if r.get('window_record', False) is focus]
        if not group:
            continue
        check([r['input_phase'] for r in group] == ['button_down', 'button_up']
              and group[0]['button'] == group[1]['button']
              and group[0]['window'] == group[1]['window']
              and (focus or action['route'] == 'addressed'),
              'unrelated input or extra button pair')
    check(proof['primary_inputs'] == len(inputs) and natural(proof['primary_inputs']),
          'non-primary button or incomplete input journal')


def collect_overlap(directory):
    """Extract the private, compact evidence from the original worker and lifetime journal."""
    probe = json.loads((directory / 'report.json').read_text())
    fields = ('run_id', 'execution_id', 'witness', 'actor', 'passed', 'start',
              'overlap_before_us', 'overlap_after_us', 'counter_delta')
    proof = {k: probe[k] for k in fields}
    if 'warmup_execution_id' in probe:
        proof['warmup_execution_id'] = probe['warmup_execution_id']
    proof['cleanup'] = {'passed': probe['cleanup']['passed']}
    rows = read_rows(directory / 'fixture/native-events.jsonl')
    proof.update(journal_summary(rows, probe['actor'], probe['witness']))
    return proof


def journal_summary(rows, actor, owner):
    check(actor[0] != owner['pid'] and len(rows) >= 2 and rows[0]['kind'] == 'launch' and rows[-1]['kind'] == 'quit'
          and all(identity(e) == tuple(actor[:2]) and natural(e['sequence']) and e['sequence'] == n
                  and natural(e['at_us']) for n, e in enumerate(rows, 1))
          and all(a['at_us'] <= b['at_us'] for a, b in zip(rows, rows[1:])),
          'incomplete or unrelated lifetime journal')
    increments, inputs, focus = [], [], []
    for e in rows[1:-1]:
        if e['kind'] == 'increment':
            check(natural(e.get('counter')) and e['counter'] == 1, 'invalid counter in target journal')
            increments.append(e['at_us'])
        elif e['kind'] == 'input':
            check(natural(e.get('button')) and e['button'] == 0 and natural(e['type']) and e['type'] in (1, 2)
                  and e['window'] == actor[2], 'unrelated input')
            inputs.append(e)
        else:
            check(e['kind'] == 'web-loaded', 'unexpected mutation or input')
            continue
        focus.append(dict(at_us=e['at_us'], kind=e['kind'], frontmost_pid=e.get('frontmost_pid')))
    check(len(increments) == 1 and [e['type'] for e in inputs] in ([], [1, 2], [1, 2, 1, 2]),
          'unexpected counter or input sequence')
    check_event_focus(focus, owner, increments, [e['at_us'] for e in inputs])
    return dict(increments=increments, primary_inputs=len(inputs), event_focus=focus)


def check_saved_overlap(saved, rebuilt):
    # Earlier summaries omitted event_focus. Only a successful reconstruction
    # from the original native journal can provide that missing measurement.
    check(isinstance(saved, dict) and rebuilt.get('event_focus'), 'missing reconstructed foreground witness')
    expected = rebuilt if 'event_focus' in saved else {k: v for k, v in rebuilt.items() if k != 'event_focus'}
    check(json.dumps(saved, sort_keys=True) == json.dumps(expected, sort_keys=True), 'overlap recording changed')


def review_arm(directory, binary_sha256):
    """Rebuild measurements from the original files, without starting a process."""
    from input_impact import Samples, assess
    from input_impact_audit import capture_requests, split_teardown, witness_proof

    cursor = directory / 'cursor'
    summary = json.loads((directory / 'report.json').read_text())
    check(summary['passed'] is True and summary['scenario'] == 'G08' and summary['calibrated'] is True
          and summary['binary_sha256'] == binary_sha256,
          'failed, diagnostic or mismatched G08 attempt')
    original = json.loads((cursor / 'report.json').read_text())
    check(original['binary_sha256'] == binary_sha256, 'candidate changed across reports')
    sensors = {name: Samples(read_rows(cursor / (name + '.jsonl')), name) for name in ('focus', 'cursor')}
    data = original['self_check']
    journal = read_rows(cursor / 'witness/native-events.jsonl')
    check(journal[-1]['kind'] == 'quit', 'witness did not close')
    proof, events = witness_proof(journal, data['pid'], data['start_us'], data['reset_us'], sensors)
    rebuilt = dict(run_id=summary['run_id'], measurement_end_us=original['supervisor_teardown']['end_us'],
                   self_check=proof, witness_events=events, witness_end_us=journal[-1]['at_us'],
                   calls=[], trace=[], evidence_gaps=[])
    split_teardown(cursor / 'probe', sensors, rebuilt)
    capture_requests(cursor / 'probe', sensors, rebuilt)
    check(not rebuilt['evidence_gaps'] and all(original[k] == v for k, v in rebuilt.items()),
          'raw recordings disagree with the input audit')
    result = assess(original)
    check(result['passed'] and result['no_observed_interference'] is True,
          'incomplete or failed impact assessment')
    overlap = collect_overlap(cursor / 'probe')
    check(summary['counter_delta'] == overlap['counter_delta'] and summary['execution_id'] == overlap['execution_id'],
          'different supervisor and worker results')
    saved = directory / 'overlap.json'
    if saved.exists():
        check_saved_overlap(json.loads(saved.read_text()), overlap)
    audit = dict(original, overlap=overlap, assessment=result)
    check_overlap_evidence(audit, summary['start'])
    return audit


def main():
    import argparse
    from pathlib import Path

    parser = argparse.ArgumentParser(description='Review one G08 recording in place. No live GUI or input.')
    for name in ('dtw', 'default', 'output'):
        parser.add_argument('--' + name, type=Path, required=True)
    args = parser.parse_args()
    fingerprint = hashlib.sha256(args.dtw.read_bytes()).hexdigest()
    arms = {'default': review_arm(args.default.resolve(), fingerprint)}
    args.output.mkdir(mode=0o700, parents=True, exist_ok=False)
    (args.output / 'audits.json').write_text(json.dumps(arms, indent=2) + '\n')
    print(json.dumps({'scenario': 'G08', 'binary_sha256': fingerprint, 'validated_trials': 1}))


if __name__ == '__main__':
    main()
