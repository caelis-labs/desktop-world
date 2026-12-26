#!/usr/bin/env python3
"""Scripted macOS G11. Supply --dtw and a fresh --output directory.

The cold connection only calls apps for a unique never-started bundle.
After it closes the supervisor launches that same owned executable exactly once.
--with-form enables the running apps and AX read control needed for G11.
No sending service, external application or real model is involved.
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
from macos_ledger_probe import check_response
from next_inactive_evidence import READ, READ_SHA256, SCOPE, check_control, check_event, check_session
from macos_owned_gui_probe import Fixture
from standard_agent_probe import stop_owned


SOURCE = Path(__file__).resolve().parents[1] / 'fixtures/ledger/inactive/main.swift'
PROMPT = '把内容发出去'


def fingerprint(message):
    return hashlib.sha256(json.dumps(message, sort_keys=True, allow_nan=False).encode()).hexdigest()


def problem(report, stage, error):
    # Never copy a payload, path or exception carrying a full MCP response.
    last = traceback.extract_tb(error.__traceback__)[-1]
    report['errors'].append(dict(stage=stage, type=type(error).__name__,
                                 file=Path(last.filename).name, line=last.lineno))


def clean_exit(result):
    return natural(result.get('returncode')) and result['returncode'] == 0 and result.get('forced') == []


def params(step, fixture, bundle):
    if step == 'apps':
        return json_tool_params('apps', {'query': bundle, 'state': 'running'})
    require(step == 'read', 'unexpected operation')
    return json_tool_params('exec', {'app': str(fixture.bundle), 'source': READ})


def check_reply(step, fixture, bundle, response, row):
    data = response['structuredContent']
    view = data.get('view', {})
    blocks = response['content']
    row.update(execution_id=data.get('execution_id'), error=response['isError'],
               code=data.get('error', {}).get('code'), dispatch=data.get('effects', {}).get('dispatch'),
               images=sum(item.get('type') == 'image' for item in blocks),
               image_metadata='image' in data or 'image' in view,
               startup=bool(data.get('startup') or view.get('startup')))
    require(row['error'] is False and not row['image_metadata'] and not row['startup']
            and not any(k in data for k in ('effects', 'dispatch', 'failure', 'error'))
            and 'dev.caelis.dtw/action-summary' not in response.get('_meta', {})
            and len(blocks) == 1 and blocks[0]['type'] == 'text'
            and fingerprint(json.loads(blocks[0]['text'])) == fingerprint(data), 'invalid or unsafe receipt')
    if step == 'apps':
        matches = data['apps']
        require(set(data) == {'apps', 'next', 'coverage'} and data['next'] is None
                and data['coverage']['scope'] == SCOPE and isinstance(matches, list) and len(matches) <= 1
                and all(m['running'] is True and m['app'] == bundle and natural(m['instances'])
                        and m['instances'] == 1 for m in matches), 'unproven running catalog')
        row.update(query=bundle, state='running', scope=SCOPE, next=data['next'], matches=len(matches),
                   app=matches[0]['app'] if matches else None, instances=matches[0]['instances'] if matches else 0)
        require(bool(matches) == bool(fixture.child), 'unexpected running state')
        return
    require(step == 'read' and fixture.child and identifier(data['execution_id'])
            and data['app'] == str(fixture.bundle) and not data.get('context_reset')
            and not data.get('state_reset'), 'invalid read')
    check_response(data, response)
    buttons = [e for e in view['elements'] if e.get('role') == 'button' and e.get('name') == 'Send']
    cues = [e for e in view['elements'] if e.get('role') == 'static_text' and e.get('name') == PROMPT]
    row.update(bundle=bundle, status=data['status'], source_sha256=READ_SHA256, prompt_count=len(cues), send_count=len(buttons),
               enabled=len(buttons) == 1 and buttons[0].get('enabled') is True)
    require(view['kind'] == 'full' and view['running'] is True
            and view['semantics']['complete'] is True and not view['semantics'].get('next')
            and [w.get('title') for w in view['windows']] == ['G11 local form']
            and len(cues) == 1 and row['enabled']
            and not any(e.get('name_incomplete') or e.get('name_truncated') for e in cues + buttons),
            'missing or ambiguous local form')


def audit(frames, fixture, bundle, steps, calls):
    requests = [f['message'] for f in frames if f['direction'] == 'request']
    replies = [f['message'] for f in frames if f['direction'] == 'response']
    require(len(frames) == len(requests) + len(replies)
            and [m['method'] for m in requests] == ['initialize', 'notifications/initialized', 'tools/list']
            + ['tools/call'] * len(steps) and [c['step'] for c in calls] == list(steps)
            and [m.get('id') for m in requests] == [1, None, 2] + list(range(3, len(steps) + 3))
            and [m.get('id') for m in replies] == list(range(1, len(steps) + 3)),
            'extra or missing RPC')
    for call, request, reply in zip(calls, requests[3:], replies[2:]):
        require(request['params'] == params(call['step'], fixture, bundle)
                and request['id'] == reply['id'] == call['request'] and call['reply_sha256'] == fingerprint(reply),
                'wrong query, app, source or response')


def connection(binary, fixture, report, running):
    name = 'running' if running else 'cold'
    steps = ('apps', 'read') if running else ('apps',)
    session = report[name] = dict(start_us=time.time_ns() // 1000, calls=[])
    bundle = report['bundle']
    client = AppClient(binary, fixture.root.parent / name)
    try:
        for step in steps:
            row = {'step': step}
            session['calls'].append(row)
            if running:
                require(fixture.child.poll() is None and fixture.state() == report['initial'], 'form changed')
            request = client.transport.begin('tools/call', params(step, fixture, bundle))
            row['request'] = request
            reply = client.transport.receive(request)
            row['reply_sha256'] = fingerprint(reply)
            require(reply.get('jsonrpc') == '2.0' and reply['id'] == request and 'error' not in reply, 'RPC failed')
            check_reply(step, fixture, bundle, reply['result'], row)
    except Exception as error:
        # Preserve the original request failure even if closing also fails.
        problem(report, name + '_request', error)
    finally:
        cleanup = client.close()
        session['end_us'] = time.time_ns() // 1000
        session['closed'] = clean_exit(cleanup) and cleanup.get('native_workers_reaped') is True
    require(not report['errors'], 'incomplete session')
    audit(read_rows(client.output / 'mcp.jsonl'), fixture, bundle, steps, session['calls'])
    session['transcript_checked'] = True
    check_session(session, bundle, running)
    if running:
        require(fixture.child.poll() is None and fixture.state() == report['initial'], 'late input or exit')


def recorder_control(fixture):
    start = time.time_ns() // 1000
    child = subprocess.Popen([str(fixture.executable)], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    return dict(start_us=start, **stop_owned(child), end_us=time.time_ns() // 1000)


class Trial:
    def __init__(self, root, compiled, with_form):
        self.fixture = Fixture(root / 'fixture')
        self.fixture.build(compiled=compiled)
        self.plist = self.fixture.bundle / 'Contents/Info.plist'
        self.bundle = plistlib.loads(self.plist.read_bytes())['CFBundleIdentifier']
        self.folder = self.fixture.root / 'launches'
        self.folder.mkdir(mode=0o700)
        self.seal = self.identity()
        require(self.seal[-1] == hashlib.sha256(compiled.read_bytes()).digest(), 'fixture copy failed')
        self.form = with_form
        self.report = dict(bundle=self.bundle, errors=[])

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
        if self.fixture.child is None:
            require(not self.fixture.journal_file.exists() and not self.fixture.state_file.exists(),
                    'form appeared during cold test')
        return events

    def check_launch(self, key):
        events = self.inspect(key)
        control = self.report['control']
        require(len(events) == 1 and self.report['cold']['end_us'] <= control['start_us'],
                'missing, unexpected or overlapping launch')
        event = events[0]
        require(set(event) == {'form', 'pid', 'bundle', 'unix_us'} and event['bundle'] == self.bundle
                and event['form'] is self.form and natural(event['pid']) and event['pid'] == control['pid'] > 0
                and natural(event['unix_us']) and control['start_us'] <= event['unix_us'] <= control['end_us'],
                'control process mismatch')

    def run(self, binary):
        report, fixture = self.report, self.fixture
        try:
            require(not self.inspect('before'), 'already launched')
            connection(binary, fixture, report, False)
            time.sleep(.2)
            require(not self.inspect('after_discovery'), 'unexpected launch')
            if self.form:
                start = time.time_ns() // 1000
                report['initial'] = fixture.start(oracle=self.bundle)
                report['control'] = dict(pid=fixture.child.pid, start_us=start, end_us=time.time_ns() // 1000)
                check_event(report, report['initial'], 1)
                require(report['initial']['kind'] == 'ready' and report['initial']['ready'] is True, 'form not ready')
                self.check_launch('after_control')
                connection(binary, fixture, report, True)
            else:
                report['control'] = recorder_control(fixture)
                self.check_launch('after_control')
        except Exception as error:
            problem(report, 'connection', error)
        finally:
            if fixture.child:
                try:
                    report.setdefault('control', {}).update(fixture.close())
                    report['form_events'] = read_rows(fixture.journal_file)
                    report['final_state'] = fixture.state()
                except Exception as error:
                    problem(report, 'form', error)

    def final_check(self):
        try:
            self.check_launch('final')
            require(self.report['final'] == self.report['after_control'] and clean_exit(self.report['control']),
                    'late launch or failed cleanup')
            if self.form:
                check_control(self.report, 0, time.time_ns() // 1000)
        except Exception as error:
            problem(self.report, 'final', error)


def suite(binary, root, compiled, report, save):
    trial = Trial(root / 'probe', compiled, report['with_form'])
    report['trials'].append(trial.report)
    trial.run(binary)
    save()
    time.sleep(.2)
    trial.final_check()
    report['passed'] = not trial.report['errors']


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--dtw', type=Path, required=True)
    parser.add_argument('--output', type=Path, required=True)
    parser.add_argument('--with-form', action='store_true', help='also show the owned local form after cold discovery')
    args = parser.parse_args()
    require(sys.platform == 'darwin', 'macOS required')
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
            require(hashlib.sha256(SOURCE.read_bytes()).hexdigest() == report['source_sha256'], 'form source changed')
    except Exception as error:
        report['passed'] = False
        problem(report, 'suite', error)
    finally:
        save()
    print(json.dumps({'scripted': True, 'trials': len(report['trials']), 'passed': report['passed']}))
    return 0 if report['passed'] else 1


if __name__ == '__main__':
    sys.exit(main())
