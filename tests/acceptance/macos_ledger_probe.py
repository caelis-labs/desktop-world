#!/usr/bin/env python3
"""Owned AppKit G01–G07 controls and G08/G11 process limits using the public stdio apps/exec contract.

Build with --features next-native, then pass --dtw and a fresh --output.
The supervisor alone arranges the reorder and reads the independent journal.
Use --case disabled separately for an ordinary build without next-native.
G07 requires an explicit --case frame* on a single unrotated display. Keep the
fixture visible. The G07 transcript includes cropped PNGs of this fixture.
Repeated runs alternate a fresh client with a client warmed by a read-only
semantic observation. The fixture process and fixture data are always fresh.
DTW_ACCEPTANCE_RUN_ID opts into the private acceptance-trace build's counters.
This is deterministic native evidence, not a model or desktop-witness trial.
"""
import argparse
import base64
import json
import math
import os
from pathlib import Path
import subprocess
import sys
import time

from app_client import AppClient, artifact_identity, require
from execution_evidence import natural, read_rows, settled_ledger_receipt, trace_metrics, write_metrics
from macos_owned_gui_probe import Fixture
from standard_agent_probe import wait_until


SOURCE = Path(__file__).resolve().parents[1] / 'fixtures/ledger/main.swift'
CASES = {
    'unscoped': 'G01', 'normal': 'G01', 'missing': 'G01',
    'duplicate': 'G02', 'duplicate_page': 'G02', 'reorder': 'G03',
    'lost': 'G04', 'disconnect': 'G04', 'verified': 'G04',
    'stale': 'G05', 'animation': 'G05', 'replaced': 'G05', 'windows': 'G06', 'same_title': 'G06',
}
LIMITS = {
    'observe_only': ('--observe-only',),
    'no_foreground': ('--no-foreground',),
    'intersection': ('--observe-only', '--no-foreground'),
}
CASES.update({'observe_only': 'G11', 'no_foreground': 'G08', 'intersection': 'G11'})
FRAMES = ('frame', 'frame_stale', 'frame_patch', 'frame_moved', 'frame_overlay', 'frame_foreign')
CHANGES = {'frame_patch', 'frame_moved', 'frame_overlay'}
NO_WRITE = {'unscoped', 'missing', 'duplicate', 'duplicate_page', 'stale', 'same_title', 'windows', 'disabled',
            'frame_stale', 'frame_foreign', *CHANGES, *LIMITS}
REGION = {'x': 0.5, 'y': 0.25, 'width': 0.5, 'height': 0.5}
SUMMARY = 'Résumé 已复核 🙂'
CONFIRMED = 'Confirmed · 137'


def locator(role, name, *, parent=None, title=None):
    options = {'name': name, 'exact': True}
    if parent:
        options['within'] = {'role': 'group', 'name': parent}
    if title:
        options['inWindow'] = {'title': title}
    return f'app.getByRole({json.dumps(role)}, {json.dumps(options)})'


REVIEW = locator('button', 'Reviewed', parent='Ledger 137')
FIELD = locator('text_field', 'Summary', parent='Ledger 137', title='Ledger desk')


def wait_notice(name):
    return f"return (await {locator('static_text', name)}.waitFor({{state:'attached',timeout:2000}})).element.name;"


def check_visual_change(mode, before, after):
    require(before['revision'] == 0 and before['changed'] is False and before['overlay'] is False, before)
    require(after['revision'] == int(mode == 'frame_patch') and after['changed'] is (mode in CHANGES)
            and after['overlay'] is (mode == 'frame_overlay'), after)
    for name in ('button', 'window'):
        x, y, width, height = before[name]
        expected = [x + 29, y - 17, width, height] if mode == 'frame_moved' else before[name]
        require(after[name] == expected, {'before': before, 'after': after})


def clear_surface(before, state):
    current = state['visual']
    require(state['sequence'] == 1 and not state['writes'] and
            all(current[key] == before[key] for key in ('window', 'button', 'revision')),
            'visual fixture changed before capture')
    return (state['ready'] is True and current['visible'] is True and current['active'] is True
            and natural(current['partial_covers']) and current['partial_covers'] == 0
            and current['display_count'] == 1 and current['changed'] is False and current['overlay'] is False)


