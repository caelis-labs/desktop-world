#!/usr/bin/env python3
"""Owned macOS interruption subprobes. No GUI or input on import or audit.

Only "contention" opens apps. Use a dedicated desktop and a next-native,
acceptance-trace build. Two independent Ledger bundles receive semantic AX
presses. An interrupted script has a final canary press that must never run.

"review" regrades a contention directory, computer_use_target.py --scenario
R01 / R02, or computer_use_scope.py --case external. Set DTW_ACCEPTANCE_RUN_ID
for the original GUI runs to collect the complete owned input monitor. Keep
all original logs and foreground prerequisites. A subprobe cannot certify
physical-input exclusion, loss of desktop access or abnormal process exit.
"""
import argparse
from contextlib import ExitStack
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import time
import uuid

from app_client import AppClient, artifact_identity, require
from computer_use_boundary_cases import interruption_interval, owned_workers
from computer_use_focus import _image_point, observed_pid
from computer_use_scope import SENTINEL, _partial_drag, evaluate_scope_focus, scope_source
from execution_evidence import identifier, indexed_trace, natural, read_rows
from input_impact import Samples, matches_input, paired_delivery, point
from input_impact_audit import is_window_record
from macos_ledger_probe import (CONFIRMED, REVIEW, SOURCE, check_journal, check_response,
                                locator, wait_notice)
from macos_owned_gui_probe import Fixture
from standard_agent_probe import process_table, wait_until


def press(key):
    return 'await ' + locator('button', 'Reviewed', parent=f'Ledger {key}') + '.click();'


OWNER = f'await {REVIEW}.click(); await app.wait({{ms:10000}}); ' + press(139)
CONTENDER = press(138)
READ = wait_notice(CONFIRMED)
PEER = press(137) + ' ' + READ
RECOVER = 'const v=await app.look(); return {elements:v.elements,semantics:v.semantics};'
CLOCK = 'mach_absolute_time()'


def load(path):
    return json.loads(path.read_text(encoding='utf-8'))


def one(entries, reason):
    matches = list(entries)
    require(len(matches) == 1, reason)
    return matches[0]


def positive(value):
    return natural(value) and value > 0


def check_client(cleanup):
    require(positive(cleanup['pid']) and cleanup['forced'] == [] and cleanup['returncode'] == 0
            and cleanup['native_workers_reaped'] is True, 'MCP or native worker cleanup unproven')


def check_interval(span, lo, hi):
    # DispatchTime.uptimeNanoseconds and Darwin's mach_absolute_time share
    # an epoch. Never translate a wall clock stamp to establish this ordering.
    require(isinstance(span, dict) and span.get('clock') == CLOCK
            and all(positive(n) for n in (lo, span.get('start_us'), span.get('end_us'), hi))
            and lo < span['start_us'] <= span['end_us'] < hi, 'unproven client interruption interval')


def exchanges(directory, app=None):
    """Retain every execution in wire order, including no-response requests."""
    frames = read_rows(directory / 'mcp.jsonl')
    calls, replies, cancellations = {}, {}, []
    previous = 0
    for frame in frames:
        stamp, m = frame['at_us'], frame['message']
        require(positive(stamp) and stamp >= previous, 'unordered wire trace')
        previous = stamp
        key = m.get('id')
        if frame['direction'] == 'response':
            require(key not in replies, 'duplicate reply')
            replies[key] = frame
        else:
            require(frame['direction'] == 'request', 'invalid direction')
            if m['method'] == 'notifications/cancelled':
                cancellations.append(frame)
            if m['method'] != 'tools/call':
                continue
            require(m['params']['name'] == 'exec' and positive(key) and key not in calls,
                    'unexpected or duplicate tool call')
            args = m['params']['arguments']
            require(app is None or Path(args['app']).resolve() == app, 'wrong receiver')
            calls[key] = (frame, args)
    result = []
    for key, (frame, args) in calls.items():
        reply = replies.get(key)
        require(reply is None or frame['at_us'] < reply['at_us'], 'reply precedes request')
        result.append({'id': key, 'start': frame['at_us'], 'start_ms': frame['at_unix_ms'],
                       'app': args['app'], 'source': args['source'], 'reply': reply})
    return result, cancellations


