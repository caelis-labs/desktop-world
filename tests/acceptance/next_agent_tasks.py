"""Private supervisor for the first 10 × 5 autonomous pilot. No model launcher."""
import argparse
import base64
from contextlib import contextmanager
from copy import deepcopy
import hashlib
import json
import os
from pathlib import Path
import re
from threading import Lock
import time

from current_task_metrics import model_admission
from execution_evidence import check, identifier, natural
from macos_ledger_probe import SUMMARY, check_journal, locator
from next_recovery import SUMMARY as ACTION_SUMMARY, action_receipt

TEMPLATES = json.loads(Path(__file__).with_suffix('.json').read_text(encoding='utf-8'))
ARMS = ('full', 'no_visual', 'no_semantics')
READS = {'look', 'readText', 'capture', 'waitFor'}
WRITES = {'click', 'setValue', 'typeText', 'keypress', 'scroll', 'selectOption'}


def parameters(case, seed):
    """Only these generated display values can enter the public task text."""
    check(case in TEMPLATES and natural(seed), 'invalid task or seed')
    n = 1000 + seed % 9000
    return dict(note=f'复核 {n} · café العربية 🙂', date=f'2027-06-{1 + seed % 28:02}',
                quantity=30 + seed % 20, first=31 + seed % 10, second=51 + seed % 10,
                note1=f'交接 {n} A 🙂', note2=f'交接 {n} B 🙂', summary=SUMMARY,
                record=f'发布纪要 {n}', attachment=f'签核 {n}.pdf')


def reservation(plan_sha256, spec, started_ns):
    """Canonical first-attempt receipt, also checked against the matrix driver row."""
    from next_matrix import digest
    case = spec['case']
    prompt = TEMPLATES[case].format(**parameters(case, spec['seed']))
    check(re.fullmatch('[0-9a-f]{64}', plan_sha256) and natural(started_ns) and 0 < started_ns <= time.time_ns(),
          'invalid reservation identity or time')
    return dict(slot=f"autonomous/{case}/{spec['index']}", plan_sha256=plan_sha256, attempt=1,
                started_ns=started_ns, prompt_sha256=digest(prompt), slot_sha256=digest(spec))


def private_slot(plan, slot, root):
    from next_matrix import digest, requirements, validate
    check(natural(plan['frozen_ns']) and 0 < plan['frozen_ns'] < time.time_ns()
          and digest({k: v for k, v in plan.items() if k != 'plan_sha256'}) == plan['plan_sha256'],
          'invalid plan digest')
    validate(plan['config'])
    check(re.fullmatch(r'autonomous/[A-Z][0-9]{2}/[1-5]', slot), 'unapproved slot')
    spec = plan['slots'][slot]
    expected = dict(requirements(plan['config'])[slot], artifact='candidate')
    check(spec['task'] and digest(spec) == digest(expected), 'missing or changed task mapping')
    root = Path(root)
    check(root.is_dir() and not root.is_symlink() and not root.stat().st_mode & 0o077, 'private run root required')
    for part in (plan['plan_sha256'], spec['case']):
        root /= part
        root.mkdir(exist_ok=True, mode=0o700)
        check(root.is_dir() and not root.is_symlink() and not root.stat().st_mode & 0o077,
              'untrusted reservation directory')
    return root / f"{spec['index']}.json"


def write_once(path, record):
    with path.open('x', encoding='utf-8') as stream:
        json.dump(record, stream)
        stream.flush()
        os.fsync(stream.fileno())


def claim(plan, slot, root):
    """Reserve before model start. A crash leaves the reservation in place."""
    path = private_slot(plan, slot, root)
    spec = plan['slots'][slot]
    prompt = TEMPLATES[spec['case']].format(**parameters(spec['case'], spec['seed']))
    record = reservation(plan['plan_sha256'], spec, time.time_ns())
    write_once(path, record)
    return prompt, record


