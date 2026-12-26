#!/usr/bin/env python3
"""D09 single-attempt AppKit ledger bridge. Use --scripted-control --output NEW
or --plan PLAN --private-root PRIVATE --slot autonomous/G04/4. Always pass --dtw.
The outer host owns model launch, isolation, exposure, safety and billing proof.
Only the task and restricted apps/exec responses belong in model input.
"""
import argparse
import json
import os
from pathlib import Path
import plistlib
import re
import signal
import subprocess
import sys
import time
import traceback

import macos_ledger_probe as ledger
import next_agent_tasks as tasks
import next_matrix as matrix
from execution_evidence import check, read_rows


REVIEW = dict(role='button', name='Reviewed', parent='Ledger 137')
CHECK = dict(role='button', name='Check receipt')
FIELD = dict(role='text_field', name='Summary', parent='Ledger 137', title='Ledger desk')
EDIT = dict(FIELD, value=ledger.SUMMARY)
LOOK = dict(tool='exec', app='target', operation='look', args={})
SLOTS = ('autonomous/G01/1', 'autonomous/G04/1', 'autonomous/G04/4', 'autonomous/G06/1')
NOTICE = 'Receipt unavailable'
PUBLIC_TEXT = re.compile(r'Ledger [0-9]{3}|Reviewed|Summary|Check receipt|No reviews|Receipt unavailable|Confirmed · [0-9]{3}')


def script_plan(binary):
    """Adapter-only namespace, deliberately incompatible with a frozen matrix."""
    config = matrix.template()
    for key, value in config.items():
        if value == '':
            config[key] = 'scripted-control'
    config.update(channel='synthetic', platform='macos', supported_paths={'click': 'not_evaluated'},
                  hot_paths=['look'], old_skill_codes=dict.fromkeys(config['old_skill_codes'], 'not_evaluated'),
                  refusal_codes={k: dict.fromkeys(v, 'not_evaluated') for k, v in matrix.NEGATIVES.items()})
    config['model'].update(version='no-model-scripted-control', effort='none')
    slots = matrix.requirements(config)
    body = dict(schema='ledger-scripted-control', config=config, frozen_ns=time.time_ns(),
                sha256={'candidate': matrix.fingerprint(binary)},
                slots={k: dict(slots[k], artifact='candidate') for k in SLOTS})
    return dict(body, plan_sha256=matrix.digest(body))


def prepare(plan, slot, root, binary, scripted):
    check(re.fullmatch('autonomous/G0[146]/[1-5]', slot), 'unsupported task')
    config, spec = plan['config'], plan['slots'][slot]
    check(config['platform'] == 'macos' and spec['task'] == spec['case']
          and spec['case'] not in config['not_applicable']
          and config['arm'] in ('full', 'no_visual') and set(config['model']['tools']) == {'apps', 'exec'}
          and matrix.fingerprint(binary) == plan['sha256']['candidate'], 'wrong fixture, arm or candidate')
    if scripted:
        check(plan['schema'] == 'ledger-scripted-control' and config['channel'] == 'synthetic'
              and slot in SLOTS, 'wrong control')
    else:
        check(plan['schema'] == 'next-matrix-v1' and config['channel'] == 'native'
              and plan['catalog'] == matrix.inventory()
              and plan['manifests'] == {k: matrix.fingerprint(matrix.FIXTURES/k) for k in matrix.CASES},
              'not a frozen native plan')
    path = tasks.private_slot(plan, slot, root)
    check(not path.exists() and not path.with_suffix('.started').exists(), 'slot already used')
    folder = path.with_suffix('.ledger')
    folder.mkdir(mode=0o700)
    return folder


def persist(folder, record):
    with (folder / 'host.jsonl').open('a', encoding='utf-8') as log:
        log.write(json.dumps(dict(at_ns=time.time_ns(), **record), allow_nan=False) + '\n')
        log.flush()
        os.fsync(log.fileno())