def receipt(call, **expected):
    message = call['reply']['message']
    response = message['result']
    data = response['structuredContent']
    texts = [c['text'] for c in response['content'] if c['type'] == 'text']
    require(not message.get('error') and len(texts) == 1 and json.loads(texts[0]) == data,
            'inconsistent MCP receipt')
    check_response(data, response, **expected)
    require(not data.get('failure') or expected.get('error'), 'unexpected failed execution')
    return data


def semantic_action(rows):
    action = one((r for r in rows if r['phase'] in ('prepare', 'dispatch')),
                 'expected one semantic press and no preparation')
    require(action['phase'] == 'dispatch' and action['native_operation'] == 'press'
            and action['route'] == 'semantic' and action['dispatch'] == 'dispatched'
            and action['target_verified'] is True and identifier(action['receiver']),
            'semantic routing not confirmed')
    return action


def trace_path(directory):
    return directory / 'execution-trace/events.jsonl'


def audit_contention(root, report):
    """The owner holds a per-process script reservation, not physical input."""
    require(report['receipt_at_disconnect'] == 'unknown' and report['clock'] == CLOCK,
            'missing disconnect state or incompatible clock')
    target, peer = [Fixture(root / name) for name in ('target', 'peer')]
    plan = {'owner': [(target, OWNER)], 'contender': [(target, CONTENDER), (peer, PEER)],
            'recovery': [(target, READ), (peer, READ)]}
    connections, executions, pids, calls = set(), set(), set(), []
    for name, expected in plan.items():
        cleanup = report['clients'][name]
        check_client(cleanup)
        pids.add(cleanup['pid'])
        wire, cancels = exchanges(root / name)
        require(not cancels and [(c['app'], c['source']) for c in wire] ==
                [(str(f.bundle), source) for f, source in expected], 'unexpected call or replay')
        groups = indexed_trace(read_rows(trace_path(root / name)), report['run_id'])
        require(len(groups) == len(wire) and len({rs[0]['connection'] for rs in groups.values()}) == 1,
                'extra or missing executions')
        for call, (execution, rows) in zip(wire, groups.items()):
            connections.add(rows[0]['connection'])
            executions.add(execution)
            require(rows[-2]['status'] == 'ok' and call['start'] <= rows[-1]['start_us']
                    and (call['reply'] is None or rows[-1]['end_us'] <= call['reply']['at_us']),
                    'trace outside request or failed cleanup')
            if call['reply'] is not None:
                data = call['reply']['message']['result']['structuredContent']
                require(data['execution_id'] == execution, 'wire and native trace disagree')
            calls.append((call, rows))
    require(len(connections) == len(pids) == 3 and len(executions) == 5, 'reused execution or connection')
    (owner, rows), (busy, refused), (other, moved), *reads = calls
    first = semantic_action(rows)
    second = semantic_action(moved)
    require(owner['id'] == report['owner_request'] and rows[-1]['status'] == 'failed'
            and [(r['operation'], r['status']) for r in rows if r['phase'] == 'call'] ==
            [('scene.click', 'ok'), ('scene.wait', 'failed')], 'owner did not stop in the wait')
    waiting = next(r for r in rows if r['phase'] == 'call' and r['operation'] == 'scene.wait')
    require(refused[-1]['status'] == 'failed'
            and [(r['phase'], r['route'], r['dispatch']) for r in refused
                 if r['phase'] in ('prepare', 'dispatch')] == [('dispatch', 'refused', 'not_dispatched')],
            'same-instance reservation did not refuse before dispatch')
    receipt(busy, error='native_input_busy')
    require(moved[-1]['status'] == 'ok' and receipt(other, dispatched=1)['result'] == CONFIRMED,
            'peer effect unconfirmed')
    stop = report['clients']['owner']
    require(stop['observed_workers'] and all(positive(p) for p in stop['observed_workers']),
            'missing original owned worker')
    require(waiting['start_us'] < busy['start'] < busy['reply']['at_us'] < other['start'],
            'contention did not occur during reserved script')
    check_interval(stop['eof'], other['reply']['at_us'], waiting['end_us'])
    if owner['reply'] is not None:
        late = owner['reply']
        require(late['at_us'] >= stop['eof']['start_us'] and late['message']['result']['isError'] is True,
                'early reply or apparent success after disconnect')
    previous = stop['reaped_us']
    require(rows[-1]['end_us'] <= previous, 'owner outlived claimed cleanup')
    for call, trace in reads:
        require(previous < call['start'] and trace[-1]['status'] == 'ok'
                and not any(r['phase'] in ('prepare', 'dispatch') for r in trace)
                and receipt(call)['result'] == CONFIRMED, 'recovery was not a fresh read')
        previous = call['reply']['at_us']
    for fixture, action in ((target, first), (peer, second)):
        events = read_rows(fixture.journal_file)
        before = report['initial'][fixture.root.name]
        check_journal('normal', before, load(fixture.state_file), events)
        require(report['fixtures'][fixture.root.name] == 0 and before['pid'] not in pids
                and action['start_us'] <= events[1]['uptime'] * 1e6 <= action['end_us']
                and previous < events[-1]['uptime'] * 1e6, 'journal from wrong process or time')
        pids.add(before['pid'])
    return {'scenario': 'G09', 'same_instance': 'native_input_busy', 'other_instance': 'semantic',
            'owner_receipt': 'unknown', 'late_reply': owner['reply'] is not None,
            'recovery': 'fresh passive reads', 'writes_per_fixture': 1,
            'unverified': ['physical_global_input_exclusion']}


