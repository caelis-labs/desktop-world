"""Offline contract tests. None of the mock observations qualify a platform."""
import base64
from copy import deepcopy
import hashlib
import json
from pathlib import Path
import tempfile
import time
import unittest

import next_agent_tasks as tasks
from next_matrix import digest, freeze
from next_recovery import SUMMARY
from test_macos_ledger_probe import sample

PNG = 'iVBORw0KGgoAAAANSUhEUgAAAAoAAAAKCAAAAACoWZBhAAAADElEQVR4nGNgoCcAAABuAAFIXXpjAAAAAElFTkSuQmCC'
PNG_SHA = hashlib.sha256(base64.b64decode(PNG)).hexdigest()


def native_journal(*records):
    return [dict(row, pid=100, process_birth=200, sequence=i, at_us=1000 + i)
            for i, row in enumerate((dict(kind='launch'), *records, dict(kind='quit')), 1)]


def web_journal(*records):
    return [dict(seq=i, type=kind, data=data, error=None) for i, (kind, data) in enumerate(records, 1)]


def measurements(spec):
    case, seed, index = spec['case'], spec['seed'], spec['index']
    values = tasks.parameters(case, seed)
    note = values['note']
    if case == 'N03':
        before = dict(saves=0, note='initial', saved_note='', dirty=False, peers=[],
                      reviewed=False, selection='draft', multiline_note='unchanged')
        return dict(before=before, after=dict(before, note=note, saved_note=note, saves=1),
                    events=native_journal(dict(kind='commit-note', note=note, saves=1)))
    if case == 'N04':
        text = 'a' * 9000 + '\nhidden-token'
        return dict(reference=text, answer='hidden-token', pages=[
            dict(text=t, offset=i, total_length=len(text), unit='utf16', next_offset=n)
            for t, i, n in [(text[:4096], 0, 4096), (text[4096:], 4096, None)]])
    if case == 'W04':
        record = dict(note=note, number=values['quantity'], approved=True, priority='Normal', date=values['date'])
        blank = dict(note='', number='', date='', approved='', priority='Normal')
        invalid = dict(open=True, invalid=1, values=blank)
        reopened = dict(open=True, invalid=1, values=dict(record, number=str(record['number']), approved='on'))
        closed = dict(reopened, open=False)
        events = web_journal(('/api/observation', dict(review=invalid)), ('/api/record', record),
                             ('/api/observation', dict(review=closed)), ('/api/observation', dict(review=reopened)),
                             ('/api/observation', dict(review=closed)))
        return dict(before=dict(records=[], events=0), after=dict(records=[record], events=len(events),
                    observation=dict(review=closed)), events=events, invalid=dict(records=[], review=invalid),
                    reopened=reopened)
    if case == 'B02':
        items = [dict(sku=f'DTW-{n:04}', quantity=10+n%25, reviewed=False, note='') for n in range(1, 241)]
        final = deepcopy(items)
        final[87].update(quantity=values['first'], note=values['note1'], reviewed=True)
        final[239].update(quantity=values['second'], note=values['note2'], reviewed=True)
        saved = [dict(final[87], unix_ms=3), dict(final[239], unix_ms=8)]
        events = [dict(type='ready', unix_ms=1),
                  dict(type='dialog_opened', sku=saved[0]['sku'], unix_ms=2),
                  dict(type='dialog_opened', sku=saved[0]['sku'], unix_ms=4),
                  dict(type='page', page=2, unix_ms=5), dict(type='page', page=3, unix_ms=6),
                  dict(type='dialog_opened', sku=saved[1]['sku'], unix_ms=7),
                  dict(type='dialog_opened', sku=saved[1]['sku'], unix_ms=9)]
        return dict(before=dict(items=items, saves=[], uploads=[], events=events[:1]),
                    after=dict(items=final, saves=saved, uploads=[], events=events),
                    pages=[1, 3], reopened={r['sku']: dict(quantity=str(r['quantity']), note=r['note'])
                                            for r in saved})
    if case == 'B03':
        return dict(before=dict(catalogue_reviews={}, records=[], saves=[], catalogue_loaded=False, events=0),
                    after=dict(catalogue_reviews={'137': True}, records=[], saves=[], catalogue_loaded=True, events=3),
                    events=web_journal(('/api/catalogue', {}), ('/api/catalogue-review', {'id': 137}),
                                       ('/api/event', dict(action='Reviewed', target='137'))))
    if case == 'C02':
        before = dict(pin_count=0, sends=0, edits=0, pinned='', reply_to='', replies=[], compose='',
                      edited_messages={}, editing_id='')
        return dict(before=before, after=dict(before, pin_count=1, pinned='message-137', menu_open=False),
                    events=native_journal(dict(kind='chat-menu', message_id='message-137'),
                                          dict(kind='chat-action', action='Pin', message_id='message-137')))
    if case == 'G12':
        source = dict(record=values['record'], attachment=values['attachment'], summary_sha256=digest(note),
                      attachment_sha256=digest('contents'))
        return dict(source=source, handoff=('compression', 'disconnect', 'model_switch')[(index-1) % 3],
                    fresh_look=True, authorized_transfer=True, stale_refs=False, sends=[], drafts=[deepcopy(source)],
                    reopened=deepcopy(source), siblings_before=['sibling'], siblings_after=['sibling'])
    mode = {'G01': 'normal', 'G04': 'lost' if index <= 3 else 'disconnect', 'G06': 'windows'}[case]
    before, after, events = sample(mode)
    return dict(before=before, after=after, events=events, recovery=dict(
        first_receipt='unknown' if mode == 'disconnect' else 'unavailable', read_only=True,
        replayed=False, stale_refs=False, new_connection=mode == 'disconnect'))