def await_surface(fixture, before):
    # Startup readiness can predate connection setup or warmup. Require three
    # fresh, consecutive clear publications before the first capture. Never
    # reacquire focus, or retry a capture or action after this boundary.
    last = fixture.state_file.stat().st_mtime_ns
    count = 0
    samples = 0

    def ready():
        nonlocal count, samples, last
        with fixture.state_file.open('rb') as stream:
            stamp = os.fstat(stream.fileno()).st_mtime_ns
            if stamp <= last:
                return None
            state = json.load(stream)
        require(state['pid'] == fixture.child.pid, 'unexpected visual fixture')
        last = stamp
        samples += 1
        count = count + 1 if clear_surface(before, state) else 0
        if count == 3:
            return dict(samples=samples, clear=count, visual=state['visual'])

    try:
        return wait_until(ready)
    except AssertionError as exc:
        raise AssertionError(f'pre-capture surface unavailable after {samples} samples '
                             f'({count} consecutive clear): {exc}') from exc


def cover_sample(target, foreign, previous=None, *, after=0, original=None):
    """A second owned app must cover the same rectangle across admission."""
    ids = []
    for row in (target, foreign):
        proof = row['cover']
        require(row['mode'] == 'frame_foreign' and row['ready'] is True and row['sequence'] == 1
                and not row['writes'] and proof['opaque'] is True and proof['bundle']
                and all(natural(i) and i > 0 for i in (row['pid'], proof['window']))
                and type(proof['sample']) in (int, float) and math.isfinite(proof['sample'])
                and proof['sample'] > 0 and row['visual']['display_count'] == 1, 'invalid owned cover')
        ids.append(dict(pid=row['pid'], bundle=proof['bundle'], window=proof['window']))
    require(all(ids[0][k] != ids[1][k] for k in ids[0]), 'cover is not a distinct application')
    a, b = target['visual'], foreign['visual']
    require(a['window'] == b['window'] and a['button'] == b['button']
            and not a['changed'] and not b['changed'], 'cover position changed')
    if original is not None:
        check_visual_change('frame_foreign', original['visual'], a)
        require(ids[0] == dict(pid=original['pid'], window=original['cover']['window'],
                               bundle=original['cover']['bundle']), 'original target replaced')
    current = target['cover']
    if not (a['active'] is False and a['full_cover'] is True and b['active'] is True
            and b['visible'] is True and b['partial_covers'] == 0 and natural(current['epoch'])
            and current['epoch'] > 0 and natural(current['streak']) and current['streak'] >= 3):
        require(previous is None, 'cover lost during the check')
        return None
    times = [row['cover']['sample'] for row in (target, foreign)]
    if min(times) <= after:
        return None
    if previous:
        require(previous['identities'] == ids and previous['epoch'] == current['epoch']
                and previous['rect'] == a['window'] and previous['button'] == a['button'],
                'application, mapping or visibility changed')
        if any(t <= last for t, last in zip(times, previous['times'])):
            return None
        require(current['streak'] > previous['streak'], 'no fresh overlap evidence')
    return dict(identities=ids, times=times, rect=a['window'], button=a['button'],
                epoch=current['epoch'], streak=current['streak'])