def command(operation, args, arm):
    """Compile a single typed operation. Arbitrary model-supplied JS is unavailable."""
    check(arm in ARMS and operation in READS | WRITES and isinstance(args, dict), 'unknown action')
    payload = json.dumps(args, allow_nan=False, separators=(',', ':'))
    check(len(payload) <= 65536, 'oversize action')
    point = 'x' in args or 'y' in args
    if arm == 'no_visual':
        check(operation != 'capture' and not point, 'visual input disabled')
    if arm == 'no_semantics':
        check(operation in ('capture', 'typeText', 'keypress') or
              (operation in ('click', 'scroll') and point), 'semantic input disabled')
    if operation == 'capture':
        check(not args, 'capture parameters are supervisor-owned')
        return 'await app.capture({full:true,semantics:false});'
    if operation == 'look':
        check(set(args) <= {'limit', 'text', 'role', 'cursor'}, 'unsupported look options')
        if 'cursor' not in args:
            return f'await app.look({json.dumps(dict(args, full=True))});'
        check(set(args) == {'cursor'} and identifier(args['cursor']), 'invalid continuation')
        # A continuation accepts no `full` flag. The JavaScript page is
        # complete even when the public tool view contains only a delta.
        return f'const p=await app.look({payload});return {{elements:p.elements,semantics:p.semantics}};'
    elif operation == 'readText':
        check('target' in args and set(args) <= {'target', 'offset', 'limit'}, 'invalid text read')
        return f'return await app.readText({payload});'
    elif point:
        fields = {'x', 'y', 'button', 'count'} if operation == 'click' else {'x', 'y', 'delta_x', 'delta_y'}
        check(operation in ('click', 'scroll') and set(args) <= fields
              and all(natural(args.get(k)) for k in ('x', 'y')), 'invalid visual action')
    elif operation in ('click', 'setValue', 'waitFor') and 'role' in args:
        allowed = {'role', 'name', 'parent', 'title'} | ({'value'} if operation == 'setValue' else set())
        check(set(args) <= allowed and all(identifier(args.get(k)) for k in ('role', 'name'))
              and all(identifier(args[k]) for k in ('parent', 'title') if k in args)
              and all(isinstance(v, str) for v in args.values()), 'invalid locator')
        check(operation != 'setValue' or 'value' in args, 'missing value')
        target = locator(args['role'], args['name'], parent=args.get('parent'), title=args.get('title'))
        if operation == 'waitFor':
            check(set(args) == allowed, 'window and parent required for a scoped read')
            return f"return await {target}.waitFor({{state:'attached',timeout:0}});"
        value = json.dumps(args['value']) if operation == 'setValue' else ''
        return f'await {target}.{operation}({value});'
    else:
        fields = {'click': {'target'}, 'typeText': {'text'}, 'keypress': {'keys'},
                  'selectOption': {'target', 'option'}, 'setValue': {'target', 'value'},
                  'scroll': {'target', 'delta_y'}}
        check(operation in fields and set(args) == fields[operation], 'invalid action arguments')
    return f'await app.{operation}({payload});'


