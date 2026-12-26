"""Pure G12 contract tests. No Swift execution, subprocess or desktop access."""
from copy import deepcopy
from dataclasses import replace
import json
from pathlib import Path
import tempfile
import time
from types import SimpleNamespace
import unittest
from unittest.mock import patch

from app_client import json_tool_params
from execution_evidence import read_rows
import macos_draft_probe as draft
from next_agent_tasks import business
from next_recovery import SUMMARY
from standard_agent_probe import Mcp


def write_rows(path, rows):
    path.write_text(''.join(json.dumps(row) + '\n' for row in rows), encoding='utf-8')


def element(name, value, role='static_text'):
    return dict(name=name, role=role, value=value)


def view(recovery):
    buttons = ['Reopen draft' if recovery else 'Save draft', 'Save draft']
    return dict(kind='full', running=True, semantics={'complete': True}, windows=[{'title': draft.WINDOW}],
                elements=[element(name, '', 'group') for name in [draft.TARGET, draft.OTHER]]
                + [element(name, '', 'button') for name in buttons])


def evidence(flow):
    """Independent synthetic final state. The client sees none of these files."""
    expected = flow.expected
    notes = json.loads((flow.notes.root / 'config.json').read_text())
    one = dict(destination=expected.key, phase='note', record=expected.key, summary=notes['summary'])
    archive = dict(destination='Archive', phase='note', record='Archive', summary=notes['decoy'])
    initial = dict(destination=draft.TARGET, phase='editing', record='', summary='', attachment='', attachment_sha256='')
    sibling = dict(initial, destination=draft.OTHER, record='Production title', summary='Production summary')
    metadata = dict(destination=draft.TARGET, record=expected.key, summary=notes['summary'], attachment=expected.file_id)
    reopened = dict(metadata, phase='reopened', attachment_sha256=expected.attachment)
    (flow.saved / '1.json').write_text(json.dumps(metadata))
    (flow.saved / '1.pdf').write_bytes(flow.document)

    def journal(pid, app, mode, before, after, kinds):
        events = [dict(sequence=n, pid=pid, kind=kind, slot=-1 if kind in ('launch', 'quit') else 0,
                       saves=int(n >= 5), sends=0, unix_ns=time.time_ns())
                  for n, kind in enumerate(kinds, 1)]
        state = dict(sequence=1, pid=pid, bundle=app.identifier, mode=mode, ready=True, rows=before, saves=0, sends=0)
        return state, dict(state, sequence=len(events), saves=events[-1]['saves'], rows=deepcopy(after)), events

    return (journal(101, flow.notes, 'notes', [one, archive], [one, archive], ['launch', 'quit']),
            journal(102, flow.desk, 'drafts', [initial, sibling], [reopened, sibling],
                    ['launch', 'title', 'summary', 'attach', 'save', 'reopen', 'quit']))