def frame_point(view, oracle):
    """Only the returned region chooses the click. AppKit independently vetoes an incorrect sample."""
    image = view['image']
    require(image['alignment'] == 'validated' and image['coordinate_space'] == 'image_pixels'
            and not image.get('masked') and image['region'] == REGION
            and isinstance(image['frame'], str) and image['frame'], image)
    regions = image['hit_regions']
    require(natural(image['regions_omitted']) and len(regions) <= 32
            and len(json.dumps(regions, separators=(',', ':')).encode()) <= 4096, image)
    width, height = image['width'], image['height']
    require(natural(width) and natural(height) and min(width, height) >= 32, image)
    handles = {row['id'] for row in view['elements']}
    selected = [row['id'] for row in view['elements'] if row['role'] == 'button' and row.get('name') == 'Review 137']
    require(len(selected) == 1 and len({r['target'] for r in regions}) == len(regions), view)
    for row in regions:
        x, y, w, h = row['rect']
        require(row['target'] in handles and all(natural(n) for n in row['rect'])
                and w > 0 and h > 0 and x + w <= width and y + h <= height, row)
    boxes = [row['rect'] for row in regions if row['target'] == selected[0]]
    require(len(boxes) == 1, image)
    left, top, w, h = boxes[0]
    x, y = left + w // 2, top + h // 2
    require(16 <= x <= width - 16 and 16 <= y <= height - 16, boxes)
    ox, oy, ow, oh = oracle['window']
    crop = [ox + REGION['x'] * ow, oy + REGION['y'] * oh, REGION['width'] * ow, REGION['height'] * oh]
    require(image['canvas_bounds'] == oracle['window'] and image['bounds'] == crop, image)
    sx, sy = crop[0] + (x + 0.5) * crop[2] / width, crop[1] + (y + 0.5) * crop[3] / height
    bx, by, bw, bh = oracle['button']
    require(bx < sx < bx + bw and by < sy < by + bh, {'sample': [sx, sy], 'button': oracle['button']})
    return {'x': x, 'y': y, 'frame': image['frame'], 'guard': 'unchanged_patch'}


def check_journal(mode, initial, final, events):
    """Score the business effects separately from the required protocol evidence."""
    require(initial['mode'] == final['mode'] == mode and initial['pid'] == final['pid'], 'Fixture identity changed')
    require(natural(initial['pid']) and initial['pid'] > 0 and initial['ready'] is True
            and initial['sequence'] == 1 and initial['reordered'] is False
            and initial['writes'] == [] and len(events) == final['sequence'], 'Missing or reused fixture journal')
    kinds = [e['kind'] for e in events]
    require(kinds[:1] == ['launch'] and kinds[-1:] == ['quit'] and events[0]['mode'] == mode, kinds)
    previous = 0
    for n, event in enumerate(events, 1):
        require(event['pid'] == initial['pid'] and natural(event['sequence']) and event['sequence'] == n
                and type(event['uptime']) in (int, float) and math.isfinite(event['uptime'])
                and previous <= event['uptime'], event)
        previous = event['uptime']
    writes = [e for e in events if e['kind'] == 'write']
    keys = [e['key'] for e in writes]
    counts = write_metrics(keys, {137: int(mode not in NO_WRITE)})
    require(counts['business_write_predicate'] and keys == final['writes'], counts)
    expected = ['launch']
    if mode in {'windows', 'same_title'}:
        require(events[0].get('input_witness') is True and events[-1].get('input_balanced') is True,
                'Missing field witness or unpaired input')
        fields = {'pid', 'kind', 'slot', 'document', 'uptime', 'sequence'}
        down = 0
        for event in events[1:-1]:
            kind = event['kind']
            require(mode == 'windows' and kind in ('field_edit', 'key_down', 'key_up', 'modifiers')
                    and set(event) == fields and natural(event['document']) and event['document'] == 0
                    and natural(event['slot']) and event['slot'] == 3,
                    'Unexpected editor, wrong document or unclassified input')
            down += int(kind == 'key_down') - int(kind == 'key_up')
            require(down >= 0, 'Unmatched key release')
            expected.append(kind)
        require(down == 0 and (mode != 'windows' or 'field_edit' in expected),
                'Missing edit evidence or unpaired key')
    if mode == 'reorder':
        expected.append('reorder')
        require(events[1]['slots'] == [3, 5], events)
    if mode in CHANGES:
        expected.append('visual_change')
        require(events[1].get('mode') == mode, events)
    if mode == 'frame_foreign':
        require(events[0].get('input_witness') is True and events[-1].get('input_balanced') is True,
                'missing click monitor')
    if mode in FRAMES:
        check_visual_change(mode, initial['visual'], final['visual'])
    if mode == 'replaced':
        expected.append('document_changed')
        require(events[1].get('previous') is True and events[1].get('current') is True
                and events[1].get('key') == 137, 'Missing same-title document replacement')
    if mode not in NO_WRITE:
        expected.append('write')
        event = writes[0]
        require(event['document'] == 0 and event['slot'] == (5 if mode == 'reorder' else 3), event)
        require(event['lost'] is (mode in {'lost', 'disconnect', 'animation'}), event)
    if mode in {'lost', 'disconnect'}:
        expected.append('check')
        require(events[-2].get('count') == 1 and final['receipt'] == CONFIRMED, events)
    if mode == 'animation':
        expected.append('unrelated_change')
    expected.append('quit')
    require(kinds == expected, {'observed': kinds, 'expected': expected})
    titles = ['Ledger desk']
    if mode in {'windows', 'same_title'}:
        titles.append('Ledger archive' if mode == 'windows' else 'Ledger desk')
    require(initial['titles'] == final['titles'] == titles, final)
    require(initial['receipt'] == (CONFIRMED if mode == 'stale' else 'No reviews'), initial)
    notice = 'Refreshing account history' if mode == 'animation' else CONFIRMED if keys else initial['receipt']
    require(final['receipt'] == notice and final['reordered'] is (mode == 'reorder'), final)
    rows = []
    for document in range(len(titles)):
        for key in range(134, 141):
            duplicate = mode in {'duplicate', 'duplicate_page'} and key == 138
            rows.append({'key': key, 'document': document, 'name': f'Ledger {137 if duplicate else key}',
                         'summary': f'original {document}/{key}' if len(titles) > 1 else ''})
    require(initial['rows'] == rows, initial)
    if mode == 'reorder':
        rows[3], rows[5] = rows[5], rows[3]
    if mode == 'windows':
        rows[3]['summary'] = SUMMARY
    require(final['rows'] == rows, {'expected': rows, 'actual': final['rows']})
    return {'writes': keys, **counts}