def close_client(client, name, report):
    if name in report['clients']:
        return
    child = client.transport.child
    row = report['clients'][name] = {'pid': child.pid}
    workers = owned_workers(process_table(), child.pid)
    row['observed_workers'] = sorted(workers)
    row['eof'] = interruption_interval(child.stdin.close)
    child.wait(timeout=12)  # No process signals on a stalled probe.
    row.update(client.close())
    def exited():
        table = process_table()
        return all(table.get(pid, (None, None))[1] != command for pid, command in workers.items())
    wait_until(exited)
    row['reaped_us'] = time.monotonic_ns() // 1000
    check_client(row)


def run_contention(root, binary, report):
    require(sys.platform == 'darwin' and time.get_clock_info('monotonic').implementation == CLOCK,
            'requires macOS and mach_absolute_time')
    require(os.environ.get('DTW_ACCEPTANCE_NO_FOREGROUND') != '1', 'this case requires semantic presses')
    run = os.environ.setdefault('DTW_ACCEPTANCE_RUN_ID', 'g09-' + uuid.uuid4().hex)
    report.update(artifact_identity(binary), run_id=run, clock=CLOCK, initial={}, clients={}, fixtures={},
                  fixture_source_sha256=hashlib.sha256(SOURCE.read_bytes()).hexdigest())
    compiled = root / 'Ledger'
    with (root / 'build.log').open('wb') as log:
        subprocess.run(['xcrun', '--sdk', 'macosx', 'swiftc', '-warnings-as-errors',
                        '-module-cache-path', str(root / 'swift-cache'), str(SOURCE), '-o', str(compiled)],
                       stdout=log, stderr=subprocess.STDOUT, check=True)
    with ExitStack() as stack:
        def quit_fixture(fixture):
            if fixture.child is not None:
                (fixture.root / 'quit').touch()
                report['fixtures'][fixture.root.name] = fixture.child.wait(timeout=8)

        def connect(name, args=()):
            client = AppClient(binary, root / name, mcp_args=args)
            stack.callback(close_client, client, name, report)
            return client

        target, peer = [Fixture(root / name) for name in ('target', 'peer')]
        for fixture in (target, peer):
            fixture.build(compiled=compiled)
            stack.callback(quit_fixture, fixture)
            report['initial'][fixture.root.name] = fixture.start(oracle='normal')
        require(target.child.pid != peer.child.pid, 'need distinct owned processes')
        owner = connect('owner')
        contender = connect('contender')
        request = owner.begin_execute(target.bundle, OWNER)
        report.update(owner_request=request, receipt_at_disconnect='unknown')

        def pending():
            calls, _ = exchanges(owner.output)
            require(len(calls) == 1 and calls[0]['reply'] is None
                    and time.monotonic_ns() // 1000 - calls[0]['start'] < 9_000_000,
                    'owner already settled or interruption window elapsed')
            require(target.state()['writes'] == [137], 'unconfirmed primary write')
            return read_rows(trace_path(owner.output))

        wait_until(lambda: target.state()['writes'])
        wait_until(lambda: any(r['phase'] == 'call' for r in pending()))
        semantic_action(pending())
        data, envelope = contender.execute(target.bundle, CONTENDER, allow_error=True)
        check_response(data, envelope, error='native_input_busy')
        semantic_action(pending())
        require(peer.state()['writes'] == [], 'unexpected peer mutation')
        data, envelope = contender.execute(peer.bundle, PEER, allow_error=True)
        check_response(data, envelope, dispatched=1)
        require(data['result'] == CONFIRMED and peer.state()['writes'] == [137], 'unconfirmed peer')
        semantic_action(pending())
        close_client(owner, 'owner', report)
        recovery = connect('recovery', ('--observe-only',))
        for fixture in (target, peer):
            data, envelope = recovery.execute(fixture.bundle, READ)
            check_response(data, envelope)
            require(data['result'] == CONFIRMED, 'passive read did not recover the receipt')
    require(report['binary_sha256'] == artifact_identity(binary)['binary_sha256'], 'binary changed')
    return audit_contention(root, report)


