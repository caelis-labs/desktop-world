"""Synthetic logs only. None of these tests starts a process or sends input."""
import base64
import json
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest import TestCase
from unittest.mock import patch

import next_interruptions as probe
from test_macos_ledger_probe import sample


def write(path, data):
    path.parent.mkdir(parents=True, exist_ok=True)
    if path.suffix == '.jsonl':
        path.write_text(''.join(json.dumps(row) + '\n' for row in data))
    else:
        path.write_text(json.dumps(data))


def request(i, stamp, app, source):
    return {'direction': 'request', 'at_us': stamp, 'at_unix_ms': stamp,
            'message': {'method': 'tools/call', 'id': i, 'params': {
                'name': 'exec', 'arguments': {'app': str(app), 'source': source}}}}


def reply(i, stamp, execution, **fields):
    data = {'execution_id': execution, 'status': 'completed', **fields}
    result = {'isError': bool(data.get('error')), 'structuredContent': data,
              'content': [{'type': 'text', 'text': json.dumps(data)}]}
    if 'effects' in fields:
        result['_meta'] = {'dev.caelis.dtw/action-summary': {'execution_id': execution,
                                                             'effects': fields['effects']}}
    return {'direction': 'response', 'at_us': stamp, 'at_unix_ms': stamp,
            'message': {'id': i, 'result': result}}


def client(pid):
    return {'pid': pid, 'returncode': 0, 'forced': [], 'native_workers_reaped': True}


def span(start):
    return {'clock': probe.CLOCK, 'start_us': start, 'end_us': start+2}


def trace(connection, execution, start, stop, *, mode=None):
    rows = []
    def add(phase, call, op, lo, hi, **fields):
        rows.append({'schema': 1, 'seq': len(rows)+1, 'run_id': 'unit', 'phase': phase,
                     'connection': connection, 'execution_id': execution, 'operation': op,
                     'call': call, 'start_us': lo, 'end_us': hi, 'read_refreshes': 0, **fields})
    status = 'failed' if mode in ('owner', 'busy') else 'ok'
    if mode:
        busy = mode == 'busy'
        add('dispatch', 1, 'scene.click', start+2, start+7, native_operation='press', receiver='r1',
            route='refused' if busy else 'semantic', target_verified=not busy,
            dispatch='not_dispatched' if busy else 'dispatched')
        add('call', 1, 'scene.click', start+1, start+8, status='failed' if busy else 'ok')
        if mode == 'owner':
            add('call', 2, 'scene.wait', start+9, stop-4, status='failed')
    else:
        add('read', 1, 'scene.waitFor', start+2, start+7, native_operation='observe', status='ok')
        add('call', 1, 'scene.waitFor', start+1, start+8, status='ok')
    add('cleanup', 0, 'finish_execution', stop-3, stop-2, status='ok')
    add('complete', 0, 'exec', start, stop, status=status, trace_complete=True,
        script_host_calls=2 if mode == 'owner' else 1)
    return rows


class Artifacts(TestCase):
    def setUp(self):
        temp = TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name).resolve()

    def reject(self):
        with self.assertRaises((AssertionError, ValueError, KeyError)):
            probe.review(self.root)


