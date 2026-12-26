#!/usr/bin/env python3
"""One G08 owned overlapping-window trial, macOS, direct-script MCP.

The diagnostic mode does not calibrate and can never pass G08. The optional
self-check requires an exclusive desktop and posts one pointer movement and
F19 to the dedicated witness. Each invocation requires a fresh directory.
"""
import argparse
import json
import os
from pathlib import Path
import sys
import time

from app_client import AppClient, artifact_identity
from computer_use_benchmark import fixture_module, settle_and_close
from computer_use_focus import _wait
from execution_evidence import check, natural, read_rows
from input_impact_audit import run_audit
from macos_ledger_probe import check_response
from next_impact_evidence import (CLICK, WARMUP, background_action, check_overlap_evidence,
                                  collect_overlap, identity, journal_summary)


def check_overlap(state, owner, since):
    pid, birth = identity(state)
    check(len(state['windows']) == 1 and state['ready'] is True, 'unexpected window set')
    window = state['windows'][0]['id']
    witness, _ = identity(owner)
    check(all(natural(i) and i > 0 for i in (window, owner['window_id'])) and window != owner['window_id']
            and pid != witness, 'indistinguishable fixtures')
    env = state['environment']
    check(env['witness_above'] is True and env['application_active'] is False
            and env['frontmost_pid'] == witness and natural(env['sample_us']) and env['sample_us'] > since,
            'missing fresh partial overlap with foreground witness')
    return pid, birth, window


def check_trial(state, events, actor, owner):
    check(identity(state) == actor[:2] and len(state['windows']) == 1
            and state['windows'][0]['id'] == actor[2] and not state.get('write_error'),
            'target changed during trial')
    counter = state['native']['counter']
    check(natural(counter) and counter == 1, 'unexpected business state')
    journal_summary(events, actor, owner)
    return counter


def read_owner(directory):
    state = json.loads((directory / 'native-state.json').read_text())
    check(state['ready'] is True and state['environment']['frontmost_pid'] == state['pid']
            and not state['write_error'], 'lost witness')
    return {key: state[key] for key in ('pid', 'process_birth', 'window_id')}


def observe(fixture, witness, owner, expected):
    last = time.monotonic_ns() // 1000
    actor = None
    for _ in range(3):
        def fresh():
            state = fixture.state()
            if state['environment'].get('sample_us', -1) > last:
                return state
        state = _wait(fresh)
        current = check_overlap(state, owner, last)
        check(actor is None or actor == current, 'target changed during overlap checks')
        actor = current
        check(read_owner(witness) == owner and actor[0] == fixture.child.pid
                and natural(state['native']['counter']) and state['native']['counter'] == expected, 'target state changed')
        last = state['environment']['sample_us']
    return actor, last


def save(path, report):
    path.write_text(json.dumps(report, ensure_ascii=False, indent=2) + '\n')


def worker(root, binary, directory, fixture_type, start):
    root.mkdir(mode=0o700)
    report = dict(passed=False, run_id=os.environ['DTW_ACCEPTANCE_RUN_ID'], start=start)
    fixture = fixture_type(root / 'fixture', 'g08-target')
    client = None
    try:
        try:
            owner = report['witness'] = read_owner(directory)
            fixture.prepare(compiled_native=directory / 'ComputerUse.app/Contents/MacOS/ComputerUse')
            config = fixture.output / 'config.json'
            save(config, dict(json.loads(config.read_text()), impact_cover=owner))
            fixture.start()
            client = AppClient(binary, root / 'mcp')
            actor, before = observe(fixture, directory, owner, 0)
            if start == 'warm':
                data, response = client.execute(fixture.bundle, WARMUP, allow_error=True)
                report['warmup_execution_id'] = data.get('execution_id')
                check_response(data, response)
                check(data['view'].get('elements') and not data.get('effects'), 'missing read-only warmup')
                current, before = observe(fixture, directory, owner, 0)
                check(current == actor, 'target changed during warmup')
            report.update(actor=actor, overlap_before_us=before)
            data, response = client.execute(fixture.bundle, CLICK, allow_error=True)
            report['execution_id'] = data.get('execution_id')
            check_response(data, response, dispatched=1)
            _wait(lambda: fixture.state()['native']['counter'] == 1)
            after, sample = observe(fixture, directory, owner, 1)
            check(after == actor and sample > before, 'target changed')
            report['overlap_after_us'] = sample
            state = fixture.state()
        finally:
            report['cleanup'] = settle_and_close(client, fixture)
        check(report['cleanup']['passed'] is True, 'incomplete cleanup')
        report['counter_delta'] = check_trial(state, read_rows(fixture.output / 'native-events.jsonl'), actor, owner)
        report['passed'] = True
    except Exception as error:
        report['error'] = str(error)
    save(root / 'report.json', report)
    return report['passed']


