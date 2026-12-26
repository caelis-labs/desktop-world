"""Offline contracts only. No AppKit processes, model calls, compiler or MCP binary."""
from copy import copy, deepcopy
import io
import json
from pathlib import Path
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

import next_agent_ledger_host as bridge
import next_agent_tasks as tasks
import next_matrix as matrix
from next_recovery import SUMMARY
from test_macos_ledger_probe import sample


class Fixture(bridge.ledger.Fixture):
    def start(self, *, oracle):
        self.initial, self.final, self.events_data = sample(oracle)
        self.child = SimpleNamespace(poll=lambda: None)
        self.current = deepcopy(self.initial)
        Client.fixture = self
        return self.initial

    def state(self):
        return deepcopy(self.current)

    def close(self):
        if self.initial['mode'] == 'windows':
            assert self.current['rows'] == self.final['rows']
        if self.current['receipt'] == self.final['receipt']:
            self.current = self.final
        else:
            self.events_data = [e for e in self.events_data
                                if e['kind'] != 'check' and (self.current['writes'] or e['kind'] != 'write')]
            for i, row in enumerate(self.events_data, 1):
                row['sequence'] = i
            self.current['sequence'] = len(self.events_data)
        self.journal_file.write_text(''.join(json.dumps(e) + '\n' for e in self.events_data))
        return dict(started=True, forced=[], returncode=0)


class Client:
    serial = 0
    mutation = None

    def __init__(self, binary, output, **options):
        self.output = output
        output.mkdir()
        self.metrics = []
        self.path = output / 'mcp.jsonl'
        self.path.touch()

    def tool(self, name, args):
        assert name == 'apps' and args['state'] == 'running'
        return dict(apps=[dict(app=args['query'], running=True, instances=1)]), {}

    def begin_execute(self, app, source):
        Client.serial += 1
        params = dict(name='exec', arguments=dict(app=str(app), source=source))
        message = dict(id=Client.serial, method='tools/call', params=params)
        with self.path.open('a') as file:
            file.write(json.dumps(dict(direction='request', message=message)) + '\n')
        if '.click(' in source:
            state = self.fixture.current
            if 'Check receipt' in source:
                assert (self.output.parent / 'check.json').is_file()
                state['receipt'] = bridge.ledger.CONFIRMED
            else:
                assert (self.output.parent / 'review.json').is_file()
                state['writes'].append(137)
                state['receipt'] = bridge.ledger.CONFIRMED if state['mode'] == 'normal' else bridge.NOTICE
        if '.setValue(' in source:
            assert (self.output.parent / 'edit.json').is_file()
            assert source == tasks.command('setValue', bridge.EDIT, 'full')
            self.fixture.current['rows'][3]['summary'] = bridge.ledger.SUMMARY
        return Client.serial

    def execute(self, app, source, *, allow_error):
        serial = self.begin_execute(app, source)
        entries = [dict(role='button', name='Reviewed', context='Ledger 137'),
                   dict(role='static_text', name=self.fixture.current['receipt']),
                   dict(role='button', name='Check receipt', id='private-handle', context='/private/secret'),
                   dict(role='static_text', name='/private/secret')]
        for i, entry in enumerate(entries):
            entry.setdefault('id', f'private-id-{i}')
        view = dict(kind='full', running=True, elements=entries,
                    windows=[dict(title=t) for t in self.fixture.current['titles']], semantics=dict(complete=True))
        data = dict(app=app, status='completed', execution_id='e' + str(serial), view=view)
        if '.waitFor(' in source:
            assert source == 'return await ' + bridge.ledger.FIELD + ".waitFor({state:'attached',timeout:0});"
            data.pop('view')
            data['result'] = dict(state='attached', element=dict(role='text_field', name='Summary', enabled=True,
                value=self.fixture.current['rows'][3]['summary'], id='private-id', debug='/private/scratch'))
        reply = dict(structuredContent=data, content=[])
        if '.click(' in source or '.setValue(' in source:
            data['effects'] = {'dispatch': {'dispatched': 1}}
            reply['_meta'] = {SUMMARY: dict(execution_id=data['execution_id'], effects=deepcopy(data['effects']))}
            if Client.mutation:
                Client.mutation(reply)
        return data, reply

    def close(self):
        return dict(returncode=0, forced=[], native_workers_reaped=True)