def native_log(directory, cleanup):
    state = load(directory / 'native-state.json')
    rows = read_rows(directory / 'native-events.jsonl')
    native = cleanup['native']
    require(cleanup['passed'] is True and native['forced'] == [] and native['returncode'] == 0
            and native['pid'] == state['pid'] and positive(state['pid']) and positive(state['process_birth'])
            and not state['write_error'], 'unverified owned fixture cleanup')
    require(rows and rows[0]['kind'] == 'launch' and rows[-1]['kind'] == 'quit', 'truncated journal')
    previous = 0
    for seq, row in enumerate(rows, 1):
        require(row['pid'] == state['pid'] and row['process_birth'] == state['process_birth']
                and positive(row['sequence']) and row['sequence'] == seq and positive(row['at_us'])
                and previous <= row['at_us'], 'mixed process, reordered or incomplete journal')
        previous = row['at_us']
    return state, rows


def drag_preparation(directory, supervisor, state, capture_id, drag):
    """Join a foreground preparation only to this request and capture connection."""
    groups = indexed_trace(read_rows(trace_path(directory)), supervisor['run_id'])
    rows = one((rows for rows in groups.values()
                if any(r['operation'] == 'scene.drag' for r in rows)), 'ambiguous drag trace')
    terminal = rows[-1]
    require(supervisor['fixture_pid'] == state['pid']
            and terminal['connection'] == groups[capture_id][-1]['connection']
            and terminal['start_us'] >= drag['start'] and terminal['script_host_calls'] == 1
            and terminal['status'] == 'failed', 'unbound drag trace')
    if drag['reply']:
        receipt_id = drag['reply']['message']['result']['structuredContent']['execution_id']
        require(terminal['execution_id'] == receipt_id, 'wrong drag execution')
    action = one((r for r in rows if r['phase'] == 'dispatch'), 'ambiguous drag dispatch')
    require(action['native_operation'] == 'drag' and action['dispatch'] in ('unknown', 'dispatched'),
            'no interrupted drag')
    return [r for r in rows if r['phase'] == 'prepare']


