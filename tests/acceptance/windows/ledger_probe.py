#!/usr/bin/env python3
"""Owned D07 WinForms Ledger, source checkout only. Requires an unlocked Windows desktop.

Pass --dtw and a fresh --output. Ordinary builds must explicitly refuse the
guarded click. Add --next-windows-uia only for that experimental build.
The supervisor arranges the rebind and scores the append-only application log.
All DTW observations and actions use the public apps/exec client.
"""
import argparse
from collections import Counter
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import time

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from app_client import AppClient, artifact_identity, require
from execution_evidence import natural, read_rows, settled_ledger_receipt, write_metrics
from windows.transport import read


REFUSALS = {
    'unsupported': ('unsupported_capability', 'window'),
    'unscoped': ('selector_ambiguous', None),
    'duplicate': ('selector_ambiguous', 'within'),
    'missing': ('selector_not_found', 'within'),
    'neighbor': ('selector_not_found', 'target'),
    'disabled': ('selector_not_ready', 'target'),
    'rebind': ('scope_changed', 'target'),
}
EXPERIMENTAL = ('unscoped', 'normal', 'duplicate', 'missing', 'neighbor', 'disabled', 'reorder')


def action(mode):
    options = {'name': 'Reviewed', 'exact': True}
    if mode != 'unscoped':
        options['within'] = {'role': 'group', 'name': 'Ledger 999' if mode == 'missing' else 'Ledger 137'}
    return f"await app.getByRole('button', {json.dumps(options)}).click();"


def check_action(mode, data, response):
    effects = data.get('effects', {})
    dispatch = effects.get('dispatch', {})
    execution = data.get('execution_id')
    expected = REFUSALS[mode][0] if mode in REFUSALS else None
    require(isinstance(execution, str) and execution and settled_ledger_receipt(data, expected)
            and all(natural(value) for value in dispatch.values()), data)
    require(response.get('_meta', {}).get('dev.caelis.dtw/action-summary') ==
            {'execution_id': execution, 'effects': effects}, 'Untrusted or missing action summary')
    require(not any(block.get('type') == 'image' for block in response.get('content', [])), 'Unexpected image')
    if mode in REFUSALS:
        code, stage = REFUSALS[mode]
        failure = data.get('failure', {})
        diagnostics = failure.get('diagnostics', {})
        require(response.get('isError') is True and data.get('error', {}).get('code') == failure.get('code') == code
                and (stage is None or diagnostics.get('stage') == stage)
                and failure.get('dispatch') == 'not_dispatched' and dispatch == {'not_dispatched': 1}
                and not effects.get('focus_preparation') and not diagnostics.get('focus_preparation'), data)
    else:
        require(mode in ('normal', 'reorder') and not response.get('isError') and data.get('status') == 'completed'
                and dispatch == {'dispatched': 1} and not data.get('error') and not data.get('failure'), data)


def check_roles(mode, groups, buttons):
    # Unfiltered look can omit passive groups. A text filter retains the
    # provider's actual role even when its spelling differs from "group".
    expected = [f'Ledger {137 if mode == "duplicate" and key == 138 else key}' for key in range(134, 141)]
    require(Counter(row['name'] for row in groups) == Counter(expected), groups)
    if mode != 'unsupported':
        require(all(row['role'] == 'group' for row in groups), groups)
    labels = ['Reviewed'] * 7
    if mode == 'neighbor':
        labels[3] = 'Pending'
    require(Counter(row['name'] for row in buttons) == Counter(labels), buttons)
    require(all(row['role'] == 'button' and 'press' in row['actions']
                and type(row['enabled']) is bool for row in buttons)
            and sum(row['enabled'] is False for row in buttons) == int(mode == 'disabled'), buttons)
    for row in groups + buttons:
        require(row.get('role') and not row.get('name_incomplete') and not row.get('name_truncated')
                and not row.get('actions_incomplete'), row)


def check_rows(mode, snapshot, initial, *, reordered=False, committed=False):
    require(snapshot['pid'] == initial['pid'] and snapshot['mode'] == mode and snapshot['ready'] is True
            and snapshot['reordered'] is reordered and snapshot['writes'] == ([137] if committed else [])
            and snapshot['key_downs'] == 0 and (committed or snapshot['mouse_downs'] == 0), snapshot)
    keys = list(range(134, 141))
    if reordered:
        keys[3], keys[5] = keys[5], keys[3]
    require(len(snapshot['rows']) == len(keys), snapshot)
    for slot, key in enumerate(keys):
        row = snapshot['rows'][slot]
        handles = row['handles_created']
        require(natural(handles) and handles >= 2 and handles == initial['rows'][slot]['handles_created']
                and row['key'] == key and row['group'] == f'Ledger {137 if mode == "duplicate" and key == 138 else key}'
                and row['button'] == ('Pending' if mode == 'neighbor' and key == 137 else 'Reviewed')
                and row['enabled'] is (key != 137 or mode != 'disabled')
                and natural(row['reviews']) and row['reviews'] == int(committed and key == 137), row)