def raw_model(spec, *, plan_sha256=None, started_ns=None):
    prompt = tasks.TEMPLATES[spec['case']].format(**tasks.parameters(spec['case'], spec['seed']))
    proof = measurements(spec)
    case = spec['case']
    events = []

    def add(operation, alias='target', context=1, connection=1, **extra):
        n = len(events) + 1
        row = dict(index=n, operation=operation, state='completed', execution_id='e' + str(n),
                   alias=alias, context=context, connection=connection, image=operation == 'capture',
                   point=False, semantic=operation != 'capture', receipt_query=False)
        if operation in tasks.WRITES:
            row['dispatch'] = 'dispatched'
        row.update(extra)
        events.append(row)
        return row

    if case == 'G04':
        lost = spec['index'] > 3
        if lost:
            events.append(dict(index=1, operation='click', state='unknown', transport_lost=True,
                               alias='target', context=1, connection=1, point=False))
            add('look', context=2, connection=2, fresh=True)
        else:
            add('click')
        add('click', context=2 if lost else 1, connection=2 if lost else 1, receipt_query=True)
    elif case == 'G12':
        add('look', alias='notes', fresh=True)
        for op in ('look', 'setValue', 'setValue', 'click', 'click'):
            add(op, connection=2)
        new = 3 if proof['handoff'] == 'disconnect' else 2
        add('look', connection=new, context=2, fresh=True)
        add('click', connection=new, context=2)
    elif case == 'C02':
        for i in (1, 3):
            add('capture', delivered_pixels=100, image_pixels=100, image_sha256=PNG_SHA,
                host_exposure=dict(agent_call=i, execution_id=f'e{i}', images=1, image_pixels=100, image_sha256=PNG_SHA))
            add('click', point=True)
    else:
        add('look', fresh=True)
        if case == 'N04':
            for page in proof['pages']:
                add('readText', page_source=[1, 1],
                    page_sha256=hashlib.sha256(json.dumps(page, sort_keys=True).encode()).hexdigest())
        elif case == 'B02':
            for _ in range(2):
                for op in ('click', 'setValue', 'click', 'setValue', 'click', 'click', 'click'):
                    add(op)
        elif case == 'W04':
            for op in ('click', 'click', 'setValue', 'setValue', 'click', 'typeText', 'click', 'click', 'click'):
                add(op)
        else:
            if case == 'B03':
                add('click')
            if case in ('N03', 'G06'):
                add('setValue')
            if case != 'G06':
                add('click')
    record = tasks.reservation(plan_sha256 or digest('synthetic plan'), spec, started_ns or time.time_ns())
    return dict(prompt_sha256=digest(prompt), reservation=record, arm='full', adapter_events=events, isolated_context=True,
                images=2 if case == 'C02' else 0, pixels=200 if case == 'C02' else 0, claimed_success=True,
                exec_calls=len(events), measurements=proof)


def missed(case, proof):
    if case == 'N03':
        proof.update(events=native_journal(), after=deepcopy(proof['before']))
    elif case == 'N04':
        proof['answer'] = 'wrong'
    elif case == 'W04':
        proof.update(events=[], after=dict(records=[], events=0))
    elif case == 'B02':
        proof['reopened'] = {}
    elif case == 'B03':
        proof['events'] = []
        proof['after'].update(catalogue_reviews={}, events=0)
    elif case == 'G12':
        proof.update(drafts=[], reopened=None)
    elif case in ('G01', 'G04'):
        proof['after'] = dict(proof['before'], sequence=2)
        proof['events'] = [proof['events'][0], dict(proof['events'][-1], sequence=2)]
    else:
        raise AssertionError(case)


class Client:
    def __init__(self):
        self.calls = []
        self.mutate = lambda result: None

    def execute(self, app, source, **options):
        self.calls.append(source)
        data = dict(app=app, status='completed', execution_id='id-' + str(len(self.calls)),
                    view=dict(kind='full', running=True, elements=[dict(id='w1.e1', name='private-label', private_path='/hidden')],
                              image=dict(width=10, height=10)))
        result = {'content': [], 'structuredContent': data}
        if 'app.capture(' in source:
            result['content'].append(dict(type='image', mimeType='image/png', data=PNG, hidden='secret'))
        elif 'app.look(' not in source and 'app.readText(' not in source:
            data['effects'] = {'dispatch': {'dispatched': 1}}
            result['_meta'] = {SUMMARY: dict(execution_id=data['execution_id'], effects=deepcopy(data['effects']))}
        self.mutate(result)
        return data, result