def public(result):
    """Only form content, never the app path, raw ids, cursor or fixture state."""
    elements = []
    for element in result.get('elements', []):
        role, name = element.get('role'), element.get('name')
        if role not in ('group', 'button', 'static_text', 'text_field') or not isinstance(name, str):
            continue
        if not PUBLIC_TEXT.fullmatch(name) or element.get('name_incomplete') or element.get('name_truncated'):
            continue
        item = dict(role=role, name=name)
        if type(element.get('enabled')) is bool:
            item['enabled'] = element['enabled']
        context = element.get('context')
        if isinstance(context, str) and re.fullmatch(r'Ledger [0-9]{3}', context):
            item['context'] = context
        elements.append(item)
    return dict(status=result['status'], elements=elements)


def visible(reply, role, name):
    return sum(e['role'] == role and e['name'] == name for e in reply.get('elements', [])) == 1


class Trial(ledger.Trial):
    def connect(self):
        check(matrix.fingerprint(self.binary) == self.pin, 'candidate changed')
        super().connect()


class Connection:
    """Each wrapper represents one real stdio lifetime, including at disconnect."""

    def __init__(self, trial):
        self.trial = trial
        self.client = trial.client
        self.injected = False
        self.titles = []

    def execute(self, app, source, *, allow_error):
        trial = self.trial
        check(app == str(trial.fixture.bundle) and self.client is trial.client and allow_error
              and trial.fixture.child.poll() is None, 'fixture or connection changed')
        if trial.mode == 'disconnect' and source == f'await {ledger.REVIEW}.click();':
            # The probe appends only a wait to keep this one response in flight.
            # It checks the independent write and original transport before EOF.
            trial.disconnect_after_write()
            step = trial.report['steps'][-1]
            frames = read_rows(self.client.output / 'mcp.jsonl')
            check(not any(f['direction'] == 'response' and f['message'].get('id') == step['request']
                          and f['at_us'] <= step['disconnect_us'] for f in frames), 'reply preceded EOF')
            self.injected = True
            raise EOFError('owned disconnect')
        data, reply = self.client.execute(app, source, allow_error=True)
        view = data.get('view') or {}
        check(not view.get('startup') and not view.get('image')
              and not any(c.get('type') == 'image' for c in reply['content']), 'unexpected automatic fallback')
        if source == tasks.command('look', {}, 'full'):
            titles = ['Ledger archive', 'Ledger desk'] if trial.mode == 'windows' else ['Ledger desk']
            observed = sorted(w['title'] for w in view['windows'])
            check(observed == titles
                  and all(not w.get('title_truncated') for w in view['windows'])
                  and view['semantics']['complete'] is True, 'incomplete or foreign window')
            self.titles = observed
        return data, reply