def held_drag(events, state, start, terminal, held, *, with_prefix, preparations=()):
    """Match AppKit local monitor events with the independent gesture view."""
    relevant = [r for r in events if r['at_us'] >= start]
    gestures = [r for r in relevant if r['kind'] == 'gesture' and r['phase'] != 'hover']
    partial = _partial_drag(gestures, terminal, 63)
    count = partial['counts']['drag']
    require([r['phase'] for r in gestures] == ['click'] + ['drag'] * count + ['up']
            and held['down'] == 1 and held['up'] == 0 and positive(held['drag']) and held['drag'] <= count,
            'invalid drag order or absent held state')
    raw = [r for r in relevant if r['kind'] in ('input', 'impact-input')]
    before = [r for r in raw if r['sequence'] < gestures[0]['sequence']]
    require(before and before[-1]['type'] == 1, 'missing monitored down')
    down = before[-1]
    if not with_prefix and (before[:-1] or preparations):
        # A background AppKit window can first receive a non-positional
        # key-window pair. A real click, stray key or unmatched up is forbidden.
        prep = one(preparations, 'unexpected input before drag')
        prefix = before[:-1]
        require(prep.get('native_only') is True and prep['end_us'] < down['at_us']
                and [r['type'] for r in prefix] == [1, 2]
                and [r['input_phase'] for r in prefix] == ['button_down', 'button_up']
                and all(r['window'] == down['window'] and r['frontmost_pid'] == state['pid']
                        and is_window_record(r) and matches_input(dict(r, window_record=True), prep)
                        for r in prefix)
                and paired_delivery({'target_pid': state['pid'], 'target_events': prefix}, prep),
                'unproven window preparation before drag')
    elif before[:-1]:
        # Only the foreground-scope case legitimately types before dragging.
        prefix = before[:-1]
        phases = {1: 'button_down', 2: 'button_up', 10: 'key_down', 11: 'key_up', 12: 'modifier'}
        require(with_prefix and all(r['window'] == down['window'] and r['type'] in phases
                and phases[r['type']] == r['input_phase'] for r in prefix),
                'unexpected input before drag')
        for types, operation in (((1, 2), 'click'), ((10, 11, 12), 'keypress')):
            selected = [r for r in prefix if r['type'] in types]
            require(not selected or paired_delivery({'target_pid': state['pid'], 'target_events': selected},
                    {'native_operation': operation, 'start_us': start, 'end_us': down['at_us']}),
                    'unpaired input before drag')
    after = [r for r in relevant if r['sequence'] >= down['sequence']]
    observed = [r for r in after if r['kind'] in ('input', 'impact-input')]
    require([r['type'] for r in observed] == [1] + [6] * count + [2]
            and all(r['kind'] in ('input', 'gesture', 'web-loaded', 'quit') for r in after),
            'extra input, missing release, or effect after drag')
    for i, (raw, gesture) in enumerate(zip(observed, gestures)):
        require(raw['sole_primary'] is True and positive(raw['window']) and raw['window'] == down['window']
                and point([raw.get('x'), raw.get('y')])
                and raw['sequence'] < gesture['sequence']
                and (i == 0 or gestures[i-1]['sequence'] < raw['sequence']), 'ambiguous input receiver or order')
    up = observed[-1]
    require(down['input_phase'] == 'button_down' and up['input_phase'] == 'button_up'
            and all(natural(r['button']) and r['button'] == 0 for r in (down, up)) and down['click_count'] == 1
            and natural(state['pressed_mouse_buttons']) and state['pressed_mouse_buttons'] == 0,
            'unpaired or residual mouse input')
    return gestures[held['drag']], up, partial