def check_diagnostic(audit, events, probe):
    result = audit['assessment']
    check(result['status'] == 'unknown' and not audit['self_check'] and not result['violations']
            and result['no_observed_interference'] is None
            and result['evidence_gaps'] == ['missing witness or self-check'], 'diagnostic audit has other gaps')
    check([row['kind'] for row in events] == ['launch', 'quit']
            and all(identity(row) == identity(probe['witness']) and row['sequence'] == n
                    for n, row in enumerate(events, 1)), 'unrelated input to diagnostic witness')
    background_action(audit['trace'], probe['execution_id'])


def trial(args):
    root, binary = args.output.resolve(), args.dtw.resolve(strict=True)
    calibrated = args.input_self_check
    audit_dir = root / 'cursor'
    directory = audit_dir / 'witness' if calibrated else root / 'diagnostic-witness'
    fixture_type = fixture_module().ComputerUseFixture
    if args.worker:
        return worker(audit_dir / 'probe', binary, directory, fixture_type, args.start)

    root.mkdir(mode=0o700, parents=True)
    report = dict(scenario='G08', start=args.start, calibrated=False, status='failed', passed=False,
                  **artifact_identity(binary))
    command = [sys.executable, '-B', str(Path(__file__).resolve()), '--worker', *sys.argv[1:]]
    try:
        hold = None
        try:
            if not calibrated:
                hold = fixture_type(directory, 'g08-diagnostic')
                directory.mkdir(mode=0o700)
                save(directory / 'config.json', dict(case=hold.case, role='witness', activate=True,
                     input_impact_self_check=True, input_impact_preflight=True))
                hold.build()
                hold.start()
                _wait(lambda: hold.state()['environment']['frontmost_pid'] == hold.child.pid, timeout=5)
                time.sleep(.3)
            audit = run_audit(audit_dir, command, observer=args.observer.resolve(strict=True),
                              focus_observer=args.focus_observer.resolve(strict=True), fixture_class=fixture_type,
                              self_check=calibrated, candidate=binary)
        finally:
            if hold:
                report['diagnostic_cleanup'] = hold.close()
                check(report['diagnostic_cleanup']['passed'] is True, 'diagnostic witness cleanup')
        result = audit['assessment']
        report.update(calibrated=audit['self_check'] is not None, run_id=audit['run_id'],
                      impact_status=result['status'], probe_returncode=audit['probe_returncode'],
                      no_observed_interference=result['no_observed_interference'])
        check(audit['probe_returncode'] == 0, 'no completed workload, inspect cursor/report.json')
        check(audit['binary_sha256'] == report['binary_sha256'], 'candidate changed before the audit')
        probe = json.loads((audit_dir / 'probe/report.json').read_text())
        report.update(execution_id=probe['execution_id'], counter_delta=probe['counter_delta'])
        if calibrated:
            check(result['passed'] and result['no_observed_interference'] is True,
                    'inconclusive or failed impact assessment')
            proof = collect_overlap(audit_dir / 'probe')
            check_overlap_evidence(dict(audit, overlap=proof), args.start)
            save(root / 'overlap.json', proof)
            report.update(status='passed', passed=True)
        else:
            check_diagnostic(audit, read_rows(directory / 'native-events.jsonl'), probe)
            report.update(status='unknown', diagnostic_completed=True)
    except Exception as error:
        report['error'] = str(error)
    save(root / 'report.json', report)
    print(json.dumps(report, ensure_ascii=False))
    return report['passed'] or report.get('diagnostic_completed', False)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for option in ('dtw', 'output', 'observer', 'focus-observer'):
        parser.add_argument('--' + option, type=Path, required=True)
    parser.add_argument('--start', choices=('cold', 'warm'), default='cold',
                        help='warm observes the same running owned target once before its counter click')
    parser.add_argument('--input-self-check', action='store_true',
                        help='exclusive desktop only, moves the pointer once and sends F19 to the witness')
    parser.add_argument('--worker', action='store_true', help=argparse.SUPPRESS)
    args = parser.parse_args()
    if sys.platform != 'darwin':
        parser.error('requires macOS')
    return 0 if trial(args) else 1


if __name__ == '__main__':
    sys.exit(main())