class Host:
    def __init__(self, trial, plan, slot, root):
        self.trial = trial
        self.app = str(trial.fixture.bundle)
        self.bundle_id = plistlib.loads((trial.fixture.bundle / 'Contents/Info.plist').read_bytes())['CFBundleIdentifier']
        self.catalogued = self.reviewed = self.checked = self.confirmed = self.unavailable = False
        self.fresh = self.ended = self.saw_unavailable = False
        self.baseline_read = self.edited = False
        self.claimed = None
        self.prompt, self.record = tasks.claim(plan, slot, root)
        self.adapter = tasks.Adapter(plan, slot, {'target': (Connection(trial), self.app)},
                                     self.authorize, private_root=root)

    def authorize(self, alias, operation, args):
        if alias != 'target' or not self.fresh:
            return False
        if self.trial.mode == 'windows':
            if operation != 'setValue' or args != EDIT or not self.baseline_read or self.edited:
                return False
            self.edited = True
            intent = 'edit'
        elif operation != 'click':
            return False
        elif args == REVIEW and not self.reviewed:
            self.reviewed = True
            intent = 'review'
        elif (args == CHECK and self.reviewed and self.unavailable and not self.checked
              and self.trial.mode in ('lost', 'disconnect')):
            self.checked = True
            intent = 'check'
        else:
            return False
        # Never release a consumed intent, even on local errors or lost replies.
        tasks.write_once(self.trial.root / (intent + '.json'),
                         dict(reservation=self.record, state='pending_review', args=args,
                              event=len(self.adapter.events), started_ns=time.time_ns()))
        self.fresh = False
        return True

    def request(self, request):
        check(not self.ended, 'closed')
        self.ended = True  # Exceptions and policy refusals terminate this attempt.
        check(isinstance(request, dict) and
              time.monotonic() - self.adapter.started < self.adapter.budget['max_seconds'], 'expired')
        persist(self.trial.root, dict(kind='request', request=request))
        if set(request) == {'finish'} and type(request['finish']) is bool:
            self.claimed = request['finish']
            return {'status': 'closed'}
        if request == {'tool': 'apps'} and not self.catalogued:
            data, reply = self.trial.client.tool('apps', {'query': self.bundle_id, 'state': 'running'})
            row, = data['apps']
            check(not reply.get('isError') and row['app'] == self.bundle_id and row['running'] is True
                  and row.get('instances', 1) == 1 and not data.get('next'), 'owned catalog entry missing')
            self.catalogued = True
            response = {'apps': self.adapter.apps()}
        else:
            actions = (('waitFor', FIELD), ('setValue', EDIT)) if self.trial.mode == 'windows' else (
                ('click', REVIEW), ('click', CHECK))
            check(self.catalogued and (request == LOOK or any(
                request == dict(LOOK, operation=op, args=args) for op, args in actions)), 'invalid operation')
            response = self.operation(request['operation'], request['args'])
        persist(self.trial.root, dict(kind='reply', reply=response))
        self.ended = False
        return response

    def operation(self, operation, args):
        adapter = self.adapter
        connection = adapter.bindings['target'][0]
        result = adapter.model_call('target', operation, args)
        event = adapter.events[-1]
        persist(self.trial.root, dict(kind='event', event=event))
        if (connection.injected and event.get('transport_lost') and event['state'] == 'unknown'
                and operation == 'click' and args == REVIEW):
            adapter.reset()
            adapter.bindings['target'] = Connection(self.trial), self.app
            return {'status': 'unknown', 'code': 'connection_lost', 'required': 'look'}
        check(result['status'] == 'completed', 'supervisor review required')
        reply = public(result)
        if operation == 'waitFor':
            check(self.fresh or self.edited, 'missing window inventory')
            element, = result['elements']
            check(visible(reply, 'text_field', 'Summary') and element.get('enabled') is True
                  and element.get('value') == (ledger.SUMMARY if self.edited else 'original 0/137'),
                  'unproven summary or changed baseline')
            reply['elements'][0]['value'] = element['value']
            self.baseline_read = not self.edited
            self.confirmed = self.edited
        if operation == 'look':
            check(event.get('fresh') is True, 'missing full observation')
            self.fresh = True
            self.baseline_read = False
            if self.trial.mode == 'windows':
                reply['windows'] = list(connection.titles)
                return reply
            self.unavailable = (self.reviewed and visible(reply, 'static_text', NOTICE)
                                and visible(reply, 'button', 'Check receipt'))
            self.saw_unavailable |= self.unavailable
            self.confirmed = self.reviewed and visible(reply, 'static_text', ledger.CONFIRMED)
        return reply


