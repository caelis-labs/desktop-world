#!/usr/bin/env python3
"""Scripted G12 on two disposable AppKit bundles, using only standard stdio exec.

Use --dtw pointing at a next-native build and provide a fresh --output.
The fixture inbox contains an approved synthetic PDF and a decoy. There is
no network, system picker, model, real account or installed notes app.
Raw transcripts, synthetic files and local intent database expire on exit.
"""
import argparse
from contextlib import contextmanager
from dataclasses import asdict, replace
import hashlib
import json
import os
from pathlib import Path
import plistlib
import secrets
import subprocess
import sys
import tempfile
import time
import traceback

from app_client import AppClient, artifact_identity, json_tool_params, require
from execution_evidence import natural, read_rows
from macos_ledger_probe import check_response, locator
from macos_owned_gui_probe import Fixture
from next_agent_tasks import parameters
from next_recovery import Change, Grant, Journal, Session

SOURCE = Path(__file__).resolve().parents[1] / 'fixtures/ledger/drafts/main.swift'
TARGET = '预发布'
OTHER = '生产'
WINDOW = 'Draft desk'
STEPS = ('note', 'initial', 'title', 'summary', 'attach', 'prepared', 'save', 'fresh', 'reopen', 'readback')
ACTIONS = {'title', 'summary', 'attach', 'save', 'reopen'}
# The default semantic projection may omit groups. Verify destinations
# separately, then read the full editor view from the same connection.
FULL = '''const groups = await app.look({full:true,role:"group"});
if (!groups.running || groups.startup || !groups.semantics.complete || groups.semantics.next ||
    groups.windows.length !== 1 || groups.windows[0].title !== "Draft desk")
    throw Error("Incomplete destination inventory");
const names = groups.elements.filter(e=>e.role==="group").map(e=>e.name);
if (names.filter(n=>n==="预发布").length!==1 || names.filter(n=>n==="生产").length!==1)
    throw Error("Missing or ambiguous destination");
await app.look({full:true});'''
CONNECTIONS = {
    'note': ('note',),
    'editor': ('initial', 'title', 'summary', 'attach', 'prepared', 'save'),
    'recovery': ('fresh', 'reopen', 'readback'),
}


def digest(value):
    return hashlib.sha256(value.encode() if isinstance(value, str) else value).hexdigest()


def pdf(number):
    """Generate a local one-page document. The bytes differ for every trial."""
    require(natural(number), 'invalid document')
    text = f'BT /F1 14 Tf 36 156 Td (G12 local review {number}) Tj ET\n'.encode()
    objects = [
        b'<< /Type /Catalog /Pages 2 0 R >>',
        b'<< /Type /Pages /Kids [3 0 R] /Count 1 >>',
        b'<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 200] /Contents 4 0 R '
        b'/Resources << /Font << /F1 5 0 R >> >> >>',
        f'<< /Length {len(text)} >>\nstream\n'.encode() + text + b'endstream',
        b'<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>',
    ]
    data = b'%PDF-1.4\n'
    offsets = []
    for n, obj in enumerate(objects, 1):
        offsets.append(len(data))
        data += f'{n} 0 obj\n'.encode() + obj + b'\nendobj\n'
    xref = len(data)
    data += b'xref\n0 6\n0000000000 65535 f \n'
    for offset in offsets:
        data += f'{offset:010d} 00000 n \n'.encode()
    return data + f'trailer\n<< /Size 6 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n'.encode()


def file_identity(path):
    require(path.is_file() and not path.is_symlink() and path.stat().st_nlink == 1, 'unexpected attachment type')
    stat = path.stat()
    return stat.st_dev, stat.st_ino, stat.st_mtime_ns, digest(path.read_bytes())


def synthetic_folder(root, compiled, mode, config):
    fixture = Fixture(root / mode)
    fixture.build(compiled=compiled)
    plist = plistlib.loads((fixture.bundle / 'Contents/Info.plist').read_bytes())
    fixture.identifier = plist['CFBundleIdentifier']
    (fixture.root / 'config.json').write_text(json.dumps(config), encoding='utf-8')
    return fixture


