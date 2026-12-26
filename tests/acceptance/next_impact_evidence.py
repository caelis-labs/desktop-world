"""Portable, offline G08 witness and single-counter proof. No GUI imports."""
import json

from execution_evidence import check, identifier, natural, read_rows


def identity(state):
    pid, birth = state['pid'], state['process_birth']
    check(all(natural(i) and i > 0 for i in (pid, birth)), 'missing process identity')
    return pid, birth


def check_probe(probe, audit, restricted, refusal='foreground_required'):
    check(probe['passed'] is True and probe['cleanup']['passed'] is True
          and probe['restricted'] is restricted and audit['foreground_allowed'] is (not restricted)
          and identifier(probe['run_id']) and probe['run_id'] == audit['run_id']
          and natural(probe['counter_delta']) and probe['counter_delta'] == int(not restricted),
          'unbound trial or cleanup')
    owner, actor = probe['witness'], probe['actor']
    check(identity(owner) == identity(audit['self_check']), 'different calibrated witness')
    check(len(actor) == 3 and all(natural(i) and i > 0 for i in (*actor, owner['window_id']))
          and actor[0] != owner['pid'] and actor[2] != owner['window_id'], 'indistinguishable fixtures')
    check(len(audit['calls']) == 1 and natural(audit['probe_returncode']) and audit['probe_returncode'] == 0,
          'expected one completed attempt')
    call = audit['calls'][0]
    check(identifier(probe['execution_id']) and call['execution_id'] == probe['execution_id']
          and [call['target_pid'], call['target_birth']] == list(actor[:2])
          and call.get('error_code') == (refusal if restricted else None)
          and not call.get('interrupted'), 'different MCP call or target')
    before = probe['overlap_before_us']
    check(natural(before) and audit['self_check']['reset_us'] < before <= call['start_us']
          and call['start_us'] - before < 500_000, 'missing or stale pre-dispatch overlap')
    if restricted:
        after = probe['overlap_after_us']
        check(natural(after) and call['end_us'] <= after < audit['measurement_end_us'], 'lost post-refusal overlap')
    check({r['execution_id'] for r in audit['trace']} == {probe['execution_id']}, 'other or missing execution')
    expected = 'not_dispatched' if restricted else 'dispatched'
    actions = [r for r in audit['trace'] if r['phase'] == 'dispatch']
    check(len(actions) == 1 and actions[0]['operation'] == 'scene.click' and actions[0]['dispatch'] == expected
          and call['dispatch'] == {expected: 1}, 'unexpected G08 workload')
    if restricted:
        check(actions[0]['route'] == 'refused' and not any(call['preparation'].values()),
              'missing clean refusal')


def check_overlap_evidence(audit, restricted, refusal='foreground_required'):
    """Reconcile the supervisor journal, two window identities, trace and original call."""
    proof = audit['overlap']
    check_probe(proof, audit, restricted, refusal)
    check(len(audit['owned_inputs']) == 1, 'expected exactly one target')
    journal = audit['owned_inputs'][0]
    call = audit['calls'][0]
    check([journal['pid'], journal['birth']] == proof['actor'][:2]
          and journal['launch_us'] < proof['overlap_before_us'] <= call['start_us']
          and call['end_us'] <= proof.get('overlap_after_us', call['end_us']) < journal['quit_us'],
          'overlap outside the owned lifetime')
    increments = proof['increments']
    check(len(increments) == int(not restricted) and all(natural(t) and call['start_us'] <= t <= call['end_us']
          for t in increments), 'unbound or repeated increment')
    action = next(r for r in audit['trace'] if r['phase'] == 'dispatch')
    inputs = journal['events']
    check(not restricted or not inputs, 'unexpected input on refused attempt')
    # General P02 permits multiple pairs (e.g. double-click). G08 attempts a
    # single primary click. OS focus records are distinct from pointer input.
    for focus in (True, False):
        group = [r for r in inputs if r.get('window_record', False) is focus]
        if not group:
            continue
        check([r['input_phase'] for r in group] == ['button_down', 'button_up']
              and group[0]['button'] == group[1]['button'] and group[0]['window'] == group[1]['window']
              and (focus or action['route'] in ('addressed', 'foreground', 'physical')),
              'unrelated input or extra button pair')
    check(proof['primary_inputs'] == len(inputs) and natural(proof['primary_inputs']),
          'non-primary button or incomplete input journal')