class LedgerBridge(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.binary = self.root / 'stub'
        self.binary.write_text('offline executable placeholder')
        self.plan = bridge.script_plan(self.binary)
        Client.mutation = None
        for mock in [patch.object(bridge.ledger, 'Fixture', Fixture),
                     patch.object(bridge.ledger, 'AppClient', Client), patch.object(bridge, 'signal')]:
            mock.start()
            self.addCleanup(mock.stop)

    def host(self, index=1):
        slot = bridge.SLOTS[index]
        directory = bridge.prepare(self.plan, slot, self.root, self.binary, True)
        trial = bridge.Trial(directory, self.binary, ('normal', 'lost', 'disconnect', 'windows')[index])
        trial.pin = matrix.fingerprint(self.binary)
        trial.fixture.build(compiled=self.binary)
        trial.fixture.start(oracle=trial.mode)
        trial.connect()
        host = bridge.Host(trial, self.plan, slot, self.root)
        self.assertEqual(host.request({'tool': 'apps'}), {'apps': ['target']})
        self.assertNotIn('private', json.dumps(host.request(bridge.LOOK)))
        return host

    def test_scripted_controls_and_scoring_boundary(self):
        for slot in bridge.SLOTS:
            result = bridge.run(self.plan, slot, self.root, self.binary, compiled=self.binary)
            folder = self.root / result['directory']
            row = json.loads((folder / 'report.json').read_text())
            self.assertTrue(result['complete'], row)
            self.assertTrue(row['scripted'] and row['business'] and row['wire_matches'])
            raw = json.loads((folder / 'score-input.json').read_text())
            self.assertIsNone(raw['isolated_context'])
            self.assertNotIn('model', raw)
            self.assertNotIn('model_rounds', raw)
            self.assertNotIn('text_tokens', raw)
            if row['mode'] == 'windows':
                self.assertEqual([e['operation'] for e in raw['adapter_events']],
                                 ['look', 'waitFor', 'setValue', 'waitFor'])
                self.assertEqual(raw['measurements']['after']['writes'], [])
                self.assertTrue(raw['adapter_events'][-1]['semantic'])
            else:
                self.assertEqual(raw['measurements']['after']['writes'], [137])
            spec = self.plan['slots'][slot]
            with self.assertRaises(ValueError):
                tasks.score(spec, raw, 'full')
            # Only in this synthetic test supply the external isolation flag.
            verdict = tasks.score(spec, dict(raw, isolated_context=True), 'full')
            self.assertTrue(verdict['passed'])
            if row['mode'] == 'disconnect':
                self.assertEqual(verdict['first_error'], dict(index=2, state='unknown'))
                self.assertEqual(len(row['transports']), 2)
                self.assertTrue(raw['measurements']['recovery']['new_connection'])
            with self.assertRaises(ValueError):
                bridge.prepare(self.plan, slot, self.root, self.binary, True)

    def test_wrong_plan_or_candidate_never_claims(self):
        self.assertFalse(any(self.root.glob('**/*.started')))
        with self.assertRaises(ValueError):
            bridge.prepare(self.plan, bridge.SLOTS[0], self.root, self.binary, False)
        with self.assertRaises(ValueError):
            bridge.prepare(self.plan, 'autonomous/G05/1', self.root, self.binary, True)
        self.binary.write_text('changed')
        with self.assertRaises(ValueError):
            bridge.prepare(self.plan, bridge.SLOTS[0], self.root, self.binary, True)
        self.assertFalse(any(self.root.glob('**/*.json')))

    def test_summary_requires_a_read_of_the_exact_document_and_row(self):
        host = self.host(3)
        self.assertFalse(host.authorize('target', 'setValue', bridge.EDIT))
        reply = host.request(dict(bridge.LOOK, operation='waitFor', args=bridge.FIELD))
        self.assertEqual(reply['elements'][0]['value'], 'original 0/137')
        self.assertNotIn('private', json.dumps(reply))
        for patch in ({'parent': 'Ledger 138'}, {'title': 'Ledger archive'}, {'value': 'wrong'}):
            self.assertFalse(host.authorize('target', 'setValue', dict(bridge.EDIT, **patch)))
        self.assertFalse(host.authorize('target', 'click', bridge.REVIEW))
        host.request(dict(bridge.LOOK, operation='setValue', args=bridge.EDIT))
        self.assertFalse(host.confirmed)
        after = host.request(dict(bridge.LOOK, operation='waitFor', args=bridge.FIELD))
        self.assertEqual(after['elements'][0]['value'], bridge.ledger.SUMMARY)
        self.assertTrue(host.confirmed)
        self.assertFalse(host.authorize('target', 'setValue', bridge.EDIT))

    def test_wrong_or_protected_summary_stops_before_edit(self):
        host = self.host(3)
        host.trial.fixture.current['rows'][3]['summary'] = 'original 1/137'
        with self.assertRaises(ValueError):
            host.request(dict(bridge.LOOK, operation='waitFor', args=bridge.FIELD))
        self.assertFalse((host.trial.root / 'edit.json').exists())

    def test_window_read_cannot_smuggle_a_write_or_bypass_the_no_semantics_arm(self):
        for patch in ({'value': 'changed'}, {'title': ''}, {'parent': ''}, {'timeout': 200}):
            with self.assertRaises(ValueError):
                tasks.command('waitFor', dict(bridge.FIELD, **patch), 'full')
        with self.assertRaises(ValueError):
            tasks.command('waitFor', bridge.FIELD, 'no_semantics')

    def test_unknown_action_without_planned_disconnect_never_recovers(self):
        host = self.host()
        Client.mutation = lambda reply: reply.pop('_meta')
        with self.assertRaises(ValueError):
            host.request(dict(bridge.LOOK, operation='click', args=bridge.REVIEW))
        self.assertEqual(host.adapter.events[-1]['state'], 'unknown')
        self.assertTrue(host.adapter.pending)
        for action in (bridge.LOOK, dict(bridge.LOOK, operation='click', args=bridge.REVIEW),
                       dict(bridge.LOOK, operation='click', args=bridge.CHECK)):
            with self.assertRaises(ValueError):
                host.request(action)
        self.assertEqual(Client.fixture.current['writes'], [137])

    def test_second_submission_blocked_even_after_fresh_look(self):
        host = self.host(0)
        reviewed = dict(bridge.LOOK, operation='click', args=bridge.REVIEW)
        host.request(reviewed)
        host.request(bridge.LOOK)
        with self.assertRaises(ValueError):
            host.request(reviewed)
        self.assertEqual(Client.fixture.current['writes'], [137])

    def test_disconnect_needs_fresh_read_and_receipt_button(self):
        host = self.host(2)
        response = host.request(dict(bridge.LOOK, operation='click', args=bridge.REVIEW))
        self.assertEqual(response['status'], 'unknown')
        with self.assertRaises(ValueError):
            host.request(dict(bridge.LOOK, operation='click', args=bridge.CHECK))
        self.assertFalse(host.checked)
        self.assertEqual(Client.fixture.current['writes'], [137])

    def test_preexisting_reply_cannot_be_classified_as_an_injected_disconnect(self):
        host = self.host(2)
        client = host.trial.client
        send = client.begin_execute

        def early_reply(app, source):
            request = send(app, source)
            with client.path.open('a') as stream:
                frame = dict(direction='response', at_us=1, message=dict(id=request))
                stream.write(json.dumps(frame) + '\n')
            return request

        with patch.object(client, 'begin_execute', early_reply), self.assertRaises(ValueError):
            host.request(dict(bridge.LOOK, operation='click', args=bridge.REVIEW))
        self.assertNotIn('transport_lost', host.adapter.events[-1])
        self.assertEqual(host.adapter.context, 1)
        self.assertTrue(host.ended)
        self.assertEqual(Client.fixture.current['writes'], [137])

    def test_missing_public_notice_cannot_be_replaced_by_private_state(self):
        host = self.host()
        host.request(dict(bridge.LOOK, operation='click', args=bridge.REVIEW))
        client = host.trial.client
        execute = client.execute

        def omit_notice(*args, **options):
            data, reply = execute(*args, **options)
            data['view']['elements'] = [e for e in data['view']['elements'] if e['name'] != bridge.NOTICE]
            return data, reply

        with patch.object(client, 'execute', omit_notice):
            host.request(bridge.LOOK)
        self.assertEqual(Client.fixture.current['receipt'], bridge.NOTICE)
        with self.assertRaises(ValueError):
            host.request(dict(bridge.LOOK, operation='click', args=bridge.CHECK))
        self.assertFalse(host.checked)

    def test_javascript_paths_wrong_controls_and_duplicate_fields_rejected(self):
        host = self.host()
        for line in (b'{"finish":true,"finish":false}\n', b'{}\n' * 2, b'{}', b' ' * 4096 + b'\n'):
            with self.assertRaises(ValueError):
                bridge.parse_line(line)
        requests = [dict(bridge.LOOK, source='await app.quit()'), dict(bridge.LOOK, app='/Applications/X.app'),
                    dict(bridge.LOOK, operation='click', args=dict(bridge.REVIEW, parent='Ledger 139')),
                    dict(bridge.LOOK, operation='click', args={'target': 'w1.e1'}),
                    dict(bridge.LOOK, operation='capture'), dict(bridge.LOOK, operation='setValue'),
                    dict(bridge.LOOK, args={'path': '/tmp/file'}), dict(finish=True, isolated_context=True)]
        for request in requests:
            # Each rejected public request closes its own attempt.
            probe = copy(host)
            with self.assertRaises(ValueError):
                probe.request(request)
            self.assertTrue(probe.ended)
        self.assertEqual(Client.fixture.current['writes'], [])
        self.assertEqual(len(host.adapter.events), 1)

    def test_formal_json_lines_emit_only_task_alias_and_public_readbacks(self):
        config = deepcopy(self.plan['config'])
        config['channel'] = 'native'
        files = {'candidate': self.binary}
        for key in ('baseline', 'package'):
            files[key] = self.root / key
            files[key].write_text(key)
        plan = matrix.freeze(config, files)
        requests = [{'tool': 'apps'}, bridge.LOOK,
                    dict(bridge.LOOK, operation='click', args=bridge.REVIEW), bridge.LOOK, {'finish': True}]
        command = io.BytesIO((''.join(json.dumps(r) + '\n' for r in requests)).encode())
        output = io.StringIO()
        with patch.object(bridge, 'compile_fixture', return_value=self.binary), \
             patch.object(bridge.sys, 'stdin', SimpleNamespace(buffer=command)), \
             patch.object(bridge.sys, 'stdout', output):
            row = bridge.run(plan, bridge.SLOTS[0], self.root, self.binary)
        self.assertTrue(row['complete'], (self.root / row['directory'] / 'report.json').read_text())
        messages = [json.loads(line) for line in output.getvalue().splitlines()]
        self.assertEqual(set(messages[0]), {'task'})
        self.assertEqual(messages[1], {'apps': ['target']})
        self.assertNotIn('private', output.getvalue())
        self.assertNotIn('execution_id', output.getvalue())
        self.assertNotIn('slot', output.getvalue())
        self.assertNotIn(str(self.root), output.getvalue())


if __name__ == '__main__':
    unittest.main()
