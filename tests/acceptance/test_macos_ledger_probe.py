import copy
import unittest

from macos_ledger_probe import CONFIRMED, REGION, SUMMARY, check_journal, check_response, check_visual_change, frame_point, clear_surface, cover_sample


def sample(mode='normal'):
    initial = {'mode': mode, 'pid': 1001, 'sequence': 1, 'writes': [], 'receipt': 'No reviews',
               'ready': True, 'reordered': False, 'titles': ['Ledger desk'],
               'rows': [{'key': key, 'document': 0, 'name': f'Ledger {key}', 'summary': ''} for key in range(134, 141)]}
    events = [{'kind': 'launch', 'mode': mode}, {'kind': 'write', 'key': 137, 'document': 0, 'slot': 3,
              'lost': mode in ('lost', 'disconnect')}, {'kind': 'quit'}]
    final = copy.deepcopy(initial)
    final.update(writes=[137], receipt=CONFIRMED)
    if mode == 'replaced':
        events.insert(1, {'kind': 'document_changed', 'previous': True, 'current': True, 'key': 137})
    if mode == 'reorder':
        final['rows'][3], final['rows'][5] = final['rows'][5], final['rows'][3]
        final['reordered'] = True
        events[1]['slot'] = 5
        events.insert(1, {'kind': 'reorder', 'slots': [3, 5]})
    if mode in ('lost', 'disconnect'):
        events.insert(2, {'kind': 'check', 'count': 1})
    if mode in ('windows', 'same_title'):
        initial['titles'].append('Ledger archive' if mode == 'windows' else 'Ledger desk')
        initial['rows'] = [dict(key=k, document=d, name=f'Ledger {k}', summary=f'original {d}/{k}')
                           for d in range(2) for k in range(134, 141)]
        final = copy.deepcopy(initial)
        events = [dict(events[0], input_witness=True), dict(events[-1], input_balanced=True)]
        if mode == 'windows':
            final['rows'][3]['summary'] = SUMMARY
            events.insert(1, dict(kind='field_edit', document=0, slot=3))
    for n, event in enumerate(events, 1):
        event.update(sequence=n, pid=initial['pid'], uptime=n * 0.1)
    final['sequence'] = len(events)
    return initial, final, events