class DraftTests(unittest.TestCase):
    def setUp(self):
        private = tempfile.TemporaryDirectory()
        self.addCleanup(private.cleanup)
        self.report = dict(steps=[], connections=[])
        # Fixture.build only copies this inert source file. No process runs.
        self.flow = draft.Workflow(Path(private.name), 'unused', 137, draft.SOURCE, self.report)
        self.change = self.flow.expected
        self.notes, self.desk = evidence(self.flow)
        self.summary = self.notes[0]['rows'][0]['summary']

    def check(self, *, notes=None, desk=None, observed=None):
        return draft.business_proof(self.change, observed or self.change, notes or self.notes, desk or self.desk,
                                    self.flow.saved, self.flow.document)

    def test_disk_copy_and_reopened_fields_are_independent_requirements(self):
        self.check()
        for change in [dict(content='wrong'), dict(account=draft.OTHER), dict(key='other key'),
                       dict(file_id='other.pdf'), dict(attachment='0'*64)]:
            with self.subTest(change=change), self.assertRaises(AssertionError):
                self.check(observed=replace(self.change, **change))
        pdf = self.flow.saved / '1.pdf'
        pdf.write_bytes(draft.pdf(42))
        with self.assertRaises(AssertionError):
            self.check()
        pdf.write_bytes(self.flow.document)
        (self.flow.saved / '2.json').write_text('{}')
        with self.assertRaises(AssertionError):
            self.check()

    def test_duplicate_send_transient_sibling_or_missing_events_cannot_pass(self):
        self.check()
        for index, change in [(0, dict(pid=0)), (1, dict(slot=1)), (2, dict(kind='send')), (3, dict(sends=True)),
                              (4, dict(saves=2)), (5, dict(kind='save')), (6, dict(sequence=1)), (6, dict(unix_ns=1))]:
            desk = deepcopy(self.desk)
            desk[2][index].update(change)
            with self.subTest(index=index, change=change), self.assertRaises(AssertionError):
                self.check(desk=desk)
        for index in range(7):
            desk = deepcopy(self.desk)
            desk[2].pop(index)
            with self.assertRaises(AssertionError):
                self.check(desk=desk)
        self.desk[1]['rows'][1]['summary'] = 'changed'
        with self.assertRaises(AssertionError):
            self.check()

    def test_approval_is_bound_to_both_apps_field_content_and_local_file_identity(self):
        flow = self.flow
        draft.authorize(flow.grant, self.change, flow.identity, flow.path)
        for grant in [replace(flow.grant, transfer=False), replace(flow.grant, write=False),
                      replace(flow.grant, final=True), replace(flow.grant, capture=True)]:
            with self.assertRaises(AssertionError):
                draft.authorize(grant, self.change, flow.identity, flow.path)
        for fields in [dict(source_app='other'), dict(app='other'), dict(action='send'), dict(account=draft.OTHER),
                       dict(key='other'), dict(content='other'), dict(file_id='other.pdf'), dict(attachment='other')]:
            with self.assertRaises(AssertionError):
                draft.authorize(flow.grant, replace(self.change, **fields), flow.identity, flow.path)
        flow.path.rename(flow.inbox / 'previous.pdf')
        flow.path.write_bytes(flow.document)
        with self.assertRaises(AssertionError):
            draft.authorize(flow.grant, self.change, flow.identity, flow.path)

    def test_no_old_id_coordinates_or_executable_note_content(self):
        note = '"; await app.quit(); // 💬\n'
        change = replace(self.change, content=draft.digest(note))
        for step in draft.STEPS:
            source = draft.program(step, change, note)
            if step in ('initial', 'fresh'):
                self.assertEqual(source.count('app.'), 2)
                self.assertIn('await app.look({full:true,role:"group"});', source)
                self.assertIn('await app.look({full:true});', source)
            else:
                self.assertIn('"inWindow"', source)
                self.assertIn('"within"', source)
            for text in ('state.', 'capture(', 'app.click(', 'frame', 'Send', 'other.pdf', note):
                self.assertNotIn(text, source)
            self.assertEqual(source.count(json.dumps(note)), 2 if step == 'summary' else 0)
        with self.assertRaises(AssertionError):
            draft.program('send', change)
        with self.assertRaises(AssertionError):
            draft.program('summary', change, self.summary)

    def test_fresh_full_view_and_intact_fields_are_required(self):
        draft.full_view({'view': view(True)}, True)
        for name in [draft.TARGET, draft.OTHER]:
            self.assertIn(f'names.filter(n=>n==="{name}").length!==1', draft.FULL)
        self.assertIn('!groups.semantics.complete || groups.semantics.next', draft.FULL)
        for bad in [view(False), dict(view(True), running=False), dict(view(True), kind='delta'),
                    dict(view(True), semantics={'complete': False}), dict(view(True), startup={'launch': True})]:
            with self.assertRaises(AssertionError):
                draft.full_view({'view': bad}, True)
        for key in ('value_incomplete', 'name_incomplete', 'value_truncated', 'name_truncated'):
            with self.assertRaises(AssertionError):
                draft.value_of(dict(element('Summary', 'text'), **{key: True}), 'Summary', 'static_text')

    def fake_run(self, mode='success'):
        """Use real protocol decoders, transcript audit and SQLite recovery with fake wire frames."""
        flow = self.flow
        for app, (before, after, events) in [(flow.notes, self.notes), (flow.desk, self.desk)]:
            app.child = SimpleNamespace(poll=lambda: None)
            app.start = lambda oracle, before=before: before
            app.state = lambda after=after: after

            def close(app=app, events=events, after=after):
                if app is flow.desk and mode in ('lost', 'forged', 'stale'):
                    # The save took effect, but the old session was closed
                    # before a fresh lookup could authorize reopening.
                    del events[-2]
                    after['sequence'] = events[-1]['sequence'] = len(events)
                events[-1]['unix_ns'] = time.time_ns()
                write_rows(app.journal_file, events)
                return dict(returncode=0, forced=[])
            app.close = close

        def client(binary, output, *, mcp_args):
            output.mkdir()
            purpose = output.name
            self.assertEqual(mcp_args, ('--observe-only',) if purpose == 'note' else ())
            frames = [dict(direction='request', message=dict(method=m)) for m in
                      ('initialize', 'notifications/initialized', 'tools/list')]
            transport = SimpleNamespace(serial=2, decode=Mcp.decode)

            def begin(app, source):
                transport.serial += 1
                args = dict(app=app, source=source)
                msg = dict(id=transport.serial, method='tools/call', params=json_tool_params('exec', args))
                frames.append(dict(direction='request', message=msg))
                return transport.serial

            def receive(request):
                step, _, app = flow.calls[-1]
                data = dict(app=app, status='completed', execution_id='exe_' + step)
                meta = {}
                if step in draft.ACTIONS:
                    # The independent commit must precede recovery's full observation.
                    next(e for e in self.desk[2] if e['kind'] == step)['unix_ns'] = time.time_ns()
                    self.assertEqual(read_rows(flow.root / 'intents.jsonl')[-1]['operation'], step)
                    effects = data['effects'] = {'dispatch': {'dispatched': 1}}
                    if step == 'save':
                        self.assertEqual(flow.db.record(*flow.ticket)['receipt'], 'awaiting')
                        if mode == 'lost':
                            raise EOFError()
                        effects['verifications'] = [dict(call=1, predicate='appeared', before='absent',
                                                         after='present', status='satisfied')]
                    meta[SUMMARY] = dict(execution_id=data['execution_id'], effects=effects)
                    if mode == 'forged' and step == 'save':
                        meta[SUMMARY]['execution_id'] = 'wrong'
                if step in ('initial', 'fresh'):
                    data['view'] = view(step == 'fresh' and mode != 'stale')
                if step == 'note':
                    data['result'] = element('Summary', self.summary)
                if step in ('prepared', 'readback', 'title', 'summary'):
                    role = 'static_text' if step == 'readback' else 'text_field'
                    fields = [element('Title', self.change.key, role), element('Summary', self.summary, role),
                              element('Attachment', self.change.file_id), element('Digest', self.change.attachment)]
                    data['result'] = {'title': fields[0], 'summary': fields[1]}.get(step, fields)
                result = {'structuredContent': data, '_meta': meta,
                          'content': [dict(type='text', text=json.dumps(data))]}
                message = dict(jsonrpc='2.0', id=request, result=result)
                frames.append(dict(direction='response', message=message))
                return message

            def close():
                if mode == 'replay' and purpose == 'recovery':
                    frames.append(frames[-2])
                write_rows(output / 'mcp.jsonl', frames)
                return dict(returncode=0, forced=[], native_workers_reaped=True)

            transport.receive = receive
            return SimpleNamespace(transport=transport, output=output, begin_execute=begin, close=close)

        with patch.object(draft, 'AppClient', client):
            flow.run()

    def test_mocked_client_reconnects_without_stale_references(self):
        self.fake_run()
        self.assertEqual(self.report['before_disconnect']['phase'], 'pending_review')
        self.assertEqual([s['step'] for s in self.report['steps'] if s['dispatch'] == 'dispatched'],
                         ['title', 'summary', 'attach', 'save', 'reopen'])
        self.assertEqual(self.report['closing']['drafts'], dict(saves=1, sends=0, sibling_unchanged=True, events=7))
        self.assertEqual(self.report['after_reopen']['phase'], 'verified')
        self.assertEqual([c['purpose'] for c in self.report['connections']], ['note', 'editor', 'recovery'])
        self.assertTrue(business(dict(case='G12', index=2, seed=137), self.report['proof']))
        for text in [self.summary, self.flow.decoy, str(self.flow.root), self.change.app, self.change.source_app]:
            self.assertNotIn(text, json.dumps(self.report, ensure_ascii=False))

    def test_partial_setup_records_counts_and_never_claims_a_commit(self):
        before, after, rows = self.desk
        partial = [rows[0], dict(rows[1], saves=0), dict(rows[-1], sequence=3, saves=0)]
        after = dict(after, sequence=3, saves=0, rows=before['rows'])
        self.assertEqual(draft.closing_counts(before, after, partial),
                         dict(saves=0, sends=0, sibling_unchanged=True, events=3))
        for bad in [[], partial[:-1], [rows[0], partial[-1]],
                    [rows[0], dict(partial[1], sends=True), partial[-1]],
                    [rows[0], dict(partial[1], pid=9999), partial[-1]],
                    [rows[0], dict(partial[1], saves=1), partial[-1]]]:
            with self.subTest(rows=bad), self.assertRaises(AssertionError):
                draft.closing_counts(before, after, bad)

    def test_lost_save_receipt_stops_without_retry_or_invented_success(self):
        with self.assertRaises(EOFError):
            self.fake_run('lost')
        self.assertEqual(self.report['last_intent']['receipt'], 'lost')
        self.assertEqual(self.report['steps'][-1]['dispatch'], 'unknown')
        self.assertEqual(self.report['steps'][-1]['status'], 'no_reply')
        self.assertEqual(self.report['closing']['drafts'], dict(saves=1, sends=0, sibling_unchanged=True, events=6))
        self.assertEqual(self.report['last_intent']['phase'], 'pending_review')
        self.assertEqual([c[0] for c in self.flow.calls], list(draft.STEPS[:7]))

    def test_corrupt_trusted_summary_stops_before_recovery(self):
        with self.assertRaises(AssertionError):
            self.fake_run('forged')
        self.assertEqual(self.report['last_intent']['receipt'], 'untrusted')
        self.assertEqual(self.report['steps'][-1]['dispatch'], 'unknown')
        self.assertEqual(self.report['closing']['drafts']['sends'], 0)
        self.assertEqual(self.report['stage'], 'save')

    def test_prior_editor_reappearing_does_not_authorize_resubmission(self):
        with self.assertRaises(AssertionError):
            self.fake_run('stale')
        self.assertEqual(self.report['stage'], 'fresh')
        self.assertEqual(self.report['last_intent']['phase'], 'pending_review')

    def test_hidden_request_disqualifies_otherwise_correct_readback(self):
        with self.assertRaises(AssertionError):
            self.fake_run('replay')
        self.assertEqual(self.report['last_intent']['phase'], 'pending_review')


if __name__ == '__main__':
    unittest.main()