def check_journal(mode, initial, final, events):
    require(mode in EXPERIMENTAL or mode in ('unsupported', 'rebind'), mode)
    require(natural(initial['pid']) and initial['pid'] and initial['sequence'] == 1
            and initial['closed'] is False and final['closed'] is True and final['publication'] > initial['publication']
            and len(events) == final['sequence'], 'Incomplete fixture evidence')
    committed = mode not in REFUSALS
    check_rows(mode, initial, initial)
    moved = mode in ('reorder', 'rebind')
    check_rows(mode, final, initial, reordered=moved, committed=committed)
    kinds = ['launch']
    if moved:
        kinds.append('reorder')
    if committed:
        kinds.append('write')
    kinds.append('quit')
    require([row['kind'] for row in events] == kinds, events)
    if mode == 'rebind':
        require(events[1].get('name_reads') == 4, 'Missing in-flight provider rebind')
    previous = 0
    for index, row in enumerate(events, 1):
        write = row['kind'] == 'write'
        require(row['pid'] == initial['pid'] and row['mode'] == mode and natural(row['sequence'])
                and row['sequence'] == index and natural(row['ticks']) and row['ticks'] >= previous
                and row['reordered'] is (moved and index > 1)
                and row['slot'] == ((5 if mode == 'reorder' else 3) if write else -1)
                and (write or row['key'] == -1), row)
        previous = row['ticks']
    writes = [row['key'] for row in events if row['kind'] == 'write']
    metrics = write_metrics(writes, {137: int(committed)})
    require(metrics['business_write_predicate'] and writes == final['writes'], metrics)
    return {'writes': writes, **metrics}


def wait_state(child, root, predicate):
    until = time.monotonic() + 10
    while time.monotonic() < until:
        require(child.poll() is None, 'Owned fixture exited early')
        state = read(root / 'state.json')
        if state:
            require(state['pid'] == child.pid and state['ready'] and not state['closed'], state)
            if predicate(state):
                return state
        time.sleep(.03)
    raise AssertionError('Missing WinForms state publication')


def discover(client, exe):
    data, response = client.tool('apps', {'query': str(exe), 'state': 'running'})
    require(not response.get('isError') and len(data['apps']) == 1, data)
    target = data['apps'][0]
    app = target['app']
    require(app.casefold() == str(exe).casefold() and target.get('instances', 1) == 1, target)
    return app


def observe(client, app, mode, report):
    ids = report['observation_ids'] = []
    for name, source in [('groups', "return await app.look({full:true,text:'Ledger'});"),
                         ('buttons', 'return await app.look({full:true});')]:
        data, _ = client.execute(app, source)
        execution = data.get('execution_id')
        require(data.get('app') == app and settled_ledger_receipt(data)
                and isinstance(execution, str) and execution and execution not in ids, data)
        ids.append(execution)
        view = data['view']
        rows = report[name] = [row for row in view['elements'] if (
            (row.get('name') or '').startswith('Ledger ') if name == 'groups'
            else row.get('name') in ('Reviewed', 'Pending'))]
        require(view['kind'] == 'full' and view['semantics']['complete'] is True
                and rows and not data.get('effects') and not client.metrics[-1]['image_count'], data)
    check_roles(mode, report['groups'], report['buttons'])