class LedgerProbeTests(unittest.TestCase):
    def test_latched_startup_ready_is_not_a_capture_precondition(self):
        before = dict(window=[5, 10, 880, 600], button=[12, 30, 20, 40], display_count=1,
                      active=True, visible=True, partial_covers=0, revision=0, changed=False, overlay=False)
        state = dict(sequence=1, writes=[], visual=before, ready=True)
        self.assertTrue(clear_surface(before, state))
        for update in [dict(active=False), dict(visible=False), dict(partial_covers=1), dict(partial_covers=-1),
                       dict(partial_covers=False), dict(changed=True), dict(overlay=True), dict(display_count=2)]:
            self.assertFalse(clear_surface(before, dict(state, visual=dict(before, **update))))
        for update in [dict(revision=2), dict(button=[15, 30, 20, 40])]:
            with self.assertRaises(AssertionError):
                clear_surface(before, dict(state, visual=dict(before, **update)))
        with self.assertRaises(AssertionError):
            clear_surface(before, dict(state, writes=[137]))

    def test_editor_witness_requires_a_real_edit_and_refuses_missing_or_ambiguous_proof(self):
        for mode in ('windows', 'same_title'):
            before, after, events = sample(mode)
            check_journal(mode, before, after, events)
            for index, field in ((0, 'input_witness'), (-1, 'input_balanced')):
                bad = copy.deepcopy(events)
                bad[index].pop(field)
                with self.assertRaises(AssertionError):
                    check_journal(mode, before, after, bad)
        before, after, events = sample('windows')
        with self.assertRaises(AssertionError):
            check_journal('windows', before, dict(after, sequence=2), [events[0], dict(events[-1], sequence=2)])
        for replacement in (dict(document=1), dict(slot=-1), dict(slot=4), dict(key_code=1), dict(text='secret')):
            with self.subTest(replacement=replacement), self.assertRaises(AssertionError):
                check_journal('windows', before, after, [events[0], dict(events[1], **replacement), events[-1]])

    def test_transient_edit_or_wrong_window_key_fails_even_if_the_field_is_restored(self):
        before, after, events = sample('windows')
        expanded = [events[0], dict(events[1], kind='key_down'), events[1],
                    dict(events[1], kind='key_up'), events[-1]]
        for i, event in enumerate(expanded, 1):
            event.update(sequence=i, uptime=i)
        after.update(sequence=len(expanded))
        check_journal('windows', before, after, expanded)
        for change in (dict(document=1), dict(slot=10), dict(kind='field_edit', document=1, slot=10),
                       dict(kind='key_up'), dict(kind='modifiers')):
            bad = copy.deepcopy(expanded)
            bad[1].update(change)
            with self.subTest(change=change), self.assertRaises(AssertionError):
                check_journal('windows', before, after, bad)

    def test_business_oracle_rejects_missing_duplicate_and_sibling_writes(self):
        initial, final, events = sample()
        self.assertTrue(check_journal('normal', initial, final, events)['business_write_predicate'])
        with self.assertRaises(AssertionError):
            check_journal('normal', initial, final, [])
        events[1]['key'] = 139
        final['writes'] = [139]
        with self.assertRaises(AssertionError):
            check_journal('normal', initial, final, events)
        initial, final, events = sample()
        events.insert(2, dict(events[1], sequence=3))
        events[-1]['sequence'] = final['sequence'] = 4
        final['writes'].append(137)
        with self.assertRaises(AssertionError):
            check_journal('normal', initial, final, events)

    def test_reorder_requires_new_slot_and_no_edit_of_sibling(self):
        initial, final, events = sample('reorder')
        check_journal('reorder', initial, final, events)
        events[2]['slot'] = 3
        with self.assertRaises(AssertionError):
            check_journal('reorder', initial, final, events)
        events[2]['slot'] = 5
        final['rows'][4]['summary'] = 'unrelated change'
        with self.assertRaises(AssertionError):
            check_journal('reorder', initial, final, events)

    def test_document_replacement_needs_both_underlying_identities(self):
        initial, final, events = sample('replaced')
        check_journal('replaced', initial, final, events)
        for field in ('previous', 'current', 'key'):
            with self.subTest(field=field), self.assertRaises(AssertionError):
                changed = copy.deepcopy(events)
                changed[1][field] = False
                check_journal('replaced', initial, final, changed)

    def test_lost_requires_receipt_check_after_only_write(self):
        initial, final, events = sample('lost')
        check_journal('lost', initial, final, events)
        events[1], events[2] = dict(events[2], sequence=2), dict(events[1], sequence=3)
        with self.assertRaises(AssertionError):
            check_journal('lost', initial, final, events)

    def test_ambiguous_refusal_must_have_no_focus_or_dispatch(self):
        data = {'execution_id': 'exe_1', 'error': {'code': 'selector_ambiguous'},
                'failure': {'code': 'selector_ambiguous', 'dispatch': 'not_dispatched',
                            'diagnostics': {'stage': 'within'}},
                'effects': {'dispatch': {'not_dispatched': 1}}}
        response = {'isError': True, '_meta': {'dev.caelis.dtw/action-summary':
                    {'execution_id': data['execution_id'], 'effects': data['effects']}}}
        check_response(data, response, error='selector_ambiguous', stage='within')
        for effects in [{}, {'dispatch': {'unknown': 1}}, {'dispatch': {'not_dispatched': True}},
                        {'dispatch': {'not_dispatched': 1},
                         'focus_preparation': {'dispatch': {'dispatched': 1}}}]:
            with self.subTest(effects=effects), self.assertRaises(AssertionError):
                changed = copy.deepcopy(response)
                changed['_meta']['dev.caelis.dtw/action-summary']['effects'] = effects
                check_response(dict(data, effects=effects), changed, error='selector_ambiguous', stage='within')

    def test_rejects_contradictory_or_unsettled_summaries(self):
        for issue in ({'execution_unsettled': True}, {'payload_expired': True}, {'failure': {'code': 'unknown'}},
                      {'issues': [{'dispatch': 'unknown'}]}, {'issues_omitted': 1},
                      {'verifications': [{'status': 'unknown'}]}):
            effects = {'dispatch': {'dispatched': 1}}
            data = {'execution_id': 'test', 'effects': effects, 'status': 'completed'}
            if issue.keys() & {'issues', 'issues_omitted', 'verifications'}:
                effects.update(issue)
            else:
                data.update(issue)
            response = {'_meta': {'dev.caelis.dtw/action-summary': {'execution_id': 'test', 'effects': effects}}}
            with self.subTest(issue=issue), self.assertRaises(AssertionError):
                check_response(data, response, dispatched=1)

    def test_missing_wrong_or_forged_action_summary_rejects_success(self):
        effects = {'dispatch': {'dispatched': 1}, 'verifications': [{'call': 1, 'status': 'unknown'}]}
        data = {'execution_id': 'exe_1', 'effects': effects, 'status': 'completed',
                'result': {'effects': {'verifications': [{'call': 1, 'status': 'satisfied'}]}}}
        for summary in (None, {'execution_id': 'exe_other', 'effects': effects},
                        {'execution_id': 'exe_1', 'effects': data['result']['effects']}):
            with self.subTest(summary=summary), self.assertRaises(AssertionError):
                check_response(data, {'_meta': {'dev.caelis.dtw/action-summary': summary}}, dispatched=1)


    def test_rejects_wrong_launch_or_final_state_and_clock_reversal(self):
        for field, value in [('ready', False), ('reordered', True), ('sequence', 0), ('titles', ['wrong'])]:
            initial, final, events = sample()
            with self.subTest(field=field), self.assertRaises(AssertionError):
                check_journal('normal', dict(initial, **{field: value}), final, events)
        initial, final, events = sample()
        with self.assertRaises(AssertionError):
            check_journal('normal', initial, dict(final, receipt='No reviews'), events)
        events[1]['uptime'] = 0
        with self.assertRaises(AssertionError):
            check_journal('normal', initial, final, events)

    def test_g07_cropped_region_uses_independent_appkit_geometry(self):
        truth = {'window': [-230, 40, 200, 180], 'button': [-115, 109, 20, 10]}
        image = {'alignment': 'validated', 'coordinate_space': 'image_pixels', 'width': 200, 'height': 180,
                 'canvas_bounds': truth['window'], 'bounds': [-130, 85, 100, 90], 'region': REGION,
                 'frame': 'f_1', 'hit_regions': [{'target': 'w1.e3', 'rect': [30, 48, 40, 20]}], 'regions_omitted': 0}
        view = {'elements': [{'id': 'w1.e3', 'name': 'Review 137', 'role': 'button'}], 'image': image}
        self.assertEqual(frame_point(view, truth), {'x': 50, 'y': 58, 'frame': 'f_1', 'guard': 'unchanged_patch'})
        for key, value in [('masked', True), ('alignment', 'unknown'), ('frame', ''), ('region', {}),
                           ('hit_regions', [{'target': 'w1.e3', 'rect': [160, 24, 40, 8]}]),
                           ('hit_regions', [{'target': 'w1.e3', 'rect': [160, 24, 41, 8]}]),
                           ('hit_regions', [{'target': 'w1.e4', 'rect': [30, 48, 40, 20]}])]:
            with self.subTest(field=key), self.assertRaises(AssertionError):
                frame_point(dict(view, image=dict(image, **{key: value})), truth)

    def test_cover_requires_distinct_apps_and_fresh_uninterrupted_overlap(self):
        def sample_pair(stamp, streak):
            def actor(pid, active):
                return dict(mode='frame_foreign', pid=pid, sequence=1, ready=True, writes=[],
                            cover=dict(bundle=f'example.{pid}', window=pid+90, opaque=True, epoch=1,
                                       sample=stamp, streak=streak),
                            visual=dict(display_count=1, window=[12, 34, 560, 412], button=[20, 40, 12, 12],
                                        changed=False, active=active, full_cover=not active,
                                        partial_covers=int(not active), visible=active))
            return actor(110, False), actor(112, True)
        self.assertIsNone(cover_sample(*sample_pair(1, 2)))
        before = cover_sample(*sample_pair(2, 3))
        self.assertIsNone(cover_sample(*sample_pair(2, 4), before))
        self.assertIsNone(cover_sample(*sample_pair(3, 4), before, after=3.01))
        self.assertEqual(cover_sample(*sample_pair(4, 6), before, after=3)['streak'], 6)
        a, b = sample_pair(4, 7)
        for state in (a, b):
            state['visual']['button'][0] += 1
        with self.assertRaises(AssertionError):
            cover_sample(a, b, before)
        a, b = sample_pair(4, 7)
        a['visual'].update(revision=0, overlay=False)
        original = copy.deepcopy(a)
        self.assertIsNotNone(cover_sample(a, b, original=original))
        original['cover']['window'] += 1
        with self.assertRaises(AssertionError):
            cover_sample(a, b, original=original)
        for field, value in (('pid', 112), ('mode', 'frame'), ('sequence', 2), ('writes', [137])):
            a, b = sample_pair(4, 7)
            a[field] = value
            with self.subTest(field=field), self.assertRaises(AssertionError):
                cover_sample(a, b, before)
        for section, changes in [('cover', dict(bundle='example.112')), ('cover', dict(window=202)),
                                 ('cover', dict(opaque=False)), ('cover', dict(epoch=2)),
                                 ('cover', dict(streak=3)), ('visual', dict(active=True)),
                                 ('visual', dict(window=[13, 34, 560, 412])), ('visual', dict(full_cover=False))]:
            a, b = sample_pair(4, 7)
            a[section].update(changes)
            with self.subTest(changes=changes), self.assertRaises(AssertionError):
                cover_sample(a, b, before)

    def test_g07_patch_cannot_substitute_window_motion_or_occlusion(self):
        before = {'window': [80, 120, 540, 418], 'button': [240, 300, 125, 30],
                  'overlay': False, 'changed': False, 'revision': 0}
        after = dict(before, changed=True, revision=1)
        check_visual_change('frame_patch', before, after)
        for field, value in [('overlay', True), ('changed', False), ('revision', 0), ('window', [109, 103, 540, 418])]:
            with self.subTest(field=field), self.assertRaises(AssertionError):
                check_visual_change('frame_patch', before, dict(after, **{field: value}))


if __name__ == '__main__':
    unittest.main()