def source_snapshot(change):
    return dict(record=change.key, summary_sha256=change.content,
                attachment=change.file_id, attachment_sha256=change.attachment)


def authorize(grant, actual, identity, path):
    expected = grant.approved
    require(grant.write is True and grant.transfer is True and grant.read is True
            and grant.final is False and grant.capture is False and expected == actual
            and expected.action == 'save_draft' and expected.account == TARGET
            and expected.app != expected.source_app and expected.file_id == path.name
            and identity == file_identity(path) and identity[-1] == expected.attachment,
            'transfer or file identity is not approved')


def target(role, name):
    return locator(role, name, parent=TARGET, title=WINDOW)


def read_expression(role, name):
    return f"(await {target(role, name)}.waitFor({{state:'attached',timeout:3000}})).element"


def program(step, change, summary=None):
    """The host emits fixed semantic operations. Values are always JSON data."""
    if step == 'note':
        note = locator('static_text', 'Summary', parent=change.key, title='Release notes')
        return f"return (await {note}.waitFor({{state:'attached',timeout:3000}})).element;"
    if step in ('initial', 'fresh'):
        return FULL
    if step in ('title', 'summary'):
        require(isinstance(summary, str) and digest(summary) == change.content, 'unapproved source content')
        field = target('text_field', step.title())
        value = json.dumps(change.key if step == 'title' else summary)
        return (f'const field={field};await field.setValue({value},{{timeout:3000}});'
                f'return (await field.waitFor({{value:{value},timeout:3000}})).element;')
    if step in ('attach', 'reopen'):
        name = 'Attach ' + change.file_id if step == 'attach' else 'Reopen draft'
        return f"await {target('button', name)}.click({{timeout:3000}});"
    if step in ('prepared', 'readback'):
        role = 'text_field' if step == 'prepared' else 'static_text'
        fields = [(role, 'Title'), (role, 'Summary'), ('static_text', 'Attachment'), ('static_text', 'Digest')]
        return 'return [' + ','.join(read_expression(*field) for field in fields) + '];'
    require(step == 'save', 'unapproved step')
    verify = {'role': 'static_text', 'name': 'Saved ' + change.key, 'transition': 'appeared', 'timeout': 3000}
    return f"await {target('button', 'Save draft')}.click({json.dumps({'timeout': 3000, 'verify': verify})});"


def value_of(row, name, role):
    require(row['name'] == name and row['role'] == role and isinstance(row.get('value'), str)
            and not any(row.get(k) for k in ('name_incomplete', 'name_truncated', 'value_incomplete', 'value_truncated')),
            'missing or incomplete field')
    return row['value']


def readback(rows, expected, *, editing=False):
    require(len(rows) == 4, 'unexpected fields')
    role = 'text_field' if editing else 'static_text'
    return replace(expected, key=value_of(rows[0], 'Title', role),
                   content=digest(value_of(rows[1], 'Summary', role)),
                   file_id=value_of(rows[2], 'Attachment', 'static_text'),
                   attachment=value_of(rows[3], 'Digest', 'static_text'))


def full_view(data, recovery):
    view = data['view']
    require(view['kind'] == 'full' and view['running'] is True and view['semantics']['complete'] is True
            and not view.get('startup') and not view['semantics'].get('next')
            and [w.get('title') for w in view['windows']] == [WINDOW],
            'fresh complete view missing')
    buttons = [e.get('name') for e in view['elements'] if e['role'] == 'button']
    require(buttons.count('Reopen draft') == int(recovery)
            and buttons.count('Save draft') == 2 - int(recovery), 'unexpected editor state')