def trial(binary, executable, root, mode, report, *, warm):
    root.mkdir()
    exe = root / executable.name
    shutil.copy2(executable, exe)
    child = client = initial = None
    report.update(mode=mode, source=action(mode), passed=False, cleanup_errors=[],
                  start='warm' if warm else 'cold')
    try:
        child = subprocess.Popen([str(exe), str(root), mode])
        initial = report['initial'] = wait_state(child, root, lambda state: True)
        check_rows(mode, initial, initial)
        client = AppClient(binary, root / 'protocol')
        app = discover(client, exe)
        observe(client, app, mode, report)
        if not warm:
            # Establish the old layout for both arms. A cold locator starts
            # with no semantic baseline or retained objects on its connection.
            observer, client = client, None
            report['observer_cleanup'] = observer.close()
            client = AppClient(binary, root / 'cold')
            require(discover(client, exe) == app, 'Application changed after preflight')
        if mode == 'reorder':
            (root / 'reorder').touch()
        before = wait_state(child, root, lambda state: state['reordered'] is (mode == 'reorder')
                            and state['publication'] > initial['publication'])
        check_rows(mode, before, initial, reordered=mode == 'reorder')
        report['before'] = before
        if mode == 'rebind':
            (root / 'rebind').touch(exist_ok=False)
        data, response = client.execute(app, report['source'], allow_error=True)
        report['receipt'] = data
        require(data.get('app') == app and data.get('execution_id') not in report['observation_ids'], data)
        check_action(mode, data, response)
        first = wait_state(child, root, lambda state: mode in REFUSALS or state['writes'])
        after = wait_state(child, root, lambda state: state['publication'] > first['publication'])
        check_rows(mode, after, initial, reordered=mode in ('reorder', 'rebind'), committed=mode not in REFUSALS)
    except BaseException as error:
        report['failure'] = repr(error)
        raise
    finally:
        errors = report['cleanup_errors']
        if client:
            try:
                report['mcp_cleanup'] = client.close()
            except BaseException as error:
                errors.append(repr(error))
        if child:
            try:
                require(child.poll() is None, 'Fixture terminated before supervisor shutdown')
                (root / 'stop').touch()
                require(child.wait(timeout=8) == 0, 'Fixture exited nonzero')
            except BaseException as error:
                errors.append(repr(error))
                if child.poll() is None:
                    child.terminate()  # Exact Popen handle of this run only.
                    child.wait(timeout=5)
            report['fixture_exit'] = child.poll()
        if initial:
            try:
                final = report['final'] = read(root / 'state.json')
                events = read_rows(root / 'events.jsonl')
                report['journal'] = check_journal(mode, initial, final, events)
            except BaseException as error:
                errors.append(repr(error))
    require(not errors, errors)
    report['passed'] = True


def compile_fixture(output):
    base = Path(os.environ['SystemRoot']) / 'Microsoft.NET'
    candidates = [base / name / 'v4.0.30319/csc.exe' for name in ('Framework64', 'Framework')]
    compiler = next((path for path in candidates if path.is_file()), None)
    require(compiler, 'Windows .NET Framework C# compiler required')
    exe = output / 'LedgerFixture.exe'
    process = subprocess.run([str(compiler), '/nologo', '/target:winexe', '/warnaserror+', '/out:' + str(exe),
                              '/reference:System.Windows.Forms.dll,System.Drawing.dll,System.Web.Extensions.dll',
                              str(Path(__file__).resolve().with_name('LedgerFixture.cs'))], capture_output=True, timeout=60)
    (output / 'compile.stdout').write_bytes(process.stdout)
    (output / 'compile.stderr').write_bytes(process.stderr)
    require(process.returncode == 0 and exe.is_file(), 'WinForms compilation failed, inspect retained logs')
    return exe


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    operation = parser.add_mutually_exclusive_group(required=True)
    operation.add_argument('--dtw', type=Path)
    operation.add_argument('--compile-only', action='store_true', help='build the fixture without running any GUI')
    parser.add_argument('--output', type=Path, required=True)
    parser.add_argument('--installed-package', type=Path)
    parser.add_argument('--next-windows-uia', action='store_true')
    parser.add_argument('--rebind-during-read', action='store_true',
                        help='Only run the experimental fourth button name read rebind control')
    parser.add_argument('--repeat', type=int, default=1, help='trials per mode, alternating cold and warm')
    args = parser.parse_args()
    if args.rebind_during_read and not args.next_windows_uia:
        parser.error('--rebind-during-read requires --next-windows-uia')
    output = args.output.resolve()
    if args.compile_only:
        if args.next_windows_uia or args.installed_package or args.repeat != 1:
            parser.error('live trial options cannot be used with --compile-only')
        output.mkdir(parents=True, exist_ok=False)
        compile_fixture(output)
        return
    require(os.name == 'nt' and args.repeat >= 1, 'Windows desktop and a positive repeat count required')
    output.mkdir(parents=True, exist_ok=False)
    binary = args.dtw.resolve()
    modes = EXPERIMENTAL if args.next_windows_uia else ('unsupported',)
    if args.rebind_during_read:
        modes = ('rebind',)
    report = {'artifact': artifact_identity(binary, args.installed_package), 'passed': False,
              'scope': 'Owned WinForms button locator only. Rebind on the fourth armed name read.'
                       if args.rebind_during_read else 'Owned WinForms button locator only. Reorder before lookup.',
              'modes': modes, 'repeat': args.repeat, 'cases': []}
    try:
        executable = compile_fixture(output)
        for repeat in range(args.repeat):
            for mode in modes:
                entry = {'directory': f'{repeat + 1:03}-{mode}'}
                report['cases'].append(entry)
                trial(binary, executable, output / entry['directory'], mode, entry, warm=bool(repeat % 2))
        require(artifact_identity(binary, args.installed_package) == report['artifact'], 'Artifact changed during run')
        report['passed'] = True
    except BaseException as error:
        report['failure'] = repr(error)
        raise
    finally:
        (output / 'report.json').write_text(json.dumps(report, indent=2) + '\n', encoding='utf-8')


if __name__ == '__main__':
    main()