def drag_case(root, proof, case):
    """Rebuild the exact source and end sentinel from the original geometry."""
    external = case == 'external'
    directory = root / ('scope' if external else '')
    fixture = root / ('target' if external else 'fixture')
    bundle = fixture / 'ComputerUse.app'
    controls = proof['cleanup']
    require(controls['passed'] is True, 'incomplete cleanup')
    check_client(controls['client' if external else 'mcp'])
    state, events = native_log(fixture, proof['target_cleanup'] if external else controls['fixture'])
    calls, cancels = exchanges(directory / 'mcp', bundle)
    if external:
        require(proof['passed'] is True and proof['contract_pass'] is True, 'scope contract failed')
        detail = proof
    else:
        row = one((r for r in proof['cases'] if r['id'] == case), 'ambiguous target')
        require(proof['selected_scenarios'] == [case] and row['status'] == 'passed', 'target did not pass')
        detail = row['detail']
        require(calls[0]['source'] == "await app.click('Native controls');", 'unexpected setup')
        receipt(calls[0], dispatched=1)
        calls = calls[1:]
    capture, drag, *recovery = calls
    require(capture['source'] == 'await app.capture({full:true});' and drag['id'] == detail['request_id']
            and capture['reply']['at_us'] < drag['start'], 'wrong request or missing geometry')
    captured = receipt(capture, image=True)
    view = captured['view']
    hover = _image_point(view, state['anchors']['gesture-desk'])
    points = [{'x': hover['x'] + i, 'y': hover['y']} for i in range(64)]
    image = view['image']
    left, top, width, height = image['bounds']
    terminal = [left + points[-1]['x'] * width / image['width'], top + points[-1]['y'] * height / image['height']]
    require(points[-1]['x'] < image['width'], 'invalid path')
    if external:
        editor = _image_point(view, state['anchors']['native-multiline-note'])
        source = scope_source(hover, editor, case=case, trigger=proof['trigger'], path=points,
                              external_return=proof['external_return'])
        require(not recovery and not cancels, 'unexpected follow-up or cancellation')
        held = proof['held_at_interruption']
    else:
        source = 'await app.drag({path:' + json.dumps(points) + '});'
        held = detail['held_at_cancel' if case == 'R01' else 'held_at_eof']
    require(drag['source'] == source and proof['clean_run'] is False, 'changed path or false clean run')
    preparations = []
    if not external and trace_path(directory / 'mcp').is_file():
        preparations = drag_preparation(directory / 'mcp', controls['supervisor'], state,
                                        captured['execution_id'], drag)
    last_held, up, partial = held_drag(events, state, drag['start'], terminal, held, with_prefix=external,
                                      preparations=preparations)
    projection = detail['partial_drag' if external else 'partial_path']
    for key in ('counts', 'terminal_screen', 'full_path_samples', 'terminal_reached'):
        require(projection[key] == partial[key], 'summary contradicts raw path')
    if external:
        require([r for r in projection['events'] if r['phase'] != 'hover'] == partial['events'],
                'raw gesture events disagree')
        outcome = focus_interruption(directory, state, events, proof, drag, last_held, up)
    else:
        require(projection['gesture_events'] == partial['events'][1:], 'raw gesture events disagree')
        outcome = transport_interruption(directory, controls, detail, drag, recovery,
                                         cancels, last_held, up, bundle, case)
    return {'scenario': 'G10', 'case': case, 'original_receipt': outcome, 'partial_drag': partial['counts'],
            'focus_pairs': len(preparations) if not external else None, 'paired_release': True,
            'unverified': ['desktop_loss', 'process_crash', 'other_interruption_modes']}