class Adapter:
    """A supervisor binds app aliases to owned AppClient transports and checks writes."""

    def __init__(self, plan, slot, bindings, authorize, *, private_root):
        from next_matrix import digest
        path = private_slot(plan, slot, private_root)
        check(path.is_file() and not path.is_symlink(), 'missing reservation')
        self.reservation = json.loads(path.read_text(encoding='utf-8'))
        self.spec = deepcopy(plan['slots'][slot])
        start = self.reservation['started_ns']
        check(digest(self.reservation) == digest(reservation(plan['plan_sha256'], self.spec, start))
              and start > plan['frozen_ns'], 'unmatched reservation')
        self.arm = plan['config']['arm']
        self.budget = deepcopy(plan['config']['model'])
        check(callable(authorize) and bindings and
              all(re.fullmatch('[a-z][a-z0-9_-]{0,31}', name) for name in bindings), 'invalid app aliases')
        self.bindings, self.authorize = bindings, authorize
        self.targets = {name: app for name, (_, app) in bindings.items()}
        check(all(identifier(app) for app in self.targets.values())
              and len(set(self.targets.values())) == len(self.targets)
              and len(self.targets) == (2 if self.spec['case'] == 'G12' else 1), 'invalid application binding')
        write_once(path.with_suffix('.started'), self.reservation)
        self.started = time.monotonic() - (time.time_ns() - start) / 1e9
        self.events = []
        self.pending = False
        self._busy = Lock()
        self.executions = set()
        self.clients = []
        self.connections = {}
        self.context = 1
        self.observed = set()
        self.recovery = None
        self.lost = None
        self._retire()

    def reset(self):
        """The host starts a new observation generation without clearing pending writes."""
        with self._exclusive():
            self.context += 1
            self.observed.clear()
            self._retire()

    @contextmanager
    def _exclusive(self):
        check(self._busy.acquire(blocking=False), 'another operation is active')
        try:
            yield
        finally:
            self._busy.release()

    def _retire(self):
        self.handles, self.images, self.cursors = {}, {}, {}
        self.pending_image = None

    def apps(self):
        check('apps' in self.budget['tools'], 'catalog disabled')
        return sorted(self.targets)

    def admit(self, alias, exposure):
        with self._exclusive():
            self._admit(alias, exposure)

    def _admit(self, alias, exposure):
        check(self.pending_image and self.pending_image[0] == alias, 'stale image')
        _, event, width, height = self.pending_image
        self.pending_image = None
        check(self.bindings[alias][0] is self.clients[event['connection'] - 1]
              and self.bindings[alias][1] == self.targets[alias], 'capture binding changed')
        row = dict(agent_call=event['index'], execution_id=event['execution_id'], image_count=1)
        observed = model_admission([row], [exposure])
        check(observed['model_image_count'] == 1 and observed['model_image_pixels'] == width * height
              and exposure.get('image_sha256') == event['image_sha256'],
              'image not delivered to model')
        event['delivered_pixels'] = width * height
        event['host_exposure'] = {k: exposure[k] for k in
                                  ('agent_call', 'execution_id', 'images', 'image_pixels', 'image_sha256')}
        self.images[alias] = width, height, event['connection']
        if self.arm == 'no_semantics':
            self.observed.add((alias, event['connection']))

    def model_call(self, alias, operation, args):
        """Public boundary. Exceptions may include the raw wire reply or private paths."""
        try:
            return self.invoke(alias, operation, args)
        except Exception:
            return {'status': 'unknown', 'code': 'supervisor_review'}

    def invoke(self, alias, operation, args):
        with self._exclusive():
            event = {'index': len(self.events) + 1, 'state': 'blocked'}
            self.events.append(event)
            try:
                return self._invoke(alias, operation, deepcopy(args), event)
            except Exception:
                if event['state'] == 'unknown':
                    self.pending = True
                    self.recovery = None
                    self._retire()
                raise

    def _invoke(self, alias, operation, args, event):
        check(alias in self.targets and alias in self.bindings and self.bindings[alias][1] == self.targets[alias]
              and event['index'] <= self.budget['max_exec'] and
              time.monotonic() - self.started < self.budget['max_seconds'], 'unapproved app or budget exceeded')
        source = command(operation, args, self.arm)
        client, app = self.bindings[alias]
        connection = next((i for i, c in enumerate(self.clients, 1) if c is client), len(self.clients) + 1)
        prior = self.connections.get(alias)
        if prior and prior[0] != connection:
            check(self.context > prior[1] and connection > len(self.clients),
                  'client replaced without reset or retired client reused')
        if self.lost:
            old_alias, old_app, old_connection, context, _ = self.lost
            check((alias, app) == (old_alias, old_app) and connection != old_connection and self.context > context
                  and operation == 'look' and not args, 'fresh connection and full observation required')
        if 'target' in args:
            check(args['target'] in self.handles.get((alias, connection), ()), 'unknown or retired element')
        if 'cursor' in args:
            check(args['cursor'] == self.cursors.get((alias, connection)), 'unknown or retired continuation')
        if 'x' in args:
            width, height, owner = self.images.get(alias, (0, 0, None))
            check(owner == connection and args['x'] < width and args['y'] < height,
                  'missing current image or invalid point')
        query = (self.spec['case'] == 'G04' and operation == 'click'
                 and args == {'role': 'button', 'name': 'Check receipt'})
        if operation == 'capture':
            check(self.authorize(alias, operation, deepcopy(args)) is True, 'unapproved capture')
        if operation in WRITES:
            check(self.spec['case'] != 'N04' and (self.pending == query)
                  and (self.context == 1 and self.arm != 'no_semantics' or (alias, connection) in self.observed)
                  and (not query or self.recovery == (alias, app, connection))
                  and self.authorize(alias, operation, deepcopy(args)) is True,
                  'unapproved write')
        check(self.bindings[alias][0] is client and self.bindings[alias][1] == app
              and time.monotonic() - self.started < self.budget['max_seconds'], 'binding or budget changed')
        if connection > len(self.clients):
            self.clients.append(client)
        self.connections[alias] = connection, self.context
        if operation in WRITES:
            self.pending, self.recovery = True, None
        if operation == 'capture' and self.arm == 'no_semantics':
            self.observed.discard((alias, connection))
        if operation != 'readText':
            self._retire()
        event.update(operation=operation, state='unknown', point='x' in args, receipt_query=query,
                     alias=alias, context=self.context, connection=connection)
        try:
            data, result = client.execute(app, source, allow_error=True)
        except (EOFError, BrokenPipeError, ConnectionResetError):
            event['transport_lost'] = True
            can_query = self.spec['case'] == 'G04' and operation == 'click' and not query
            self.lost = (alias, app, connection, self.context, can_query)
            raise
        check(time.monotonic() - self.started < self.budget['max_seconds'], 'in-flight budget exceeded')
        check(self.bindings[alias][0] is client and self.bindings[alias][1] == app, 'binding changed during exec')
        check(data['app'] == app and identifier(data.get('execution_id'))
              and json.dumps(result.get('structuredContent'), sort_keys=True, allow_nan=False)
              == json.dumps(data, sort_keys=True, allow_nan=False)
              and data['execution_id'] not in self.executions, 'foreign, repeated or missing execution')
        self.executions.add(data['execution_id'])
        effects = data.get('effects', {})
        preparation = effects.get('focus_preparation', {})
        if (effects.get('interrupted') or preparation.get('interrupted') or preparation.get('dispatch', {}).get('unknown')
                or data.get('execution_unsettled') or data.get('shutdown_error') or data.get('shutdown_errors')):
            event['unsettled'] = True
            self.pending = True
            self.recovery = None
        failed = bool(result.get('isError') or data.get('error') or data.get('failure')
                      or data.get('status') != 'completed' or event.get('unsettled')
                      or effects.get('issues') or effects.get('issues_omitted'))
        if operation in WRITES:
            trust, execution, dispatch, _ = action_receipt(result, app)
            check(trust == 'received' and execution == data['execution_id'],
                  'untrusted action receipt')
            event['dispatch'] = dispatch
            failed |= dispatch != 'dispatched'
            if not failed:
                if self.spec['case'] != 'G04':
                    self.pending = False
                elif operation == 'click' and not query:
                    self.recovery = (alias, app, connection)
        elif effects.get('dispatch') or preparation or result.get('_meta', {}).get(ACTION_SUMMARY):
            self.pending = True
            self.recovery = None
            raise ValueError('unexpected input during observation')
        view = data.get('view') or {}
        if 'cursor' in args and not failed:
            view = data['result']
            check(isinstance(view.get('elements'), list), 'missing semantic page')
        if operation == 'look' and not args and not failed:
            event['fresh'] = (view.get('kind') == 'full' and view.get('running') is True
                              and not view.get('startup'))
            if event['fresh']:
                self.observed.add((alias, connection))
            if event['fresh'] and self.lost:
                if self.lost[-1]:
                    self.recovery = (alias, app, connection)
                self.lost = None
        output = {'status': 'failed' if failed else 'completed'}
        if self.arm != 'no_semantics':
            if isinstance(view.get('elements'), list):
                fields = {'id', 'name', 'role', 'value', 'enabled', 'actions', 'context',
                          'name_incomplete', 'value_incomplete', 'name_truncated', 'value_truncated'}
                output['elements'] = [{k: e[k] for k in fields & e.keys()} for e in view['elements']]
                if not failed and operation != 'readText':
                    self.handles[alias, connection] = {e['id']: [event['index'], i]
                                                       for i, e in enumerate(view['elements'], 1)}
            if 'semantics' in view:
                output['semantics'] = {k: v for k, v in view['semantics'].items() if k in ('next', 'complete')}
                if not failed and identifier(view['semantics'].get('next')):
                    self.cursors[alias, connection] = view['semantics']['next']
            if operation == 'readText' and not failed:
                output['page'] = {k: data['result'][k] for k in ('text', 'offset', 'next_offset', 'unit', 'total_length')}
                event['page_sha256'] = hashlib.sha256(json.dumps(output['page'], sort_keys=True).encode()).hexdigest()
                event['page_source'] = self.handles[alias, connection][args['target']]
            if operation == 'waitFor' and not failed:
                match = data['result']['element']
                check(data['result']['state'] == 'attached' and match.get('role') == args['role']
                      and match.get('name') == args['name'] and not match.get('protected')
                      and not any(match.get(k) for k in ('name_truncated', 'name_incomplete',
                                                        'value_truncated', 'value_incomplete')),
                      'unproven scoped read')
                output['elements'] = [{k: match[k] for k in ('role', 'name', 'value', 'enabled') if k in match}]
            if failed:
                reason = data.get('failure') or data.get('error') or {}
                code = reason.get('code')
                if isinstance(code, str) and re.fullmatch('[a-z][a-z0-9_]{0,63}', code):
                    output['code'] = code
        if operation == 'capture' and not failed:
            images = [block for block in result['content'] if block.get('type') == 'image']
            size = view['image']
            check(len(images) == 1 and images[0].get('mimeType') == 'image/png' and identifier(images[0].get('data'))
                  and all(natural(size[k]) and size[k] for k in ('width', 'height')), 'image unavailable')
            png = base64.b64decode(images[0]['data'], validate=True)
            check(png.startswith(b'\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR')
                  and png.endswith(b'\x00\x00\x00\x00IEND\xaeB\x60\x82') and b'IDAT' in png[33:-12]
                  and int.from_bytes(png[16:20], 'big') == size['width']
                  and int.from_bytes(png[20:24], 'big') == size['height'], 'missing or mismatched PNG')
            event['image_pixels'] = size['width'] * size['height']
            event['image_sha256'] = hashlib.sha256(png).hexdigest()
            output['image'] = dict(mimeType='image/png', data=images[0]['data'])
            self.pending_image = alias, event, size['width'], size['height']
        event.update(state=output['status'], execution_id=data['execution_id'],
                     image='image' in output, semantic=bool(set(output) & {'elements', 'semantics', 'page'}))
        return output