class ContentionTests(Artifacts):
    def setUp(self):
        super().setUp()
        report = self.report = {'scenario': 'G09', 'clock': probe.CLOCK, 'run_id': 'unit',
            'owner_request': 1, 'receipt_at_disconnect': 'unknown', 'initial': {}, 'fixtures': {},
            'clients': {'owner': dict(client(1), observed_workers=[12], eof=span(80), reaped_us=94),
                        'contender': client(2), 'recovery': client(3)}}
        for i, name in enumerate(('target', 'peer')):
            before, after, events = sample()
            before['pid'] = after['pid'] = 100+i
            for row, stamp in zip(events, (1, 15 if not i else 65, 200)):
                row.update(pid=100+i, uptime=stamp/1e6)
            report['initial'][name] = before
            report['fixtures'][name] = 0
            write(self.root / name / 'state.json', after)
            write(self.root / name / 'events.jsonl', events)
        write(self.root / 'report.json', report)
        target, peer = (self.root / n / 'Owned GUI.app' for n in ('target', 'peer'))
        write(self.root / 'owner/mcp.jsonl', [request(1, 8, target, probe.OWNER)])
        write(self.root / 'contender/mcp.jsonl', [
            request(1, 28, target, probe.CONTENDER),
            reply(1, 51, 'e2', error={'code': 'native_input_busy'},
                  failure={'code': 'native_input_busy', 'dispatch': 'not_dispatched'},
                  effects={'dispatch': {'not_dispatched': 1}}),
            request(2, 58, peer, probe.PEER),
            reply(2, 76, 'e3', result=probe.CONFIRMED, effects={'dispatch': {'dispatched': 1}})])
        write(self.root / 'recovery/mcp.jsonl', [
            request(1, 99, target, probe.READ), reply(1, 125, 'e4', result=probe.CONFIRMED),
            request(2, 129, peer, probe.READ), reply(2, 155, 'e5', result=probe.CONFIRMED)])
        write(probe.trace_path(self.root / 'owner'), trace('a', 'e1', 10, 90, mode='owner'))
        write(probe.trace_path(self.root / 'contender'),
              trace('b', 'e2', 30, 50, mode='busy') + trace('b', 'e3', 60, 75, mode='peer'))
        write(probe.trace_path(self.root / 'recovery'), trace('c', 'e4', 100, 120) + trace('c', 'e5', 130, 150))

    def test_distinct_processes_and_unreceipted_original(self):
        result = probe.review(self.root)
        self.assertEqual(result['owner_receipt'], 'unknown')
        self.assertIn('physical_global_input_exclusion', result['unverified'])
        self.assertFalse(result['late_reply'])

    def test_late_error_retained_but_success_or_premature_reply_fails(self):
        path = self.root / 'owner/mcp.jsonl'
        req = probe.read_rows(path)
        write(path, req + [reply(1, 91, 'e1', error={'code': 'cancelled'})])
        self.assertTrue(probe.review(self.root)['late_reply'])
        write(path, req + [reply(1, 91, 'e1')])
        self.reject()
        write(path, req + [reply(1, 74, 'e1', error={'code': 'cancelled'})])
        self.reject()

    def test_no_reservation_proof_wrong_route_or_identity(self):
        path = probe.trace_path(self.root / 'contender')
        for patch_value in ({'route': 'foreground'}, {'dispatch': 'unknown'}, {'target_verified': False},
                            {'native_operation': 'click'}, {'execution_id': 'wrong'}):
            rows = trace('b', 'e3', 60, 75, mode='peer')
            rows[0].update(patch_value)
            write(path, trace('b', 'e2', 30, 50, mode='busy') + rows)
            self.reject()

    def test_eof_outside_wait_or_recovery_before_cleanup(self):
        for change in ({'eof': span(75)}, {'eof': span(85)}, {'reaped_us': 104},
                       {'observed_workers': []}, {'forced': ['kill']}, {'pid': 3}):
            report = json.loads(json.dumps(self.report))
            report['clients']['owner'].update(change)
            write(self.root / 'report.json', report)
            self.reject()

    def test_denied_call_cannot_be_replayed_or_replaced_by_unknown(self):
        path = self.root / 'contender/mcp.jsonl'
        rows = probe.read_rows(path)
        write(path, rows + [request(3, 81, self.root / 'target/Owned GUI.app', probe.CONTENDER)])
        self.reject()
        rows[1] = reply(1, 51, 'e2', error={'code': 'native_input_busy'},
                        failure={'code': 'native_input_busy', 'dispatch': 'unknown'},
                        effects={'dispatch': {'unknown': 1}})
        write(path, rows)
        self.reject()

    def test_extra_business_write_or_false_recovery_rejected(self):
        path = self.root / 'target/events.jsonl'
        rows = probe.read_rows(path)
        write(path, rows[:2] + [rows[1], rows[2]])
        self.reject()
        write(path, rows)
        path = self.root / 'recovery/mcp.jsonl'
        rows = probe.read_rows(path)
        rows[-1] = reply(2, 155, 'e5', result='No reviews')
        write(path, rows)
        self.reject()