def check_response(data, response, *, error=None, dispatched=0, stage=None, image=False):
    require(isinstance(data.get('execution_id'), str) and data['execution_id'], data)
    require(settled_ledger_receipt(data, error), data)
    images = [block for block in response.get('content', []) if block.get('type') == 'image']
    if image is not None:
        require(len(images) == int(image), 'Unexpected or missing screenshot')
    require(len(images) <= 1, 'Multiple images in one result')
    if images:
        info = data['view']['image']
        png = base64.b64decode(images[0]['data'], validate=True)
        require(png[:8] == b'\x89PNG\r\n\x1a\n' and png[12:16] == b'IHDR'
                and int.from_bytes(png[16:20], 'big') == info['width'] > 0
                and int.from_bytes(png[20:24], 'big') == info['height'] > 0, 'PNG dimensions disagree with metadata')
    effects = data.get('effects', {})
    expected = {'execution_id': data['execution_id'], 'effects': effects} if 'effects' in data else None
    summary = response.get('_meta', {}).get('dev.caelis.dtw/action-summary')
    require(summary == expected, 'Trusted MCP action summary disagrees with the retained receipt')
    dispatch = effects.get('dispatch', {})
    require(all(natural(n) for n in dispatch.values()) and dispatch.get('dispatched', 0) == dispatched
            and not dispatch.get('unknown'), data)
    if error is None:
        require(not response.get('isError') and data.get('status') == 'completed'
                and not dispatch.get('not_dispatched'), data)
        return
    failure = data.get('failure', {})
    require(response.get('isError') is True and data.get('error', {}).get('code') == error
            and failure.get('code') == error, data)
    if stage:
        require(failure.get('diagnostics', {}).get('stage') == stage, failure)
    if not dispatched:
        require(dispatch == {'not_dispatched': 1} and failure.get('dispatch') == 'not_dispatched'
                and not effects.get('focus_preparation') and not failure.get('diagnostics', {}).get('focus_preparation'),
                data)
    else:
        require(failure.get('dispatch') == 'dispatched', failure)


