"""G08 pure controls. No native process or desktop access."""
import unittest
from copy import deepcopy
from next_impact_probe import check_overlap, check_trial, check_diagnostic
from next_impact_evidence import check_probe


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

    def trial(self, restricted):
        state = deepcopy(self.target)
        if not restricted:
            state['native']['counter'] = 1
        events = [dict(kind='launch')] + ([] if restricted else [dict(kind='increment', counter=1)]) + [dict(kind='quit')]
        for n, event in enumerate(events, 1):
            event.update(pid=8, process_birth=21, sequence=n, at_us=100+n)
        return state, events

    def test_unchanged_counter_cannot_hide_wrong_or_late_input(self):
        for restricted in (False, True):
            state, events = self.trial(restricted)
            self.assertEqual(check_trial(state, events, (8, 21, 10), restricted), int(not restricted))
            for bad in [events[:-1], events + events, [dict(events[0], pid=9), *events[1:]],
                        [events[0], dict(events[-1], kind='input'), *events[1:]]]:
                with self.assertRaises(ValueError):
                    check_trial(state, bad, (8, 21, 10), restricted)
            with self.assertRaises(ValueError):
                check_trial(dict(state, native=dict(counter=not restricted)), events, (8, 21, 10), restricted)
        state, events = self.trial(True)
        for kind in ('input', 'impact-input', 'increment', 'quit', 'another_mutation'):
            hidden = [events[0], dict(events[1], kind=kind), dict(events[1], sequence=3)]
            with self.assertRaises(ValueError):
                check_trial(state, hidden, (8, 21, 10), True)

    def test_extra_button_pair_cannot_hide_behind_a_correct_counter(self):
        state, events = self.trial(False)
        def pair(button):
            return [dict(events[0], kind='input', window=10, type=value, button=button)
                    for value in (1 + button * 2, 2 + button * 2)]
        rows = [events[0], *pair(0), *pair(1), *events[1:]]
        for i, event in enumerate(rows, 1):
            event.update(at_us=200+i, sequence=i)
        with self.assertRaisesRegex(ValueError, 'unrelated input'):
            check_trial(state, rows, (8, 21, 10), False)

    def test_diagnostic_cannot_ignore_violations_or_witness_input(self):
        events = [dict(self.owner, kind=k, sequence=n) for n, k in enumerate(('launch', 'quit'), 1)]
        result = dict(status='unknown', violations=[], evidence_gaps=['missing witness or self-check'])
        check_diagnostic(dict(assessment=result, self_check=None), events, self.owner)
        for diff in [dict(status='failed'), dict(status='passed'), dict(violations=['cleanup']),
                     dict(evidence_gaps=['missing witness or self-check', 'coverage'])]:
            with self.assertRaises(ValueError):
                check_diagnostic(dict(assessment=dict(result, **diff), self_check=None), events, self.owner)
        with self.assertRaises(ValueError):
            check_diagnostic(dict(assessment=result, self_check=None),
                             [events[0], dict(self.owner, kind='keyDown', sequence=2), dict(events[1], sequence=3)],
                             self.owner)

    def test_host_report_is_bound_to_the_audited_refusal(self):
        report = dict(passed=True, cleanup=dict(passed=True), restricted=True, run_id='g08-1',
                      execution_id='exec', counter_delta=0, witness=self.owner, actor=[8, 21, 10],
                      overlap_before_us=190, overlap_after_us=240)
        audit = dict(foreground_allowed=False, run_id='g08-1', probe_returncode=0, measurement_end_us=260,
                     trace=[dict(execution_id='exec', phase='dispatch', operation='scene.click', route='refused', dispatch='not_dispatched')],
                     calls=[dict(execution_id='exec', start_us=195, end_us=210, target_pid=8, target_birth=21, error_code='foreground_required',
                                 preparation={}, dispatch={'not_dispatched': 1})],
                     self_check=dict(pid=4, process_birth=7, reset_us=110))
        check_probe(report, audit, True)
        for key, value in [('overlap_before_us', 109), ('overlap_before_us', 198), ('overlap_after_us', 208),
                           ('overlap_after_us', 290), ('counter_delta', True), ('execution_id', 'other')]:
            with self.subTest(key=key), self.assertRaises(ValueError):
                check_probe(dict(report, **{key: value}), audit, True)
        for key, value in [('probe_returncode', 1), ('foreground_allowed', True), ('calls', []), ('trace', []),
                           ('calls', audit['calls'] * 2), ('run_id', 'other'),
                           ('calls', [dict(audit['calls'][0], preparation={'dispatched': 1})]),
                           ('self_check', dict(pid=4, process_birth=8))]:
            with self.subTest(key=key), self.assertRaises(ValueError):
                check_probe(report, dict(audit, **{key: value}), True)