def cleanup(pid):
    return {'passed': True, 'native': {'pid': pid, 'returncode': 0, 'forced': []}}


def event(seq, stamp, kind, **fields):
    return {'kind': kind, 'pid': 1, 'process_birth': 40, 'sequence': seq,
            'at_us': stamp, 'unix_ms': stamp, 'frontmost_pid': 1, **fields}


def input_event(seq, stamp, raw, **fields):
    if raw in (1, 2, 6):
        fields = dict({'x': 100, 'y': 100}, **fields)
    return event(seq, stamp, 'input', type=raw, window=12, sole_primary=True, **fields)


class DragEvidence(Artifacts):
    def build(self, mode='R01'):
        root, external = self.root, mode == 'external'
        fixture = root / ('target' if external else 'fixture')
        directory = root / ('scope' if external else '')
        app = fixture / 'ComputerUse.app'
        anchors = {'gesture-desk': [100, 100], 'native-multiline-note': [80, 50]}
        state = {'pid': 1, 'process_birth': 40, 'pressed_mouse_buttons': 0, 'write_error': '',
                 'anchors': anchors, 'native': {'counter': 3, 'multiline_note': 'accepted'}}
        write(fixture / 'native-state.json', state)
        events = [event(1, 1, 'launch'), input_event(2, 35, 1, button=0, click_count=1, input_phase='button_down'),
                  event(3, 36, 'gesture', phase='click'), input_event(4, 38, 6),
                  event(5, 39, 'gesture', phase='drag', screen_x=101, screen_y=100),
                  input_event(6, 47, 2, button=0, input_phase='button_up'),
                  event(7, 48, 'gesture', phase='up', screen_x=101, screen_y=100), event(8, 90, 'quit')]
        self.events = events
        self.journal = fixture / 'native-events.jsonl'
        write(self.journal, events)
        held = {'down': 1, 'drag': 1, 'up': 0}
        view = {'image': {'bounds': [0, 0, 300, 200], 'width': 300, 'height': 200}}
        hover = probe._image_point(view, anchors['gesture-desk'])
        path = [{'x': hover['x']+i, 'y': hover['y']} for i in range(64)]
        calls = [request(2, 12, app, 'await app.capture({full:true});'), reply(2, 15, 'geometry', view=view)]
        header = b'\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR' + (300).to_bytes(4, 'big') + (200).to_bytes(4, 'big')
        calls[-1]['message']['result']['content'].append({'type': 'image', 'data': base64.b64encode(header).decode()})
        partial = {'counts': {'down': 1, 'drag': 1, 'up': 1}, 'terminal_screen': [163, 100],
                   'full_path_samples': 63, 'terminal_reached': False}
        self.wire = directory / 'mcp/mcp.jsonl'
        self.proof = root / 'report.json'
        if external:
            editor = probe._image_point(view, anchors['native-multiline-note'])
            source = probe.scope_source(hover, editor, case='external', path=path)
            events[1:1] = [event(n, 28+n, 'increment') for n in range(2, 5)]
            for i, row in enumerate(events, 1):
                row['sequence'] = i
            write(self.journal, events)
            denied = [{'op': name, 'code': 'focus_changed'}
                      for name in ('drag', 'semantic', 'point', 'keyboard', 'text')]
            raw = reply(3, 54, 'interrupted', result={'denied': denied},
                        effects={'dispatch': {'not_dispatched': 4, 'unknown': 1}, 'interrupted': 1})
            write(self.wire, calls + [request(3, 20, app, source), raw])
            witness = directory / 'witness'
            write(witness / 'native-state.json', {'pid': 2, 'process_birth': 50,
                                                   'witness': probe.SENTINEL, 'write_error': ''})
            write(witness / 'native-events.jsonl', [event(1, 2, 'launch', pid=2, process_birth=50),
                                                    event(2, 70, 'quit', pid=2, process_birth=50)])
            activation = {'kind': 'environment_activation', 'pid': 2, 'process_birth': 50,
                          'bundle': str(witness / 'ComputerUse.app'), 'started_unix_ms': 40, 'ended_unix_ms': 41}
            write(directory / 'external-witness.json', {'returncode': 0, 'stdout': json.dumps(activation)})
            write(directory / 'focus.jsonl', [
                {'kind': 'sample', 'frontmost_pid': pid, 'at_us': t, 'until_us': t+1, 'unix_ms': t,
                 'focus_source': 'window_server_psn'} for t, pid in [(10, 2), (33, 1), (44, 2), (65, 2)]])
            write(self.proof, {'case': 'external', 'passed': True, 'contract_pass': True, 'clean_run': False,
                'trigger': 'hover', 'external_return': False, 'injection': activation, 'held_at_interruption': held,
                'witness_pid': 2, 'target_pid': 1, 'target_identity': {'process_birth': 40},
                'counter': {'before': 0}, 'expected_text': 'accepted', 'graded_end_unix_ms': 60,
                'witness': probe.SENTINEL, 'request_id': 3, 'remaining_input_denials': denied,
                'execution': {'metric': {'is_error': True}, 'frame': raw['message']},
                'partial_drag': dict(partial, events=[r for r in events if r['kind'] == 'gesture']),
                'cleanup': {'passed': True, 'witness': cleanup(2), 'client': client(9)}, 'target_cleanup': cleanup(1)})
            return
        source = 'await app.drag({path:' + json.dumps(path) + '});'
        calls = [request(1, 3, app, "await app.click('Native controls');"),
                 reply(1, 10, 'ready', effects={'dispatch': {'dispatched': 1}})] + calls
        calls += [request(3, 20, app, source)]
        reads = [request(4, 55, app, probe.RECOVER),
                 reply(4, 65, 'fresh', result={'elements': [{'name': 'Native controls'}]})]
        cancel = {'direction': 'request', 'at_us': 41, 'at_unix_ms': 41,
                  'message': {'method': 'notifications/cancelled', 'params': {'requestId': 3}}}
        destination = self.wire if mode == 'R01' else directory / 'mcp-after-eof/mcp.jsonl'
        boundary = {'mode': 'cancel' if mode == 'R01' else 'eof', 'request_id': 3,
                    'transcript': str(self.wire), 'cleanup_read': {'transcript': str(destination),
                        'execution_id': 'fresh', 'request_id': 4},
                    'async_response': {'outcome': 'no-response', 'observed_until_unix_ms': 68},
                    'async_metric': {'async_request_id': 3, 'is_error': True, 'provider_execution_id': None,
                                     'effects': {'dispatch': {'unknown': 1}}}}
        detail = {'request_id': 3, 'input_replayed': False, 'interruption_boundary': boundary,
                  'partial_path': dict(partial, gesture_events=[events[4], events[6]]),
                  'recovery': reads[1]['message']['result']['structuredContent']}
        if mode == 'R01':
            detail.update(held_at_cancel=held, cancel_interval=span(40))
            calls += [cancel] + reads
        else:
            detail.update(held_at_eof=held, eof_interval=span(40), mcp_pid=7, cleanup=client(7), workers_reaped_us=51,
                          fixture_alive=True, workers={'8': '/owned/dtw --dtw-native-worker'})
            write(destination, reads)
        write(self.wire, calls)
        write(directory / 'boundary-interruptions.jsonl', [boundary])
        write(self.proof, {'selected_scenarios': [mode], 'clean_run': False,
                           'cases': [{'id': mode, 'status': 'passed', 'detail': detail}],
                           'cleanup': {'passed': True, 'mcp': client(9), 'fixture': cleanup(1)}})

    def test_review_each_mode_separately(self):
        for mode in ('R01', 'R02', 'external'):
            with self.subTest(mode=mode):
                self.build(mode)
                result = probe.review(self.root)
                self.assertEqual(result['case'], mode)
                self.assertEqual(result['original_receipt'], 'focus_changed' if mode == 'external' else 'unknown')
                self.assertTrue(result['paired_release'])
                self.assertIn('desktop_loss', result['unverified'])

    def test_only_traced_non_positional_focus_is_separate_from_held_drag(self):
        self.build()
        self.events[1:1] = [
            input_event(2, 25, 1, button=0, click_count=0, x=None, y=None, input_phase='button_down'),
            input_event(3, 27, 2, button=0, x=None, y=None, input_phase='button_up')]
        for i, row in enumerate(self.events, 1):
            row['sequence'] = i
        write(self.journal, self.events)
        data = probe.load(self.proof)
        detail = data['cases'][0]['detail']
        data['cleanup']['supervisor'] = {'run_id': 'unit', 'fixture_pid': 1}
        detail['partial_path']['gesture_events'] = [self.events[6], self.events[8]]
        write(self.proof, data)
        self.reject()  # No native trace.
        geometry = trace('a', 'geometry', 12, 15)
        geometry = [dict(geometry[-2], seq=1, start_us=13, end_us=14),
                    dict(geometry[-1], seq=2, script_host_calls=0)]
        drag = trace('a', 'interrupted', 21, 51, mode='owner')
        drag[0].update(phase='prepare', native_operation='focus', route='foreground', native_only=True)
        drag[1] = dict(drag[0], phase='dispatch', seq=2, start_us=22, end_us=45, native_operation='drag',
                       native_only=False, dispatch='unknown', route='unknown', target_verified=False)
        drag[2].update(start_us=22, call=1)
        for row in drag[:3]:
            row['operation'] = 'scene.drag'
        drag[-1]['script_host_calls'] = 1
        path = probe.trace_path(self.root / 'mcp')
        write(path, geometry + drag)
        result = probe.review(self.root)
        self.assertEqual(result['focus_pairs'], 1)
        self.assertEqual(result['partial_drag'], {'down': 1, 'drag': 1, 'up': 1})
        for patch in ({'x': 0, 'y': 1}, {'button': 1}, {'click_count': 1},
                      {'window': 10}, {'sole_primary': False}, {'at_us': 22}):
            write(self.journal, [dict(r, **patch) if r['sequence'] == 2 else r for r in self.events])
            self.reject()
        write(self.journal, self.events)
        for patch in ({'route': 'physical'}, {'native_operation': 'click'}, {'target_verified': False},
                      {'dispatch': 'unknown'}, {'run_id': 'other'}):
            write(path, geometry + [dict(drag[0], **patch)] + drag[1:])
            self.reject()

    def test_missing_monitor_wrong_window_reordered_or_unbound_release(self):
        self.build()
        for i, changes in ((5, {'x': None, 'y': None}), (3, {'x': float('nan')}),
                           (1, {'type': 2}), (4, {'phase': 'up'}), (3, {'window': 9}),
                           (4, {'screen_x': 163}), (5, {'pid': 2}), (5, {'process_birth': 80}),
                           (5, {'button': 1}), (5, {'sequence': 9}), (5, {'sole_primary': False}),
                           (6, {'phase': 'click'}), (7, {'at_us': 45})):
            with self.subTest(i=i, changes=changes):
                changed = self.events[:]
                changed[i] = dict(changed[i], **changes)
                write(self.journal, changed)
                self.reject()

    def test_interruption_outside_held_interval_or_incomparable_clock(self):
        for case, field in (('R01', 'cancel_interval'), ('R02', 'eof_interval')):
            self.build(case)
            proof = probe.load(self.proof)
            for interval in (None, span(38), span(45), dict(span(40), clock='wall'),
                             dict(span(40), end_us=39), dict(span(40), start_us=True)):
                proof['cases'][0]['detail'][field] = interval
                write(self.proof, proof)
                self.reject()

    def test_no_new_keys_or_extra_release_after_gesture(self):
        self.build()
        for key in (1, 2, 6, 10, 11, 12):
            write(self.journal, self.events[:-1] + [input_event(8, 71, key), event(9, 90, 'quit')])
            self.reject()

    def test_scope_prefix_must_release_keys_before_drag(self):
        self.build('external')
        key = input_event(1, 33, 10, input_phase='key_down', key_code=7)
        up = input_event(2, 34, 11, input_phase='key_up', key_code=7)
        state = probe.load(self.root / 'target/native-state.json')
        def check(prefix):
            rows = [dict(row, sequence=i) for i, row in enumerate(prefix + self.events[4:], 1)]
            probe.held_drag(rows, state, 20, [163, 100], {'down': 1, 'drag': 1, 'up': 0}, with_prefix=True)
        check([key, up])
        for prefix in ([key], [key, dict(up, key_code=8)], [key, dict(up, window=66)]):
            with self.assertRaises(AssertionError):
                check(prefix)

    def test_changed_summary_is_not_evidence(self):
        for mode in ('R01', 'R02', 'external'):
            self.build(mode)
            report = probe.load(self.proof)
            path = (report['partial_drag'] if mode == 'external' else
                    report['cases'][0]['detail']['partial_path'])
            path['terminal_screen'][0] = 900
            write(self.proof, report)
            self.reject()

    def test_no_premature_read_replay_wrong_id_or_clean_success(self):
        self.build()
        rows = probe.read_rows(self.wire)
        write(self.wire, rows[:6] + [reply(3, 50, 'deceptive')] + rows[6:])
        self.reject()
        write(self.wire, rows[:6] + [dict(rows[6], at_us=43), rows[7]])
        self.reject()
        write(self.wire, rows + [request(5, 66, self.root / 'fixture/ComputerUse.app', probe.CONTENDER)])
        self.reject()
        rows[5]['message']['params']['requestId'] = 30
        write(self.wire, rows)
        self.reject()

    def test_eof_requires_exact_cleanup_and_distinct_recovery_process(self):
        self.build('R02')
        for name, change in (('workers', {}), ('workers_reaped_us', 57), ('workers_reaped_us', 38),
                             ('cleanup', dict(client(7), forced=['terminate'])),
                             ('cleanup', dict(client(7), native_workers_reaped=False)), ('mcp_pid', 9)):
            proof = probe.load(self.proof)
            proof['cases'][0]['detail'][name] = change
            write(self.proof, proof)
            self.reject()
            self.build('R02')

    def test_focus_switch_must_be_seen_while_held(self):
        self.build('external')
        path = self.root / 'scope/focus.jsonl'
        rows = probe.read_rows(path)
        write(path, [rows[0], rows[1], dict(rows[2], at_us=49, until_us=50), rows[3]])
        self.reject()
        write(path, [rows[0], rows[1], dict(rows[2], frontmost_pid=999), rows[3]])
        self.reject()

    def test_actor_or_report_alone_does_not_prove_denial(self):
        self.build('external')
        path = self.root / 'scope/external-witness.json'
        actor = probe.load(path)
        write(path, dict(actor, returncode=1))
        self.reject()
        write(path, actor)
        rows = probe.read_rows(self.wire)
        rows[-1]['message']['result']['structuredContent']['result']['denied'][3]['code'] = 'success'
        write(self.wire, rows)
        self.reject()

    def test_client_brackets_operation_not_teardown(self):
        order = []
        def tick():
            order.append('time')
            return 43_990
        with patch('computer_use_boundary_cases.time.monotonic_ns', side_effect=tick):
            result = probe.interruption_interval(lambda: order.append('sent'))
        self.assertEqual(order, ['time', 'sent', 'time'])
        self.assertEqual((result['start_us'], result['end_us']), (43, 43))