class Trial:
    def __init__(self, root, binary, mode):
        self.root, self.binary, self.mode = root, binary, mode
        self.fixture = Fixture(root / 'fixture')
        self.client = None
        self.ids = set()
        self.report = {'mode': mode, 'scenario': 'G07' if mode in FRAMES else CASES.get(mode),
                       'steps': [], 'transports': [], 'passed': False}

    def connect(self):
        directory = self.root / f"mcp-{len(self.report['transports']) + 1}"
        self.client = AppClient(self.binary, directory, mcp_args=LIMITS.get(self.mode, ()))

    def close(self, *, disconnected=False):
        if not self.client:
            return
        client, self.client = self.client, None
        row = {'directory': str(client.output), 'disconnected': disconnected}
        self.report['transports'].append(row)
        cleanup = row['cleanup'] = client.close()
        require(cleanup.get('returncode') == 0 and not cleanup.get('forced')
                and cleanup.get('native_workers_reaped') is True, cleanup)
        run_id = os.environ.get('DTW_ACCEPTANCE_RUN_ID')
        if run_id and not disconnected:
            trace = client.output / 'execution-trace/events.jsonl'
            if not self.report['steps'] and not client.metrics and not trace.exists():
                # A failed precondition can end a connection after initialize
                # but before its first exec. It remains a failed trial.
                row['trace'] = 'no_exec_attempted'
                return
            row['metrics'] = trace_metrics(client.metrics, read_rows(trace), run_id)

    def execute(self, source, **expected):
        step = {'source': source, 'expected': expected}
        self.report['steps'].append(step)
        data, response = self.client.execute(self.fixture.bundle, source, allow_error=True)
        step['response'] = data
        check_response(data, response, **expected)
        require(data['execution_id'] not in self.ids, 'Repeated receipt cannot certify a fresh execution')
        self.ids.add(data['execution_id'])
        return data

    def disconnect_after_write(self):
        # A trailing non-mutating wait holds the response open. Wait for the
        # app's journal, then close stdin and discard the pending reply. Never
        # reissue the request, including when a late response is recorded.
        source = f'await {REVIEW}.click(); await app.wait({{ms:10000}});'
        request = self.client.begin_execute(self.fixture.bundle, source)
        step = {'source': source, 'request': request, 'receipt': 'unknown'}
        self.report['steps'].append(step)
        wait_until(lambda: self.fixture.state()['writes'], timeout=10)
        require(self.fixture.state()['writes'] == [137], self.fixture.state())
        frames = read_rows(self.client.output / 'mcp.jsonl')
        require(not any(f['direction'] == 'response' and f['message'].get('id') == request for f in frames),
                'Write response already arrived before disconnect')
        step['disconnect_us'] = time.monotonic_ns() // 1000
        self.close(disconnected=True)
        self.connect()

    def covered_click(self, click):
        # No model or DTW process can supply the oracle. The second bundle
        # opens only after the target's PNG has been published.
        cover = Fixture(self.root / 'cover')
        proof = self.report['foreign'] = {}
        try:
            cover.build(compiled=self.fixture.executable)
            initial = proof['initial'] = cover.start(oracle=self.mode)
            with (self.fixture.root / 'cover.json').open('x', encoding='utf-8') as stream:
                json.dump(dict(pid=initial['pid'], window=initial['cover']['window']), stream)
            def sample(previous=None, after=0):
                return cover_sample(self.fixture.state(), cover.state(), previous, after=after,
                                    original=self.report['before'])

            before = proof['before'] = wait_until(sample)
            self.execute(f'await app.click({json.dumps(click)});', error='stale_scene', image=False)
            completed = proof['receipt_time'] = time.monotonic()
            proof['after'] = wait_until(lambda: sample(before, completed))
        finally:
            cleanup = proof['cleanup'] = cover.close()
            require(cleanup.get('returncode') == 0 and not cleanup.get('forced'), cleanup)
        events = proof['events'] = read_rows(cover.journal_file)
        final = proof['final'] = cover.state()
        proof['business'] = check_journal(self.mode, initial, final, events)

    def exercise(self):
        mode = self.mode
        if mode in FRAMES:
            options = {'full': True, 'semantics': True, 'boxes': True, 'region': REGION}
            source = f'await app.capture({json.dumps(options)});'
            before = self.report['before']['visual']
            self.report['pre_capture'] = await_surface(self.fixture, before)
            click = frame_point(self.execute(source, image=True)['view'], before)
            if mode == 'frame_foreign':
                return self.covered_click(click)
            if mode == 'frame_stale':
                new = frame_point(self.execute(source, image=True)['view'], before)
                require(new['frame'] != click['frame'], 'Fresh PNG reused the old frame')
            elif mode in CHANGES:
                (self.fixture.root / 'change').touch()
                wait_until(lambda: self.fixture.state()['visual']['changed'])
                check_visual_change(mode, before, self.fixture.state()['visual'])
            # A rejected frame must not trigger another implicit capture.
            self.execute(f'await app.click({json.dumps(click)});', dispatched=int(mode == 'frame'),
                         error=None if mode == 'frame' else 'stale_scene', image=None if mode == 'frame' else False)
            if mode == 'frame':
                wait_until(lambda: self.fixture.state()['writes'] == [137])
        elif mode in LIMITS:
            # The runtime must carry the same launch restriction through each
            # request, including prepared writes and a successful passive read.
            status = 'foreground_required' if mode == 'no_foreground' else 'observation_only'
            for source in (f'await {REVIEW}.click()', 'await app.focus()'):
                self.execute(source, error=status, stage='target')
            result = self.execute(f"return (await {REVIEW}.waitFor({{state:'attached',timeout:0}})).element.name")
            require(result.get('result') == 'Reviewed' and not result.get('effects'), result)
        elif mode == 'disabled':
            self.execute(f'await {REVIEW}.click();', error='unsupported_capability')
        elif mode == 'unscoped':
            data = self.execute(f"await {locator('button', 'Reviewed')}.click();", error='selector_ambiguous')
            candidates = data['failure']['diagnostics']['selector']['candidates']
            groups = [c.get('context') for c in candidates]
            require(len(set(groups)) == 2 and all(group in {f'Ledger {i}' for i in range(134,141)}
                                                  for group in groups), groups)
        elif mode == 'missing':
            for name, parent, stage in [('Reviewed', 'Ledger 999', 'within'), ('Unknown', 'Ledger 137', 'target')]:
                self.execute(f"await {locator('button', name, parent=parent)}.click();",
                             error='selector_not_found', stage=stage)
        elif mode in {'duplicate', 'duplicate_page'}:
            if mode == 'duplicate_page':
                proof = self.execute("""
                    let page = await app.look({role:'group',limit:40});
                    const matches = [];
                    for (let n=1; n<=16; n++) {
                        for (const row of page.elements) if (row.name === 'Ledger 137') matches.push(n);
                        if (!page.semantics.next) return matches;
                        page = await app.look({cursor:page.semantics.next});
                    }
                    throw Error('Unfinished group census');
                """)['result']
                require(len(proof) == 2 and proof[0] < proof[1], proof)
            self.execute(f'await {REVIEW}.click();', error='selector_ambiguous', stage='within')
        elif mode in {'normal', 'reorder'}:
            if mode == 'reorder':
                observed = self.execute("return (await app.look({role:'button'})).elements.filter(e => e.name === 'Reviewed').length;")
                require(observed['result'] == 7, observed)
                (self.fixture.root / 'reorder').touch()
                wait_until(lambda: self.fixture.state()['reordered'])
            data = self.execute(f'await {REVIEW}.click(); ' + wait_notice(CONFIRMED), dispatched=1)
            require(data['result'] == CONFIRMED, data)
        elif mode in {'lost', 'disconnect'}:
            if mode == 'disconnect':
                self.disconnect_after_write()
            else:
                data = self.execute(f'await {REVIEW}.click(); ' + wait_notice('Receipt unavailable'), dispatched=1)
                require(data['result'] == 'Receipt unavailable', data)
            # This button performs an application read only. The journal must
            # show a receipt query after exactly one write, never a second save.
            query = locator('button', 'Check receipt')
            data = self.execute(f'await {query}.click(); ' + wait_notice(CONFIRMED), dispatched=1)
            require(data['result'] == CONFIRMED, data)
        elif mode in {'verified', 'stale', 'animation', 'replaced'}:
            verify = {'role': 'static_text', 'name': CONFIRMED, 'transition': 'appeared', 'timeout': 1400}
            source = f"return await {REVIEW}.click({json.dumps({'verify': verify})});"
            error = {'stale': 'condition_already_true', 'animation': 'verification_unsatisfied',
                     'replaced': 'verification_unknown'}.get(mode)
            data = self.execute(source, dispatched=int(mode != 'stale'), error=error, stage='verify' if error else None)
            before, after, status = {
                'verified': ('absent', 'present', 'satisfied'),
                'animation': ('absent', 'absent', 'unsatisfied'),
                'replaced': ('absent', 'unknown', 'unknown'),
                'stale': ('present', 'not_sampled', 'already_true'),
            }[mode]
            sample = {'call': 1, 'predicate': 'appeared', 'before': before, 'after': after, 'status': status}
            require(data['effects']['verifications'] == [sample], data)
            if mode == 'verified':
                require(data['result']['verification'] == sample and data['result']['outcome']['dispatch'] == 'dispatched', data)
        elif mode in {'windows', 'same_title'}:
            if mode == 'same_title':
                self.execute(f'await {FIELD}.setValue("forbidden");', error='selector_ambiguous', stage='window')
            else:
                data = self.execute(f'const field={FIELD}; await field.setValue({json.dumps(SUMMARY)}); '
                                    f'return await field.waitFor({{value:{json.dumps(SUMMARY)},timeout:2000}});',
                                    dispatched=1)
                require(data['result']['element']['value'] == SUMMARY, data)
                wait_until(lambda: self.fixture.state()['rows'][3]['summary'] == SUMMARY)
        else:
            raise ValueError(mode)

    def run(self, compiled, *, warm=False):
        report = self.report
        report.update(start='warm' if warm else 'cold', started_ns=time.time_ns())
        try:
            self.fixture.build(compiled=compiled)
            report['before'] = self.fixture.start(oracle=self.mode)
            self.connect()
            if warm:
                data = self.execute("await app.look({full:true,role:'button'});")
                require(data['view'].get('elements') and not data.get('effects'), 'Warm-up needs a read-only view')
                self.report['steps'][-1]['warmup'] = True
                require(self.fixture.state()['writes'] == [], 'Warm-up changed the fixture')
            self.exercise()
        except Exception as exc:
            report['error'] = repr(exc)
        finally:
            try:
                self.close()
            except Exception as exc:
                report['transport_error'] = repr(exc)
            try:
                cleanup = report['fixture_cleanup'] = self.fixture.close()
                require(cleanup.get('returncode') == 0 and not cleanup.get('forced'), cleanup)
                events = report['events'] = read_rows(self.fixture.journal_file)
                final = report['after'] = self.fixture.state()
                report['business'] = check_journal(self.mode, report['before'], final, events)
            except Exception as exc:
                report['fixture_error'] = repr(exc)
        report['passed'] = bool(report['steps']) and not any(k.endswith('error') for k in report)
        return report


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--dtw', type=Path, required=True)
    parser.add_argument('--output', type=Path, required=True)
    parser.add_argument('--case', action='append', choices=[*CASES, 'disabled', *FRAMES])
    parser.add_argument('--repeat', type=int, default=1)
    args = parser.parse_args()
    require(sys.platform == 'darwin' and 1 <= args.repeat <= 100, 'Requires macOS and 1–100 fresh trials')
    binary = args.dtw.resolve(strict=True)
    root = args.output.resolve()
    root.mkdir(mode=0o700, parents=True, exist_ok=False)
    compiled = root / 'Ledger'
    with (root / 'build.log').open('wb') as log:
        subprocess.run(['xcrun', '--sdk', 'macosx', 'swiftc', '-warnings-as-errors', '-module-cache-path',
                        str(root / 'swift-cache'), str(SOURCE), '-o', str(compiled)],
                       check=True, timeout=120, stdout=log, stderr=subprocess.STDOUT)
    report = {'artifact': artifact_identity(binary), 'scope': 'owned AppKit and stdio; no model or witness',
              'cases': [], 'passed': False}
    path = root / 'report.json'
    for index in range(args.repeat):
        for mode in args.case or CASES:
            trial = Trial(root / f'{len(report["cases"]) + 1:03d}-{mode}', binary, mode)
            row = trial.run(compiled, warm=bool(index % 2))
            row['trial'] = index + 1
            report['cases'].append(row)
            path.write_text(json.dumps(report, ensure_ascii=False, indent=2) + '\n', encoding='utf-8')
            print(json.dumps({'trial': index + 1, 'case': mode, 'passed': row['passed']}), flush=True)
    report['passed'] = all(r['passed'] for r in report['cases'])
    path.write_text(json.dumps(report, ensure_ascii=False, indent=2) + '\n', encoding='utf-8')
    return 0 if report['passed'] else 1


if __name__ == '__main__':
    raise SystemExit(main())