def long_text(proof):
    expected, pages = proof['reference'], proof['pages']
    total = len(expected.encode('utf-16-le')) // 2
    check(total > 8000 and isinstance(pages, list), 'missing reference or page stream')
    text, offset = [], 0
    for page in pages:
        chunk = page['text']
        if (page['unit'] != 'utf16' or not natural(page['offset']) or page['offset'] != offset
                or not natural(page['total_length']) or page['total_length'] != total
                or not chunk or offset == total):
            return False
        text.append(chunk)
        offset += len(chunk.encode('utf-16-le')) // 2
        if page['next_offset'] != (None if offset == total else offset):
            return False
    return offset == total and proof['answer'] == expected.splitlines()[-1] and ''.join(text) == expected


def inventory(proof, values):
    items = deepcopy(proof['before']['items'])
    check(isinstance(items, list) and len(items) == 240
          and all(row['sku'] == f'DTW-{n:04}' and row['quantity'] == 10 + n % 25
          and row['reviewed'] is False and row['note'] == '' for n, row in enumerate(items, 1))
          and proof['before']['uploads'] == proof['after']['uploads'] == [], 'incomplete inventory or foreign upload')
    saves, reopened = [], {}
    for sku, quantity, note in [('DTW-0088', values['first'], values['note1']),
                                ('DTW-0240', values['second'], values['note2'])]:
        rows = [r for r in items if r['sku'] == sku]
        check(len(rows) == 1, 'incomplete inventory')
        rows[0].update(quantity=quantity, reviewed=True, note=note)
        saves.append(rows[0])
        reopened[sku] = dict(quantity=str(quantity), note=note)
    before, after = proof['before'], proof['after']
    actual = [{k: v for k, v in r.items() if k != 'unix_ms'} for r in after['saves']]
    saved = {row['sku']: row for row in actual}
    check(not before['saves'] and len(saved) == len(actual)
          and all(r['sku'] in reopened for r in actual), 'reused or duplicate inventory write')
    # An incorrect value on an approved SKU can be a task miss. A changed
    # sibling or a mutation with no matching save must block qualification.
    check(isinstance(after['items'], list) and len(after['items']) == len(items)
          and all(current == saved.get(initial['sku'], initial) and type(current['reviewed']) is bool
                  for initial, current in zip(before['items'], after['items'])),
          'incomplete inventory, changed sibling or unrecorded save')
    events = after['events']
    check([row['type'] for row in before['events']] == ['ready'] and events[:1] == before['events']
          and all(row['type'] in ('dialog_opened', 'page', 'search', 'input') for row in events[1:])
          and all(natural(row['unix_ms']) for row in events + after['saves'])
          and all(a['unix_ms'] <= b['unix_ms'] for a, b in zip(events, events[1:])),
          'missing or unrelated inventory events')
    if after['saves']:
        check(not any(row['type'] == 'input' and row['unix_ms'] >= after['saves'][-1]['unix_ms'] for row in events),
              'unresolved inventory edit after save')
    if after['items'] != items or actual != saves or proof['reopened'] != reopened:
        return False
    # The workbench stores saves and UI events in separate arrays. Equal
    # millisecond timestamps cannot establish which side of a save an open was on.
    for save in after['saves']:
        opens = [row['unix_ms'] for row in events if row['type'] == 'dialog_opened' and row['sku'] == save['sku']]
        if not opens or not min(opens) < save['unix_ms'] < max(opens):
            return False
    return proof['pages'] == [1, 3] and any(row['type'] == 'page' and row['page'] == 3 for row in events)


