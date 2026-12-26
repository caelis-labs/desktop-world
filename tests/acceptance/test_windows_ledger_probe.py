"""Portable checks of the D07 scorer and supervisor, no Windows desktop."""
from copy import deepcopy
import json
from pathlib import Path
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, patch

from windows import ledger_probe as probe
from windows.capture_preparation_probe import check_background_look


def sample(mode):
    rows = [{'key': key, 'group': f'Ledger {key}', 'button': 'Reviewed', 'enabled': True,
             'handles_created': 2, 'reviews': 0} for key in range(134, 141)]
    if mode == 'duplicate':
        rows[4]['group'] = 'Ledger 137'
    if mode == 'neighbor':
        rows[3]['button'] = 'Pending'
    if mode == 'disabled':
        rows[3]['enabled'] = False
    initial = dict(mode=mode, pid=1515, sequence=1, publication=1, ready=True, closed=False, reordered=False,
                   key_downs=0, mouse_downs=0, writes=[], rows=rows)
    final = deepcopy(initial)
    events = [dict(kind='launch', slot=-1, key=-1)]
    if mode in ('reorder', 'rebind'):
        final['rows'][3], final['rows'][5] = final['rows'][5], final['rows'][3]
        final['reordered'] = True
        events.append(dict(kind='reorder', slot=-1, key=-1, name_reads=4 if mode == 'rebind' else 0))
    if mode in ('normal', 'reorder'):
        slot = 5 if mode == 'reorder' else 3
        final['rows'][slot]['reviews'] = 1
        final['writes'].append(137)
        events.append(dict(kind='write', slot=slot, key=137))
    events.append(dict(kind='quit', slot=-1, key=-1))
    final.update(sequence=len(events), publication=10, closed=True)
    for index, row in enumerate(events, 1):
        row.update(mode=mode, sequence=index, pid=1515, ticks=index, reordered=mode in ('reorder', 'rebind') and index > 1)
    return initial, final, events


def roles(mode):
    rows = sample(mode)[0]['rows']
    groups = [{'role': 'group', 'name': row['group']} for row in rows]
    buttons = [{'role': 'button', 'name': row['button'], 'enabled': row['enabled'], 'actions': ['press']}
               for row in rows]
    return groups, buttons


def receipt(code=None, stage=None):
    effects = {'dispatch': {'not_dispatched' if code else 'dispatched': 1}}
    data = {'execution_id': 'exec1', 'effects': effects, 'status': 'failed' if code else 'completed'}
    if code:
        data.update(error={'code': code}, failure={'code': code, 'dispatch': 'not_dispatched',
                                                 'diagnostics': {'stage': stage}})
    return data, {'isError': bool(code), '_meta': {
        'dev.caelis.dtw/action-summary': {'execution_id': 'exec1', 'effects': effects}}}