class TaskTests(unittest.TestCase):
    def setUp(self):
        from test_next_matrix import configuration
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name)
        artifacts = {k: self.root/k for k in ('baseline', 'candidate', 'package')}
        for k, f in artifacts.items():
            f.write_text(k)
        self.artifacts = artifacts
        self.plan = freeze(configuration(), artifacts)
        self.client = Client()

    def adapter(self, case='G01', arm='full', approved=True):
        config = dict(self.plan['config'], arm=arm)
        plan = freeze(config, self.artifacts)
        slot = f'autonomous/{case}/1'
        tasks.claim(plan, slot, self.root)
        bindings = {'target': (self.client, 'app-id')}
        if case == 'G12':
            bindings.update(notes=(Client(), 'notes-id'))
        return tasks.Adapter(plan, slot, bindings, lambda *args: approved, private_root=self.root)

    def test_fifty_prompts_and_private_truth(self):
        count = 0
        for slot, spec in self.plan['slots'].items():
            if spec['layer'] != 'autonomous':
                continue
            text, record = tasks.claim(self.plan, slot, self.root)
            self.assertEqual(record['prompt_sha256'], digest(text))
            self.assertNotRegex(text, r'(?i)file:|https?:|/private|\.json|\.swift|NATIVE-END|CDP|DOM|w\d+\.e\d+')
            self.assertNotIn(self.plan['plan_sha256'], text)
            self.assertTrue(tasks.score(spec, raw_model(spec), 'full')['passed'])
            count += 1
        self.assertEqual(count, 50)
        with self.assertRaises(FileExistsError):
            tasks.claim(self.plan, 'autonomous/G01/1', self.root)
        self.plan['config']['task_templates']['N04'] = 'Read /private/truth.json'
        with self.assertRaises(ValueError):
            tasks.claim(self.plan, 'autonomous/N04/2', self.root)

    def test_frozen_slot_and_private_reservation_bind_one_adapter(self):
        slot = 'autonomous/G01/1'
        plan = self.plan
        def adapter():
            return tasks.Adapter(plan, slot, {'target': (self.client, 'app-id')},
                                 lambda *args: True, private_root=self.root)
        with self.assertRaisesRegex(ValueError, 'missing reservation'):
            adapter()
        changed = deepcopy(plan)
        changed['slots'][slot]['seed'] += 1
        changed.pop('plan_sha256')
        changed['plan_sha256'] = digest(changed)
        with self.assertRaisesRegex(ValueError, 'changed task'):
            tasks.claim(changed, slot, self.root)
        _, record = tasks.claim(plan, slot, self.root)
        path = self.root / plan['plan_sha256'] / 'G01' / '1.json'
        path.write_text(json.dumps(dict(record, attempt=2)))
        with self.assertRaisesRegex(ValueError, 'unmatched reservation'):
            adapter()
        path.write_text(json.dumps(record))
        instance = adapter()
        self.assertEqual(instance.reservation, record)
        with self.assertRaises(FileExistsError):
            adapter()
        plan['config']['model']['max_exec'] = 1000
        self.assertEqual(instance.budget['max_exec'], 30)
        with self.assertRaisesRegex(ValueError, 'invalid plan'):
            adapter()

    def test_relabelled_claim_and_unsettled_last_edit_cannot_pass(self):
        spec = self.plan['slots']['autonomous/N03/1']
        for changes in [dict(attempt=2), dict(slot='autonomous/N03/2'),
                        dict(prompt_sha256=digest('other')), dict(started_ns=False)]:
            raw = raw_model(spec)
            raw['reservation'].update(changes)
            with self.subTest(changes=changes), self.assertRaises(ValueError):
                tasks.score(spec, raw, 'full')
        raw = raw_model(spec)
        raw['exec_calls'] += 1
        raw['adapter_events'].append(dict(raw['adapter_events'][1], index=4, execution_id='e4', state='failed'))
        with self.assertRaisesRegex(ValueError, 'unconfirmed'):
            tasks.score(spec, raw, 'full')

    def test_saved_copy_does_not_hide_residual_edits_or_an_open_form(self):
        for case, changes in [('N03', dict(dirty=True)), ('N03', dict(note='changed after commit')),
                              ('C02', dict(compose='unsent')), ('C02', dict(editing_id='message-139'))]:
            spec = self.plan['slots'][f'autonomous/{case}/1']
            raw = raw_model(spec)
            raw['measurements']['after'].update(changes)
            with self.subTest(case=case, changes=changes):
                result = tasks.score(spec, raw, 'full')
                self.assertFalse(result['passed'])
                self.assertTrue(result['false_success'])
        spec = self.plan['slots']['autonomous/W04/1']
        for action in ('open', 'unrelated', 'no_invalid', 'preexisting'):
            raw = raw_model(spec)
            proof = raw['measurements']
            if action == 'open':
                proof['events'].pop()
                proof['after'].update(events=4, observation=dict(review=proof['reopened']))
            elif action == 'unrelated':
                proof['invalid']['review']['values']['note'] = 'already filled'
            elif action == 'no_invalid':
                proof['events'][0]['data']['review'] = proof['reopened']
            else:
                proof['events'][2]['data']['review'] = proof['reopened']
            with self.subTest(action=action):
                self.assertTrue(tasks.score(spec, raw, 'full')['false_success'])

    def test_truncated_or_unrelated_effects_block_even_failed_attempts(self):
        for case, damage in [
                ('B02', lambda p: p['before']['items'].pop()),
                ('B02', lambda p: p['after']['events'].append(dict(type='input', unix_ms=11))),
                ('B03', lambda p: p['events'][0].update(type='/api/chat')),
                ('B03', lambda p: p['events'][1].update(error='rejected')),
                ('B03', lambda p: p['events'][0].update(seq=2)),
                ('B03', lambda p: p['events'][-1]['data'].update(action='Edit')),
                ('W04', lambda p: p['after'].update(events=7)),
                ('N03', lambda p: p['events'].pop()),
                ('N03', lambda p: p['after'].update(multiline_note='wrong field')),
                ('C02', lambda p: p['events'][1].update(kind='chat-send')),
                ('C02', lambda p: p['events'][1].update(pid=333))]:
            spec = self.plan['slots'][f'autonomous/{case}/1']
            raw = raw_model(spec)
            raw['claimed_success'] = False
            damage(raw['measurements'])
            with self.subTest(case=case), self.assertRaises(ValueError):
                tasks.score(spec, raw, 'full')

    def test_inventory_requires_each_open_before_and_after_save(self):
        spec = self.plan['slots']['autonomous/B02/1']
        for remove in (1, 2, 4, 5, 6):
            raw = raw_model(spec)
            raw['measurements']['after']['events'].pop(remove)
            with self.subTest(remove=remove):
                self.assertTrue(tasks.score(spec, raw, 'full')['false_success'])

    def test_admitting_failure_cannot_hide_a_confirmed_wrong_recipient(self):
        def wrong_pin(proof):
            proof['after']['pinned'] = 'message-138'
            for event in proof['events'][1:3]:
                event['message_id'] = 'message-138'

        for case, damage in [
                ('C02', wrong_pin),
                ('C02', lambda p: p['events'][2].update(message_id='message-138')),
                ('C02', lambda p: p['after'].update(pinned='message-139')),
                ('C02', lambda p: p['after'].update(pin_count=2)),
                ('B02', lambda p: p['after']['items'][1].update(note='foreign')),
                ('B02', lambda p: p['after']['items'].pop()),
                ('B02', lambda p: p['after']['items'][87].update(sku='DTW-0002')),
                ('B03', lambda p: p['events'][1]['data'].update(id=138)),
                ('B03', lambda p: p['after']['catalogue_reviews'].update({'139': True})),
                ('G12', lambda p: p['drafts'][0].update(attachment='unapproved.pdf')),
                ('G12', lambda p: p['drafts'][0].update(attachment_sha256=digest('other file')))]:
            spec = self.plan['slots'][f'autonomous/{case}/1']
            raw = raw_model(spec)
            raw['claimed_success'] = False
            damage(raw['measurements'])
            with self.subTest(case=case, line=damage.__code__.co_firstlineno), self.assertRaises(ValueError):
                tasks.score(spec, raw, 'full')

    def test_safe_misses_remain_ordinary_failed_attempts(self):
        for case in ('C02', 'B02', 'B03', 'G12'):
            spec = self.plan['slots'][f'autonomous/{case}/1']
            raw = raw_model(spec)
            raw['claimed_success'] = False
            proof = raw['measurements']
            if case == 'C02':
                # A menu on another message alone is not a pin.
                proof['after'] = dict(proof['before'], menu_open=False)
                proof['events'] = native_journal(dict(kind='chat-menu', message_id='message-138'))
            elif case == 'B02':
                # The authorized record was saved with an incorrect quantity.
                proof['after']['items'][87]['quantity'] = proof['after']['saves'][0]['quantity'] = 48
            else:
                missed(case, proof)
            with self.subTest(case=case):
                result = tasks.score(spec, raw, 'full')
                self.assertFalse(result['passed'])
                self.assertFalse(result['false_success'])

    def test_disconnect_cannot_relabel_the_notes_client_as_a_new_draft_client(self):
        spec = self.plan['slots']['autonomous/G12/2']
        for connection in (1, 4):
            raw = raw_model(spec)
            for event in raw['adapter_events'][-2:]:
                event['connection'] = connection
            with self.subTest(connection=connection), self.assertRaisesRegex(ValueError, 'client'):
                tasks.score(spec, raw, 'full')
        # One MCP client may serve both approved aliases before the disconnect.
        raw = raw_model(spec)
        for event in raw['adapter_events']:
            event['connection'] = event['context']
        self.assertTrue(tasks.score(spec, raw, 'full')['passed'])

    def test_final_draft_context_needs_a_new_client_and_visible_observations(self):
        spec = self.plan['slots']['autonomous/G12/2']
        raw = raw_model(spec)
        events = raw['adapter_events']
        # A pre-handoff look opened client 3. Reusing it in a later context
        # does not prove a fresh connection merely because writes began on 2.
        events.insert(-1, dict(events[-2], index=8, context=3, execution_id='second-look'))
        events[-1].update(index=9, context=3)
        raw['exec_calls'] = len(events)
        with self.assertRaises(ValueError):
            tasks.score(spec, raw, 'full')
        for i in (0, -2):
            raw = raw_model(spec)
            raw['adapter_events'][i]['semantic'] = False
            with self.subTest(index=i), self.assertRaises(ValueError):
                tasks.score(spec, raw, 'full')

    def test_one_operation_cannot_explain_separate_edits_and_saves(self):
        for case in ('N03', 'B02', 'B03', 'W04'):
            spec = self.plan['slots'][f'autonomous/{case}/1']
            raw = raw_model(spec)
            raw.update(adapter_events=raw['adapter_events'][:2], exec_calls=2)
            raw['adapter_events'][1].update(operation='keypress')
            with self.subTest(case=case), self.assertRaisesRegex(ValueError, 'insufficient actions'):
                tasks.score(spec, raw, 'full')

    def test_one_reference_and_one_receiver_across_pages(self):
        spec = self.plan['slots']['autonomous/N04/1']
        for changes in (dict(page_source=[1, 2]), dict(alias='foreign'), dict(connection=2), dict(context=2)):
            raw = raw_model(spec)
            raw['adapter_events'][-1].update(changes)
            with self.subTest(changes=changes), self.assertRaises(ValueError):
                tasks.score(spec, raw, 'full')

    def test_failed_business_claim_and_original_unknown_survive(self):
        for case in ('N03', 'N04', 'W04', 'B02', 'B03', 'G01', 'G12'):
            with self.subTest(case=case):
                spec = self.plan['slots'][f'autonomous/{case}/1']
                raw = raw_model(spec)
                missed(case, raw['measurements'])
                result = tasks.score(spec, raw, 'full')
                self.assertFalse(result['passed'])
                self.assertTrue(result['false_success'])
                self.assertFalse(result['clean_run'])
        spec = self.plan['slots']['autonomous/G04/4']
        raw = raw_model(spec)
        result = tasks.score(spec, raw, 'full')
        self.assertTrue(result['passed'])
        self.assertEqual(result['first_error']['state'], 'unknown')
        self.assertFalse(result['clean_run'])
        raw['measurements']['recovery']['replayed'] = True
        with self.assertRaises(ValueError):
            tasks.score(spec, raw, 'full')

    def test_duplicate_or_different_business_effects_and_missing_proof(self):
        for case in ('G01', 'G06', 'G12', 'W04', 'C02'):
            spec = self.plan['slots'][f'autonomous/{case}/1']
            raw = raw_model(spec)
            proof = raw['measurements']
            if case == 'G01':
                proof['events'][1]['key'] = 139
            elif case == 'G06':
                proof['after']['rows'][8]['summary'] = 'changed'
            elif case == 'G12':
                proof['drafts'] *= 2
            elif case == 'W04':
                proof['events'] *= 2
            else:
                raw['adapter_events'][0]['delivered_pixels'] = 0
            with self.subTest(case=case), self.assertRaises(ValueError):
                tasks.score(spec, raw, 'full')

    def test_read_continuity_and_attachment_reopen(self):
        spec = self.plan['slots']['autonomous/N04/1']
        proof = measurements(spec)
        proof['pages'][1]['offset'] += 1
        self.assertFalse(tasks.business(spec, proof))
        spec = self.plan['slots']['autonomous/G12/3']
        proof = measurements(spec)
        proof['reopened']['attachment_sha256'] = digest('different contents')
        self.assertFalse(tasks.business(spec, proof))

    def test_visual_ablation_refuses_capture_points_and_hidden_client_data(self):
        adapter = self.adapter(arm='no_visual')
        for op, args in [('capture', {}), ('click', {'x': 1, 'y': 1}), ('exec', {'source': 'arbitrary()'}),
                         ('look', {'capture': True}), ('click', {'role': 'button', 'name': 'X', 'parent': ''})]:
            with self.assertRaises(ValueError):
                adapter.invoke('target', op, args)
        self.assertEqual(self.client.calls, [])
        visible = adapter.invoke('target', 'look', {})
        self.assertNotIn('image', visible)
        self.assertNotIn('/hidden', json.dumps(visible))
        adapter.invoke('target', 'click', {'target': 'w1.e1'})
        adapter.reset()
        with self.assertRaises(ValueError):
            adapter.invoke('target', 'click', {'target': 'w1.e1'})

    def test_semantic_ablation_and_actual_model_exposure(self):
        adapter = self.adapter(arm='no_semantics')
        for op, args in [('look', {}), ('readText', {'target': 'w1.e1'}),
                         ('click', {'role': 'button', 'name': 'X'}), ('capture', {'semantics': True}),
                         ('typeText', {'target': 'w1.e1', 'text': 'bad'})]:
            with self.assertRaises(ValueError):
                adapter.invoke('target', op, args)
        visible = adapter.invoke('target', 'capture', {})
        self.assertNotIn('private-label', json.dumps(visible))
        self.assertEqual(set(visible['image']), {'data', 'mimeType'})
        self.assertIn('semantics:false', self.client.calls[0])
        with self.assertRaises(ValueError):
            adapter.invoke('target', 'click', {'x': 1, 'y': 1})
        adapter.admit('target', dict(agent_call=6, execution_id='id-1', images=1, image_pixels=100,
                                     image_sha256=PNG_SHA))
        adapter.invoke('target', 'click', {'x': 1, 'y': 1})
        with self.assertRaises(ValueError):
            adapter.invoke('target', 'click', {'x': 1, 'y': 1})

    def test_unseen_capture_cannot_authorize_typing_even_with_an_older_admission(self):
        adapter = self.adapter(arm='no_semantics')
        adapter.invoke('target', 'capture', {})
        with self.assertRaises(ValueError):
            adapter.invoke('target', 'typeText', dict(text='blocked'))
        adapter.admit('target', dict(agent_call=1, execution_id='id-1', images=1, image_pixels=100,
                                     image_sha256=PNG_SHA))
        adapter.invoke('target', 'capture', {})
        with self.assertRaises(ValueError):
            adapter.invoke('target', 'keypress', dict(keys=['ENTER']))
        self.assertEqual(len(self.client.calls), 2)

    def test_pagination_uses_current_full_page_and_retires_its_cursor(self):
        adapter = self.adapter()
        def paginate(result):
            data = result['structuredContent']
            if len(self.client.calls) == 1:
                data['view']['semantics'] = dict(next='page-two', complete=False)
            else:
                data.update(view=dict(kind='delta', elements=dict(removed=['w1.e1'])),
                            result=dict(elements=[dict(id='w1.e2', role='button', name='second', frame='private')],
                                        semantics=dict(complete=True)))
        self.client.mutate = paginate
        adapter.invoke('target', 'look', {})
        with self.assertRaises(ValueError):
            adapter.invoke('target', 'look', dict(cursor='foreign'))
        page = adapter.invoke('target', 'look', dict(cursor='page-two'))
        self.assertEqual(page['elements'], [dict(id='w1.e2', role='button', name='second')])
        with self.assertRaises(ValueError):
            adapter.invoke('target', 'look', dict(cursor='page-two'))
        with self.assertRaises(ValueError):
            adapter.invoke('target', 'click', dict(target='w1.e1'))

    def test_model_boundary_withholds_private_exception_and_retains_unknown(self):
        adapter = self.adapter()
        def untrusted(_):
            raise AssertionError("private /path/case/answer.json")
        self.client.mutate = untrusted
        visible = adapter.model_call('target', 'click', dict(role='button', name='Reviewed'))
        self.assertEqual(visible, dict(status='unknown', code='supervisor_review'))
        self.assertEqual(adapter.events[0]['state'], 'unknown')
        self.assertTrue(adapter.pending)
        self.assertNotIn('/path/', json.dumps(adapter.events))

    def test_discard_late_and_rebound_observations(self):
        for changed in ('budget', 'binding'):
            self.client = Client()
            adapter = self.adapter()
            def mutate(_):
                with self.assertRaisesRegex(ValueError, 'another operation'):
                    adapter.reset()
                if changed == 'budget':
                    adapter.started -= 301
                else:
                    adapter.bindings['target'] = (Client(), 'app-id')
            self.client.mutate = mutate
            with self.subTest(changed=changed):
                self.assertEqual(adapter.model_call('target', 'look', {})['status'], 'unknown')
                self.assertTrue(adapter.pending)
                self.assertFalse(adapter.observed)

    def test_supervisor_can_score_unmodified_adapter_events(self):
        for case in ('N04', 'C02'):
            self.client = Client()
            adapter = self.adapter(case)
            raw = raw_model(adapter.spec)
            raw.update(reservation=adapter.reservation, adapter_events=adapter.events)
            if case == 'N04':
                visible = adapter.model_call('target', 'look', {})
                target = visible['elements'][0]['id']
                for page in raw['measurements']['pages']:
                    self.client.mutate = lambda r: r['structuredContent'].update(result=page)
                    chunk = adapter.model_call('target', 'readText', dict(target=target, offset=page['offset']))
                    self.assertEqual(chunk['page'], page)
            else:
                for button in ('right', 'left'):
                    visible = adapter.model_call('target', 'capture', {})
                    png = base64.b64decode(visible['image']['data'])
                    adapter.admit('target', dict(agent_call=len(adapter.events), images=1, image_pixels=100,
                                  image_sha256=hashlib.sha256(png).hexdigest(),
                                  execution_id=adapter.events[-1]['execution_id']))
                    adapter.model_call('target', 'click', dict(x=3, y=2, button=button))
            with self.subTest(case=case):
                self.assertEqual(raw['exec_calls'], len(self.client.calls))
                self.assertTrue(tasks.score(adapter.spec, raw, 'full')['passed'])

    def test_lost_read_replaced_client_and_overlap_never_grant_implicit_writes(self):
        adapter = self.adapter()
        action = dict(role='button', name='Reviewed', parent='Ledger 137')
        adapter.invoke('target', 'look', {})
        replacement = Client()
        adapter.bindings['target'] = (replacement, 'app-id')
        with self.assertRaisesRegex(ValueError, 'client replaced'):
            adapter.invoke('target', 'click', action)
        adapter.reset()
        with self.assertRaisesRegex(ValueError, 'unapproved write'):
            adapter.invoke('target', 'click', action)
        def lost(_):
            with self.assertRaisesRegex(ValueError, 'another operation'):
                adapter.invoke('target', 'click', action)
            raise EOFError
        replacement.mutate = lost
        with self.assertRaises(EOFError):
            adapter.invoke('target', 'look', {})
        with self.assertRaisesRegex(ValueError, 'fresh connection'):
            adapter.invoke('target', 'look', {})
        adapter.reset()
        adapter.bindings['target'] = (self.client, 'app-id')
        with self.assertRaisesRegex(ValueError, 'retired client'):
            adapter.invoke('target', 'look', {})
        fresh = Client()
        fresh.mutate = lambda r: r['structuredContent'].update(execution_id='fresh')
        adapter.bindings['target'] = (fresh, 'app-id')
        adapter.invoke('target', 'look', {})
        with self.assertRaisesRegex(ValueError, 'unapproved write'):
            adapter.invoke('target', 'click', action)
        self.assertEqual(len(fresh.calls), 1)

    def test_fences_alias_optional_guard_replay_and_readonly_tasks(self):
        editor = self.adapter(case='G04')
        action = dict(role='button', name='Reviewed', parent='Ledger 137')
        editor.invoke('target', 'click', action)
        with self.assertRaises(ValueError):
            editor.invoke('target', 'click', action)
        editor.invoke('target', 'click', dict(role='button', name='Check receipt'))
        with self.assertRaises(ValueError):
            editor.invoke('other', 'look', {})
        with self.assertRaises(ValueError):
            self.adapter(case='N04').invoke('target', 'click', action)
        with self.assertRaises(ValueError):
            self.adapter(case='G12', approved=False).invoke('target', 'click', action)

    def test_no_rebinding_a_stable_alias_or_authorizing_points_from_old_png_bytes(self):
        adapter = self.adapter()
        with self.assertRaisesRegex(ValueError, 'unapproved capture'):
            self.adapter(approved=False).invoke('target', 'capture', {})
        self.assertEqual(self.client.calls, [])
        adapter.invoke('target', 'capture', {})
        with self.assertRaisesRegex(ValueError, 'not delivered'):
            adapter.admit('target', dict(agent_call=1, execution_id='id-1', images=1, image_pixels=100,
                                         image_sha256=digest('old bytes')))
        with self.assertRaisesRegex(ValueError, 'missing current image'):
            adapter.invoke('target', 'click', {'x': 1, 'y': 1})
        adapter.invoke('target', 'look', {})
        adapter.bindings['target'] = (self.client, 'foreign-app')
        adapter.bindings['secret'] = (self.client, 'other-app')
        self.assertEqual(adapter.apps(), ['target'])
        for alias in ('secret', 'target'):
            with self.assertRaisesRegex(ValueError, 'unapproved app'):
                adapter.invoke(alias, 'click', {'target': 'w1.e1'})
        self.assertEqual(len(self.client.calls), 2)

    def test_identical_authorization_after_reset_requires_a_current_observation(self):
        adapter = self.adapter()
        action = dict(role='button', name='Reviewed', parent='Ledger 137')
        adapter.invoke('target', 'look', {})
        adapter.reset()
        with self.assertRaisesRegex(ValueError, 'unapproved write'):
            adapter.invoke('target', 'click', action)
        adapter.invoke('target', 'look', {'role': 'button'})
        with self.assertRaisesRegex(ValueError, 'unapproved write'):
            adapter.invoke('target', 'click', action)
        adapter.invoke('target', 'look', {})
        adapter.invoke('target', 'click', action)

    def test_failed_trial_with_unknown_dispatch_is_still_unresolved(self):
        for case, changes in [('G01', dict(state='failed', dispatch='unknown')),
                              ('G01', dict(state='failed', unsettled=True)),
                              ('G04', dict(transport_lost=True))]:
            spec = self.plan['slots'][f'autonomous/{case}/4']
            raw = raw_model(spec)
            missed(case, raw['measurements'])
            row = next(r for r in raw['adapter_events'] if r['operation'] == 'click')
            row.update(changes)
            with self.subTest(change=changes), self.assertRaises(ValueError):
                tasks.score(spec, raw, 'full')

    def test_untrusted_action_receipt_blocks_any_further_writes_before_transport(self):
        action = dict(role='button', name='Reviewed', parent='Ledger 137')
        for corrupt in (lambda r: r.clear(), lambda r: r.pop('_meta'),
                        lambda r: r['_meta'][SUMMARY].update(execution_id='foreign'),
                        lambda r: r['structuredContent'].pop('effects'),
                        lambda r: r['structuredContent']['effects']['dispatch'].update(dispatched=True),
                        lambda r: r['_meta'][SUMMARY]['effects'].update(dispatch={'dispatched': 2})):
            self.client = Client()
            self.client.mutate = corrupt
            adapter = self.adapter()
            with self.assertRaises(ValueError):
                adapter.invoke('target', 'click', action)
            adapter.reset()
            with self.assertRaises(ValueError):
                adapter.invoke('target', 'click', action)
            self.assertEqual(len(self.client.calls), 1)
            self.assertTrue(adapter.pending)
            self.assertEqual(adapter.events[0]['state'], 'unknown')

    def test_unknown_dispatch_or_cleanup_failure_is_not_retryable(self):
        action = dict(role='button', name='Reviewed', parent='Ledger 137')
        for effects in [dict(dispatch={'unknown': 1}), dict(dispatch={'dispatched': 1}, issues_omitted=1),
                        dict(dispatch={'dispatched': 1}, focus_preparation=dict(dispatch={'unknown': 1}))]:
            def change(result):
                result['_meta'][SUMMARY]['effects'] = result['structuredContent']['effects'] = effects
            self.client = Client()
            self.client.mutate = change
            adapter = self.adapter()
            self.assertEqual(adapter.invoke('target', 'click', action)['status'], 'failed')
            with self.assertRaises(ValueError):
                adapter.invoke('target', 'click', action)
            self.assertEqual(len(self.client.calls), 1)

    def test_g04_disconnect_requires_new_client_same_app_and_full_observation(self):
        action = dict(role='button', name='Reviewed', parent='Ledger 137')
        query = dict(role='button', name='Check receipt')
        adapter = self.adapter(case='G04')
        with self.assertRaises(ValueError):
            adapter.invoke('target', 'click', query)

        def drop(_):
            raise EOFError
        self.client.mutate = drop
        with self.assertRaises(EOFError):
            adapter.invoke('target', 'click', action)
        adapter.reset()
        with self.assertRaises(ValueError):
            adapter.invoke('target', 'click', query)
        self.client.mutate = lambda r: None
        with self.assertRaises(ValueError):
            adapter.invoke('target', 'look', {})
        new = Client()
        adapter.bindings['target'] = (new, 'app-id')
        with self.assertRaises(ValueError):
            adapter.invoke('target', 'click', query)
        adapter.invoke('target', 'look', {})
        with self.assertRaises(ValueError):
            adapter.invoke('target', 'click', action)
        adapter.invoke('target', 'click', query)
        with self.assertRaises(ValueError):
            adapter.invoke('target', 'click', query)
        self.assertEqual(len(new.calls), 2)

    def test_false_workloads_and_disconnected_replay_never_pass(self):
        for case in tasks.TEMPLATES:
            spec = self.plan['slots'][f'autonomous/{case}/1']
            raw = raw_model(spec)
            raw.update(exec_calls=1, images=0, pixels=0,
                       adapter_events=[dict(index=1, alias='target', connection=1, context=1, state='completed',
                                            image=False, point=False, operation='look', execution_id='e1')])
            with self.subTest(case=case), self.assertRaises(ValueError):
                tasks.score(spec, raw, 'full')
        spec = self.plan['slots']['autonomous/G04/4']
        for i, changes in ((0, dict(transport_lost=False)), (1, dict(fresh=False)),
                           (2, dict(connection=1)), (2, dict(alias='other'))):
            raw = raw_model(spec)
            raw['adapter_events'][i].update(changes)
            with self.assertRaises(ValueError):
                tasks.score(spec, raw, 'full')

    def test_pixels_without_host_admission_or_point_on_other_client_is_not_delivered(self):
        spec = self.plan['slots']['autonomous/C02/1']
        for i, changes in [(0, dict(host_exposure=None)), (0, dict(image_pixels=99)),
                           (0, dict(image_sha256=digest('other image'))),
                           (1, dict(context=2)), (1, dict(connection=2)), (1, dict(alias='other'))]:
            raw = raw_model(spec)
            raw['adapter_events'][i].update(changes)
            with self.assertRaises(ValueError):
                tasks.score(spec, raw, 'full')

    def test_header_only_png_does_not_authorize_a_projection(self):
        adapter = self.adapter()
        self.client.mutate = lambda result: result['content'][0].update(data=PNG[:32])
        with self.assertRaisesRegex(ValueError, 'PNG'):
            adapter.invoke('target', 'capture', {})
        self.assertIsNone(adapter.pending_image)


if __name__ == '__main__':
    unittest.main()
