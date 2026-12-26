"""Deterministic P02 counterexamples, independent of a running GUI."""
import copy
import json
import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import Mock, patch

from computer_use_acceptance import merge_evidence
from computer_use_benchmark import BenchmarkReport, load_targets, settle_and_close, summarize
from input_impact import CLOCK, POLICY_VERSION, Samples, assess
from input_impact_audit import calibrate, capture_requests, run_audit, split_teardown, target_evidence, witness_proof


def sensor_rows(*, move=False, restore=False, focus=False):
    rows = {'focus': [], 'cursor': []}
    for tick in range(26):
        us = tick * 1000
        common = {'at_us': us, 'until_us': us + 10}
        x = 0 if tick < 5 else 20
        if move and tick >= 14 and not (restore and tick >= 16):
            x = 60
        pid = 10 if tick < 3 else 20
        if focus and tick >= 14:
            pid = 30
        rows['cursor'].append(dict(common, x=x, y=10))
        rows['focus'].append(dict(common, kind='sample', frontmost_pid=pid))
    return rows


def witness():
    events = [
        {'at_us': 2000, 'kind': 'launch'}, {'at_us': 4500, 'kind': 'calibration',
                                           'origin': [0, 10], 'destination': [20, 10]},
        {'at_us': 5500, 'kind': 'keyDown', 'test_key': True},
        {'at_us': 5600, 'kind': 'keyUp', 'test_key': True},
        {'at_us': 22000, 'kind': 'quit'}]
    return [dict(row, sequence=index, pid=20, process_birth=999) for index, row in enumerate(events, 1)]


def evidence(**changes):
    sensors = {name: Samples(rows, name) for name, rows in sensor_rows(**changes).items()}
    check, inputs = witness_proof(witness(), 20, 1000, 8000, sensors)
    trace = [
        {'phase': 'dispatch', 'operation': 'scene.click', 'native_operation': 'click',
         'call': 1, 'start_us': 12000, 'end_us': 17000, 'route': 'addressed', 'target_verified': True,
         'dispatch': 'dispatched', 'release': 'released', 'keyboard_destination': 'none', 'receiver': 'r1'},
        {'phase': 'call', 'operation': 'scene.click', 'call': 1, 'start_us': 11500, 'end_us': 17500, 'status': 'ok'},
        {'phase': 'cleanup', 'operation': 'finish_execution', 'call': 0, 'status': 'ok',
         'start_us': 18000, 'end_us': 18500},
        {'phase': 'complete', 'operation': 'exec', 'call': 0, 'script_host_calls': 1, 'trace_complete': True, 'status': 'ok',
         'start_us': 11000, 'end_us': 19000}]
    return {
        'policy_version': POLICY_VERSION, 'clock': CLOCK, 'run_id': 'trial', 'foreground_allowed': True,
        'self_check': check, 'witness_events': inputs, 'witness_end_us': 22000, 'evidence_gaps': [],
        'probe_returncode': 0, 'measurement_end_us': 21800,
        'owned_inputs': [dict(pid=30, birth=111, launch_us=8100, quit_us=21600, input_count=0, events=[])],
        'continuous': {name: sensor.window(8000, 21800) for name, sensor in sensors.items()},
        'trace': [dict(row, schema=1, run_id='trial', connection='c1', execution_id='e1', seq=i,
                       read_refreshes=0) for i, row in enumerate(trace, 1)],
        'calls': [{'request_id': 2, 'execution_id': 'e1', 'connection': 'c1', 'transcript': 'mcp/mcp.jsonl',
                   'request_sha256': 'digest', 'start_us': 10000, 'end_us': 20000, 'target_pid': 30,
                   'dispatch': {'dispatched': 1}, 'preparation': {}, 'target_birth': 111, 'target_events': [],
                   **{name: sensor.window(10000, 20000) for name, sensor in sensors.items()}}]}


def store(path, rows):
    path.parent.mkdir(exist_ok=True, parents=True)
    path.write_text(''.join(json.dumps(row) + '\n' for row in rows))


def record_inputs(trial, *events):
    rows = [dict(event, sequence=i, sole_primary=True, window=2) for i, event in enumerate(events, 2)]
    trial['owned_inputs'][0].update(events=rows, input_count=len(rows))
    for call in trial['calls']:
        call['target_events'] = [r for r in rows if call['start_us'] <= r['at_us'] <= call['end_us']]