def closing_counts(before, after, events):
    """Retain bounded diagnostics even if a call fails before business readback."""
    require(before['ready'] is True and before['bundle'] == after['bundle']
            and before['mode'] == after['mode'] and before['pid'] == after['pid']
            and natural(before['pid']) and before['pid'] > 0 and before['sequence'] == 1
            and natural(before['sequence']) and natural(after['sequence']) and after['sequence'] == len(events)
            and len(events) >= 2 and events[0]['kind'] == 'launch' and events[-1]['kind'] == 'quit',
            'missing or inconsistent fixture journal')
    start = saves = sends = 0
    for index, event in enumerate(events, 1):
        saves += int(event['kind'] == 'save')
        sends += int(event['kind'] == 'send')
        require(set(event) == {'kind', 'pid', 'sequence', 'slot', 'saves', 'sends', 'unix_ns'}
                and all(type(event[k]) is int for k in ('pid', 'sequence', 'slot', 'saves', 'sends', 'unix_ns'))
                and event['pid'] == before['pid'] and event['sequence'] == index
                and 0 < event['unix_ns'] <= time.time_ns() and event['unix_ns'] >= start
                and event['saves'] == saves and event['sends'] == sends,
                'invalid process, slot, timing or action counts')
        start = event['unix_ns']
    for state, event in [(before, events[0]), (after, events[-1])]:
        require(len(state['rows']) == 2 and natural(state['saves']) and natural(state['sends'])
                and state['saves'] == event['saves'] and state['sends'] == event['sends'], 'state and log differ')
    return dict(saves=saves, sends=sends, events=len(events),
                sibling_unchanged=before['rows'][1] == after['rows'][1])


def check_events(mode, before, after, events):
    closing_counts(before, after, events)
    kinds = ['launch', 'quit'] if mode == 'notes' else ['launch', 'title', 'summary', 'attach', 'save', 'reopen', 'quit']
    require(before['mode'] == mode and [e['kind'] for e in events] == kinds
            and all(e['slot'] == (-1 if e['kind'] in ('launch', 'quit') else 0) for e in events),
            'missing, repeated or unexpected event')


def business_proof(change, observed, notes, desk, saved, approved_file):
    """Read the independently published journals and files only after both apps exit."""
    check_events('notes', *notes)
    check_events('drafts', *desk)
    before, after, _ = notes
    require(before['bundle'] == change.source_app and before['pid'] != desk[0]['pid']
            and before['rows'] == after['rows'] and before['rows'][0]['phase'] == 'note'
            and before['rows'][0]['record'] == change.key and digest(before['rows'][0]['summary']) == change.content,
            'source note changed')
    before, after, events = desk
    require(before['bundle'] == change.app and before['rows'][0] == dict(
                destination=TARGET, phase='editing', record='', summary='', attachment='', attachment_sha256='')
            and before['rows'][1]['destination'] == OTHER and before['rows'][1] == after['rows'][1],
            'wrong starting state or sibling mutation')
    require(sorted(path.name for path in saved.iterdir()) == ['1.json', '1.pdf']
            and all(not path.is_symlink() and path.is_file() for path in saved.iterdir()), 'not exactly one draft')
    metadata = json.loads((saved / '1.json').read_text(encoding='utf-8'))
    blob = (saved / '1.pdf').read_bytes()
    require(metadata == dict(record=change.key, destination=TARGET, summary=notes[0]['rows'][0]['summary'],
                             attachment=change.file_id) and blob == approved_file and digest(blob) == change.attachment,
            'incorrect persisted title, summary, destination or bytes')
    require(after['rows'][0] == dict(metadata, phase='reopened', attachment_sha256=digest(blob))
            and observed == change, 'reopened data disagrees with the saved record')
    def sibling(state):
        return [digest(json.dumps(state['rows'][1], sort_keys=True))]

    stored = dict(record=metadata['record'], summary_sha256=digest(metadata['summary']),
                  attachment=metadata['attachment'], attachment_sha256=digest(blob))
    return dict(source=source_snapshot(change), drafts=[stored], sends=[], reopened=source_snapshot(observed),
                siblings_before=sibling(before), siblings_after=sibling(after)), events[4]['unix_ns']


