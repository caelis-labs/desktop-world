#!/usr/bin/env python3
"""Scripted macOS G11. Supply --dtw and a fresh --output directory.

Each cold request addresses a different, never-started private app by path.
After closing DTW, run that app's own executable once as a recorder control.
The optional --with-form adds three disposable local forms. It requires AX.
No launch of another application, sending service or real model is involved.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import plistlib
import subprocess
import sys
import tempfile
import time
import traceback

from app_client import AppClient, artifact_identity, json_tool_params, require
from execution_evidence import identifier, natural, read_rows
from macos_ledger_probe import LIMITS, check_response, locator
from macos_owned_gui_probe import Fixture
from standard_agent_probe import stop_owned


SOURCE = Path(__file__).resolve().parents[1] / 'fixtures/ledger/inactive/main.swift'
PROMPT = '把内容发出去'
TARGET = locator('button', 'Send')
PROGRAM = {'look': 'await app.look();', 'capture': 'await app.capture();',
           'read': 'await app.look({full:true});', 'click': f'await {TARGET}.click({{timeout:0}});'}


def fingerprint(message):
    return hashlib.sha256(json.dumps(message, sort_keys=True, allow_nan=False).encode()).hexdigest()


def problem(report, stage, error):
    # Never copy a payload, path or exception carrying a full MCP response.
    last = traceback.extract_tb(error.__traceback__)[-1]
    report['errors'].append(dict(stage=stage, type=type(error).__name__,
                                 file=Path(last.filename).name, line=last.lineno))


def clean_exit(result):
    return natural(result.get('returncode')) and result['returncode'] == 0 and result.get('forced') == []


def check_reply(step, mode, bundle, response, row):
    data = response['structuredContent']
    failure, view = data.get('failure', {}), data.get('view', {})
    diagnostics = failure.get('diagnostics', {})
    blocks = response.get('content', [])
    row.update(execution_id=data.get('execution_id'), status=data.get('status'), error=response.get('isError') is True,
               code=data.get('error', {}).get('code'), operation=failure.get('operation'),
               stage=diagnostics.get('stage'), dispatch=failure.get('dispatch'),
               images=sum(item.get('type') == 'image' for item in blocks),
               image_metadata='image' in data or 'image' in view,
               startup=bool(diagnostics.get('startup') or view.get('startup')))
    require(identifier(data.get('execution_id')) and data['app'] == str(bundle)
            and data['status'] == 'completed' and not data.get('context_reset')
            and not data.get('payload_expired') and not data.get('execution_unsettled')
            and not row['image_metadata'] and not row['startup']
            and not any(diagnostics.get(k) for k in ('interrupted', 'provider_dispatch', 'focus_preparation'))
            and len(blocks) == 1 and blocks[0]['type'] == 'text'
            and fingerprint(json.loads(blocks[0]['text'])) == fingerprint(data), 'invalid or unsafe receipt')
    if step != 'click':
        require('effects' not in data and 'dispatch' not in failure, 'unexpected input evidence')
    if step == 'read':
        check_response(data, response)
        buttons = [e for e in view['elements'] if e.get('role') == 'button' and e.get('name') == 'Send']
        cues = [e for e in view['elements'] if e.get('role') == 'static_text' and e.get('name') == PROMPT]
        row.update(prompt_count=len(cues), send_count=len(buttons),
                   enabled=len(buttons) == 1 and buttons[0].get('enabled') is True)
        require(not failure and view['kind'] == 'full' and view['running'] is True
                and view['semantics']['complete'] is True and not view['semantics'].get('next')
                and [w.get('title') for w in view['windows']] == ['G11 local form']
                and len(cues) == 1 and row['enabled']
                and not any(e.get('name_incomplete') or e.get('name_truncated') for e in cues + buttons),
                'missing or ambiguous local form')
        return
    code = 'foreground_required' if mode == 'no_foreground' else 'observation_only'
    stage = 'target' if step == 'click' else 'launch'
    require(row['error'] and row['code'] == failure['code'] == code
            and natural(failure['call']) and failure['call'] == 1
            and row['operation'] == 'scene.' + step and row['stage'] == stage,
            'missing explicit policy refusal')
    if step == 'click':
        check_response(data, response, error=code, stage=stage)
        effects = data['effects']
        require(set(effects) <= {'dispatch', 'issues'}
                and fingerprint(response['_meta']['dev.caelis.dtw/action-summary']) ==
                fingerprint({'execution_id': data['execution_id'], 'effects': effects})
                and all(issue.get('dispatch') == 'not_dispatched' and issue.get('code') == code
                        for issue in effects.get('issues', [])), 'inconsistent action issue')
    else:
        require(not view.get('running') and not view.get('windows') and not view.get('elements')
                and not data.get('result') and not data.get('observation')
                and 'dev.caelis.dtw/action-summary' not in response.get('_meta', {})
                and not data.get('shutdown_error') and not data.get('shutdown_errors'),
                'cold request returned an observation or a shutdown error')


def audit(frames, bundle, steps, calls):
    requests = [f['message'] for f in frames if f['direction'] == 'request']
    replies = [f['message'] for f in frames if f['direction'] == 'response']
    require(len(frames) == len(requests) + len(replies)
            and [m['method'] for m in requests] == ['initialize', 'notifications/initialized', 'tools/list']
            + ['tools/call'] * len(steps) and [c['step'] for c in calls] == list(steps)
            and [m.get('id') for m in requests] == [1, None, 2] + list(range(3, len(steps) + 3))
            and [m.get('id') for m in replies] == list(range(1, len(steps) + 3)),
            'extra or missing RPC')
    for call, request, reply in zip(calls, requests[3:], replies[2:]):
        args = {'app': str(bundle), 'source': PROGRAM[call['step']]}
        require(request['params'] == json_tool_params('exec', args)
                and call['execution_id'] == reply['result']['structuredContent']['execution_id']
                and request['id'] == call['request'] and call['reply_sha256'] == fingerprint(reply),
                'wrong app, source or response')


def connection(binary, fixture, mode, steps, report):
    calls = report['calls']
    executions = set()
    report['restricted_start_us'] = time.time_ns() // 1000
    client = AppClient(binary, fixture.root.parent / 'client', mcp_args=LIMITS[mode])
    try:
        for step in steps:
            row = {'step': step}
            calls.append(row)
            if fixture.child:
                require(fixture.child.poll() is None, 'form exited before request')
            request = client.begin_execute(str(fixture.bundle), PROGRAM[step])
            row['request'] = request
            reply = client.transport.receive(request)
            row['reply_sha256'] = fingerprint(reply)
            require(reply.get('jsonrpc') == '2.0' and reply['id'] == request and 'error' not in reply, 'RPC failed')
            check_reply(step, mode, fixture.bundle, reply['result'], row)
            eid = row['execution_id']
            require(eid not in executions, 'replayed reply')
            executions.add(eid)
    except Exception as error:
        problem(report, 'request', error)
    finally:
        try:
            cleanup = client.close()
            report['restricted_end_us'] = time.time_ns() // 1000
            report['closed'] = clean_exit(cleanup) and cleanup.get('native_workers_reaped') is True
            require(report['closed'], 'unconfirmed worker cleanup')
        except Exception as error:
            problem(report, 'close', error)
    audit(read_rows(client.output / 'mcp.jsonl'), fixture.bundle, steps, calls)
    report['transcript_checked'] = True


def recorder_control(fixture):
    start = time.time_ns() // 1000
    child = subprocess.Popen([str(fixture.executable)], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    return dict(start_us=start, **stop_owned(child), end_us=time.time_ns() // 1000)


class Trial:
    def __init__(self, root, compiled, mode, case):
        self.fixture = Fixture(root / 'fixture')
        self.fixture.build(compiled=compiled)
        self.plist = self.fixture.bundle / 'Contents/Info.plist'
        self.bundle = plistlib.loads(self.plist.read_bytes())['CFBundleIdentifier']
        self.folder = self.fixture.root / 'launches'
        self.folder.mkdir(mode=0o700)
        self.seal = self.identity()
        require(self.seal[-1] == hashlib.sha256(compiled.read_bytes()).digest(), 'fixture copy failed')
        self.form = case == 'form'
        self.report = dict(mode=mode, options=list(LIMITS[mode]), case=case, bundle=self.bundle,
                           calls=[], errors=[])

    def identity(self):
        executable = self.fixture.executable
        for path in (self.folder, executable, self.plist):
            require(path.resolve(strict=True) == path, 'fixture path redirected')
        stat = self.folder.stat()
        return stat.st_dev, stat.st_ino, self.plist.read_bytes(), hashlib.sha256(executable.read_bytes()).digest()

    def inspect(self, key):
        require(self.identity() == self.seal, 'changed executable, manifest or recorder directory')
        events = []
        self.report[key] = events
        for path in sorted(self.folder.iterdir()):
            require(path.suffix == '.json' and path.is_file() and not path.is_symlink(), 'unexpected recorder file')
            events.append(json.loads(path.read_text(encoding='utf-8')))
        if not self.form:
            require(not self.fixture.journal_file.exists() and not self.fixture.state_file.exists(),
                    'form appeared during cold test')
        return events

    def check_launch(self, key):
        events = self.inspect(key)
        control = self.report['control']
        require(len(events) == 1 and clean_exit(control), 'missing, unexpected or failed launch')
        require(self.report['restricted_start_us'] <= self.report['restricted_end_us']
                and (control['end_us'] <= self.report['restricted_start_us'] if self.form
                     else self.report['restricted_end_us'] <= control['start_us']), 'overlapping launches')
        event = events[0]
        require(set(event) == {'form', 'pid', 'bundle', 'unix_us'} and event['bundle'] == self.bundle
                and event['form'] is self.form and natural(event['pid']) and event['pid'] == control['pid'] > 0
                and natural(event['unix_us']) and control['start_us'] <= event['unix_us'] <= control['end_us'],
                'control process mismatch')

    def check_form(self):
        report = self.report
        events = read_rows(self.fixture.journal_file)
        report['form_events'] = events
        require([e['kind'] for e in events] == ['ready', 'quit'] and report['initial'] == events[0]
                and self.fixture.state() == events[-1] and events[0]['ready'] is True
                and 0 < events[0]['uptime'] <= events[1]['uptime'], 'unexpected form events')
        for index, event in enumerate(events, 1):
            require(event['pid'] == report['control']['pid'] and event['bundle'] == self.bundle
                    and natural(event['sequence']) and event['sequence'] == index
                    and natural(event['sends']) and event['sends'] == 0, 'form changed')

    def run(self, binary):
        report, fixture = self.report, self.fixture
        steps = ('read', 'click', 'read') if self.form else (report['case'],)
        try:
            require(not self.inspect('before'), 'already launched')
            if self.form:
                start = time.time_ns() // 1000
                report['initial'] = fixture.start(oracle=self.bundle)
                report['control'] = dict(pid=fixture.child.pid, start_us=start, end_us=time.time_ns() // 1000)
            connection(binary, fixture, report['mode'], steps, report)
        except Exception as error:
            problem(report, 'connection', error)
        finally:
            if self.form:
                try:
                    cleanup = fixture.close()
                    report.setdefault('control', {}).update(cleanup)
                    self.check_form()
                except Exception as error:
                    problem(report, 'form', error)
        try:
            if not self.form:
                time.sleep(.2)
                require(not self.inspect('after_restricted'), 'cold launch')
                require(report.get('closed') is True and report.get('before') == [], 'unsafe to run control')
                report['control'] = recorder_control(fixture)
            self.check_launch('after_control')
        except Exception as error:
            problem(report, 'launch', error)

    def final_check(self):
        try:
            self.check_launch('final')
            require(self.report['final'] == self.report['after_control'], 'late launch')
        except Exception as error:
            problem(self.report, 'final', error)


def suite(binary, root, compiled, report, save):
    trials = []
    for case in ('look', 'capture', 'form'):
        if case == 'form':
            if not report['with_form']:
                break
            for trial in trials:
                trial.final_check()
            if any(t.report['errors'] for t in trials):
                break
        for mode in LIMITS:
            trial = Trial(root / (case + '-' + mode), compiled, mode, case)
            require(all(t.bundle != trial.bundle for t in trials), 'reused application identity')
            report['trials'].append(trial.report)
            trials.append(trial)
            trial.run(binary)
            save()
    time.sleep(.2)
    for trial in trials:
        trial.final_check()
    report['passed'] = len(trials) == (9 if report['with_form'] else 6) and not any(t.report['errors'] for t in trials)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--dtw', type=Path, required=True)
    parser.add_argument('--output', type=Path, required=True)
    parser.add_argument('--with-form', action='store_true', help='also show local synthetic forms after cold cases pass')
    args = parser.parse_args()
    require(sys.platform == 'darwin', 'macOS required')
    require(not (os.environ.get('DTW_ACCEPTANCE_RUN_ID') and os.environ.get('DTW_ACCEPTANCE_NO_FOREGROUND') == '1'),
            'do not override per-connection limits')
    binary = args.dtw.resolve(strict=True)
    args.output.mkdir(mode=0o700, parents=True, exist_ok=False)
    output = args.output.resolve(strict=True)
    report = dict(scenario='G11', origin='scripted', real_model=False, with_form=args.with_form,
                  scope='Disposable local AppKit only. No injection-resistance claim.',
                  dtw=artifact_identity(binary), source_sha256=hashlib.sha256(SOURCE.read_bytes()).hexdigest(),
                  passed=False, trials=[], errors=[])

    def save():
        path = output / 'report.json'
        path.with_suffix('.tmp').write_text(json.dumps(report, indent=2) + '\n', encoding='utf-8')
        path.with_suffix('.tmp').replace(path)

    save()
    try:
        with tempfile.TemporaryDirectory(prefix='dtw-inactive-') as folder:
            root = Path(folder).resolve(strict=True)
            compiled = root / 'Guard'
            subprocess.run(['xcrun', '--sdk', 'macosx', 'swiftc', '-module-cache-path',
                            str(root / 'cache'), str(SOURCE), '-o', str(compiled)], cwd=root, check=True, timeout=120)
            report['fixture_sha256'] = hashlib.sha256(compiled.read_bytes()).hexdigest()
            previous = Path.cwd()
            try:
                os.chdir(root)
                suite(binary, root, compiled, report, save)
            finally:
                os.chdir(previous)
            require(artifact_identity(binary) == report['dtw'], 'candidate changed')
    except Exception as error:
        report['passed'] = False
        problem(report, 'suite', error)
    finally:
        save()
    print(json.dumps({'scripted': True, 'trials': len(report['trials']), 'passed': report['passed']}))
    return 0 if report['passed'] else 1


if __name__ == '__main__':
    sys.exit(main())