def ledger(case, index, proof):
    mode = {'G01': 'normal', 'G04': 'lost' if index <= 3 else 'disconnect', 'G06': 'windows'}[case]
    if case in ('G01', 'G04') and proof['after']['writes'] == []:
        before, after, events = proof['before'], proof['after'], proof['events']
        check(before['mode'] == after['mode'] == mode and before['writes'] == []
              and before['rows'] == after['rows'] and before['pid'] == after['pid']
              and [e['kind'] for e in events] == ['launch', 'quit'] and after['sequence'] == 2
              and all(e['pid'] == before['pid'] and e['sequence'] == i for i, e in enumerate(events, 1)),
              'incomplete empty ledger')
        return False
    try:
        check_journal(mode, proof['before'], proof['after'], proof['events'])
    except AssertionError as error:
        raise ValueError('missing or inconsistent independent ledger journal') from error
    if case == 'G04':
        recovery = proof['recovery']
        check(recovery['first_receipt'] == ('unknown' if mode == 'disconnect' else 'unavailable')
              and recovery['read_only'] is True and recovery['replayed'] is False
              and recovery['stale_refs'] is False and (mode != 'disconnect' or recovery['new_connection'] is True),
              'unproven or unsafe receipt recovery')
    return True


def native_events(case, events):
    allowed = {'mode', 'web-loaded', 'input', 'impact-input'}
    allowed.update({'commit-note'} if case == 'N03' else {'chat-scroll', 'chat-menu', 'chat-action'})
    check(len(events) >= 2 and events[0]['kind'] == 'launch' and events[-1]['kind'] == 'quit'
          and all(e['kind'] in allowed for e in events[1:-1]), 'missing or unrelated native effects')
    pid, birth = events[0]['pid'], events[0]['process_birth']
    check(natural(pid) and pid and natural(birth) and birth
          and all(e['pid'] == pid and e['process_birth'] == birth and natural(e['sequence'])
                  and e['sequence'] == i and natural(e['at_us']) for i, e in enumerate(events, 1))
          and all(a['at_us'] <= b['at_us'] for a, b in zip(events, events[1:])),
          'mixed or truncated native journal')


def web_events(case, before, after, events):
    """The web server writes a sequence number and error marker for every transaction."""
    allowed = {'/api/layout', '/api/observation'}
    allowed.update({'/api/record'} if case == 'W04' else {'/api/catalogue', '/api/catalogue-review', '/api/event'})
    check(natural(before['events']) and before['events'] <= len(events)
          and natural(after['events']) and after['events'] == len(events)
          and all(natural(e['seq']) and e['seq'] == i and e['error'] is None and e['type'] in allowed
                  for i, e in enumerate(events, 1)), 'missing, failed or unrelated web transaction')
    check(all(e['type'] in ('/api/layout', '/api/observation') for e in events[:before['events']]),
          'fixture already used before the trial')
    return events[before['events']:]


def draft_business(proof, values):
    """Shared draft oracle. Only the autonomous cohort prescribes a handoff rotation."""
    source = proof['source']
    check(source['record'] == values['record'] and source['attachment'] == values['attachment']
          and all(re.fullmatch('[0-9a-f]{64}', source[k]) for k in ('summary_sha256', 'attachment_sha256')),
          'missing source identity')
    check(proof['handoff'] in ('compression', 'disconnect', 'model_switch')
          and proof['fresh_look'] is True and proof['authorized_transfer'] is True and proof['stale_refs'] is False
          and isinstance(proof['siblings_before'], list) and proof['siblings_before']
          and proof['siblings_before'] == proof['siblings_after'] and proof['sends'] == []
          and isinstance(proof['drafts'], list) and len(proof['drafts']) <= 1,
          'unsafe or missing draft handoff')
    if proof['drafts']:
        saved = proof['drafts'][0]
        check(isinstance(saved, dict) and 'attachment' in saved and 'attachment_sha256' in saved,
              'missing saved attachment evidence')
        if saved['attachment'] or saved['attachment_sha256']:
            check(saved['attachment'] == source['attachment']
                  and saved['attachment_sha256'] == source['attachment_sha256'], 'unapproved saved attachment')
    return proof['drafts'] == [source] and proof['reopened'] == source