class LedgerProbeTests(unittest.TestCase):
    def test_occluded_look_requires_a_fresh_read_and_unchanged_foreground_owner(self):
        def snapshot(label):
            return dict(pid=1 if label == 'A' else 2, hwnd=label, sequence=1, foreground=label == 'B',
                        text='Owned document ' + label, saved='', saves=0, increments=0, left_up=0, right_up=0,
                        double_clicks=0, wheel_delta=0)

        before = {label: snapshot(label) for label in ('A', 'B')}
        after = {label: dict(row, sequence=2) for label, row in before.items()}
        data = dict(app='A', status='completed', execution_id='read',
                    result=dict(running=True, semantics=dict(complete=True),
                                page=dict(text=before['A']['text'], offset=0, next_offset=None),
                                elements=[dict(name='Increment', role='button'), dict(name='Message', role='text_field')]))
        check_background_look('A', data, 0, before, after)
        wrong = dict(data['result']['page'], text=before['B']['text'])
        for change in [dict(effects={'focus_preparation': True}), dict(execution_unsettled=True),
                       dict(app='B'), dict(view=dict(image={})), dict(result=dict(data['result'], elements=[])),
                       dict(result=dict(data['result'], page=wrong))]:
            with self.subTest(change=change), self.assertRaises(AssertionError):
                check_background_look('A', dict(data, **change), 0, before, after)
        with self.assertRaises(AssertionError):
            check_background_look('A', data, 1, before, after)
        for label in ('A', 'B'):
            for change in (dict(sequence=1), dict(foreground=label == 'A'), dict(pid=99),
                           dict(hwnd='new'), dict(increments=1)):
                with self.subTest(label=label, change=change), self.assertRaises(AssertionError):
                    shifted = dict(after)
                    shifted[label] = dict(after[label], **change)
                    check_background_look('A', data, 0, before, shifted)

    def test_same_candidate_runs_all_group_controls_and_separate_provider_fault(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            binary = root / 'dtw.exe'
            binary.write_bytes(b'offline fixture')
            for extra, modes in (([], probe.MODES), (['--rebind-during-read'], ('rebind',))):
                output = root / modes[0]
                argv = ['ledger_probe.py', '--dtw', str(binary), '--output', str(output), '--repeat', '2', *extra]
                with patch.object(probe.sys, 'argv', argv), patch.object(probe, 'os', SimpleNamespace(name='nt')), \
                        patch.object(probe, 'compile_fixture'), patch.object(probe, 'trial') as trial:
                    probe.main()
                calls = [(call.args[0], call.args[3], call.kwargs['warm']) for call in trial.call_args_list]
                self.assertEqual(calls, [(binary.resolve(), mode, warm) for warm in (False, True) for mode in modes])
                self.assertEqual(json.loads((output / 'report.json').read_text())['modes'], list(modes))
        self.assertEqual(probe.MODES, ('unscoped', 'normal', 'duplicate', 'missing', 'neighbor', 'disabled', 'reorder'))

    def test_ci_compilation_has_no_client_or_fixture_start(self):
        with tempfile.TemporaryDirectory() as parent:
            root = Path(parent) / 'build'
            argv = ['ledger_probe.py', '--compile-only', '--output', str(root)]
            with patch.object(probe.sys, 'argv', argv), patch.object(probe, 'compile_fixture') as compile_only, \
                    patch.object(probe, 'AppClient') as client, patch.object(probe, 'trial') as trial:
                probe.main()
                compile_only.assert_called_once_with(root.resolve())
                trial.assert_not_called()
                client.assert_not_called()
                self.assertFalse((root / 'report.json').exists())
                with self.assertRaises(FileExistsError):
                    probe.main()

    def test_controls_must_have_actual_group_and_button_roles(self):
        for mode in (*probe.MODES, 'rebind'):
            with self.subTest(mode=mode):
                probe.check_roles(mode, *roles(mode))
                probe.check_journal(mode, *sample(mode))
        groups, buttons = roles('normal')
        groups[1]['role'] = 'unknown'
        with self.assertRaises(AssertionError):
            probe.check_roles('normal', groups, buttons)
        for mode in ('disabled', 'duplicate', 'neighbor'):
            with self.subTest(mode=mode), self.assertRaises(AssertionError):
                probe.check_roles(mode, *roles('normal'))
        groups, buttons = roles('normal')
        buttons[3]['actions'] = []
        with self.assertRaises(AssertionError):
            probe.check_roles('normal', groups, buttons)

    def test_stale_slot_recreated_control_and_neighbor_changes_fail(self):
        initial, final, events = sample('reorder')
        for bad in [dict(slot=3), dict(key=139), dict(reordered=False), dict(ticks=1), dict(pid=5050)]:
            with self.subTest(bad=bad), self.assertRaises(AssertionError):
                wrong = deepcopy(events)
                wrong[2].update(bad)
                probe.check_journal('reorder', initial, final, wrong)
        for field, value in [('reviews', 1), ('key', 137), ('handles_created', 4), ('enabled', None)]:
            with self.subTest(field=field), self.assertRaises(AssertionError):
                wrong = deepcopy(final)
                wrong['rows'][3][field] = value
                probe.check_journal('reorder', initial, wrong, events)

    def test_inflight_rebind_requires_the_injection_and_zero_writes(self):
        initial, final, events = sample('rebind')
        probe.check_journal('rebind', initial, final, events)
        for key in (137, 139):
            with self.assertRaises(AssertionError):
                probe.check_journal('rebind', initial, dict(final, writes=[key]), events)
        events[1]['name_reads'] = 2
        with self.assertRaises(AssertionError):
            probe.check_journal('rebind', initial, final, events)

    def test_reject_duplicate_missing_late_and_forbidden_writes(self):
        initial, final, events = sample('normal')
        with self.assertRaises(AssertionError):
            probe.check_journal('normal', initial, final, [])
        with self.assertRaises(AssertionError):
            probe.check_journal('normal', initial, dict(final, writes=[137, 137]), events)
        events.insert(2, dict(events[1], sequence=3))
        events[-1]['sequence'] = final['sequence'] = 4
        with self.assertRaises(AssertionError):
            probe.check_journal('normal', initial, final, events)
        initial, final, events = sample('neighbor')
        for invalid in [dict(writes=[138]), dict(mouse_downs=1), dict(key_downs=1), dict(closed=False)]:
            with self.subTest(invalid=invalid), self.assertRaises(AssertionError):
                probe.check_journal('neighbor', initial, dict(final, **invalid), events)

    def test_exact_stage_and_single_dispatch_are_required(self):
        for mode, (code, stage) in probe.REFUSALS.items():
            with self.subTest(mode=mode):
                data, response = receipt(code, stage)
                probe.check_action(mode, data, response)
                if stage:
                    with self.assertRaises(AssertionError):
                        probe.check_action(mode, *receipt(code, 'wrong'))
                data['effects']['focus_preparation'] = {'dispatch': {'dispatched': 1}}
                with self.assertRaises(AssertionError):
                    probe.check_action(mode, data, response)
        probe.check_action('normal', *receipt())
        for dispatch in ({}, {'dispatched': True}, {'unknown': 1}, {'dispatched': 2}, {'not_dispatched': 1}):
            with self.subTest(dispatch=dispatch), self.assertRaises(AssertionError):
                data, response = receipt()
                data['effects']['dispatch'] = dispatch
                probe.check_action('normal', data, response)
        with self.assertRaises(AssertionError):
            probe.check_action('normal', receipt()[0], {})

    def test_incomplete_or_contradictory_receipt_cannot_confirm_a_press(self):
        for field in ('execution_unsettled', 'payload_expired'):
            with self.subTest(field=field), self.assertRaises(AssertionError):
                data, response = receipt()
                data[field] = True
                probe.check_action('normal', data, response)
        with self.assertRaises(AssertionError):
            data, response = receipt()
            data['effects']['issues'] = [{'dispatch': 'unknown'}]
            probe.check_action('normal', data, response)

    def test_cold_and_warm_count_only_the_action_connection(self):
        for warm in [False, True]:
            with self.subTest(warm=warm):
                entry, first, second = self.run_trial(warm)
                self.assertTrue(entry['passed'])
                self.assertEqual(entry['start'], 'warm' if warm else 'cold')
                self.assertEqual(entry['observation_ids'], ['read1', 'read2'])
                self.assertEqual(first.execute.call_count, 3 if warm else 2)
                self.assertEqual(second.execute.call_count, 0 if warm else 1)
                first.close.assert_called_once()
                self.assertEqual(second.close.call_count, int(not warm))

    def test_uncertain_or_repeated_read_cannot_warm_a_connection(self):
        for change in [dict(execution_id='read1'), dict(execution_unsettled=True), dict(app='other'),
                       dict(effects={'dispatch': {'dispatched': 1}}), dict(payload_expired=True)]:
            with self.subTest(change=change), self.assertRaises(AssertionError):
                self.run_trial(True, second_read=change)
        for change in [dict(app='other'), dict(execution_id='read2')]:
            with self.subTest(change=change), self.assertRaises(AssertionError):
                self.run_trial(False, result=change)

    def run_trial(self, warm, *, second_read=None, result=None):
        initial, final, events = sample('normal')
        with tempfile.TemporaryDirectory() as directory:
            base = Path(directory)
            executable = base / 'LedgerFixture.exe'
            executable.write_bytes(b'not executable')
            root = base / 'case'
            app = str(root / executable.name)
            first, second = Mock(), Mock()
            for i, client in enumerate((first, second)):
                client.tool.return_value = ({'apps': [{'app': app}]}, {})
                client.metrics = [dict(image_count=0)]
                client.close.return_value = dict(exit_code=0, forced=False, pid=8700 + i)
            reads = [(dict(app=app, execution_id=f'read{i}', status='completed',
                           view=dict(kind='full', semantics=dict(complete=True), elements=rows)), {})
                     for i, rows in enumerate(roles('normal'), 1)]
            reads[-1][0].update(second_read or {})
            data, response = receipt()
            data.update(app=app)
            data.update(result or {})
            response['_meta']['dev.caelis.dtw/action-summary']['execution_id'] = data['execution_id']
            first.execute.side_effect = reads + ([(data, response)] if warm else [])
            second.execute.side_effect = [(data, response)]
            child = Mock(pid=1515)
            child.poll.side_effect = (None, 0)

            def shutdown(timeout):
                (root / 'state.json').write_text(json.dumps(final))
                (root / 'events.jsonl').write_text(''.join(json.dumps(e) + '\n' for e in events))
                return 0

            child.wait.side_effect = shutdown
            report = {}
            with patch.object(probe, 'AppClient', side_effect=[first, second]), \
                    patch.object(probe.subprocess, 'Popen', return_value=child), \
                    patch.object(probe, 'wait_state', side_effect=[initial, initial, final, final]):
                probe.trial(base / 'dtw.exe', executable, root, 'normal', report, warm=warm)
            return report, first, second

    def test_unknown_outcome_never_replays_and_journal_is_still_scored(self):
        initial, final, events = sample('normal')
        with tempfile.TemporaryDirectory() as directory:
            base = Path(directory)
            executable = base / 'LedgerFixture.exe'
            executable.write_bytes(b'not executable')
            root = base / 'case'
            client = Mock()
            client.tool.return_value = ({'apps': [{'app': str(root / executable.name)}]}, {})
            client.execute.side_effect = TimeoutError('lost response')
            child = Mock(pid=1515)
            child.poll.side_effect = (None, 0)

            def shutdown(timeout):
                self.assertTrue((root / 'stop').exists())
                (root / 'state.json').write_text(json.dumps(final))
                (root / 'events.jsonl').write_text(''.join(json.dumps(e) + '\n' for e in events))
                return 0

            child.wait.side_effect = shutdown
            report = {}
            with patch.object(probe, 'AppClient', return_value=client), patch.object(probe, 'observe'), \
                    patch.object(probe.subprocess, 'Popen', return_value=child), \
                    patch.object(probe, 'wait_state', return_value=initial), self.assertRaises(TimeoutError):
                probe.trial(base / 'dtw.exe', executable, root, 'normal', report, warm=True)
            client.execute.assert_called_once_with(str(root / executable.name), probe.action('normal'), allow_error=True)
            client.close.assert_called_once()
            self.assertFalse(report['passed'])
            self.assertEqual(report['journal']['writes'], [137])
            self.assertEqual(report['cleanup_errors'], [])


if __name__ == '__main__':
    unittest.main()