class PolicyTests(unittest.TestCase):
    def test_directed_input_with_coverage_has_no_observed_interference(self):
        result = assess(evidence())
        self.assertEqual(result['status'], 'passed', result)
        self.assertTrue(result['no_observed_interference'])
        self.assertEqual(result['calls'][0]['release_results'], ['released'])
        self.assertEqual(result['max_sample_gap_ms'], 1.01)
        self.assertEqual(result['metrics']['script_host_calls'], 1)
        self.assertEqual(result['focus_changes'], 0)

    def test_incomplete_sampling_still_reports_worst_gap_and_observed_change(self):
        trial = evidence(focus=True)
        trial['calls'][0]['cursor']['max_gap_us'] = 78579
        trial['continuous']['cursor']['max_gap_us'] = 237796
        result = assess(trial)
        self.assertEqual(result['status'], 'unknown', result)
        self.assertEqual(result['max_sample_gap_ms'], 237.796)
        self.assertFalse(result['no_observed_interference'])
        self.assertIsNone(result.get('foreground_ms'))
        self.assertEqual(result['metrics']['script_host_calls'], 1)
        self.assertEqual(len(result['calls']), 1)
        self.assertIsNone(result['calls'][0]['cursor_intervals'])
        self.assertEqual(result['calls'][0]['release_results'], ['released'])
        self.assertIsNone(result['moved_intervals'])

    def test_gap_cannot_hide_independent_violation_on_same_call(self):
        for violation in ('release', 'recipient', 'foreground', 'cleanup'):
            with self.subTest(violation=violation):
                trial = evidence()
                trial['calls'][0]['focus']['max_gap_us'] = 50000
                action = trial['trace'][0]
                if violation == 'release':
                    action['release'] = 'failed'
                elif violation == 'recipient':
                    action.update(native_operation='keypress', keyboard_destination='other')
                elif violation == 'foreground':
                    trial['foreground_allowed'] = False
                    action['route'] = 'physical'
                else:
                    trial['trace'][2]['status'] = 'failed'
                result = assess(trial)
                self.assertEqual(result['status'], 'failed', result)
                self.assertTrue(result['violations'])
                self.assertIn('incomplete focus coverage', result['evidence_gaps'])
                self.assertIsNone(result['calls'][0]['focus_changes'])

    def test_client_settles_before_teardown_and_unconfirmed_cleanup_has_no_marker(self):
        for complete in (False, True):
            order = []
            client, fixture = Mock(), Mock()
            fixture.child.pid = 30
            fixture.child.poll.return_value = None
            client.close.side_effect = lambda: order.append('mcp') or dict(
                returncode=0, native_workers_reaped=complete, forced=[])
            fixture.close.side_effect = lambda: order.append('fixture') or dict(passed=True)
            with patch.dict('os.environ', DTW_ACCEPTANCE_RUN_ID='trial'), \
                    patch('computer_use_benchmark.time.sleep', side_effect=lambda _: order.append('settled')):
                result = settle_and_close(client, fixture)
            self.assertEqual(result['passed'], complete)
            self.assertEqual(bool(result['supervisor']), complete)
            self.assertEqual(order, ['mcp', 'settled', 'fixture'] if complete else ['mcp', 'fixture'])

    def test_only_confirmed_post_exit_fixture_teardown_has_a_separate_window(self):
        for problem in ('none', 'early', 'gap', 'cursor', 'timing', 'unreaped', 'unrelated', 'other', 'switch_back', 'cursor_only'):
            with self.subTest(problem=problem), tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                active = problem != 'cursor_only'
                rows = sensor_rows(focus=active)
                for tick in range(26, 161):
                    sample = dict(at_us=tick*1000, until_us=tick*1000 + 10)
                    rows['cursor'].append(dict(sample, x=40 if problem in ('cursor', 'cursor_only') and tick==140 else 20, y=10))
                    departure = {'early': 40, 'gap': 100}.get(problem, 140)
                    pid = 30 if active and tick<departure else 20
                    if (problem=='other' and tick>=140) or (problem=='switch_back' and 143<=tick<145):
                        pid = 99
                    rows['focus'].append(dict(sample, kind='sample', frontmost_pid=pid))
                sensors = {key: Samples(data, key) for key, data in rows.items()}
                timing = dict(run_id='trial', fixture_pid=30, reaped_us=25000, teardown_us=130000)
                if problem == 'timing':
                    timing['teardown_us'] = 120000
                cleanup = dict(passed=True, supervisor=timing, fixture=dict(passed=True, native=dict(pid=30)),
                               mcp=dict(returncode=0, forced=[], native_workers_reaped=problem!='unreaped'))
                (root/'report.json').write_text(json.dumps(dict(cleanup=cleanup)))
                store(root/'fixture/native-events.jsonl', [dict(kind='quit', at_us=135000, pid=30)])
                trial = evidence(focus=active)
                trial['trace'][0]['route'] = 'foreground'
                trial.update(measurement_end_us=155000, witness_end_us=158000)
                if problem in ('unreaped', 'timing'):
                    with self.assertRaises(ValueError):
                        split_teardown(root, sensors, trial)
                    self.assertEqual(trial['measurement_end_us'],155000)
                    continue
                split_teardown(root, sensors, trial)
                self.assertEqual(trial['measurement_end_us'],75000)
                trial['continuous'] = {k: s.window(8000, 75000) for k,s in sensors.items()}
                if problem=='unrelated':
                    trial['supervisor_teardown']['fixture_pid'] = 66
                result = assess(trial)
                self.assertEqual(result['status'], 'passed' if problem=='none' else 'unknown', result)
                self.assertIs(result['no_observed_interference'], False)
                if problem=='none':
                    self.assertEqual(result['teardown_focus_changes'],1)

    def test_legal_foreground_can_stop_at_endpoint_but_never_claims_independence(self):
        trial = evidence(move=True, focus=True)
        trial['trace'][0]['route'] = 'foreground'
        result = assess(trial)
        self.assertEqual(result['status'], 'passed', result)
        self.assertFalse(result['no_observed_interference'])
        self.assertEqual((result['foreground_ms'], result['focus_changes'], result['moved_intervals']), (5, 1, 1))
        self.assertEqual(result['calls'][0]['cursor_intervals'][0]['after'], [60, 10])
        trial['foreground_allowed'] = False
        self.assertEqual(assess(trial)['status'], 'failed')

    def test_transient_departure_and_return_is_still_interference(self):
        trial = evidence(move=True, restore=True)
        result = assess(trial)
        self.assertEqual(result['status'], 'unknown')
        self.assertFalse(result['no_observed_interference'])
        self.assertEqual(len(result['calls'][0]['cursor_intervals']), 2)
        trial['trace'][0]['route'] = 'foreground'
        result = assess(trial)
        self.assertTrue(result['passed'])
        self.assertFalse(result['no_observed_interference'])
        trial['trace'][0]['start_us'] = 13500
        self.assertEqual(assess(trial)['status'], 'unknown')

    def test_missing_or_invalid_self_check_fails_closed_but_retains_actual_counts(self):
        for field in ('cursor', 'focus', 'keys', 'reset_us', 'calibration_us'):
            with self.subTest(field=field):
                trial = evidence()
                trial['self_check'].pop(field)
                result = assess(trial)
                self.assertEqual(result['status'], 'unknown', result)
                self.assertIsNone(result['no_observed_interference'])
                self.assertEqual(result['metrics']['script_host_calls'], 1)
        trial = evidence()
        trial['self_check']['keys'][1]['test_key'] = False
        self.assertFalse(assess(trial)['passed'])
        trial['self_check'] = None
        self.assertFalse(assess(trial)['passed'])

    def test_no_unobserved_interval_or_empty_script_can_certify_a_quiet_run(self):
        for field in ('continuous', 'measurement_end_us'):
            trial = evidence()
            trial.pop(field)
            result = assess(trial)
            self.assertEqual(result['status'], 'unknown')
            self.assertIsNone(result['no_observed_interference'])
        trial = evidence()
        trial['trace'] = trial['trace'][-2:]
        trial['trace'][0]['seq'] = 1
        trial['trace'][1].update(seq=2, script_host_calls=0)
        trial['calls'][0]['dispatch'] = {}
        self.assertIn('empty workload', assess(trial)['evidence_gaps'])

    def test_bad_observer_stream_never_acquires_valid_bounds(self):
        rows = sensor_rows()
        with self.assertRaises(ValueError):
            Samples(rows['cursor'][::-1], 'cursor')
        with self.assertRaises(ValueError):
            Samples(rows['focus'], 'focus').window(0, 8000)
        for change in ({'frontmost_pid': None}, {'error': 'interrupted'},
                       {'kind': 'activation', 'observed_frontmost_pid': 20, 'activation_pid': 30}):
            bad = copy.deepcopy(rows['focus'])
            bad[11].update(change)
            with self.assertRaises(ValueError):
                Samples(bad, 'focus').window(10000, 20000)

    def test_trace_clock_bounds_receipt_and_missing_release_are_independent_gaps(self):
        cases = [
            lambda trial: trial.update(clock='wall'),
            lambda trial: trial.update(witness_end_us=15000),
            lambda trial: trial['calls'][0].update(dispatch={}),
            lambda trial: trial['calls'][0]['cursor'].update(samples=1),
            lambda trial: trial['calls'][0]['focus'].update(max_gap_us=None),
            lambda trial: trial['trace'].pop(),
            lambda trial: trial['trace'].pop(2),
            lambda trial: trial['trace'][0].update(release='unknown'),
            lambda trial: trial['trace'][0].update(dispatch='unknown'),
            lambda trial: trial['trace'][0].update(target_verified=False),
            lambda trial: trial['trace'][0].update(start_us=1)]
        for index, damage in enumerate(cases):
            with self.subTest(index=index):
                trial = evidence()
                damage(trial)
                result = assess(trial)
                self.assertEqual(result['status'], 'unknown', result)
                self.assertTrue(result['evidence_gaps'])

    def test_takeover_then_key_wrong_recipient_release_failure_or_witness_leak_blocks(self):
        for change in ('takeover', 'destination', 'release', 'witness', 'cleanup'):
            with self.subTest(change=change):
                trial = evidence()
                action = trial['trace'][0]
                action.update(native_operation='keypress', keyboard_destination='target')
                if change == 'takeover':
                    trial['calls'][0].update(takeover_us=11500)
                elif change == 'destination':
                    action['keyboard_destination'] = 'other'
                elif change == 'release':
                    action['release'] = 'failed'
                elif change == 'witness':
                    trial['witness_events'] = [{'kind': 'keyDown', 'at_us': 15000}]
                elif change == 'cleanup':
                    trial['trace'][2]['status'] = 'failed'
                result = assess(trial)
                self.assertEqual(result['status'], 'failed', result)
                self.assertTrue(result['violations'])

    def test_observed_application_activation_needs_stop_and_attribution(self):
        trial = evidence(focus=True)
        call = trial['calls'][0]
        call.update(takeover_us=13500, focus_source='application', stopped=True)
        result = assess(trial)
        self.assertTrue(result['passed'])
        self.assertFalse(result['no_observed_interference'])
        call.pop('focus_source')
        self.assertEqual(assess(trial)['status'], 'unknown')

    def test_user_takeover_fences_the_next_request_even_on_another_connection(self):
        trial = evidence()
        prior = dict(trial['calls'][0], request_id=1, execution_id='e0', connection='c0',
                     start_us=8300, end_us=9400, takeover_us=9000, dispatch={})
        prior.update({name: Samples(rows, name).window(8300, 9400) for name, rows in sensor_rows().items()})
        trial['calls'].append(prior)
        for seq, r in enumerate(trial['trace'][1:], 1):
            trial['trace'].append(dict(r, execution_id='e0', connection='c0', seq=seq,
                                       operation='scene.look' if seq == 1 else r['operation'],
                                       start_us=8400 + (r['start_us'] - 11000) // 10,
                                       end_us=8400 + (r['end_us'] - 11000) // 10))
        result = assess(trial)
        self.assertEqual(result['status'], 'failed', result)
        self.assertIn('new input after takeover', result['violations'])
        del prior['takeover_us']
        self.assertTrue(assess(trial)['passed'])

    def test_per_call_endpoint_mismatch_or_missing_trace_retains_independent_impact(self):
        for name, value in (('cursor', [50, 10]), ('focus', 99)):
            trial = evidence()
            trial['calls'][0][name].update(before=value, after=value)
            result = assess(trial)
            self.assertEqual(result['status'], 'unknown', result)
        trial = evidence(move=True, restore=True)
        trial.update(calls=[], trace=[])
        result = assess(trial)
        self.assertEqual(result['status'], 'unknown')
        self.assertFalse(result['no_observed_interference'])
        self.assertEqual(result['cursor_changes'], 2)
        self.assertEqual(len(result['unattributed_changes']['cursor']), 2)

    def test_refused_before_preparation_does_not_authorize_displacement(self):
        trial = evidence()
        trial['foreground_allowed'] = False
        trial['trace'][0].update(dispatch='not_dispatched', route='refused', target_verified=False)
        trial['calls'][0]['dispatch'] = {'not_dispatched': 1}
        self.assertTrue(assess(trial)['passed'])
        trial['calls'][0]['cursor'] = evidence(move=True)['calls'][0]['cursor']
        self.assertFalse(assess(trial)['passed'])

    def test_native_focus_preparation_is_checked_even_without_a_separate_wire_count(self):
        trial = evidence(focus=True)
        prep = dict(trial['trace'][0], phase='prepare', native_only=True,
                    native_operation='focus', route='foreground', release='not_needed')
        trial['trace'].insert(0, prep)
        for i, row in enumerate(trial['trace'], 1):
            row['seq'] = i
        self.assertTrue(assess(trial)['passed'])
        trial['foreground_allowed'] = False
        self.assertEqual(assess(trial)['status'], 'failed')
        trial['foreground_allowed'] = True
        prep['native_only'] = False
        self.assertEqual(assess(trial)['status'], 'unknown')
        prep.update(native_only=True, native_operation='keypress')
        self.assertFalse(assess(trial)['passed'])

    def test_repeated_wire_receipt_uses_original_trace_exactly_once(self):
        trial = evidence()
        replay = copy.deepcopy(trial['calls'][0])
        sensors = {name: Samples(rows, name) for name, rows in sensor_rows().items()}
        replay.update(start_us=20500, end_us=21500,
                      **{name: sensor.window(20500, 21500) for name, sensor in sensors.items()})
        trial['calls'].append(replay)
        result = assess(trial)
        self.assertTrue(result['passed'], result)
        self.assertTrue(result['calls'][1]['replay'])
        self.assertEqual(result['metrics']['script_host_calls'], 1)
        record_inputs(trial, dict(at_us=20900, input_phase='button_down', button=3, window_record=False),
                      dict(at_us=21000, input_phase='button_up', button=3, window_record=False))
        self.assertEqual(assess(trial)['native_input_counts']['attributed'], 0)
        self.assertFalse(assess(trial)['passed'])
        record_inputs(trial)
        replay['request_id'] = 42
        self.assertFalse(assess(trial)['passed'])

    def test_same_window_outcomes_can_resolve_release_and_recipient(self):
        trial = evidence()
        trial['trace'][0].update(native_operation='keypress', release='unknown', keyboard_destination='unknown')
        record_inputs(trial, dict(at_us=12500, key_code=3, input_phase='key_down'),
                      dict(at_us=13500, key_code=3, input_phase='key_up'))
        result = assess(trial)
        self.assertTrue(result['passed'])
        self.assertEqual(result['calls'][0]['keyboard_destinations'], ['target'])
        trial['calls'][0]['target_events'][1]['window'] = 3
        self.assertFalse(assess(trial)['passed'])
        trial['calls'][0]['target_events'][1].update(window=2, sole_primary=False)
        self.assertFalse(assess(trial)['passed'])

    def test_input_outside_delivery_intervals_survives_a_successful_trace(self):
        for at_us in (8200, 11500, 14000, 18560, 20100, 21599):
            with self.subTest(at_us=at_us):
                trial = evidence()
                record_inputs(trial, dict(at_us=at_us, key_code=3, input_phase='key_down'))
                result = assess(trial)
                self.assertEqual(result['status'], 'unknown')
                self.assertIsNot(result['no_observed_interference'], True)
                self.assertEqual(result['native_input_counts']['observed'], 1)
                self.assertEqual(result['native_input_counts']['attributed'], 0)
        trial = evidence()
        trial['calls'][0]['target_events'].append(dict(at_us=18560, key_code=3, input_phase='key_down'))
        self.assertFalse(assess(trial)['passed'])

    def test_native_delivery_audit_does_not_trust_release_or_allow_a_duplicate_receiver(self):
        down = dict(at_us=12500, input_phase='button_down', button=3, window_record=False)
        up = dict(at_us=16500, input_phase='button_up', button=3, window_record=False)
        trial = evidence()
        record_inputs(trial, down, up)
        self.assertTrue(assess(trial)['passed'])
        for events in [(up,), (down,), (down, dict(up, button=4)), (down, down, up),
                       (down, dict(at_us=13500, input_phase='scroll'), up)]:
            record_inputs(trial, *events)
            self.assertFalse(assess(trial)['passed'])
        record_inputs(trial, down, up)
        for damage in (lambda r: r.pop('owned_inputs'), lambda r: r['owned_inputs'][0].update(input_count=1),
                       lambda r: r['owned_inputs'].append(r['owned_inputs'][0]),
                       lambda r: r['calls'][0].update(target_birth=112),
                       lambda r: r['calls'][0].update(target_events=[]),
                       lambda r: r['owned_inputs'][0]['events'][1].update(sequence=2)):
            bad = copy.deepcopy(trial)
            damage(bad)
            self.assertFalse(assess(bad)['passed'])
        trial['calls'][0]['takeover_us'] = 12300
        self.assertIn('new native input after takeover', assess(trial)['violations'])

    def test_focus_window_records_do_not_authorize_a_click_or_an_unrelated_button(self):
        trial = evidence(focus=True)
        action = trial['trace'][0]
        action.update(native_operation='press', route='semantic', release='not_needed')
        prepare = dict(action, phase='prepare', native_only=True, native_operation='focus', route='foreground')
        trial['trace'].insert(0, prepare)
        for seq, row in enumerate(trial['trace'], 1):
            row['seq'] = seq
        down = dict(at_us=12500, input_phase='button_down', button=3, window_record=True)
        up = dict(at_us=13500, input_phase='button_up', button=3, window_record=True)
        record_inputs(trial, down, up)
        result = assess(trial)
        self.assertTrue(result['passed'], result)
        self.assertEqual(result['native_input_counts']['focus_records'], 2)
        prepare['receiver'] = 'r2'
        self.assertFalse(assess(trial)['passed'])
        prepare['receiver'] = 'r1'
        record_inputs(trial, down, up, dict(down, at_us=14500), dict(up, at_us=15500))
        self.assertFalse(assess(trial)['passed'])
        record_inputs(trial, dict(down, window_record=False), dict(up, window_record=False))
        self.assertFalse(assess(trial)['passed'])
        record_inputs(trial, down, up)
        action.update(native_operation='click', route='addressed', release='unknown')
        result = assess(trial)
        self.assertFalse(result['passed'])
        self.assertIn('release unproven', result['evidence_gaps'])

    def test_drag_order_scroll_and_modifier_delivery_are_independently_checked(self):
        trial = evidence()
        action = trial['trace'][0]
        action.update(native_operation='drag', release='unknown')
        down = dict(at_us=12500, input_phase='button_down', button=3, window_record=False)
        up = dict(at_us=14500, input_phase='button_up', button=3, window_record=False)
        drag = dict(at_us=13500, input_phase='drag')
        record_inputs(trial, down, drag, up)
        self.assertTrue(assess(trial)['passed'])
        record_inputs(trial, down, up, dict(drag, at_us=15500))
        self.assertFalse(assess(trial)['passed'])
        action.update(native_operation='scroll', release='not_needed')
        record_inputs(trial, dict(at_us=13500, input_phase='scroll'))
        self.assertTrue(assess(trial)['passed'])
        action.update(native_operation='keypress', release='released', keyboard_destination='target')
        modifier = dict(at_us=12500, input_phase='modifier', key_code=4)
        keys = [dict(at_us=13500, input_phase='key_down', key_code=3),
                dict(at_us=14500, input_phase='key_up', key_code=3)]
        record_inputs(trial, modifier, *keys, dict(modifier, at_us=15500))
        self.assertTrue(assess(trial)['passed'])
        trial['calls'][0]['takeover_us'] = 14000
        self.assertTrue(assess(trial)['passed'])
        record_inputs(trial, *keys, dict(modifier, at_us=15500), dict(modifier, at_us=16500))
        self.assertIn('unverified modifier change after takeover', assess(trial)['evidence_gaps'])
        record_inputs(trial, modifier, *keys)
        self.assertFalse(assess(trial)['passed'])

    def test_acceptance_requires_policy_independently_from_business_and_no_interference(self):
        benchmark = BenchmarkReport(load_targets(), {})
        for row in benchmark.targets['scenarios']:
            if row['profile'] == 'core' or row['id'] in ('P01', 'P03'):
                benchmark.record(row['id'], 'passed', {})
        benchmark.data.update(clean_run=True, cleanup={'passed': True})
        trial = evidence(move=True)
        trial['trace'][0].update(route='foreground')
        def merge():
            return merge_evidence(benchmark.snapshot(), trial, capture_prefix='cursor/probe', audit_path='cursor/report.json')
        success = merge()
        self.assertTrue(success['acceptance_passed'])
        self.assertFalse(success['cursor_policy']['no_observed_interference'])
        success['cursor_policy']['evidence_gaps'].append('missing')
        self.assertFalse(summarize(success)['acceptance_passed'])
        trial.update(assessment={'status': 'passed', 'passed': True})
        trial['self_check']['keys'] = []
        inconclusive = merge()
        self.assertTrue(inconclusive['core_passed'])
        self.assertFalse(inconclusive['acceptance_passed'])
        self.assertEqual(inconclusive['counts']['inconclusive'], 1)


class TransportTests(unittest.TestCase):
    def test_plain_mcp_never_inherits_an_unrequested_trace(self):
        from standard_agent_probe import Mcp
        with tempfile.TemporaryDirectory() as temp, patch.dict(os.environ, {
                'DTW_EXECUTION_RUN_ID': 'leaked', 'DTW_EXECUTION_TRACE_FILE': 'leaked'}, clear=True):
            with patch('standard_agent_probe.subprocess.Popen', side_effect=OSError('blocked')) as launch:
                with self.assertRaisesRegex(OSError, 'blocked'):
                    Mcp('dtw', Path(temp))
            self.assertEqual(launch.call_args.args[0], ['dtw', 'mcp'])
            self.assertEqual(launch.call_args.kwargs['env'], {})
            self.assertFalse((Path(temp) / 'execution-trace').exists())

    def test_private_counters_are_opt_in_unique_and_posix_only(self):
        from standard_agent_probe import transport_environment
        with tempfile.TemporaryDirectory() as temp, patch.dict(os.environ, {}, clear=True):
            output = Path(temp)
            inherited = dict(DTW_EXECUTION_RUN_ID='other', DTW_EXECUTION_TRACE_FILE='untrusted',
                             DTW_ACCEPTANCE_RUN_ID='from_child', dtw_execution_run_id='alias', TEST='keep')
            inherited[b'DTW_EXECUTION_TRACE_FILE'] = b'untrusted'
            self.assertEqual(transport_environment(output, inherited), {'TEST': 'keep'})
            os.environ['DTW_ACCEPTANCE_RUN_ID'] = 'abc-1'
            with patch('os.name', 'nt'):
                self.assertEqual(transport_environment(output, inherited), {'TEST': 'keep'})
                self.assertFalse((output / 'execution-trace').exists())
            if os.name == 'posix':
                child = transport_environment(output, inherited)
                path = output.resolve() / 'execution-trace/events.jsonl'
                self.assertEqual(child, dict(TEST='keep', DTW_EXECUTION_RUN_ID='abc-1', DTW_EXECUTION_TRACE_FILE=str(path)))
                self.assertEqual(path.parent.stat().st_mode & 0o777, 0o700)
                self.assertFalse(path.exists())
                with self.assertRaises(FileExistsError):
                    transport_environment(output, None)

    @unittest.skipUnless(os.name == 'posix', 'POSIX trace controls')
    def test_trace_rejects_bad_identity_and_redirected_directory(self):
        from standard_agent_probe import transport_environment
        with tempfile.TemporaryDirectory() as temp, patch.dict(os.environ, DTW_ACCEPTANCE_RUN_ID='../untrusted'):
            output = Path(temp)
            with self.assertRaises(AssertionError):
                transport_environment(output, None)
            self.assertFalse((output / 'execution-trace').exists())
            os.environ['DTW_ACCEPTANCE_RUN_ID'] = 'abc'
            (output / 'execution-trace').symlink_to(output)
            with self.assertRaises(FileExistsError):
                transport_environment(output, None)


class ObserverCollectionTests(unittest.TestCase):
    def test_candidate_replacement_during_audit_is_an_evidence_gap(self):
        import hashlib
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            candidate = root / 'candidate'
            candidate.write_bytes(b'initial')

            def replace(*_, **kwargs):
                self.assertTrue(kwargs['env']['DTW_ACCEPTANCE_RUN_ID'])
                candidate.write_bytes(b'changed')
                return Mock(returncode=0)

            with patch('input_impact_audit.start_observer') as observer, \
                    patch('input_impact_audit.subprocess.run', side_effect=replace), \
                    patch('input_impact_audit.time.sleep'), patch('input_impact_audit.live_sensors'):
                observer.return_value.poll.return_value = None
                report = run_audit(root / 'out', ['dummy'], observer='unused', focus_observer='unused',
                                   fixture_class=None, candidate=candidate)
            self.assertEqual(report['binary_sha256'], hashlib.sha256(b'initial').hexdigest())
            self.assertIn('candidate changed during the input audit', report['evidence_gaps'])
            self.assertFalse(report['assessment']['passed'])

    def test_preflight_only_observes_and_requires_a_clear_stable_desktop(self):
        for outcome in ('preflight', 'destination_covered', 'keyDown', 'cursor_drift', 'cleanup_error'):
            with self.subTest(outcome=outcome), tempfile.TemporaryDirectory() as temp:
                output = Path(temp) / 'cursor'
                fixture = Mock()
                app = fixture.return_value
                app.output, app.child.pid, app.case = output / 'witness', 20, 'input-impact'
                app.state.return_value = {'environment': {'frontmost_pid': 20}}
                journal = app.output / 'native-events.jsonl'
                events = witness()
                def start():
                    for name, rows in sensor_rows().items():
                        if name == 'cursor':
                            for row in rows:
                                row['x'] = 3 if outcome == 'cursor_drift' and row['at_us'] == 6000 else 0
                        store(output / (name + '.jsonl'), rows)
                    store(journal, events[:1])
                app.start.side_effect = start
                def tick(_):
                    if (app.output / 'command').exists():
                        kind = 'calibration_unavailable' if outcome == 'destination_covered' else 'preflight'
                        active = [events[0], dict(events[1], kind=kind, reason=outcome)]
                        if outcome == 'keyDown':
                            active.append(events[2])
                        store(journal, active)
                def close():
                    with journal.open('a') as stream:
                        stream.write(json.dumps(dict(events[-1], sequence=4 if outcome == 'keyDown' else 3)) + '\n')
                    return {'passed': outcome != 'cleanup_error'}
                app.close.side_effect = close
                with patch('input_impact_audit.start_observer') as observer, \
                        patch('input_impact_audit.now', side_effect=[1000, 3500, 8000]), \
                        patch('input_impact_audit.time.sleep', side_effect=tick), \
                        patch('input_impact_audit.subprocess.run') as invoke:
                    observer.return_value.poll.return_value = None
                    report = run_audit(output, None, observer='unused', focus_observer='unused',
                                       fixture_class=fixture, preflight=True)
                invoke.assert_not_called()
                self.assertTrue(json.loads((app.output / 'config.json').read_text())['input_impact_preflight'])
                self.assertEqual((app.output / 'command').read_text(), 'preflight 0 10')
                self.assertNotIn('assessment', report)
                self.assertIsNone(report['self_check'])
                self.assertEqual(report['can_calibrate'], outcome == 'preflight', report)
                if outcome == 'destination_covered':
                    self.assertIn('destination_covered', report['evidence_gaps'][0])

    def test_preflight_cannot_be_combined_with_a_probe_or_active_calibration(self):
        for command, active in [(['probe'], False), (None, True)]:
            with self.assertRaisesRegex(ValueError, 'preflight must run alone'):
                run_audit(None, command, observer=None, focus_observer=None, fixture_class=None,
                          preflight=True, self_check=active)

    def test_missing_foreground_confirmation_prevents_calibration_command(self):
        with tempfile.TemporaryDirectory() as temp:
            app = Mock()
            app.output, app.child.pid, app.case = Path(temp) / 'witness', 20, 'input-impact'
            app.state.return_value = {'environment': {'frontmost_pid': 20}}
            sensors = {name: Samples(rows, name) for name, rows in sensor_rows().items()}
            with patch('input_impact_audit.time.sleep'), patch('input_impact_audit.live_sensors', return_value=sensors), \
                    patch('input_impact_audit.now', side_effect=[1000, 1800]), self.assertRaises(ValueError):
                calibrate(app, {}, {})
            self.assertFalse((app.output / 'command').exists())

    def test_calibration_rejects_takeover_return_extra_motion_gap_or_repeated_keys(self):
        for case in ('takeover', 'drift', 'missing_bracket', 'gap', 'repeated_down', 'repeated_up'):
            with self.subTest(case=case), self.assertRaises(ValueError):
                rows, events = sensor_rows(), witness()
                if case == 'takeover':
                    rows['focus'][6]['frontmost_pid'] = 99
                elif case == 'drift':
                    rows['cursor'][6]['x'] = 11
                elif case == 'missing_bracket':
                    rows['focus'] = rows['focus'][:9]
                elif case == 'gap':
                    rows['cursor'] = rows['cursor'][:9] + [dict(rows['cursor'][9], at_us=60000, until_us=60010)]
                else:
                    index = 2 if case == 'repeated_down' else 3
                    events.insert(index, dict(events[index]))
                    for i, event in enumerate(events, 1):
                        event['sequence'] = i
                sensors = {name: Samples(values, name) for name, values in rows.items()}
                witness_proof(events, 20, 1000, 8000, sensors)

    def test_failed_witness_preflight_prevents_probe_and_preserves_cleanup(self):
        with tempfile.TemporaryDirectory() as temp:
            output = Path(temp) / 'cursor'
            fixture = Mock()
            fixture.return_value.close.return_value = {'passed': True}
            with patch('input_impact_audit.start_observer'), \
                    patch('input_impact_audit.calibrate', side_effect=ValueError('calibration unavailable')), \
                    patch('input_impact_audit.subprocess.run') as invoke:
                report = run_audit(output, ['dummy'], observer='unused', focus_observer='unused',
                                   fixture_class=fixture, self_check=True)
            invoke.assert_not_called()
            fixture.return_value.close.assert_called_once()
            self.assertIn('calibration unavailable', report['evidence_gaps'][0])
            self.assertEqual(report['assessment']['status'], 'unknown')
            self.assertIsNone(report['probe_returncode'])
            self.assertEqual(json.loads((output / 'report.json').read_text()), report)

    def test_calibration_journal_must_remain_bound_to_one_witness_lifetime(self):
        sensors = {name: Samples(rows, name) for name, rows in sensor_rows().items()}
        for field, value in [('sequence', 6), ('pid', 48), ('process_birth', 334), ('test_key', False)]:
            with self.subTest(field=field), self.assertRaises(ValueError):
                events = witness()
                events[2][field] = value
                witness_proof(events, 20, 1000, 8000, sensors)

    def test_collection_never_uses_source_text_as_evidence(self):
        trial = evidence()
        sensors = {name: Samples(rows, name) for name, rows in sensor_rows().items()}
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            request = {'direction': 'request', 'at_us': 10000, 'message': {
                'id': 2, 'method': 'tools/call', 'params': {'name': 'exec', 'arguments': {
                    'app': 'private-app', 'source': 'if(false)await app.drag();await button.click();'}}}}
            action = {'execution_id': 'e1', 'effects': {'dispatch': {'dispatched': 1}}}
            response = {'direction': 'response', 'at_us': 20000, 'message': {'id': 2, 'result': {
                'structuredContent': dict(action, app='private-app'), '_meta': {'dev.caelis.dtw/action-summary': action}}}}
            store(root / 'mcp/mcp.jsonl', [request, response])
            store(root / 'mcp/execution-trace/events.jsonl', trial['trace'])
            trial.update(trace=[], calls=[])
            capture_requests(root, sensors, trial)
            self.assertTrue(assess(trial)['passed'])
            self.assertEqual(assess(trial)['metrics']['mcp_exec_us'], 10000)
            self.assertEqual(assess(trial)['metrics']['source_bytes'],
                             len(request['message']['params']['arguments']['source'].encode()))
            self.assertNotIn('private-app', json.dumps(trial))
            self.assertNotIn('drag', json.dumps(trial))
            forged = copy.deepcopy(response)
            forged['message']['result']['_meta'] = {}
            store(root / 'mcp/mcp.jsonl', [request, forged])
            trial.update(trace=[], calls=[], evidence_gaps=[])
            capture_requests(root, sensors, trial)
            self.assertFalse(assess(trial)['passed'])
            store(root / 'mcp/mcp.jsonl', [request])
            trial.update(trace=[], calls=[], evidence_gaps=[])
            capture_requests(root, sensors, trial)
            self.assertIn('missing original reply', trial['evidence_gaps'][0])
            self.assertFalse(assess(trial)['passed'])

    def test_out_and_back_after_response_and_before_next_call_is_retained(self):
        for name in ('focus', 'cursor'):
            trial = evidence()
            rows = sensor_rows()
            for i in (21, 22):
                if name == 'focus':
                    rows[name][i]['frontmost_pid'] = 99
                else:
                    rows[name][i]['x'] = 100
            sensors = {key: Samples(samples, key) for key, samples in rows.items()}
            call = trial['calls'][0]
            call.update(end_us=19400, **{k: s.window(10000, 19400) for k, s in sensors.items()})
            self.assertFalse(call[name]['changes'])
            trial.update(measurement_end_us=24800, witness_end_us=25000)
            with tempfile.TemporaryDirectory() as temp:
                capture_requests(Path(temp), sensors, trial)
            for between_requests in (False, True):
                if between_requests:
                    trial['calls'].append(dict(call, start_us=24200, end_us=24600,
                                               **{k: s.window(24200, 24600) for k, s in sensors.items()}))
                result = assess(trial)
                self.assertEqual(result['status'], 'unknown', result)
                self.assertFalse(result['no_observed_interference'])
                self.assertEqual(len(result['unattributed_changes'][name]), 2)
                self.assertEqual(result[name + '_changes'], 2)
                self.assertEqual(result['violations'], [])

    def test_only_exact_fixture_journal_can_supply_paired_events(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            app = root / 'fixture/ComputerUse.app'
            events = [dict(kind='launch', at_us=1), dict(kind='input', at_us=12, window=123, key_code=99,
                                                         input_phase='key_down', note='private', type=10, sole_primary=True),
                      dict(kind='quit', at_us=40)]
            rows = [dict(e, pid=77, process_birth=333, sequence=i) for i, e in enumerate(events, 1)]
            path = app.parent / 'native-events.jsonl'
            store(path, rows)
            result = target_evidence(root, str(app), 10, 20, {})
            self.assertEqual(result['target_pid'], 77)
            self.assertNotIn('private', json.dumps(result))
            self.assertNotIn('99', json.dumps(result))
            rows[1]['process_birth'] = 444
            store(path, rows)
            self.assertEqual(target_evidence(root, str(app), 10, 20, {}), {})

    def test_raw_input_collection_includes_late_events_and_unaddressed_siblings(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp).resolve()
            app = root / 'fixture/ComputerUse.app'
            sensors = {name: Samples(rows, name) for name, rows in sensor_rows().items()}
            args = dict(app=str(app), source='private')
            action = dict(execution_id='e1', effects=dict(dispatch=dict(dispatched=1)))
            reply = dict(structuredContent=dict(action, app=str(app)),
                         _meta={'dev.caelis.dtw/action-summary': action})
            request = dict(id=2, method='tools/call', params=dict(name='exec', arguments=args))
            store(root / 'mcp/mcp.jsonl', [dict(direction='request', at_us=10000, message=request),
                                          dict(direction='response', at_us=20000, message=dict(id=2, result=reply))])
            trace = evidence()['trace']
            trace[0].update(release='unknown')
            store(root / 'mcp/execution-trace/events.jsonl', trace)

            def journal(path, pid, *inputs):
                events = [dict(kind='launch', at_us=8100), *inputs, dict(kind='quit', at_us=21600)]
                store(path / 'native-events.jsonl', [dict(r, sequence=i, pid=pid, process_birth=111)
                                                    for i, r in enumerate(events, 1)])

            def collect():
                trial = dict(evidence(), calls=[], trace=[])
                capture_requests(root, sensors, trial)
                for private in ('private', '654321', '456789', '987654', '123456'):
                    self.assertNotIn(private, json.dumps(trial))
                return assess(trial)

            common = dict(kind='input', window=654321, sole_primary=True, x=456789, y=987654)
            down = dict(common, at_us=12500, type=1, button=0, click_count=1, input_phase='button_down')
            up = dict(common, at_us=13500, type=2, button=0, input_phase='button_up')
            journal(app.parent, 30, down, up)
            self.assertTrue(collect()['passed'])
            stray = dict(common, at_us=21400, type=10, input_phase='key_down', key_code=123456, note='private')
            for extra in (stray, dict(common, type=22, at_us=21300), dict(common, type=6, at_us=8500)):
                rows = sorted([down, up, extra], key=lambda e: e['at_us'])
                journal(app.parent, 30, *rows)
                result = collect()
                self.assertEqual(result['status'], 'unknown')
                self.assertEqual(result['native_input_counts']['observed'], 3)
                self.assertEqual(result['native_input_counts']['attributed'], 2)
            for invalid in (dict(stray, type=77), dict(stray, input_phase='key_up'), dict(up, button=1)):
                journal(app.parent, 30, down, invalid)
                self.assertFalse(collect()['passed'])
            journal(app.parent, 30, down, up)
            journal(root / 'sibling', 31, dict(stray, at_us=12800))
            result = collect()
            self.assertEqual(result['status'], 'unknown')
            self.assertEqual(result['native_input_counts']['journals'], 2)
            self.assertEqual(result['native_input_counts']['observed'], 3)
            self.assertEqual(result['native_input_counts']['attributed'], 2)
            journal(root / 'sibling', 31, dict(kind='keyDown', at_us=20500, key_code=123456, characters='private'))
            result = collect()
            self.assertEqual(result['status'], 'failed')
            self.assertEqual(result['native_input_counts']['witness_inputs'], 1)
            self.assertIn('auxiliary witness received input', result['violations'])
            self.assertFalse(result['no_observed_interference'])
            store(root / 'mcp/execution-trace/events.jsonl', trace[:-1])
            result = collect()
            self.assertEqual(result['status'], 'failed')
            self.assertEqual(result['native_input_counts']['observed'], 3)
            self.assertIn('auxiliary witness received input', result['violations'])

    def test_late_or_duplicate_writes_survive_even_after_original_failure(self):
        with tempfile.TemporaryDirectory() as temp:
            fixture = Mock(output=Path(temp), case='trial')
            fixture.child.pid = 22
            events = [dict(kind=kind, sequence=i, pid=22, process_birth=567, saves=i-1)
                      for i, kind in enumerate(('launch', 'commit-note', 'commit-note', 'quit'), 1)]
            store(fixture.output / 'native-events.jsonl', events)
            fixture.state.return_value = {'case': 'trial', 'pid': 22, 'process_birth': 567, 'native': {'saves': 2}}
            fixture.web_state.return_value = {'case': 'trial', 'events': 2, 'catalogue_reviews': {'137': True, '139': True}}
            store(fixture.output / 'web/events.jsonl',
                  [{'seq': i, 'type': '/api/catalogue-review', 'data': {'id': k}, 'error': None}
                   for i, k in enumerate((137, 139), 1)])
            benchmark = BenchmarkReport(load_targets(), {})
            benchmark.record('N03', 'passed', {})
            benchmark.record('B03', 'failed', {'reason': 'first failure'})
            benchmark.check_journals(fixture)
            by_id = {row['id']: row for row in benchmark.snapshot()['cases']}
            self.assertEqual(by_id['N03']['status'], 'failed')
            self.assertEqual(by_id['N03']['business_metrics']['duplicate_business_writes'], 1)
            self.assertEqual(by_id['B03']['business_metrics']['wrong_business_writes'], 1)
            self.assertEqual(by_id['B03']['detail']['reason'], 'first failure')
            fixture.web_state.return_value['events'] = 3
            fixture.state.return_value['process_birth'] = 333
            failed = BenchmarkReport(load_targets(), {})
            for target in ('B03', 'N03'):
                failed.record(target, 'passed', {})
            failed.check_journals(fixture)
            for row in failed.snapshot()['cases']:
                if row['id'] in ('B03', 'N03'):
                    self.assertEqual(row['status'], 'inconclusive')
                    self.assertIsNone(row['business_metrics']['duplicate_business_writes'])