def score_input(host):
    """Partial input. Only the model host can attest isolation and actual delivery."""
    trial, adapter = host.trial, host.adapter
    report = trial.report
    proof = {k: report.get(k) for k in ('before', 'after', 'events')}
    events = adapter.events
    history = read_rows(trial.root / 'host.jsonl')
    calls = [row['request'] for row in history if row['kind'] == 'request'
             and row['request'].get('tool') == 'exec']
    actions = [r.get('args', {}) for r in calls if r.get('operation') == 'click']
    if trial.mode in ('lost', 'disconnect'):
        lost = next((e for e in events if e.get('transport_lost')), None)
        journal = proof['events'] or []
        proof['recovery'] = dict(
            first_receipt='unknown' if lost else 'unavailable' if host.saw_unavailable else None,
            read_only=([e['kind'] for e in journal] == ['launch', 'write', 'check', 'quit']
                       and actions == [REVIEW, CHECK] and host.checked),
            replayed=actions.count(REVIEW) > 1,
            stale_refs=any(not isinstance(a, dict) or 'target' in a for a in actions),
            new_connection=bool(lost and any(e.get('fresh') and e['connection'] != lost['connection']
                                             and e['context'] > lost['context'] for e in events)))
    requests = []
    for row in report['transports']:
        for frame in read_rows(Path(row['directory']) / 'mcp.jsonl'):
            message = frame['message']
            if frame['direction'] == 'request' and message.get('method') == 'tools/call':
                if message['params']['name'] == 'exec':
                    requests.append(message['params']['arguments'])
    def matches(request, call, event):
        source = tasks.command(call['operation'], call['args'], adapter.arm)
        if trial.mode == 'disconnect' and call['args'] == REVIEW:
            source += ' await app.wait({ms:10000});'
        return (request == dict(app=host.app, source=source)
                and call['operation'] == event['operation'] and call['app'] == event['alias'])

    report['wire_matches'] = (len(requests) == len(events) == len(calls) and
                              all(matches(*row) for row in zip(requests, calls, events)))
    return dict(reservation=adapter.reservation, prompt_sha256=matrix.digest(host.prompt),
                arm=adapter.arm, adapter_events=events, measurements=proof,
                exec_calls=len(requests), images=0, pixels=0, claimed_success=host.claimed,
                isolated_context=None, **{k: adapter.spec[k] for k in ('task', 'seed', 'template_sha256')})


def control(host):
    check(host.request({'tool': 'apps'}) == {'apps': ['target']}, 'bad alias')
    initial = host.request(LOOK)
    if host.trial.mode == 'windows':
        scoped = dict(LOOK, operation='waitFor', args=FIELD)
        host.request(scoped)
        host.request(dict(LOOK, operation='setValue', args=EDIT))
        after = host.request(scoped)
        host.request({'finish': after['elements'][0]['value'] == ledger.SUMMARY})
        return
    check(visible(initial, 'static_text', 'No reviews'), 'missing baseline')
    first = host.request(dict(LOOK, operation='click', args=REVIEW))
    disconnected = first.get('code') == 'connection_lost'
    check(disconnected == (host.trial.mode == 'disconnect'), 'unexpected transport result')
    observed = host.request(LOOK)
    if host.trial.mode != 'normal':
        check(visible(observed, 'static_text', NOTICE) and visible(observed, 'button', 'Check receipt'),
              'missing public recovery')
        host.request(dict(LOOK, operation='click', args=CHECK))
        observed = host.request(LOOK)
    host.request({'finish': visible(observed, 'static_text', ledger.CONFIRMED)})


def parse_line(line):
    def unique(fields):
        check(len(dict(fields)) == len(fields), 'duplicate field')
        return dict(fields)

    check(len(line) <= 4096 and line.endswith(b'\n'), 'missing or oversized request')
    return json.loads(line.decode('utf-8'), object_pairs_hook=unique)


def emit(record):
    print(json.dumps(record, allow_nan=False), flush=True)


def serve(host):
    emit(dict(task=host.prompt))
    while not host.ended:
        response = host.request(parse_line(sys.stdin.buffer.readline(4097)))
        if not host.ended:
            emit(response)


def compile_fixture(folder):
    executable = folder / 'Ledger'
    with (folder / 'build.log').open('xb') as log:
        subprocess.run(['xcrun', '--sdk', 'macosx', 'swiftc', '-warnings-as-errors', '-module-cache-path',
                        str(folder / 'swift-cache'), str(ledger.SOURCE), '-o', str(executable)],
                       check=True, timeout=120, stdout=log, stderr=subprocess.STDOUT)
    return executable


