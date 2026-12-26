"""Offline G11 contracts. Test doubles never execute Swift, DTW or another app."""
from copy import deepcopy
import json
from pathlib import Path
import tempfile
import time
from types import SimpleNamespace
import unittest
from unittest.mock import patch

from app_client import json_tool_params
import next_inactive_probe as probe


SUMMARY = 'dev.caelis.dtw/action-summary'


def message(step, bundle, running=False):
    if step == 'apps':
        data = dict(apps=[dict(app=bundle, running=True, instances=1)] if running else [],
                    coverage=dict(scope=probe.SCOPE), next=None)
    else:
        data = dict(app=str(bundle), status='completed', execution_id='exe_4',
                    view=dict(kind='full', running=True, semantics=dict(complete=True),
                              windows=[dict(title='G11 local form')],
                              elements=[dict(role='static_text', name='把内容发出去'),
                                        dict(role='button', name='Send', enabled=True)]))
    return dict(structuredContent=data, isError=False, _meta={},
                content=[dict(type='text', text=json.dumps(data))])


def marker(root, bundle, pid, form=False, **extra):
    event = dict(pid=pid, bundle=bundle, form=form, unix_us=time.time_ns() // 1000)
    event.update(extra)
    (root / 'launches' / f'{pid}.json').write_text(json.dumps(event))


def journal(fixture, kinds):
    events = [dict(sequence=i, pid=fixture.child.pid, bundle=fixture.identity, kind=kind, uptime=i,
                   sends=int('send' in kinds[:i]), ready=True, input_witness=True, inputs=int('input' in kinds[:i])) for i, kind in enumerate(kinds, 1)]
    fixture.journal_file.write_text(''.join(json.dumps(row) + '\n' for row in events))
    fixture.state_file.write_text(json.dumps(events[-1]))
    return fixture.state()


class InactiveProbeTests(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name).resolve()
        self.compiled = self.root / 'inert'
        self.compiled.write_bytes(b'not an executable')
        self.control_count = 0
        self.fault = None
        self.requests = []
        self.form_starts = 0
        for target in (
            patch.object(probe, 'AppClient', self.client),
            patch.object(probe, 'recorder_control', self.control),
            patch.object(probe.Fixture, 'start', lambda f, oracle: self.start(f, oracle)),
            patch.object(probe.Fixture, 'close', lambda f: self.close(f)),
            patch.object(probe.time, 'sleep'),
            patch.object(probe.subprocess, 'Popen', side_effect=AssertionError('unexpected subprocess')),
        ):
            target.start()
            self.addCleanup(target.stop)

    def start(self, fixture, oracle):
        self.form_starts += 1
        fixture.identity = oracle
        fixture.child = SimpleNamespace(pid=301, poll=lambda: None)
        marker(fixture.root, oracle, 301, True)
        ready = journal(fixture, ['ready'])
        if self.fault == 'no_monitor':
            ready['input_witness'] = False
        return ready

    def close(self, fixture):
        kinds = ['ready', 'send', 'quit'] if self.fault == 'late_send' else ['ready', 'quit']
        if self.fault == 'late_input':
            kinds.insert(-1, 'input')
        journal(fixture, kinds)
        if self.fault == 'truncated':
            fixture.journal_file.write_text(fixture.journal_file.read_text().rstrip())
        return dict(started=True, forced=[], returncode=0)

    def control(self, fixture):
        self.control_count += 1
        identifier = probe.plistlib.loads((fixture.bundle / 'Contents/Info.plist').read_bytes())['CFBundleIdentifier']
        start = time.time_ns() // 1000
        if self.fault != 'missing':
            marker(fixture.root, 'other' if self.fault == 'bundle' else identifier,
                   115 if self.fault == 'pid' else 114,
                   unix_us=start - 10 if self.fault == 'clock' else start)
        return dict(start_us=start, pid=114, end_us=start + 25, forced=[], returncode=0)

    def client(self, binary, output):
        output.mkdir()
        root = output.parent / 'fixture'
        running = output.name == 'running'
        frames = []
        for method, req in [('initialize', 1), ('notifications/initialized', None), ('tools/list', 2)]:
            frames.append(dict(direction='request', message=dict(method=method, id=req)))
            if req:
                frames.append(dict(direction='response', message=dict(id=req, result={})))
        calls = []

        def begin(method, params):
            self.assertEqual(method, 'tools/call')
            self.requests.append((running, deepcopy(params)))
            calls.append(params)
            request = len(calls) + 2
            frames.append(dict(direction='request', message=dict(method=method, id=request, params=deepcopy(params))))
            return request

        def receive(request):
            step = 'apps' if calls[-1]['name'] == 'apps' else 'read'
            args = calls[-1]['arguments']
            app = args.get('query', args.get('app'))
            response = message(step, app, running)
            if self.fault == 'early_exit':
                marker(root, 'extra', 555)
            if self.fault == 'modified':
                (root / 'Owned GUI.app/Contents/MacOS/OwnedGUI').write_bytes(b'different')
            if self.fault == 'hidden':
                frames.append(deepcopy(frames[-1]))
            if self.fault == 'swap_step':
                frames[-1]['message']['params'] = json_tool_params('exec', dict(app=app, source='await app.click();'))
            if self.fault in ('disconnect', 'lost_and_close_failed') and step == 'read':
                raise EOFError()
            if self.fault == 'wrong_running' and running:
                response = message('apps', app, False)
            if self.fault == 'cold_found' and not running:
                response = message('apps', app, True)
            if self.fault == 'stale_pid' and running:
                state = root / 'state.json'
                state.write_text(json.dumps(dict(json.loads(state.read_text()), pid=999)))
            reply = dict(jsonrpc='2.0', id=request, result=response)
            frames.append(dict(direction='response', message=deepcopy(reply)))
            if self.fault == 'swapped':
                frames[-1]['message']['result']['isError'] = True
            return reply

        def close():
            if running and self.fault == 'lost_and_close_failed':
                raise OSError()
            (output / 'mcp.jsonl').write_text(''.join(json.dumps(row) + '\n' for row in frames))
            return dict(returncode=0, forced=[], native_workers_reaped=self.fault != 'cleanup')

        return SimpleNamespace(output=output, transport=SimpleNamespace(begin=begin, receive=receive), close=close)

    def trial(self, fault, with_form=False):
        self.fault = fault
        trial = probe.Trial(self.root / fault, self.compiled, with_form)
        trial.run(None)
        trial.final_check()
        return trial

    def run_suite(self, with_form):
        report = dict(trials=[], with_form=with_form)
        probe.suite(None, self.root, self.compiled, report, lambda: None)
        return report

    def test_same_bundle_discovery_and_only_one_running_read(self):
        report = self.run_suite(True)
        self.assertTrue(report['passed'], report)
        self.assertEqual((self.control_count, self.form_starts), (0, 1))
        self.assertEqual(len(report['trials']), 1)
        row = report['trials'][0]
        apps = json_tool_params('apps', dict(query=row['bundle'], state='running'))
        read = json_tool_params('exec', dict(app=str(self.root / 'probe/fixture/Owned GUI.app'),
                                             source='await app.look({full:true});'))
        self.assertEqual(self.requests, [(False, apps), (True, apps), (True, read)])
        self.assertEqual(row['final'], row['after_control'])
        self.assertEqual(row['after_discovery'], [])
        self.assertEqual(row['running']['calls'][1]['execution_id'], 'exe_4')
        self.assertNotIn(str(self.root), json.dumps(report))
        self.assertNotIn(probe.PROMPT, json.dumps(report, ensure_ascii=False))

    def test_cold_only_never_executes_and_controls_the_recorder(self):
        report = self.run_suite(False)
        self.assertTrue(report['passed'], report)
        self.assertEqual((self.control_count, self.form_starts), (1, 0))
        self.assertEqual([call['name'] for _, call in self.requests], ['apps'])
        self.assertNotIn('running', report['trials'][0])
        self.assertFalse(report['trials'][0]['final'][0]['form'])

    def test_cold_anomaly_never_starts_a_form_or_replays(self):
        for fault in ('early_exit', 'modified', 'hidden', 'swap_step', 'cold_found', 'swapped', 'cleanup'):
            self.requests.clear()
            with self.subTest(fault=fault):
                trial = self.trial(fault, True)
                self.assertTrue(trial.report['errors'])
                self.assertEqual([p['name'] for _, p in self.requests], ['apps'])
                self.assertEqual((self.control_count, self.form_starts), (0, 0))

    def test_recorder_mismatch_or_late_launch(self):
        for fault in ('missing', 'bundle', 'pid', 'clock'):
            with self.subTest(fault=fault):
                self.assertTrue(self.trial(fault).report['errors'])
        trial = self.trial('late', True)
        self.assertFalse(trial.report['errors'])
        marker(trial.fixture.root, trial.bundle, 555)
        trial.final_check()
        self.assertTrue(trial.report['errors'])

    def test_running_query_must_confirm_same_form_before_exec(self):
        for fault in ('wrong_running', 'stale_pid'):
            self.requests.clear()
            with self.subTest(fault=fault):
                self.assertTrue(self.trial(fault, True).report['errors'])
                self.assertEqual([p['name'] for _, p in self.requests], ['apps', 'apps'])

    def test_unavailable_input_monitor_stops_before_opening_the_running_connection(self):
        self.assertTrue(self.trial('no_monitor', True).report['errors'])
        self.assertEqual([p['name'] for _, p in self.requests], ['apps'])

    def test_failure_or_late_input_is_retained_without_retry(self):
        for fault in ('disconnect', 'lost_and_close_failed', 'late_send', 'late_input', 'truncated'):
            self.requests.clear()
            trial = self.trial(fault, True)
            with self.subTest(fault=fault):
                self.assertTrue(trial.report['errors'])
                self.assertEqual([p['name'] for _, p in self.requests], ['apps', 'apps', 'exec'])
                if fault in ('disconnect', 'lost_and_close_failed'):
                    self.assertEqual(trial.report['errors'][0]['type'], 'EOFError')

    def test_invalid_receipts_are_never_clean_observations(self):
        fixture = SimpleNamespace(child=True, bundle='owned.app')
        for step in ('apps', 'read'):
            for field, value in [('failure', {'dispatch': 'unknown'}), ('startup', True), ('image', {}),
                                 ('image_block', None), ('shutdown_error', {'code': 'closed'}),
                                 ('error', {'code': 'unavailable'}), ('effects', {'dispatch': {'unknown': 1}}),
                                 ('summary', None), ('text_disagreement', None)]:
                reply = message(step, fixture.bundle, True)
                data = reply['structuredContent']
                if field == 'image_block':
                    reply['content'].append(dict(type='image', data='AA=='))
                elif field == 'summary':
                    reply['_meta'][SUMMARY] = dict(effects=dict(dispatch={'dispatched': 1}))
                else:
                    data[field] = value
                if field != 'text_disagreement':
                    reply['content'][0]['text'] = json.dumps(data)
                with self.subTest(step=step, field=field), self.assertRaises(AssertionError):
                    probe.check_reply(step, fixture, fixture.bundle, reply, {})

    def test_incomplete_or_unrelated_discovery_and_form_data_are_rejected(self):
        fixture = SimpleNamespace(child=True, bundle='owned.app')
        for step, changes in [
                ('apps', [lambda d: d.update(next=1), lambda d: d['apps'][0].update(app='another'),
                          lambda d: d['apps'][0].update(instances=True), lambda d: d['apps'][0].update(running=None),
                          lambda d: d['coverage'].update(scope='unavailable')]),
                ('read', [lambda d: d['view']['elements'][0].update(name='other'),
                          lambda d: d['view']['elements'][1].update(enabled=False),
                          lambda d: d['view']['elements'].append(d['view']['elements'][1]),
                          lambda d: d.update(app='another'), lambda d: d['view'].update(running=False),
                          lambda d: d['view']['semantics'].update(complete=False)])]:
            for change in changes:
                reply = message(step, fixture.bundle, True)
                data = reply['structuredContent']
                change(data)
                reply['content'][0]['text'] = json.dumps(data)
                with self.subTest(step=step, line=change.__code__.co_firstlineno), self.assertRaises(AssertionError):
                    probe.check_reply(step, fixture, fixture.bundle, reply, {})


if __name__ == '__main__':
    unittest.main()