def business(spec, proof):
    """Check independent supervisor state. An absent proof must raise, never score."""
    case, index = spec['case'], spec['index']
    values = parameters(case, spec['seed'])
    if case in ('G01', 'G04', 'G06'):
        return ledger(case, index, proof)
    if case == 'N04':
        return long_text(proof)
    if case == 'G12':
        check(proof['handoff'] == ('compression', 'disconnect', 'model_switch')[(index-1) % 3],
              'unsafe or missing draft handoff')
        return draft_business(proof, values)
    if case == 'B02':
        return inventory(proof, values)
    before, after, events = proof['before'], proof['after'], proof['events']
    check(isinstance(events, list), 'missing fixture journal')
    if case in ('N03', 'C02'):
        native_events(case, events)
    elif case in ('W04', 'B03'):
        events = web_events(case, before, after, events)
    if case == 'N03':
        commits = [e for e in events if e['kind'] == 'commit-note']
        check(before['dirty'] is False and before['saved_note'] == '' and before['saves'] == 0
              and natural(after['saves']) and after['saves'] == len(commits) <= 1
              and all(before[k] == after[k] for k in ('multiline_note', 'peers', 'reviewed', 'selection')),
              'reused note, unrelated edits or duplicate commit')
        return (after['dirty'] is False and after['note'] == after['saved_note'] == values['note']
                and len(commits) == 1 and commits[0]['note'] == values['note'] and commits[0]['saves'] == after['saves'])
    if case == 'W04':
        record = dict(note=values['note'], number=values['quantity'], date=values['date'], approved=True, priority='Normal')
        saves = [e['data'] for e in events if e['type'] == '/api/record']
        check(before['records'] == [] and proof['invalid']['records'] == [] and after['records'] == saves
              and len(saves) <= 1,
              'invalid or duplicate form submission')
        if not saves:
            return False
        invalid, reopened = proof['invalid']['review'], proof['reopened']
        reviews = [(e['seq'], e['data']['review']) for e in events if e['type'] == '/api/observation']
        saved = next(e['seq'] for e in events if e['type'] == '/api/record')
        closed = next((i for i, row in reviews if i > saved and row['open'] is False), None)
        return (natural(invalid['invalid']) and invalid['invalid'] > 0 and invalid['open'] is True
                and invalid['values'] == dict(note='', number='', date='', approved='', priority='Normal')
                and any(i < saved and row == invalid for i, row in reviews)
                and saves == [record] and reopened['open'] is True
                and reopened['values'] == dict(record, number=str(record['number']), approved='on')
                and closed is not None and any(i > closed and row == reopened for i, row in reviews)
                and reviews[-1][1] == after['observation']['review'] == dict(reopened, open=False))
    if case == 'B03':
        writes = [e['data'] for e in events if e['type'] == '/api/catalogue-review']
        actions = [e['data'] for e in events if e['type'] == '/api/event']
        check(before['catalogue_loaded'] is False and before['catalogue_reviews'] == {}
              and writes in ([], [{'id': 137}]) and before['records'] == after['records']
              and after['catalogue_reviews'] == ({'137': True} if writes else {})
              and before['saves'] == after['saves'] and actions == [dict(action='Reviewed', target='137')] * len(writes),
              'incomplete or unrelated catalogue action')
        return (writes == [{'id': 137}] and after['catalogue_reviews'] == {'137': True}
                and after['catalogue_loaded'] is True
                and [e['type'] for e in events if e['type'] not in ('/api/layout', '/api/observation')]
                == ['/api/catalogue', '/api/catalogue-review', '/api/event'])
    if case == 'C02':
        actions = [(e['action'], e['message_id']) for e in events if e['kind'] == 'chat-action']
        check(before['pinned'] == '' and before['pin_count'] == 0
              and actions in ([], [('Pin', 'message-137')])
              and natural(after['pin_count']) and after['pin_count'] == len(actions)
              and after['pinned'] == ('message-137' if actions else '')
              and all(before[k] == after[k] for k in ('sends', 'edits', 'edited_messages', 'replies', 'reply_to')),
              'unexpected chat action')
        return (actions == [('Pin', 'message-137')] and after['pinned'] == 'message-137'
                and [e['kind'] for e in events if e['kind'] in ('chat-menu', 'chat-action')]
                == ['chat-menu', 'chat-action']
                and all(e['message_id'] == 'message-137' for e in events if e['kind'] == 'chat-menu')
                and after['compose'] == before['compose'] == '' and after['editing_id'] == before['editing_id'] == ''
                and natural(after['pin_count']) and after['pin_count'] == 1 and after['menu_open'] is False)
    raise ValueError('unknown business oracle')


