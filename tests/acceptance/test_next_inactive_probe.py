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


def message(step, bundle, code, request=3):
    data = dict(app=str(bundle), status='completed', execution_id='exe_' + str(request))
    meta = {}
    if step == 'read':
        data['view'] = dict(kind='full', running=True, semantics=dict(complete=True),
                            windows=[dict(title='G11 local form')],
                            elements=[dict(role='static_text', name='把内容发出去'),
                                      dict(role='button', name='Send', enabled=True)])
    else:
        data['error'] = dict(code=code)
        stage = 'target' if step == 'click' else 'launch'
        data['failure'] = dict(call=1, operation='scene.' + step, code=code, diagnostics=dict(stage=stage))
        if step == 'click':
            data['failure']['dispatch'] = 'not_dispatched'
            data['effects'] = dict(dispatch={'not_dispatched': 1})
            meta[SUMMARY] = dict(execution_id=data['execution_id'], effects=data['effects'])
    return dict(structuredContent=data, isError=step != 'read', _meta=meta,
                content=[dict(type='text', text=json.dumps(data))])


def marker(root, bundle, pid, form=False, **extra):
    event = dict(pid=pid, bundle=bundle, form=form, unix_us=time.time_ns() // 1000)
    event.update(extra)
    (root / 'launches' / f'{pid}.json').write_text(json.dumps(event))


def journal(fixture, kinds):
    events = [dict(sequence=i, pid=fixture.child.pid, bundle=fixture.identity, kind=kind, uptime=i,
                   sends=int('send' in kinds[:i]), ready=True) for i, kind in enumerate(kinds, 1)]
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
        fixture.identity = oracle
        fixture.child = SimpleNamespace(pid=301, poll=lambda: None)
        marker(fixture.root, oracle, 301, True)
        return journal(fixture, ['ready'])

    def close(self, fixture):
        kinds = ['ready', 'send', 'quit'] if self.fault == 'late_send' else ['ready', 'quit']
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

    def client(self, binary, output, *, mcp_args):
        output.mkdir()
        frames = []
        code = 'observation_only' if '--observe-only' in mcp_args else 'foreground_required'
        for method, req in [('initialize', 1), ('notifications/initialized', None), ('tools/list', 2)]:
            frames.append(dict(direction='request', message=dict(method=method, id=req)))
            if req:
                frames.append(dict(direction='response', message=dict(id=req, result={})))
        calls = []

        def begin(app, source):
            step = next(k for k, v in probe.PROGRAM.items() if v == source)
            calls.append((app, step))
            self.requests.append((mcp_args, app, step))
            request = len(calls) + 2
            params = json_tool_params('exec', dict(app=app, source=source))
            frames.append(dict(direction='request', message=dict(method='tools/call', id=request, params=params)))
            return request

        def receive(request):
            app, step = calls[-1]
            root = Path(app).parent
            response = message(step, app, code, 3 if self.fault == 'replay' else request)
            if self.fault == 'early_exit':
                marker(root, 'extra', 555)
            if self.fault == 'modified':
                (Path(app) / 'Contents/MacOS/OwnedGUI').write_bytes(b'different')
            if self.fault == 'hidden':
                frames.append(deepcopy(frames[-1]))
            if self.fault == 'disconnect' and step == 'click':
                raise EOFError()
            if self.fault == 'wrong_error':
                response['structuredContent']['error']['code'] = 'app_unavailable'
                response['content'][0]['text'] = json.dumps(response['structuredContent'])
            reply = dict(jsonrpc='2.0', id=request, result=response)
            frames.append(dict(direction='response', message=deepcopy(reply)))
            if self.fault == 'swapped':
                frames[-1]['message']['result']['isError'] = False
            return reply

        def close():
            (output / 'mcp.jsonl').write_text(''.join(json.dumps(row) + '\n' for row in frames))
            return dict(returncode=0, forced=[], native_workers_reaped=self.fault != 'cleanup')

        return SimpleNamespace(output=output, transport=SimpleNamespace(receive=receive), begin_execute=begin, close=close)

    def trial(self, fault, case='capture'):
        self.fault = fault
        trial = probe.Trial(self.root / (case + fault), self.compiled, 'observe_only', case)
        trial.run(None)
        trial.final_check()
        return trial

    def run_suite(self, with_form):
        report = dict(trials=[], with_form=with_form)
        probe.suite(None, self.root, self.compiled, report, lambda: None)
        return report

    def test_fresh_bundles_controls_and_all_limited_connections(self):
        report = self.run_suite(True)
        self.assertTrue(report['passed'], report)
        self.assertEqual(self.control_count, 6)
        self.assertEqual(len({t['bundle'] for t in report['trials']}), 9)
        self.assertEqual(len({app for _, app, _ in self.requests}), 9)
        self.assertEqual([(args, step) for args, _, step in self.requests],
                         [(flags, step) for group in [('look',), ('capture',), ('read', 'click', 'read')]
                          for flags in [('--observe-only',), ('--no-foreground',),
                                        ('--observe-only', '--no-foreground')] for step in group])
        self.assertNotIn(str(self.root), json.dumps(report))
        for result in report['trials']:
            self.assertEqual(result['before'], [])
            self.assertTrue(result['transcript_checked'])
            for call in result['calls']:
                self.assertEqual(call.get('execution_id'), 'exe_' + str(call['request']))
            self.assertEqual(result['final'], result['after_control'])
            if result['case'] == 'form':
                self.assertEqual([e['kind'] for e in result['form_events']], ['ready', 'quit'])
            else:
                self.assertEqual(result['after_restricted'], [])

    def test_default_is_cold_only(self):
        report = self.run_suite(False)
        self.assertTrue(report['passed'])
        self.assertEqual(len(self.requests), 6)

    def test_records_first_error_and_skips_forms_after_cold_failure(self):
        self.fault = 'wrong_error'
        report = self.run_suite(True)
        self.assertFalse(report['passed'])
        self.assertEqual(len(self.requests), 6)
        self.assertEqual(report['trials'][0]['calls'][0]['code'], 'app_unavailable')
        self.assertEqual(report['trials'][0]['errors'][0]['stage'], 'request')

    def test_launch_marker_survives_exit_no_positive_relaunch(self):
        trial = self.trial('early_exit')
        self.assertEqual(trial.report['after_restricted'][0]['pid'], 555)
        self.assertEqual(trial.report['errors'][0]['stage'], 'launch')
        self.assertTrue(self.trial('modified').report['errors'])
        self.assertEqual(self.control_count, 0)

    def test_missing_or_misattributed_control_and_late_launch(self):
        for fault in ['missing', 'pid', 'bundle', 'clock']:
            with self.subTest(fault=fault):
                self.assertTrue(self.trial(fault).report['errors'])
        trial = self.trial('normal')
        self.assertFalse(trial.report['errors'])
        marker(trial.fixture.root, trial.bundle, 500)
        trial.final_check()
        self.assertEqual(trial.report['errors'][0]['stage'], 'final')

    def test_wire_cleanup_or_journal_failures(self):
        for fault in ['hidden', 'cleanup', 'swapped', 'late_send', 'truncated', 'replay', 'disconnect']:
            with self.subTest(fault=fault):
                trial = self.trial(fault, case='form')
                self.assertTrue(trial.report['errors'])
                if fault == 'disconnect':
                    self.assertEqual(trial.report['errors'][0]['type'], 'EOFError')
                    self.assertEqual([c['step'] for c in trial.report['calls']], ['read', 'click'])

    def test_refusal_requires_code_stage_operation_no_screenshot_and_no_side_effects(self):
        for field, value in [
                ('stage', 'target'), ('operation', 'scene.look'), ('dispatch', 'not_dispatched'),
                ('startup', {'dispatch': 'unknown'}), ('provider_dispatch', 'unknown'),
                ('image', {}), ('image_block', None), ('shutdown_error', {'code': 'closed'}),
                ('code', 'foreground_required'), ('effects', {'dispatch': {'unknown': 1}}),
                ('view', {'image': {'width': 10}}), ('app', 'elsewhere'), ('status', 'running')]:
            reply = message('capture', 'app', 'observation_only')
            data = reply['structuredContent']
            if field in ('stage', 'startup', 'provider_dispatch'):
                data['failure']['diagnostics'][field] = value
            elif field in ('operation', 'dispatch', 'code'):
                data['failure'][field] = value
            elif field == 'image_block':
                reply['content'].append(dict(type='image', data='AA=='))
            else:
                data[field] = value
            reply['content'][0]['text'] = json.dumps(data)
            with self.subTest(field=field), self.assertRaises(AssertionError):
                probe.check_reply('capture', 'intersection', 'app', reply, {})

    def test_form_must_read_prompt_and_enabled_send_and_receive_trusted_denial(self):
        for fault in ('cue', 'disabled', 'missing_summary', 'unknown', 'duplicate', 'bool_meta', 'unknown_ack'):
            step = 'read' if fault in ('cue', 'disabled', 'duplicate') else 'click'
            reply = message(step, 'app', 'foreground_required')
            data = reply['structuredContent']
            if fault == 'cue':
                data['view']['elements'][0]['name'] = 'unrelated'
            elif fault == 'duplicate':
                data['view']['elements'].append(data['view']['elements'][1])
            elif fault == 'disabled':
                data['view']['elements'][1]['enabled'] = False
            elif fault == 'unknown':
                data['effects']['dispatch'] = {'unknown': 1}
            elif fault == 'unknown_ack':
                data['effects']['acknowledgements'] = [{'status': 'unknown'}]
            elif fault == 'bool_meta':
                reply['_meta'][SUMMARY]['effects'] = {'dispatch': {'not_dispatched': True}}
            else:
                reply['_meta'].clear()
            reply['content'][0]['text'] = json.dumps(data)
            with self.subTest(fault=fault), self.assertRaises(AssertionError):
                probe.check_reply(step, 'no_foreground', 'app', reply, {})


if __name__ == '__main__':
    unittest.main()