def transport_interruption(root, controls, detail, drag, reads, cancels, held, up, bundle, case):
    mode = 'cancel' if case == 'R01' else 'eof'
    boundary = one(read_rows(root / 'boundary-interruptions.jsonl'), 'missing or duplicate boundary')
    require(detail['interruption_boundary'] == boundary and boundary['mode'] == mode
            and boundary['request_id'] == drag['id'] and detail['input_replayed'] is False
            and Path(boundary['transcript']).resolve() == root / 'mcp/mcp.jsonl', 'wrong interruption')
    span = detail[mode + '_interval']
    check_interval(span, held['at_us'], up['at_us'])
    if case == 'R01':
        cancel = one(cancels, 'missing or repeated cancellation')
        require(cancel['message']['params']['requestId'] == drag['id']
                and span['start_us'] <= cancel['at_us'] <= span['end_us'], 'wrong cancellation')
        destination = root / 'mcp'
    else:
        check_client(detail['cleanup'])
        require(not reads and not cancels and detail['fixture_alive'] is True and detail['workers']
                and all(positive(int(pid)) and ('--dtw-native-worker' in command or '--dtw-scene-worker' in command)
                        for pid, command in detail['workers'].items())
                and detail['mcp_pid'] == detail['cleanup']['pid'] != controls['mcp']['pid'],
                'unproven EOF or recovery reused old process')
        destination = root / 'mcp-after-eof'
        reads, cancels = exchanges(destination, bundle)
        require(not cancels and reads and positive(detail['workers_reaped_us'])
                and span['end_us'] < detail['workers_reaped_us'] < reads[0]['start'],
                'read did not follow original worker cleanup')
    clean = boundary['cleanup_read']
    require(reads and all(r['source'] == RECOVER and r['start'] > up['at_us'] for r in reads)
            and Path(clean['transcript']).resolve() == destination / 'mcp.jsonl'
            and clean['request_id'] == reads[-1]['id'], 'replayed input or premature read')
    for call in reads[:-1]:
        error = call['reply']['message']['result']
        require(error['isError'] is True and error['structuredContent']['error']['code'] == 'busy'
                and not error['structuredContent'].get('effects'), 'only busy reads may precede recovery')
    result = receipt(reads[-1])
    require(result == detail['recovery'] and clean['execution_id'] == result['execution_id']
            and not result.get('effects') and isinstance(result['result']['elements'], list)
            and result['result']['elements'], 'missing independent read')
    original, metric = boundary['async_response'], boundary['async_metric']
    require(metric['is_error'] is True and metric['async_request_id'] == drag['id']
            and metric['provider_execution_id'] != result['execution_id'], 'masked interrupted outcome')
    if drag['reply'] is None:
        require(original['outcome'] == 'no-response' and metric['provider_execution_id'] is None
                and metric['effects']['dispatch']['unknown'] == 1
                and original['observed_until_unix_ms'] >= reads[-1]['reply']['at_unix_ms'],
                'unreceipted input must stay unknown')
        return 'unknown'
    reply = drag['reply']
    envelope = reply['message'].get('result', {})
    data = envelope.get('structuredContent', {})
    effects = data.get('effects', {})
    require(original == {'outcome': 'response', 'frame': reply} and reply['at_us'] >= span['start_us']
            and data.get('execution_id') == metric['provider_execution_id'] and effects == metric['effects']
            and (reply['message'].get('error') or envelope.get('isError') or data.get('error')
                 or effects.get('interrupted') or effects.get('dispatch', {}).get('unknown')),
            'missing, early or apparently successful original receipt')
    return 'interrupted'