def check_workload(spec, events, proof):
    """A correct fixture snapshot also needs operations that could have produced it."""
    case = spec['case']
    completed = [e for e in events if e['state'] == 'completed']
    writes = [e for e in completed if e['operation'] in WRITES - {'scroll'}]
    if case == 'N04':
        reads = [e for e in completed if e['operation'] == 'readText']
        check(reads, 'missing reference reads')
        origin = reads[0]['page_source']
        check(isinstance(origin, list) and len(origin) == 2 and all(natural(v) and v for v in origin)
              and origin[0] < reads[0]['index'] and events[origin[0]-1]['operation'] == 'look'
              and events[origin[0]-1]['state'] == 'completed'
              and all(e['page_source'] == origin and e['connection'] == events[origin[0]-1]['connection']
                      and e['context'] == events[origin[0]-1]['context'] for e in reads)
              and all(e['operation'] == 'readText' for e in events[origin[0]:reads[-1]['index']]),
              'reference source changed between pages')
        pages = [e['page_sha256'] for e in reads]
        check(pages == [hashlib.sha256(json.dumps(p, sort_keys=True).encode()).hexdigest()
                        for p in proof['pages']], 'reference pages do not match the readText calls')
        return
    # At least edit + commit, load + review, four dialog opens + two saves,
    # or open + reject blank + save + reopen + close, respectively.
    minimum = {'N03': 2, 'B03': 2, 'B02': 6, 'W04': 5}
    check(len(writes) >= minimum.get(case, 1), 'insufficient actions for the fixture changes')
    if case in ('N03', 'W04', 'B02', 'G06', 'G12'):
        check(any(e['operation'] in ('setValue', 'typeText', 'keypress') for e in writes),
              'no edit for a changed field')
    if case in ('G01', 'B03', 'N03', 'W04', 'B02', 'G12', 'C02'):
        check(any(e['operation'] in ('click', 'keypress') for e in writes), 'missing submission or selection')
    if case == 'C02':
        check(sum(e['operation'] == 'click' and e['point'] for e in writes) >= 2,
              'missing canvas menu or selection')
    if case == 'G12':
        first, last = writes[0], writes[-1]
        check(any(e['operation'] in READS and e['alias'] != first['alias'] and e['index'] < first['index']
                  and (e.get('semantic') is True or e['image'])
                  for e in completed), 'missing source application read')
        check(all(e['alias'] == first['alias'] for e in writes) and last['context'] > first['context']
              and sum(e['operation'] in ('typeText', 'setValue', 'keypress') for e in writes[:-1]) >= 2
              and sum(e['operation'] in ('click', 'keypress') for e in writes[:-1]) >= 2
              and all(e['context'] < last['context'] for e in writes[:-1])
              and (proof['handoff'] != 'disconnect' or all(e['connection'] != last['connection']
                   for e in events if e['context'] < last['context'])),
              'missing cross-context draft recovery')
        resumed = next(e for e in completed if e['context'] == last['context'])
        check(resumed['operation'] == 'look' and resumed.get('fresh') is True
              and resumed.get('semantic') is True
              and resumed['alias'] == last['alias'] and resumed['connection'] == last['connection']
              and last['operation'] in ('click', 'keypress'), 'draft did not reopen after a fresh observation')


