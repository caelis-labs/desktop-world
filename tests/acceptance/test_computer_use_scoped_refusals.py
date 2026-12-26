"""Offline Windows and GTK capability-boundary tests. No UI process is launched."""
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import Mock, patch

from app_client import scoped_refusals
import linux_atspi_probe as gtk
from windows import app_protocol_probe as win


def receipt(index, code='unsupported_capability', stage='window'):
    return ({'execution_id': 'e' + str(index), 'error': {'code': code},
             'failure': {'code': code, 'diagnostics': {'stage': stage},
                         'dispatch': 'not_dispatched'},
             'effects': {'dispatch': {'not_dispatched': 1}}}, {'isError': True})


def run(execute, observe=lambda: {'writes': 0}, platform='linux'):
    return scoped_refusals(execute, observe, platform=platform, button='Increment',
                           editor='Message', title='DTW owned')


class ScopedRefusalTests(unittest.TestCase):
    def test_real_control_names_are_guarded_on_every_original_attempt(self):
        sources = []
        def execute(source):
            sources.append(source)
            return receipt(len(sources))
        result = run(execute)
        self.assertTrue(result['unchanged'])
        self.assertEqual(len(result['attempts']), 4)
        self.assertEqual(len(set(sources)), 4)
        for guard in ('"within"', '"inWindow"'):
            selected = [source for source in sources if guard in source]
            self.assertEqual(len(selected), 2)
            self.assertTrue(all('"exact": true' in source for source in selected))
            self.assertIn('Increment', selected[0])
            self.assertIn('.click(', selected[0])
            self.assertIn('Message', selected[1])
            self.assertIn('.setValue(', selected[1])

    def test_only_windows_grouped_click_must_reach_the_missing_group(self):
        def responses():
            return [receipt(1, 'wait_timeout', 'within'), receipt(2), receipt(3), receipt(4)]

        execute = Mock(side_effect=responses())
        attempts = run(execute, platform='windows')['attempts']
        self.assertEqual([(row['code'], row['stage']) for row in attempts],
                         [('wait_timeout', 'within')] + [('unsupported_capability', 'window')] * 3)
        self.assertIn('Missing owned group', execute.call_args_list[0].args[0])
        self.assertIn('click({timeout:0})', execute.call_args_list[0].args[0])
        with self.assertRaises(AssertionError):
            run(Mock(side_effect=responses()), platform='linux')
        for wrong in (receipt(1), receipt(1, 'wait_timeout', 'window'), receipt(1, 'selector_not_found', 'within')):
            with self.subTest(wrong=wrong), self.assertRaises(AssertionError):
                run(Mock(return_value=wrong), platform='windows')

    def test_unproven_receipt_or_hidden_side_effect_stops_before_next_attempt(self):
        for change in [
                lambda d, r: r.update(isError=False), lambda d, r: d.update(execution_id=''),
                lambda d, r: d['error'].update(code='selector_not_found'),
                lambda d, r: d['failure'].update(code='selector_unproven'),
                lambda d, r: d['failure'].update(dispatch='dispatched'),
                lambda d, r: d['failure'].pop('dispatch'),
                lambda d, r: d.update(view={'image': {}}),
                lambda d, r: d['failure']['diagnostics'].update(stage='target'),
                lambda d, r: d['effects'].update(interrupted=True),
                lambda d, r: d.update(execution_unsettled=True),
                lambda d, r: d.update(payload_expired=True),
                lambda d, r: d['effects'].update(issues_omitted=True),
                lambda d, r: d['effects'].update(issues=[{'code': 'other', 'dispatch': 'unknown'}]),
                lambda d, r: d['failure']['diagnostics'].update(focus_preparation=True),
                lambda d, r: d['effects'].update(focus_preparation={'attempted': 1}),
                lambda d, r: d['effects']['dispatch'].update(not_dispatched=True),
                lambda d, r: d['effects']['dispatch'].update(unknown=1),
                lambda d, r: d.update(shutdown_error={'code': 'cleanup'}),
                lambda d, r: r.update(content=[{'type': 'image'}])]:
            data, response = receipt(1)
            change(data, response)
            execute = Mock(return_value=(data, response))
            with self.subTest(data=data, response=response), self.assertRaises(AssertionError):
                run(execute)
            execute.assert_called_once()
        execute = Mock(return_value=receipt(1))
        with self.assertRaises(AssertionError):
            run(execute, Mock(side_effect=[{'edits': 0}, {'edits': 1}]))
        execute.assert_called_once()

    def test_repeated_receipt_never_counts_as_fresh_refusal(self):
        execute = Mock(return_value=receipt(1))
        with self.assertRaises(AssertionError):
            run(execute)
        self.assertEqual(execute.call_count, 2)

    def test_gtk_pair_requires_both_windows_and_one_read_only_target(self):
        windows = [{'id': 'w1', 'visible': True, 'title': 'DTW owned AT-SPI fixture'},
                   {'id': 'w2', 'visible': True, 'title': 'DTW owned AT-SPI peer'}]
        missing = dict(windows=windows, elements=[],
                       semantics=dict(complete=False, reason='atspi_window_unproven'))
        observed = dict(windows=windows, semantics=dict(complete=True, window_id='w1'),
                        elements=[dict(id='w1.e1', actions=[], role='button', name='Increment fixture'),
                                  dict(id='w1.e2', actions=[], role='text_field', name='Fixture entry')])
        self.assertEqual(gtk.check_peer(observed), 'paired_read_only')
        for view in (missing, dict(observed, windows=[windows[0], dict(windows[1], id='w1')])):
            with self.assertRaises(AssertionError):
                gtk.check_peer(view)
        for change in (dict(actions=['press']), dict(id='w2.e1'), dict(name='Other')):
            with self.subTest(change=change), self.assertRaises(AssertionError):
                gtk.check_peer(dict(observed, elements=[dict(observed['elements'][0], **change),
                                                        observed['elements'][1]]))

    def test_gtk_peer_must_have_fresh_unchanged_state(self):
        child = Mock(pid=11)
        child.poll.return_value = None
        state = {'sequence': 1, 'pid': 11, 'multi_window': True, 'clicks': 0, 'value': 'A😀BC',
                 'changes': 0, 'peer_changes': 0, 'peer_clicks': 0, 'key_events': 0}
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / 'state.json'
            path.write_text(json.dumps(state))
            def poll(read, predicate, description):
                self.assertFalse(predicate(read()))
                updated = dict(state, sequence=2)
                self.assertTrue(predicate(updated))
                return updated
            with patch.object(gtk, 'poll', side_effect=poll):
                self.assertEqual(gtk.refusal_state(path, child, multiple=True)['pid'], 11)
                for key in ('clicks', 'changes', 'peer_changes', 'peer_clicks', 'key_events'):
                    state[key] = 1
                    with self.assertRaises(AssertionError):
                        gtk.refusal_state(path, child, multiple=True)
                    state[key] = 0

    def test_windows_journal_catches_transient_change_even_if_final_text_matches(self):
        child = Mock(pid=11)
        child.poll.return_value = None
        state = dict(sequence=1, pid=11, ready=True, closed=False, keys_down_global=[], text='', hwnd='10',
                     foreground=True, editor_focused=True, saved='', saves=0, increments=0,
                     modal_open=False, menu_open=False, left_up=0, right_up=0)
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            for kinds in (['shown'], ['shown', 'text_changed'], ['shown', 'key_down'], []):
                (root / 'events.jsonl').write_text(''.join(json.dumps({'kind': k}) + '\n' for k in kinds))
                with patch.object(win, 'state', side_effect=[state, dict(state, sequence=2)]):
                    if kinds == ['shown']:
                        self.assertEqual(win.refusal_state(root, child)['text'], '')
                    else:
                        with self.assertRaises(AssertionError):
                            win.refusal_state(root, child)