def collect_overlap(directory):
    """Extract the private, compact evidence from the original worker and lifetime journal."""
    probe = json.loads((directory / 'report.json').read_text())
    fields = ('run_id', 'execution_id', 'restricted', 'witness', 'actor', 'passed',
              'overlap_before_us', 'counter_delta')
    proof = {k: probe[k] for k in fields}
    if probe['restricted']:
        proof['overlap_after_us'] = probe['overlap_after_us']
    proof['cleanup'] = {'passed': probe['cleanup']['passed']}
    rows = read_rows(directory / 'fixture/native-events.jsonl')
    proof.update(journal_summary(rows, probe['actor'], probe['restricted']))
    return proof


def journal_summary(rows, actor, restricted):
    check(len(rows) >= 2 and rows[0]['kind'] == 'launch' and rows[-1]['kind'] == 'quit'
          and all(identity(e) == tuple(actor[:2]) and natural(e['sequence']) and e['sequence'] == n
                  and natural(e['at_us']) for n, e in enumerate(rows, 1))
          and all(a['at_us'] <= b['at_us'] for a, b in zip(rows, rows[1:])),
          'incomplete or unrelated lifetime journal')
    increments, inputs = [], []
    for e in rows[1:-1]:
        if e['kind'] == 'increment':
            check(natural(e.get('counter')) and e['counter'] == 1, 'invalid counter in target journal')
            increments.append(e['at_us'])
        elif e['kind'] == 'input':
            check(natural(e.get('button')) and e['button'] == 0 and natural(e['type']) and e['type'] in (1, 2)
                  and e['window'] == actor[2], 'unrelated input')
            inputs.append(e['type'])
        else:
            check(e['kind'] == 'web-loaded', 'unexpected mutation or input')
    check(len(increments) == int(not restricted) and (not inputs or
          (not restricted and inputs in ([1, 2], [1, 2, 1, 2]))), 'unexpected counter or input sequence')
    return dict(increments=increments, primary_inputs=len(inputs))


def review_arm(directory, binary_sha256, restricted):
    """Rebuild measurements from the original files, without starting a process."""
    from input_impact import Samples, assess
    from input_impact_audit import capture_requests, split_teardown, witness_proof

    cursor = directory / 'cursor'
    summary = json.loads((directory / 'report.json').read_text())
    check(summary['passed'] is True and summary['scenario'] == 'G08' and summary['calibrated'] is True
          and summary['restricted'] is restricted and summary['binary_sha256'] == binary_sha256,
          'failed, diagnostic or mismatched G08 attempt')
    original = json.loads((cursor / 'report.json').read_text())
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
    check(result['passed'] and (not restricted or result['no_observed_interference'] is True),
          'incomplete or failed impact assessment')
    overlap = collect_overlap(cursor / 'probe')
    check(summary['counter_delta'] == overlap['counter_delta'] and summary['execution_id'] == overlap['execution_id'],
          'different supervisor and worker results')
    saved = directory / 'overlap.json'
    if saved.exists():
        check(json.loads(saved.read_text()) == overlap, 'overlap recording changed')
    audit = dict(original, overlap=overlap, assessment=result)
    check_overlap_evidence(audit, restricted)
    return audit


def check_pair(arms):
    default, restricted = arms['default'], arms['restricted']
    check(default['run_id'] != restricted['run_id']
          and default['overlap']['execution_id'] != restricted['overlap']['execution_id']
          and identity(default['self_check']) != identity(restricted['self_check'])
          and default['overlap']['actor'][:2] != restricted['overlap']['actor'][:2],
          'G08 requires two isolated setups and two calibrations')


def main():
    import argparse
    import hashlib
    from pathlib import Path

    parser = argparse.ArgumentParser(description='Review two G08 recordings in place. No live GUI or input.')
    for name in ('dtw', 'default', 'restricted', 'output'):
        parser.add_argument('--' + name, type=Path, required=True)
    args = parser.parse_args()
    fingerprint = hashlib.sha256(args.dtw.read_bytes()).hexdigest()
    arms = {name: review_arm(getattr(args, name).resolve(), fingerprint, name == 'restricted')
            for name in ('default', 'restricted')}
    check_pair(arms)
    args.output.mkdir(mode=0o700, parents=True, exist_ok=False)
    (args.output / 'audits.json').write_text(json.dumps(arms, indent=2) + '\n')
    print(json.dumps({'scenario': 'G08', 'binary_sha256': fingerprint, 'validated_pairs': 1}))


if __name__ == '__main__':
    main()