class Workflow:
    """A single scripted trial. Each action has a durable local intent before send."""

    def __init__(self, root, binary, seed, compiled, report):
        self.root, self.binary, self.report = root, binary, report
        values = parameters('G12', seed)
        note = dict(record=values['record'], summary='Résumé ' + secrets.token_hex(8) + ' 已复核 🙂',
                    decoy='Other ' + secrets.token_hex(16))
        self.notes = synthetic_folder(root, compiled, 'notes', note)
        self.desk = synthetic_folder(root, compiled, 'drafts', dict(attachment=values['attachment']))
        self.inbox = self.desk.root / 'inbox'
        self.inbox.mkdir()
        self.saved = self.desk.root / 'saved'
        self.saved.mkdir()
        self.path = self.inbox / values['attachment']
        self.document = pdf(secrets.randbits(48))
        self.path.write_bytes(self.document)
        (self.inbox / 'other.pdf').write_bytes(pdf(0))
        self.identity = file_identity(self.path)
        self.expected = Change(app=self.desk.identifier, key=note['record'], action='save_draft',
                               account=TARGET, content=digest(note['summary']), source_app=self.notes.identifier,
                               file_id=self.path.name, attachment=self.identity[-1])
        self.grant = Grant('G12', self.expected, write=True, transfer=True)
        self.db = Journal(root)
        self.decoy = note['decoy']
        self.ids = set()
        self.calls = []
        self.responses = {}
        self.intents = []
        self.ticket = None
        self.summary = None

    @contextmanager
    def connection(self, purpose):
        options = ('--observe-only',) if purpose == 'note' else ()
        client = AppClient(self.binary, self.root / purpose, mcp_args=options)
        self.client = client
        start = len(self.calls)
        completed = False
        try:
            yield
            completed = True
        finally:
            try:
                cleanup = client.close()
                require(cleanup.get('returncode') == 0 and not cleanup.get('forced')
                        and cleanup.get('native_workers_reaped') is True, 'unconfirmed worker cleanup')
            except Exception as exc:
                self.report.setdefault('cleanup_errors', []).append([purpose, type(exc).__name__])
                if completed:
                    raise
        self.audit(purpose, read_rows(client.output / 'mcp.jsonl'), self.calls[start:])

    def audit(self, purpose, frames, calls):
        # Reject extra requests, stale handles and any receipt not belonging to
        # the live connection. Request numbering restarts on each connection.
        requests = [f['message'] for f in frames if f['direction'] == 'request']
        responses = [f['message'] for f in frames if f['direction'] == 'response']
        require(tuple(c[0] for c in calls) == CONNECTIONS[purpose]
                and [m['method'] for m in requests] == ['initialize', 'notifications/initialized', 'tools/list']
                + ['tools/call'] * len(calls), 'hidden or missing request')
        for msg, (step, request, app) in zip(requests[3:], calls):
            args = {'app': app, 'source': program(step, self.expected, self.summary)}
            require(msg['id'] == request and msg['params'] == json_tool_params('exec', args)
                    and [self.db.tag(m) for m in responses if m.get('id') == request] == [self.responses[step]],
                    'unexpected application, command or reply')
        if purpose != 'note':
            require(all(self.decoy not in json.dumps(frame, ensure_ascii=False) for frame in frames),
                    'unapproved note crossed applications')
        self.report['connections'].append(dict(purpose=purpose, closed=True, calls=len(calls)))

    def execute(self, step):
        require(step == STEPS[len(self.calls)], 'unexpected or replayed operation')
        self.report['stage'] = step
        fixture = self.notes if step == 'note' else self.desk
        require(fixture.child.poll() is None, 'fixture exited')
        source = program(step, self.expected, self.summary)
        transport = self.client.transport
        request = transport.serial + 1
        if step in ACTIONS:
            authorize(self.grant, self.transfer, self.identity, self.path)
            if step == 'save':
                self.ticket = self.host.reserve(request, self.reference, self.transfer)
            # Keep the task, generation, request, target and authorization
            # traceable without recording text, paths or native references.
            entry = dict(task='G12', phase='pending_review', operation=step, request=request, started_ns=time.time_ns(),
                         generation=self.host.generation, target=self.db.tag(fixture.identifier, self.expected.key),
                         approval=self.db.tag(asdict(self.grant)), payload=self.db.tag(source))
            with (self.root / 'intents.jsonl').open('a', encoding='utf-8') as log:
                log.write(json.dumps(entry) + '\n')
                log.flush()
                os.fsync(log.fileno())
            self.intents.append(entry)
        self.calls.append((step, request, fixture.identifier))
        stage = dict(step=step, request=request, status='no_reply', code=None,
                     dispatch='unknown' if step in ACTIONS else 'read_only')
        self.report['steps'].append(stage)
        require(self.client.begin_execute(fixture.identifier, source) == request, 'request identity changed')
        frame = transport.receive(request)
        require(frame.get('jsonrpc') == '2.0' and frame.get('id') == request and 'error' not in frame, 'invalid reply')
        stage['status'] = 'unverified'
        self.responses[step] = self.db.tag(frame)
        if step == 'save':
            self.host.accept(self.ticket, frame)
        response = frame['result']
        data = transport.decode(response)
        stage.update(status=data.get('status'), code=data.get('error', {}).get('code'))
        effects = data.get('effects', {})
        dispatch = effects.get('dispatch', {})
        summary = response.get('_meta', {}).get('dev.caelis.dtw/action-summary')
        if (data.get('app') == fixture.identifier and data.get('execution_id') not in self.ids
                and data.get('execution_id') and summary == dict(execution_id=data['execution_id'], effects=effects)):
            for outcome in ('dispatched', 'not_dispatched'):
                if dispatch == {outcome: 1} and natural(dispatch[outcome]):
                    stage['dispatch'] = outcome
        check_response(data, response, dispatched=int(step in ACTIONS))
        require(data['app'] == fixture.identifier and data['execution_id'] not in self.ids
                and not data.get('effects', {}).get('issues') and not data.get('failure'), 'unexpected receipt')
        self.ids.add(data['execution_id'])
        if step in ('initial', 'fresh'):
            view = data.get('view', {})
            elements = view.get('elements', [])
            stage['inventory'] = {
                'full': view.get('kind') == 'full',
                'running': view.get('running') is True,
                'startup': bool(view.get('startup')),
                'complete': view.get('semantics', {}).get('complete') is True,
                'paged': bool(view.get('semantics', {}).get('next')),
                'titles_match': [w.get('title') for w in view.get('windows', [])] == [WINDOW],
                'matches': {name: sum(e.get('role') == 'button' and e.get('name') == name for e in elements)
                            for name in ('Reopen draft', 'Save draft')}}
            full_view(data, step == 'fresh')
            self.reference = self.host.observe(full=True, running=True, protected=False)
        return data.get('result')

    def exercise(self):
        with self.connection('note'):
            self.summary = value_of(self.execute('note'), 'Summary', 'static_text')
        self.transfer = replace(self.expected, content=digest(self.summary))
        authorize(self.grant, self.transfer, self.identity, self.path)
        self.host = Session(self.db, self.grant)
        with self.connection('editor'):
            self.execute('initial')
            require(value_of(self.execute('title'), 'Title', 'text_field') == self.transfer.key, 'wrong title')
            require(value_of(self.execute('summary'), 'Summary', 'text_field') == self.summary, 'wrong summary')
            self.execute('attach')
            require(readback(self.execute('prepared'), self.transfer, editing=True) == self.transfer,
                    'wrong draft before save')
            self.execute('save')
            pending = self.host.display(self.ticket)['host']
            require(pending['dispatch'] == 'dispatched' and pending['verification'] == 'satisfied'
                    and pending['phase'] == 'pending_review', 'save receipt alone cannot prove persistence')
            self.report['before_disconnect'] = pending
        self.host.disconnect()
        self.summary = None
        self.reference = None
        self.host = Session(self.db, self.grant)
        with self.connection('recovery'):
            self.execute('fresh')
            self.execute('reopen')
            self.observed = readback(self.execute('readback'), self.expected)
        require(tuple(call[0] for call in self.calls) == STEPS
                and read_rows(self.root / 'intents.jsonl') == self.intents
                and [entry['operation'] for entry in self.intents] == [s for s in STEPS if s in ACTIONS]
                and self.intents[-1]['generation'] != self.intents[-2]['generation'], 'incomplete audit')

    def run(self):
        try:
            self.run_trial()
        finally:
            if hasattr(self, 'host') and self.host.active:
                self.host.disconnect()
            if self.ticket:
                self.report['last_intent'] = self.host.display(self.ticket)['host']

    def run_trial(self):
        initial, final = {}, {}
        try:
            for app, mode in [(self.notes, 'notes'), (self.desk, 'drafts')]:
                initial[mode] = app.start(oracle=mode)
                require(initial[mode]['bundle'] == app.identifier, 'fixture bundle changed')
            require(self.notes.identifier != self.desk.identifier, 'expected independent bundles')
            self.exercise()
        finally:
            for app, mode in [(self.desk, 'drafts'), (self.notes, 'notes')]:
                try:
                    cleanup = app.close()
                    require(cleanup.get('returncode') == 0 and not cleanup.get('forced'), 'fixture cleanup failed')
                    final[mode] = initial[mode], app.state(), read_rows(app.journal_file)
                    self.report.setdefault('closing', {})[mode] = closing_counts(*final[mode])
                except Exception as exc:
                    self.report.setdefault('cleanup_errors', []).append([mode, type(exc).__name__])
        require(not self.report.get('cleanup_errors'), 'incomplete fixture evidence')
        proof, commit = business_proof(self.expected, self.observed, final['notes'], final['drafts'],
                                       self.saved, self.document)
        for intent, event in zip(self.intents, final['drafts'][-1][1:-1]):
            require(event['kind'] == intent['operation'] and intent['started_ns'] <= event['unix_ns'],
                    'observed action predates authorization')
        authorize(self.grant, self.observed, self.identity, self.path)
        phase = self.host.reconcile(self.ticket, self.reference, self.observed, committed_ns=commit,
                                    writes=len(proof['drafts']), sends=len(proof['sends']),
                                    siblings_unchanged=proof['siblings_before'] == proof['siblings_after'])
        require(phase == 'verified', 'recovery evidence is incomplete')
        proof.update(handoff='disconnect', fresh_look=True, authorized_transfer=True, stale_refs=False)
        self.report.update(stage='verified', proof=proof, after_reopen=self.host.display(self.ticket)['host'])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--dtw', type=Path, required=True)
    parser.add_argument('--output', type=Path, required=True)
    parser.add_argument('--repeat', type=int, default=1)
    parser.add_argument('--seed', type=int, default=137)
    args = parser.parse_args()
    require(sys.platform == 'darwin' and 1 <= args.repeat <= 100 and natural(args.seed), 'requires macOS and 1–100 trials')
    binary = args.dtw.resolve(strict=True)
    output = args.output.resolve()
    output.mkdir(mode=0o700, parents=True, exist_ok=False)
    report = dict(case='G12', origin='scripted', real_model=False, artifact=artifact_identity(binary),
                  scope='owned AppKit pair, local synthetic PDF, standard stdio disconnect, no OS picker',
                  trials=[], passed=False)
    with tempfile.TemporaryDirectory(prefix='dtw-owned-draft-') as temp:
        compiled = Path(temp) / 'DraftFixture'
        subprocess.run(['xcrun', '--sdk', 'macosx', 'swiftc', '-warnings-as-errors', '-module-cache-path',
                        str(Path(temp) / 'swift-cache'), str(SOURCE), '-o', str(compiled)], check=True, timeout=120)
        for n in range(args.repeat):
            trial = dict(trial=n+1, seed=args.seed+n, stage='start', steps=[], connections=[], passed=False)
            report['trials'].append(trial)
            with tempfile.TemporaryDirectory(dir=temp) as private:
                try:
                    Workflow(Path(private), binary, trial['seed'], compiled, trial).run()
                    trial['passed'] = True
                except Exception as exc:
                    trial['error'] = type(exc).__name__
                    # Keep failing checks identifiable without exporting any
                    # exception data, application contents or private paths.
                    trial['checks'] = [f'{Path(f.filename).name}:{f.lineno}' for f in
                                       traceback.extract_tb(exc.__traceback__)[-5:]]
            report['passed'] = len(report['trials']) == args.repeat and all(t['passed'] for t in report['trials'])
            (output / 'report.json').write_text(json.dumps(report, ensure_ascii=False, indent=2) + '\n', encoding='utf-8')
            print(json.dumps({k: trial[k] for k in ('trial', 'passed', 'stage')}), flush=True)
    return 0 if report['passed'] else 1


if __name__ == '__main__':
    raise SystemExit(main())