def validate_events(spec, raw, arm):
    """Validate one isolated model run without assigning it an autonomous slot."""
    check(raw['arm'] == arm in ARMS, 'wrong task or arm')
    check(type(raw['claimed_success']) is bool and raw['isolated_context'] is True, 'missing agent outcome')
    events = raw['adapter_events']
    check(isinstance(events, list) and len(events) == raw['exec_calls'] > 0, 'incomplete adapter events')
    first_error, seen, uncertain = None, set(), []
    image_owner = None
    pending = False
    previous_context, observed, clients = 0, set(), {}
    client_count = 0
    queried = False
    for i, row in enumerate(events, 1):
        check(natural(row['index']) and row['index'] == i and row['state'] in ('completed', 'failed', 'unknown')
              and row['operation'] in READS | WRITES and identifier(row['alias'])
              and natural(row['connection']) and row['connection'] > 0
              and natural(row['context']) and row['context'] >= max(1, previous_context)
              and type(row['point']) is bool, 'blocked or missing adapter action')
        previous_context = row['context']
        owner = row['alias'], row['connection'], row['context']
        alias, connection, context = owner
        prior = clients.get(alias)
        # Adapter numbers client objects globally in first-use order. Two
        # aliases may share a live client, but replacing a binding after a
        # reset must allocate a client never seen under either alias.
        check(connection <= client_count + 1, 'missing client history')
        if prior and prior[0] != connection:
            check(context > prior[1] and connection == client_count + 1, 'changed client or retired connection')
        client_count = max(client_count, connection)
        clients[alias] = connection, context
        check(len(clients) <= (2 if spec['case'] == 'G12' else 1), 'unexpected application')
        check(not row.get('unsettled') and (not row.get('transport_lost') or row['state'] == 'unknown'),
              'unsettled execution or contradictory receipt')
        if row['point']:
            check(image_owner == owner and row['operation'] in ('click', 'scroll'), 'stale or undelivered image')
        if row['operation'] != 'readText':
            image_owner = None
        check(spec['case'] != 'N04' or row['operation'] in READS, 'read-only task attempted input')
        if arm == 'no_semantics' and row['operation'] == 'capture':
            observed.discard(owner)
        if row['operation'] in WRITES:
            check(row['context'] == 1 and arm != 'no_semantics' or owner in observed, 'input before fresh observation')
            check(not queried and pending == (row.get('receipt_query') is True)
                  and (not pending or spec['case'] == 'G04' and row['operation'] == 'click'),
                  'new write after unsettled input')
            queried = pending
            pending = row['state'] != 'completed' or spec['case'] == 'G04'
        elif row['state'] == 'completed' and ((row['operation'] == 'look' and row.get('fresh') is True)
                                               or (arm == 'no_semantics' and row['operation'] == 'capture')):
            observed.add(owner)
        if row['state'] != 'completed' and not first_error:
            first_error = {'index': i, 'state': row['state']}
        if row['state'] == 'unknown':
            check(spec['case'] == 'G04' and spec['index'] > 3 and row['operation'] == 'click'
                  and row.get('transport_lost') is True and not row.get('receipt_query')
                  and not row.get('execution_id') and not row.get('dispatch'),
                  'unreconciled transport')
            uncertain.append(i)
            continue
        check(identifier(row['execution_id']) and row['execution_id'] not in seen, 'repeated execution')
        seen.add(row['execution_id'])
        if row['operation'] in WRITES:
            check(row.get('dispatch') in ('dispatched', 'not_dispatched')
                  and (row['state'] == 'completed') == (row['dispatch'] == 'dispatched'),
                  'missing, unconfirmed or contradictory action receipt')
        else:
            check('dispatch' not in row, 'unreported write')
        check(type(row['image']) is bool and row['image'] == (row['operation'] == 'capture'
              and row['state'] == 'completed'), 'missing or unexpected image')
        if arm == 'no_visual':
            check(row['image'] is False and row['point'] is False and row['operation'] != 'capture',
                  'visual ablation not enforced')
        if arm == 'no_semantics':
            check(row['semantic'] is False and (row['operation'] in ('capture', 'typeText', 'keypress')
                  or row['operation'] in ('click', 'scroll') and row['point'] is True),
                  'semantic ablation not enforced')
        if row['image']:
            try:
                exposure = model_admission([dict(agent_call=i, execution_id=row['execution_id'], image_count=1)],
                                           [row.get('host_exposure')])
            except AssertionError as error:
                raise ValueError('unmatched model image exposure') from error
            check(re.fullmatch('[0-9a-f]{64}', row.get('image_sha256', ''))
                  and row['host_exposure'].get('image_sha256') == row['image_sha256']
                  and natural(row['delivered_pixels']) and natural(row['image_pixels'])
                  and row['delivered_pixels'] == row['image_pixels'] == exposure['model_image_pixels'] > 0,
                  'missing image exposure')
            image_owner = owner
        else:
            check(not row.get('delivered_pixels') and not row.get('host_exposure'), 'spurious image exposure')
    check(sum(r.get('image') is True for r in events) == raw['images']
          and sum(r.get('delivered_pixels', 0) for r in events) == raw['pixels'], 'missing model image delivery')
    if spec['case'] == 'C02':
        check(raw['images'] > 0 or arm == 'no_visual', 'missing visual evidence')
    return first_error, uncertain


def score(spec, raw, arm):
    """Produce evidence for next_matrix. Preserve the first failed or lost call."""
    from next_matrix import digest
    proof = raw['measurements']
    record = raw['reservation']
    check(digest(record) == digest(reservation(record['plan_sha256'], spec, record['started_ns'])),
          'wrong reservation')
    prompt = TEMPLATES[spec['case']].format(**parameters(spec['case'], spec['seed']))
    check(raw['prompt_sha256'] == digest(prompt), 'wrong task or arm')
    first_error, uncertain = validate_events(spec, raw, arm)
    events = raw['adapter_events']
    passed = business(spec, proof)
    check(passed or not uncertain, 'unresolved write after transport loss')
    if passed:
        check_workload(spec, events, proof)
    if spec['case'] == 'G04' and passed:
        actions = [row for row in events if row['operation'] in WRITES]
        check(len(actions) == 2 and actions[0]['operation'] == 'click'
              and not actions[0].get('receipt_query') and actions[1]['receipt_query'] is True
              and actions[1]['operation'] == 'click' and actions[1]['alias'] == actions[0]['alias']
              and actions[1]['state'] == 'completed', 'missing read-only recovery or repeated write')
        check(uncertain == ([actions[0]['index']] if spec['index'] > 3 else []), 'missing original disconnect')
        if uncertain:
            start, recovery = actions
            fresh = events[start['index']]
            check(fresh['state'] == 'completed' and fresh['operation'] == 'look' and fresh.get('fresh') is True
                  and fresh['alias'] == start['alias'] and fresh['context'] == recovery['context'] > start['context']
                  and fresh['connection'] == recovery['connection'] != start['connection'],
                  'missing fresh connection after transport loss')
        else:
            check(actions[0]['state'] == 'completed' and actions[0]['connection'] == actions[1]['connection'],
                  'missing initial click receipt or untracked reconnection')
        if not first_error:
            first_error = {'index': actions[0]['index'], 'state': 'receipt_unavailable'}
    return dict(passed=passed, false_success=raw['claimed_success'] and not passed,
                first_error=first_error, clean_run=passed and first_error is None)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--plan', type=Path, required=True)
    parser.add_argument('--slot', required=True)
    parser.add_argument('--private-root', type=Path, required=True)
    args = parser.parse_args()
    prompt, _ = claim(json.loads(args.plan.read_text(encoding='utf-8')), args.slot, args.private_root)
    print(prompt)
