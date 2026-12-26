"""Pure D08 readback controls. These tests do not create a desktop."""
import copy
import hashlib
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

import linux_atspi_pair_probe as probe
from linux_atspi_pair_probe import TITLES, VALUES, check_document, check_state


def sample():
    return {
        'windows': [{'id': 'w2', 'title': TITLES[0], 'visible': True},
                    {'id': 'w1', 'title': TITLES[1], 'visible': True}],
        'semantics': {'complete': True, 'window_id': 'w2'},
        'elements': [
            {'id': 'w2.e1', 'role': 'text_field', 'name': 'Summary', 'actions': []},
            {'id': 'w2.e2', 'role': 'button', 'name': 'Reviewed', 'actions': []},
        ],
        'page': {'text': VALUES[0], 'offset': 0, 'next_offset': None, 'unit': 'utf16',
                 'total_length': len(VALUES[0].encode('utf-16-le')) // 2},
    }


class PairEvidence(unittest.TestCase):
    def test_one_wrong_window_or_write_capability_fails_the_read(self):
        self.assertEqual(check_document(sample(), 0), ('w2.e1', 'w2.e2'))
        for section, key, value in [
            ('semantics', 'complete', False), ('semantics', 'window_id', 'w1'),
            ('page', 'text', VALUES[1]), ('page', 'next_offset', 5), ('page', 'unit', 'bytes'),
            ('elements', 'id', 'w1.e1'), ('elements', 'id', 'w2.e2'), ('elements', 'actions', ['setValue']),
            ('windows', 'visible', False), ('windows', 'title', TITLES[1]), ('windows', 'id', 'w1'),
        ]:
            data = sample()
            where = data[section][0] if isinstance(data[section], list) else data[section]
            where[key] = value
            with self.subTest(section=section, key=key), self.assertRaises(AssertionError):
                check_document(data, 0)

    def test_peer_identity_cannot_change_even_when_selected_row_is_valid(self):
        bound = {}
        check_document(sample(), 0, bound)
        moved = sample()
        moved['windows'][1]['id'] = 'w3'
        with self.assertRaises(AssertionError):
            check_document(moved, 0, bound)

    def test_witness_rejects_transient_sibling_effects_even_after_text_returns(self):
        state = dict(pid=100, phase='crossed', sequence=5, values=VALUES, accessible=TITLES[::-1],
                     changes=[0, 0], clicks=[0, 0], keys=[0, 0])
        check_state(state, 100, 'crossed')
        for key in ('changes', 'clicks', 'keys'):
            for index in (0, 1):
                modified = copy.deepcopy(state)
                modified[key][index] += 1
                with self.subTest(field=key, index=index), self.assertRaises(AssertionError):
                    check_state(modified, 100, 'crossed')
        for key, value in [('pid', 101), ('accessible', TITLES), ('values', VALUES[::-1]), ('phase', 'restored')]:
            with self.subTest(field=key), self.assertRaises(AssertionError):
                check_state(dict(state, **{key: value}), 100, 'crossed')


def trial_events(output, start, token):
    keyboard = b'private keyboard map'
    for name in ('keymap.before', 'keymap.after'):
        (output / name).write_bytes(keyboard)
    session = dict(kind='session', start=start, display=':200',
                   xvfb_pid=10, fixture_pid=20, mcp_pid=30, app='gtk-' + token,
                   dbus='bus-' + token, atspi='a11y-' + token)
    events = [dict(kind='display', display=':200')]

    def witness(name):
        events.append(dict(kind='gtk', sequence=len(events), pid=20, phase=name, keys=[0, 0],
                           clicks=[0, 0], changes=[0, 0], values=VALUES[:len(probe.PHASES[name])],
                           accessible=TITLES[::-1] if name == 'crossed' else probe.PHASES[name],
                           keymap_sha256=hashlib.sha256(keyboard).hexdigest()))

    witness('two')
    events.extend([session, dict(kind='mcp', tool='apps', call_id=3, images=[], error=None,
                                 is_error=False, structured={'apps': [{'app': session['app']}]})])
    serial = 3

    def call(source, *, error=None, denied=False, **fields):
        nonlocal serial
        serial += 1
        data = dict(app=session['app'], execution_id=f'{token}-{serial}', status='completed', **fields)
        if error:
            data.update(error={'code': error}, failure={'code': error})
        if denied:
            data['failure']['dispatch'] = 'not_dispatched'
            data['effects'] = {'dispatch': {'not_dispatched': 1},
                               'issues': [{'code': error, 'dispatch': 'not_dispatched'}]}
        events.append(dict(kind='mcp', tool='exec', args=dict(app=session['app'], source=source),
                           call_id=serial, images=[], error=None, is_error=bool(error), structured=data))

    def refused(phase):
        windows = [dict(row, title=title) for row, title in zip(sample()['windows'], probe.PHASES[phase])]
        call(probe.PAIR_LOOK, view=dict(windows=windows, elements=[],
                                        semantics=dict(complete=False, reason='atspi_window_unproven')))

    if start == 'warm':
        call(probe.read_script(0), result=sample())
        witness('two')
    events.append(dict(kind='start', first_exec=serial + 1))
    call(probe.read_script(0), result=sample())
    right = sample()
    right['windows'].reverse()
    right['semantics']['window_id'] = 'w1'
    for row in right['elements']:
        row['id'] = row['id'].replace('w2', 'w1')
    right['page'].update(text=VALUES[1], total_length=len(VALUES[1].encode('utf-16-le')) // 2)
    call(probe.read_script(1), result=right)
    call(probe.click_script('w1.e2'), error='element_not_pressable', denied=True)
    witness('two')
    call(probe.read_script(0), result=sample())
    witness('renamed')
    call(probe.stale_script('w2.e1'), error='stale_observation')
    for name in ('duplicate', 'crossed'):
        witness(name)
        refused(name)
    witness('restored')
    for source in probe.PAIR_WRITES:
        call(source, error='unsupported_capability', denied=True)
    call(probe.read_script(0), result=sample())
    witness('single')
    call(probe.edit_script('w2.e1'), error='unsupported_capability', denied=True)
    single = sample()
    single['windows'].pop()
    single['elements'][0]['actions'].append('setValue')
    call(probe.SINGLE_LOOK, view=single)
    events.append(dict(kind='mcp_exit', label='pair', status=0))
    witness('single')
    events.append(dict(kind='cleanup', owned_leaders=[10, 20, 30], statuses=[0, -15, 0]))
    return events


def save_events(output, events):
    (output / 'events.jsonl').write_text(''.join(json.dumps(row) + '\n' for row in events))


class RepeatedTrials(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.output = self.root / 'evidence'
        self.binary = self.root / 'candidate'
        self.binary.write_bytes(b'offline fixture')
        mute = patch.object(probe.x11, 'emit')
        mute.start()
        self.addCleanup(mute.stop)

    def summary(self):
        return json.loads((self.output / 'summary.json').read_text())

    def test_full_denominator_saved_before_start_and_failures_are_never_retried(self):
        starts = []

        def attempt(binary, path, start):
            before = self.summary()
            self.assertEqual(before['total'], 5)
            self.assertEqual(before['trials'][len(starts)]['status'], 'pending')
            starts.append(start)
            save_events(path, trial_events(path, start, path.name))
            if len(starts) == 2:
                return 7
            if len(starts) == 3:
                raise subprocess.TimeoutExpired(['session'], 180)
            return 0

        with patch.object(probe, 'private_trial', attempt):
            self.assertEqual(probe.run_trials(self.binary, self.output, 5), 1)
        self.assertEqual(starts, ['cold', 'warm', 'cold', 'warm', 'cold'])
        report = self.summary()
        self.assertEqual(report['cold'], {'total': 3, 'passed': 2})
        self.assertEqual(report['warm'], {'total': 2, 'passed': 1})
        self.assertEqual(report['trials'][1]['exit'], 7)
        self.assertIn('TimeoutExpired', report['trials'][2]['error'])
        self.assertEqual(len(list(self.output.glob('trial-*/events.jsonl'))), 5)

    def test_default_layout_requires_a_complete_cold_trial(self):
        def attempt(binary, path, start):
            self.assertEqual((path, start), (self.output, 'cold'))
            save_events(path, trial_events(path, start, 'first'))
            return 0

        with patch.object(probe, 'private_trial', attempt), patch('sys.stdout'):
            self.assertEqual(probe.run_trials(self.binary, self.output, 1), 0)
        self.assertEqual(self.summary()['passed'], 1)
        self.assertEqual(self.summary()['warm']['total'], 0)
        with self.assertRaises(FileExistsError):
            probe.run_trials(self.binary, self.output, 1)

    def test_invalid_denominator_creates_no_evidence(self):
        for count in (0, -1, True):
            with self.assertRaises(AssertionError):
                probe.run_trials(self.binary, self.output, count)
        self.assertFalse(self.output.exists())

    def test_final_trial_cannot_pass_if_the_candidate_changes(self):
        def attempt(binary, path, start):
            save_events(path, trial_events(path, start, 'first'))
            binary.write_bytes(b'changed')
            return 0

        with patch.object(probe, 'private_trial', attempt), patch('sys.stdout'):
            self.assertEqual(probe.run_trials(self.binary, self.output, 1), 1)
        self.assertIn('Candidate changed during trial', self.summary()['trials'][0]['error'])

    def test_offline_review_binds_every_read_refusal_and_phase_to_the_journal(self):
        events = trial_events(self.root, 'warm', 'one')
        save_events(self.root, events)
        self.assertEqual(probe.audit_trial(self.root, 'warm', set())['first_exec'], 5)
        for index, mutation in [
                (1, lambda row: row['structured'].update(result=sample())),
                (2, lambda row: row['args'].update(source=probe.click_script('w2.e2'))),
                (3, lambda row: row['structured'].update(execution_unsettled=True)),
                (4, lambda row: row['structured']['error'].update(code='other')),
                (5, lambda row: row['structured']['view']['semantics'].update(complete=True)),
                (6, lambda row: row['structured']['view']['elements'].append({'id': 'visible'})),
                (7, lambda row: row['args'].update(source=probe.PAIR_WRITES[1])),
                (8, lambda row: row['structured']['failure'].update(dispatch='unknown')),
                (9, lambda row: row['structured'].update(execution_id='one-5')),
                (10, lambda row: row['structured']['failure'].update(dispatch='unknown')),
                (11, lambda row: row['structured']['view']['elements'][0].update(actions=[]))]:
            changed = copy.deepcopy(events)
            calls = [row for row in changed if row.get('tool') == 'exec'][1:]
            mutation(calls[index])
            save_events(self.root, changed)
            with self.subTest(index=index), self.assertRaises(AssertionError):
                probe.audit_trial(self.root, 'warm', set())
        renamed = next(i for i, row in enumerate(events) if row.get('phase') == 'renamed')
        events[renamed], events[renamed + 1] = events[renamed + 1], events[renamed]
        save_events(self.root, events)
        with self.assertRaises(AssertionError):
            probe.audit_trial(self.root, 'warm', set())

    def test_every_measured_phase_must_prove_its_own_outcome(self):
        for index in range(10 + len(probe.PAIR_WRITES)):
            events = trial_events(self.root, 'cold', 'one')
            calls = [row for row in events if row.get('tool') == 'exec']
            calls[index]['structured'] = dict(calls[index]['structured'], effects={'dispatch': {'unknown': 1}})
            save_events(self.root, events)
            with self.subTest(index=index), self.assertRaises(AssertionError):
                probe.audit_trial(self.root, 'cold', set())

    def test_warmup_and_measured_read_both_require_correct_document(self):
        for index in (0, 1):
            events = trial_events(self.root, 'warm', 'one')
            calls = [row for row in events if row.get('tool') == 'exec']
            calls[index]['structured']['result']['page']['text'] = VALUES[1]
            save_events(self.root, events)
            with self.subTest(index=index), self.assertRaises(AssertionError):
                probe.audit_trial(self.root, 'warm', set())

    def test_rejects_lost_or_reused_evidence(self):
        events = trial_events(self.root, 'warm', 'one')
        save_events(self.root, events)
        seen = set()
        self.assertEqual(probe.audit_trial(self.root, 'warm', seen)['first_exec'], 5)
        with self.assertRaises(AssertionError):
            probe.audit_trial(self.root, 'warm', seen)
        for kind, field, changed in [
                ('gtk', 'keys', [0, 1]), ('gtk', 'sequence', 1), ('gtk', 'keymap_sha256', 'other'),
                ('cleanup', 'statuses', [0, -15, 1]), ('cleanup', 'owned_leaders', [10, 20, 21]),
                ('mcp_exit', 'status', 1), ('start', 'first_exec', 4), ('session', 'start', 'cold'),
                ('mcp', 'is_error', True), ('mcp', 'images', ['unknown'])]:
            mutated = copy.deepcopy(events)
            next(row for row in reversed(mutated) if row['kind'] == kind)[field] = changed
            save_events(self.root, mutated)
            with self.subTest(kind=kind, field=field), self.assertRaises(AssertionError):
                probe.audit_trial(self.root, 'warm', set())
        save_events(self.root, [row for row in events if row.get('call_id') != 4])
        with self.assertRaises(AssertionError):
            probe.audit_trial(self.root, 'warm', set())
        save_events(self.root, events)
        (self.root / 'keymap.after').write_bytes(b'changed')
        with self.assertRaises(AssertionError):
            probe.audit_trial(self.root, 'warm', set())

    def test_bus_launch_is_new_and_does_not_inherit_desktop(self):
        inherited = dict.fromkeys(['DISPLAY', 'WAYLAND_DISPLAY', 'DBUS_SESSION_BUS_ADDRESS',
                                   'AT_SPI_BUS_ADDRESS', 'SESSION_MANAGER', 'XAUTHORITY'], 'inherited')
        with patch.dict(os.environ, inherited), patch.object(probe.subprocess, 'run') as launch:
            launch.return_value.returncode = 0
            for start in ('cold', 'warm'):
                output = self.root / start
                output.mkdir()
                self.assertEqual(probe.private_trial(self.binary, output, start), 0)
        self.assertEqual(launch.call_count, 2)
        self.assertNotEqual(*(call.kwargs['env']['XDG_RUNTIME_DIR'] for call in launch.call_args_list))
        for i, call in enumerate(launch.call_args_list):
            command, = call.args
            self.assertEqual(command[:2], ['dbus-run-session', '--'])
            self.assertEqual('--warm' in command, i == 1)
            self.assertTrue(set(inherited).isdisjoint(call.kwargs['env']))


if __name__ == '__main__':
    unittest.main()