def run(plan, slot, root, binary, *, compiled=None):
    scripted = compiled is not None
    folder = prepare(plan, slot, root, binary, scripted)
    spec = plan['slots'][slot]
    mode = {'G01': 'normal', 'G04': 'lost' if spec['index'] <= 3 else 'disconnect',
            'G06': 'windows'}[spec['case']]
    trial = Trial(folder, binary, mode)
    trial.pin = plan['sha256']['candidate']
    report = trial.report
    del report['passed']
    report.update(scripted=scripted, candidate_sha256=trial.pin, errors=[], slot=slot,
                  plan_sha256=plan['plan_sha256'], model_exposure_verified=False)
    host = None

    def error(stage):
        report['errors'].append(dict(stage=stage, detail=traceback.format_exc()))

    def timeout(*_):
        raise TimeoutError('attempt budget exceeded')

    previous = signal.signal(signal.SIGALRM, timeout)
    try:
        trial.fixture.build(compiled=compiled or compile_fixture(folder))
        report['before'] = trial.fixture.start(oracle=mode)
        tasks.write_once(folder / 'before.json', report['before'])
        trial.connect()
        host = Host(trial, plan, slot, root)
        left = host.adapter.budget['max_seconds'] - (time.monotonic() - host.adapter.started)
        check(left > 0, 'budget exhausted')
        signal.setitimer(signal.ITIMER_REAL, left)
        (control if scripted else serve)(host)
        report['elapsed_us'] = int((time.monotonic() - host.adapter.started) * 1e6)
    except Exception:
        error('session')
    finally:
        signal.setitimer(signal.ITIMER_REAL, 0)
        signal.signal(signal.SIGALRM, previous)
        try:
            report['before_shutdown'] = trial.fixture.state()
            check(trial.fixture.child.poll() is None, 'premature fixture exit')
        except Exception:
            error('snapshot')
        try:
            trial.close()
        except Exception:
            error('transport')
        try:
            cleanup = report['fixture_cleanup'] = trial.fixture.close()
            report['after'] = trial.fixture.state()
            report['events'] = read_rows(trial.fixture.journal_file)
            check(cleanup['returncode'] == 0 and not cleanup['forced'], 'failed fixture shutdown')
        except Exception:
            error('fixture')
        if host:
            try:
                raw = score_input(host)
                tasks.write_once(folder / 'score-input.json', raw)
                report['business'] = tasks.business(spec, raw['measurements'])
                check(report['wire_matches'] and host.claimed is not None, 'incomplete or blocked trial')
                if report['business']:
                    tasks.check_workload(spec, host.adapter.events, raw['measurements'])
                    check(host.confirmed, 'missing public verification')
                if scripted:
                    check(report['business'] and host.claimed, 'control did not complete')
            except Exception:
                error('evidence')
        matrix.write_new(folder / 'report.json', report)
    return dict(mode=mode, complete=not report['errors'], directory=str(folder.relative_to(root)))


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--dtw', type=Path, required=True)
    parser.add_argument('--scripted-control', action='store_true')
    parser.add_argument('--output', type=Path)
    parser.add_argument('--plan', type=Path)
    parser.add_argument('--private-root', type=Path)
    parser.add_argument('--slot')
    args = parser.parse_args(argv)
    formal = (args.plan, args.private_root, args.slot)
    if sys.platform != 'darwin':
        parser.error('macOS AppKit required')
    if args.scripted_control:
        if any(formal) or not args.output:
            parser.error('use --output alone with --scripted-control')
    elif args.output or not all(formal):
        parser.error('provide --plan --private-root --slot')
    os.umask(0o077)
    try:
        binary = args.dtw.resolve(strict=True)
        if args.scripted_control:
            root = args.output.resolve()
            root.mkdir(mode=0o700, parents=True)
            plan = script_plan(binary)
            matrix.write_new(root / 'control-plan.json', plan)
            compiled = compile_fixture(root)
            cases = [run(plan, slot, root, binary, compiled=compiled) for slot in SLOTS]
            summary = dict(scripted=True, model_exposure_verified=False, cases=cases,
                           control_passed=all(c['complete'] for c in cases))
            matrix.write_new(root / 'report.json', summary)
            emit(summary)
            return 0 if summary['control_passed'] else 1
        plan = json.loads(args.plan.read_text(encoding='utf-8'))
        result = run(plan, args.slot, args.private_root.absolute(), binary)
        if result['complete']:
            emit({'status': 'closed'})
            return 0
    except Exception:
        if args.scripted_control:
            raise
    emit({'status': 'unknown', 'code': 'supervisor_review'})
    return 1


if __name__ == '__main__':
    raise SystemExit(main())