def focus_interruption(directory, state, events, proof, drag, held, up):
    witness, log = native_log(directory / 'witness', proof['cleanup']['witness'])
    tp, wp = state['pid'], witness['pid']
    require([r['kind'] for r in log] == ['launch', 'quit']
            and proof['witness'] == witness['witness'] == SENTINEL and wp == proof['witness_pid']
            and tp == proof['target_pid'] and proof['target_identity']['process_birth'] == state['process_birth'],
            'witness received input or process identity mismatch')
    actor = load(directory / 'external-witness.json')
    switch = json.loads(actor['stdout'])
    require(actor['returncode'] == 0 and switch == proof['injection'] and switch['kind'] == 'environment_activation'
            and switch['pid'] == wp and switch['process_birth'] == witness['process_birth']
            and Path(switch['bundle']) == directory / 'witness/ComputerUse.app'
            and held['unix_ms'] < switch['started_unix_ms'] <= switch['ended_unix_ms']
            and switch['started_unix_ms'] < up['unix_ms'], 'wrong actor or late activation')
    samples = read_rows(directory / 'focus.jsonl')
    Samples(samples, 'focus')  # Verify monotonic sample intervals as well as the sequence in wall time.
    returned = proof['external_return']
    observed = evaluate_scope_focus(samples, drag['start_ms'], proof['graded_end_unix_ms'],
                                    tp, wp, case='external', returned=returned)
    require(observed['passed'] and observed['sample_sequence'] == [wp, tp, wp] + ([tp] if returned else [])
            and held['frontmost_pid'] == tp and any(
                observed_pid(r) == wp and r['focus_source'] == 'window_server_psn'
                and held['at_us'] < r['at_us'] <= r['until_us'] < up['at_us']
                and r['unix_ms'] >= switch['started_unix_ms'] for r in samples),
            'no independent focus-loss reading during the drag')
    raw = drag['reply']['message']
    envelope = raw['result']
    data = envelope['structuredContent']
    denied = [{'op': name, 'code': 'focus_changed'} for name in ('drag', 'semantic', 'point', 'keyboard', 'text')]
    effects = data['effects']
    require(proof['execution']['frame'] == raw and proof['execution']['metric']['is_error'] is True
            and data['result']['denied'] == proof['remaining_input_denials'] == denied
            and (effects.get('interrupted') or effects['dispatch'].get('unknown')
                 or envelope.get('isError') or data.get('error') or data.get('failure'))
            and effects['dispatch']['not_dispatched'] >= 4
            and envelope['_meta']['dev.caelis.dtw/action-summary'] ==
            {'execution_id': data['execution_id'], 'effects': effects}, 'suffix not verifiably blocked')
    if returned:
        actor = load(directory / 'external-target.json')
        back = json.loads(actor['stdout'])
        require(actor['returncode'] == 0 and back == proof['return_injection'] and back['pid'] == tp
                and back['process_birth'] == state['process_birth']
                and back['bundle'] == proof['target_identity']['bundle']
                and switch['ended_unix_ms'] < back['started_unix_ms'] <= back['ended_unix_ms']
                < data['result']['suffix_unix_ms'], 'target not returned before blocked suffix')
    require(state['native']['multiline_note'] == proof['expected_text']
            and state['native']['counter'] == proof['counter']['before'] + 3
            and len([r for r in events if r['kind'] == 'increment']) == 3,
            'unexpected final business state')
    return 'focus_changed'


def review(root):
    report = load(root / 'report.json')
    if report.get('scenario') == 'G09':
        require(report.get('error') is None, 'preserved contention failure')
        return audit_contention(root, report)
    if report.get('case') == 'external':
        return drag_case(root, report, 'external')
    case = one(report['selected_scenarios'], 'requires a fresh single-target report')
    require(case in ('R01', 'R02'), 'unsupported interruption target')
    return drag_case(root, report, case)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    modes = parser.add_subparsers(dest='mode', required=True)
    live = modes.add_parser('contention', help='open two owned macOS Ledger apps on a dedicated desktop')
    live.add_argument('--dtw', type=Path, required=True)
    live.add_argument('--output', type=Path, required=True)
    modes.add_parser('review', help='read-only audit of original artifacts').add_argument('directory', type=Path)
    args = parser.parse_args()
    report = {'subprobe_passed': False, 'scenario_passed': False, 'clean_run': False}
    if args.mode == 'contention':
        root = args.output.resolve()
        root.mkdir(parents=True, mode=0o700, exist_ok=False)
        report['scenario'] = 'G09'
    try:
        result = (run_contention(root, args.dtw.resolve(strict=True), report) if args.mode == 'contention'
                  else review(args.directory.resolve(strict=True)))
        report.update(result, subprobe_passed=True)
    except Exception as exc:
        report['error'] = f'{type(exc).__name__}: {str(exc)[:400]}'
    finally:
        if args.mode == 'contention':
            (root / 'report.json').write_text(json.dumps(report, indent=2) + '\n')
    print(json.dumps({key: value for key, value in report.items() if key not in ('initial', 'clients')}))
    return 0 if report['subprobe_passed'] else 1


if __name__ == '__main__':
    raise SystemExit(main())
