"""G08 pure controls. No native process or desktop access."""
import unittest
from copy import deepcopy
from next_impact_probe import check_overlap, check_trial, check_diagnostic
from next_impact_evidence import CLICK_SHA256, check_probe, check_saved_overlap, journal_summary


class ImpactControls(unittest.TestCase):
    def setUp(self):
        self.target = dict(pid=8, process_birth=21, ready=True, windows=[dict(id=10)],
                           environment=dict(sample_us=100, frontmost_pid=4, witness_above=True,
                                            application_active=False), native=dict(counter=0))
        self.owner = dict(pid=4, process_birth=7, window_id=19)

    def test_overlap_requires_inactive_same_receiver_and_fresh_time(self):
        identity = check_overlap(self.target, self.owner, 99)
        self.assertEqual(identity, (8, 21, 10))
        for change in [dict(sample_us=99), dict(witness_above=False), dict(application_active=True),
                       dict(frontmost_pid=9), dict(sample_us=True)]:
            with self.subTest(change=change), self.assertRaises(ValueError):
                check_overlap(dict(self.target, environment=dict(self.target['environment'], **change)), self.owner, 99)
        for change in [dict(process_birth=True), dict(pid=4), dict(windows=[dict(id=19)]), dict(ready=False)]:
            with self.subTest(change=change), self.assertRaises(ValueError):
                check_overlap(dict(self.target, **change), self.owner, 99)

    def trial(self):
        state = deepcopy(self.target)
        state['native']['counter'] = 1
        events = [dict(kind='launch'), dict(kind='increment', counter=1, frontmost_pid=4), dict(kind='quit')]
        for n, event in enumerate(events, 1):
            event.update(pid=8, process_birth=21, sequence=n, at_us=100+n)
        return state, events

    def test_exact_increment_without_wrong_or_late_input(self):
        state, events = self.trial()
        self.assertEqual(check_trial(state, events, (8, 21, 10), self.owner), 1)
        for bad in [events[:-1], events + events, [dict(events[0], pid=9), *events[1:]],
                    [events[0], dict(events[-1], kind='input'), *events[1:]]]:
            with self.assertRaises(ValueError):
                check_trial(state, bad, (8, 21, 10), self.owner)
        for count in (True, 0, 2):
            with self.assertRaises(ValueError):
                check_trial(dict(state, native=dict(counter=count)), events, (8, 21, 10), self.owner)
        for kind in ('input', 'impact-input', 'increment', 'quit', 'another_mutation'):
            hidden = [events[0], events[1], dict(events[-1], kind=kind), dict(events[-1], sequence=4)]
            with self.assertRaises(ValueError):
                check_trial(state, hidden, (8, 21, 10), self.owner)

    def test_foreground_at_increment_and_inputs_cannot_disagree_with_stable_endpoints(self):
        state, events = self.trial()
        actor = (8, 21, 10)
        down = dict(events[0], kind='input', window=10, type=1, button=0, frontmost_pid=4)
        rows = [dict(events[0], frontmost_pid=8), dict(events[0], kind='web-loaded'),
                down, events[1], dict(down, type=2), dict(events[-1], frontmost_pid=9)]
        for n, row in enumerate(rows, 1):
            row.update(sequence=n, at_us=100+n)
        self.assertEqual(check_trial(state, rows, actor, self.owner), 1)
        self.assertEqual(journal_summary(rows, actor, self.owner)['event_focus'], [
            dict(at_us=103, kind='input', frontmost_pid=4),
            dict(at_us=104, kind='increment', frontmost_pid=4),
            dict(at_us=105, kind='input', frontmost_pid=4)])
        for i in (2, 3, 4):
            for pid in (8, 9, None, False, 4.0, 'missing'):
                with self.subTest(i=i, pid=pid), self.assertRaisesRegex(ValueError, 'foreground'):
                    changed = deepcopy(rows)
                    if pid == 'missing':
                        del changed[i]['frontmost_pid']
                    else:
                        changed[i]['frontmost_pid'] = pid
                    check_trial(state, changed, actor, self.owner)

    def test_extra_button_pair_cannot_hide_behind_a_correct_counter(self):
        state, events = self.trial()
        def pair(button):
            return [dict(events[0], kind='input', window=10, type=value, button=button, frontmost_pid=4)
                    for value in (1 + button * 2, 2 + button * 2)]
        rows = [events[0], *pair(0), *pair(1), *events[1:]]
        for i, event in enumerate(rows, 1):
            event.update(at_us=200+i, sequence=i)
        with self.assertRaisesRegex(ValueError, 'unrelated input'):
            check_trial(state, rows, (8, 21, 10), self.owner)

    def test_older_overlap_requires_focus_from_the_original_journal(self):
        _, rows = self.trial()
        proof = journal_summary(rows, (8, 21, 10), self.owner)
        old = dict(increments=[102], primary_inputs=0)
        check_saved_overlap(old, proof)
        check_saved_overlap(proof, proof)
        for saved in (dict(old, increments=[103]), dict(old, event_focus=[]),
                      dict(old, event_focus=[dict(proof['event_focus'][0], frontmost_pid=8)])):
            with self.subTest(saved=saved), self.assertRaises(ValueError):
                check_saved_overlap(saved, proof)
        with self.assertRaises(ValueError):
            check_saved_overlap(old, old)

    def test_diagnostic_cannot_ignore_violations_or_witness_input(self):
        events = [dict(self.owner, kind=k, sequence=n) for n, k in enumerate(('launch', 'quit'), 1)]
        result = dict(status='unknown', no_observed_interference=None, violations=[],
                      evidence_gaps=['missing witness or self-check'])
        probe = dict(witness=self.owner, execution_id='click')
        action = dict(execution_id='click', phase='dispatch', operation='scene.click', native_operation='press',
                      target_verified=True, route='semantic', dispatch='dispatched')
        audit = dict(assessment=result, self_check=None, trace=[action])
        check_diagnostic(audit, events, probe)
        for diff in [dict(no_observed_interference=False), dict(status='failed'), dict(status='passed'),
                     dict(violations=['cleanup']),
                     dict(evidence_gaps=['missing witness or self-check', 'coverage'])]:
            with self.assertRaises(ValueError):
                check_diagnostic(dict(audit, assessment=dict(result, **diff)), events, probe)
        with self.assertRaises(ValueError):
            check_diagnostic(audit,
                             [events[0], dict(self.owner, kind='keyDown', sequence=2), dict(events[1], sequence=3)],
                             probe)
        with self.assertRaises(ValueError):
            check_diagnostic(dict(audit, trace=[dict(action, route='foreground')]), events, probe)

    def test_host_report_is_bound_to_the_verified_background_click(self):
        report = dict(passed=True, cleanup=dict(passed=True), run_id='g08-1', start='cold',
                      execution_id='exec', counter_delta=1, witness=self.owner, actor=[8, 21, 10],
                      overlap_before_us=190, overlap_after_us=240)
        audit = dict(foreground_allowed=True, run_id='g08-1', probe_returncode=0, measurement_end_us=260,
                     trace=[dict(execution_id='exec', phase='dispatch', operation='scene.click',
                                 native_operation='press', target_verified=True, route='semantic', dispatch='dispatched')],
                     calls=[dict(execution_id='exec', start_us=195, end_us=210, target_pid=8, target_birth=21, error_code=None,
                                 source_sha256=CLICK_SHA256, is_error=False, status='completed', interrupted=False,
                                 mcp_image_count=0, preparation={}, dispatch={'dispatched': 1})],
                     self_check=dict(pid=4, process_birth=7, reset_us=110))
        check_probe(report, audit)
        for key, value in [('overlap_before_us', 109), ('overlap_before_us', 198), ('overlap_after_us', 208),
                           ('overlap_after_us', 290), ('counter_delta', True), ('execution_id', 'other')]:
            with self.subTest(key=key), self.assertRaises(ValueError):
                check_probe(dict(report, **{key: value}), audit)
        for key, value in [('probe_returncode', 1), ('foreground_allowed', False), ('calls', []), ('trace', []),
                           ('calls', audit['calls'] * 2), ('run_id', 'other'),
                           ('calls', [dict(audit['calls'][0], preparation={'dispatched': 1})]),
                           ('calls', [dict(audit['calls'][0], source_sha256='other')]),
                           ('calls', [dict(audit['calls'][0], is_error=True)]),
                           ('calls', [dict(audit['calls'][0], mcp_image_count=1)]),
                           ('self_check', dict(pid=4, process_birth=8))]:
            with self.subTest(key=key), self.assertRaises(ValueError):
                check_probe(report, dict(audit, **{key: value}))
        action = audit['trace'][0]
        for change in [dict(phase='prepare'), dict(dispatch='unknown'), dict(dispatch='not_dispatched'),
                       dict(target_verified=False), dict(route='foreground'), dict(route='physical'),
                       dict(operation='scene.look'), dict(native_operation='focus')]:
            with self.subTest(change=change), self.assertRaises(ValueError):
                check_probe(report, dict(audit, trace=[dict(action, **change)]))
        with self.assertRaisesRegex(ValueError, 'without preparation'):
            check_probe(report, dict(audit, trace=[dict(action, phase='prepare', native_only=True), action]))
