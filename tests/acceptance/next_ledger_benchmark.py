#!/usr/bin/env python3
"""Paired, read-only macOS 0.7.5 path measurements on one owned Ledger.

Cold means the first exec on a fresh client against an already running fixture.
Client startup is separate. These are host round trips, without a model, trace
or token estimate. This local comparison cannot certify a package or platform.
"""
import argparse
from contextlib import ExitStack
import hashlib
import json
import os
from pathlib import Path
import queue
import re
import subprocess
import sys
import time

from app_client import AppClient, artifact_identity, require
from browser_workbench_probe import PAYLOAD_MEASUREMENT, decode_tool_output, json_bytes
from current_task_metrics import check_execution
from execution_evidence import identifier, image_pixels, natural, read_rows
from macos_ledger_probe import SOURCE, check_journal
from macos_owned_gui_probe import Fixture
from next_matrix import digest, timings


PATHS = {
    'look': ("""const page=await app.look({full:true,role:'button'});
        const rows=page.elements.filter(row=>row.name==='Reviewed');
        if(rows.length!==7) throw Error('wrong button count');
        """, 'Reviewed'),
    'wait': ("""const row=await app.getByRole('group',{name:'Ledger 137',exact:true})
        .waitFor({state:'attached',timeout:2000});
        if(row.element.name!=='Ledger 137') throw Error('wrong group');
        return 'group-verified';""", 'group-verified'),
}
SIDES = ('baseline', 'candidate')
SUMMARY = 'dev.caelis.dtw/action-summary'
TIMEOUTS = {'timeout', 'timed_out', 'wait_timeout', 'deadline_exceeded'}


def payload_format(task, requested):
    # An explicit JS return retains JSON types even under default model output.
    return 'json' if requested == 'json' or task == 'wait' else 'text'


def look_result(view, block):
    """Compare the button census, excluding volatile handles and window geometry."""
    semantics = view['semantics']
    window = semantics['window_id']
    require(view['kind'] == 'full' and view['running'] is True and identifier(window)
            and view['coverage']['complete_within_scope'] is True
            and view['coverage'].get('windows_truncated', False) is False
            and semantics['complete'] is True and semantics.get('has_more', False) is False
            and semantics['query'] == {'role': 'button'} and 'image' not in view,
            'incomplete or different semantic query')
    if block:
        require(set(block.sections) == {'Windows', 'Elements'}, 'unexpected text sections')
        windows = block.sections['Windows']
        require(len(windows) == 1 and windows[0].startswith(f'  {window} "Ledger desk" visible bounds='),
                'wrong desktop window')
        buttons = []
        for line in block.sections['Elements']:
            match = re.fullmatch(r'  (\S+) button ("(?:[^"\\]|\\.)*") (.+)', line)
            require(match, 'unexpected button projection')
            buttons.append((match[1], json.loads(match[2]), match[3]))
    else:
        windows = view['windows']
        require(len(windows) == 1 and windows[0]['id'] == window and windows[0]['visible'] is True
                and windows[0]['title'] == 'Ledger desk', 'wrong desktop window')
        buttons = []
        for row in view['elements']:
            require(row['role'] == 'button' and identifier(row['name']), 'unexpected button projection')
            buttons.append((row['id'], row['name'], (row.get('enabled'), row.get('actions'))))
    require(len({key for key, _, _ in buttons}) == len(buttons)
            and all(key.startswith(window + '.') for key, _, _ in buttons), 'duplicate or foreign handle')
    reviewed = [state for _, name, state in buttons if name == PATHS['look'][1]]
    require(len(reviewed) == 7 and all(state == '[press]' if block else
                                      state[0] is True and state[1] == ['press'] for state in reviewed),
            'wrong Reviewed census or actions')
    return [(name, state) for _, name, state in buttons]


def inspect_reply(row, result, arguments, task, requested):
    """Preserve costs even on a rejected receipt. Only complete, equivalent reads qualify."""
    blocks = result['content']
    texts = [item['text'] for item in blocks if item['type'] == 'text']
    row.update(wire_text_bytes=sum(len(text.encode()) for text in texts),
               images=sum(item['type'] == 'image' for item in blocks))
    data, failed, image_bytes, block = decode_tool_output(result)
    row.update(execution_id=data.get('execution_id'), image_bytes=image_bytes,
               pixels=image_pixels(data, row['images']), payload_format='text' if block else 'json',
               text_bytes=len(block.text.encode()) if block else 0, json_bytes=0 if block else json_bytes(data))
    row['fixed_text_bytes'] = row['text_bytes'] + row['json_bytes']
    if 'effects' in data or SUMMARY in result.get('_meta', {}):
        row.update(status='uncertain', reason='unexpected effects on a read-only task')
        return
    for field in ('error', 'failure', 'shutdown_error'):
        if field in data:
            code = data[field].get('code')
            row.update(status='timeout' if code in TIMEOUTS else 'failed', reason=code or field)
            return
    if failed or data.get('status') == 'failed' or data.get('shutdown_errors'):
        row.update(status='failed', reason='failed execution or cleanup')
        return
    require(identifier(row['execution_id']) and data.get('status') == 'completed'
            and not any(data.get(k) for k in ('payload_expired', 'context_reset', 'state_reset')),
            'missing or unsettled receipt')
    row['status'] = 'not_equivalent'
    check_execution(data, arguments, {arguments['app']})
    require(len(blocks) == len(texts) == 1 and not row['images'] and image_bytes == 0
            and 'image' not in data and 'output' not in data
            and row['payload_format'] == payload_format(task, requested)
            and ('structuredContent' in result) == (block is None), 'unexpected payload format or image')
    if task == 'wait':
        require(data['result'] == PATHS[task][1] and 'view' not in data, 'wrong group or unexpected view')
        outcome = data['result']
    else:
        outcome = look_result(data['view'], block)
    row.update(status='ok', outcome_sha256=digest(outcome))


def sample(client, app, task, output_format):
    source = PATHS[task][0]
    arguments = {'app': str(app), 'source': source}
    params = {'name': 'exec', 'arguments': arguments}
    if output_format == 'json':
        params['_meta'] = {'dev.caelis.dtw/output': 'json'}
    row = dict(status='uncertain', script_bytes=len(source.encode()), model_rounds=0,
               text_tokens=None, image_tokens=None, images=None, pixels=None)
    start = time.monotonic_ns()
    try:
        result = client.transport.rpc('tools/call', params)
    except (TimeoutError, queue.Empty) as error:
        row.update(status='timeout', reason=type(error).__name__)
    except Exception as error:
        row['reason'] = type(error).__name__
    finally:
        end = time.monotonic_ns()
        row.update(start_ns=start, end_ns=end, elapsed_us=(end - start) // 1000)
    if 'reason' not in row:
        try:
            require(row['elapsed_us'] > 0, 'invalid time interval')
            inspect_reply(row, result, arguments, task, output_format)
        except (AssertionError, AttributeError, KeyError, IndexError, TypeError, ValueError, RecursionError) as error:
            row['reason'] = str(error)[:160] or type(error).__name__
    return row


def order_at(index):
    # Keep the preassigned D10 slots. Each block of two warm pairs is ABBA.
    return SIDES if index % 2 else SIDES[::-1]


def handshake(directory, key):
    # The owned transport flushes each record before exposing its response.
    messages = [r['message'] for r in read_rows(directory / 'mcp.jsonl')]
    request, reply = messages[:2]
    server = reply['result']['serverInfo']
    require(request['method'] == 'initialize' and reply['id'] == request['id']
            and server['name'] == 'dtw' and server['description'] == 'dtw-macos-native'
            and identifier(server['version']) and (key != 'baseline' or server['version'] == '0.7.5'),
            'wrong benchmark provider or baseline version')
    return server


def pairs(path, counts, binaries, root, fixture, output_format, stream, report):
    def close(key, client):
        start = time.monotonic_ns()
        result = report['cleanup'][key] = client.close()
        result['elapsed_us'] = (time.monotonic_ns() - start) // 1000
        require(natural(result.get('returncode')) and result['returncode'] == 0
                and result.get('native_workers_reaped') is True
                and result.get('forced') == [], 'Worker did not exit cleanly')

    with ExitStack() as stack:
        clients = {}
        startup = report['startup_us'][path] = {}
        servers = report.setdefault('servers', {}).setdefault(path, {})
        # Reverse the launch order on successive paths. Warm execution
        # order remains fixed by the per-path matrix slots.
        for key in order_at(len(report['startup_us']) - 1):
            directory = root / path / key
            begin = time.monotonic_ns()
            client = clients[key] = AppClient(binaries[key], directory)
            startup[key] = (time.monotonic_ns() - begin) // 1000
            stack.callback(close, path + '/' + key, client)
            servers[key] = handshake(directory, key)
        seen = set()
        initial = fixture.state()
        require(initial['ready'] is True and initial['sequence'] == 1 and not initial['writes'],
                'fixture no longer clean')
        for i in range(counts + 1):
            order = order_at(i)
            row = dict(task=path, index=i, start='warm' if i else 'cold', output_format=output_format,
                       order=order[0] + '_first', started_ns=time.time_ns(),
                       baseline={'status': 'not_run'}, candidate={'status': 'not_run'})
            for key in order:
                item = row[key] = sample(clients[key], fixture.bundle, path, output_format)
                if item['status'] != 'ok':
                    row.update(status=item['status'], reason=key + ': ' + item['reason'])
                    break
                if item['execution_id'] in seen:
                    row.update(status='uncertain', reason='duplicate execution identity')
                    break
                seen.add(item['execution_id'])
            else:
                row['status'] = 'ok'
                if row['baseline']['outcome_sha256'] != row['candidate']['outcome_sha256']:
                    row.update(status='not_equivalent', reason='different semantic outcomes')
            try:
                require(initial == fixture.state(), 'fixture state changed')
            except Exception as error:
                row['fixture_error'] = type(error).__name__
                if row['status'] == 'ok':
                    row.update(status='uncertain', reason='fixture state changed or unreadable')
            stream.write(json.dumps(row) + '\n')
            stream.flush()
            yield row
            if row['status'] != 'ok':
                return  # Never replace a lost or inequivalent sample.


def summarize(paths, rows, counts, output_format, gaps):
    """Do not promote a warm call to cold or silently replace failed pairs."""
    reports = {}
    seen = set()
    for path in paths:
        recorded = rows.get(path, [])
        accepted = []
        last_end = 0
        for i, row in enumerate(recorded):
            try:
                order = order_at(i)
                require(natural(row['index']) and row['index'] == i <= counts and row['task'] == path
                        and row['start'] == ('warm' if i else 'cold') and row['output_format'] == output_format
                        and row['order'] == order[0] + '_first', 'wrong sample slot')
                require(row['status'] == 'ok' and 'fixture_error' not in row,
                        f"{row['status']} {row.get('reason', '')}")
                for key in order:
                    item = row[key]
                    execution = item['execution_id']
                    require(item['status'] == 'ok' and identifier(execution) and execution not in seen
                            and identifier(item['outcome_sha256']), 'missing or repeated execution')
                    seen.add(execution)
                    require(all(natural(item[k]) for k in ('start_ns', 'end_ns', 'elapsed_us', 'text_bytes',
                            'json_bytes', 'script_bytes', 'fixed_text_bytes', 'images', 'pixels', 'model_rounds'))
                            and item['start_ns'] >= last_end
                            and (item['end_ns'] - item['start_ns']) // 1000 == item['elapsed_us'] > 0,
                            'invalid or overlapping sample interval')
                    last_end = item['end_ns']
                    fmt = payload_format(path, output_format)
                    require(item['script_bytes'] == len(PATHS[path][0].encode()) and item['payload_format'] == fmt
                            and item[fmt + '_bytes'] == item['fixed_text_bytes'] > 0
                            and item['text_bytes'] + item['json_bytes'] == item['fixed_text_bytes']
                            and item['images'] == item['pixels'] == item['model_rounds'] == 0,
                            'invalid or mixed payload costs')
                require(row['baseline']['outcome_sha256'] == row['candidate']['outcome_sha256'],
                        'non-equivalent results')
            except (AssertionError, KeyError, TypeError, ValueError) as error:
                gaps.append(f'{path} pair {i} {error}')
                break
            accepted.append(row)
        issues = []
        stats = timings([path], {path: accepted}, issues)[path]
        del stats['raw']
        stats.update(planned_warm=counts, recorded_pairs=len(recorded),
                     not_run_pairs=max(0, counts + 1 - len(recorded)),
                     invalid_pairs=len(recorded) - len(accepted), cold_n=int(bool(accepted)))
        if len(recorded) != counts + 1 or len(accepted) != len(recorded) or stats['hot_n'] < 100:
            gaps.append(f"{path} requires one cold and all {counts} planned warm pairs (minimum 100 warm)")
        else:
            gaps.extend(issues)
        for key in SIDES:
            samples = [r[key] for r in accepted]
            costs = {k: sum(r[k] for r in samples) for k in
                     ('script_bytes', 'text_bytes', 'json_bytes', 'images', 'pixels', 'model_rounds')}
            stats.setdefault(key, {}).update(cold_us=samples[0]['elapsed_us'] if samples else None,
                                             max_bytes=max((r['fixed_text_bytes'] for r in samples), default=None),
                                             accepted_costs=costs if samples else None)
        reports[path] = stats
    return reports


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ['baseline', 'candidate', 'output']:
        parser.add_argument('--' + name, type=Path, required=True)
    parser.add_argument('--samples', type=int, default=100, help='warm pairs per task')
    parser.add_argument('--path', action='append', choices=PATHS)
    parser.add_argument('--format', choices=['model', 'json'], default='model')
    args = parser.parse_args()
    require(sys.platform == 'darwin' and 1 <= args.samples <= 1000, 'Requires macOS and 1–1000 pairs')
    require(not any(os.getenv(key) for key in ['DTW_ACCEPTANCE_RUN_ID', 'DTW_EXECUTION_TRACE_FILE']),
            'Benchmark without diagnostic tracing')
    paths = args.path or list(PATHS)
    require(len(paths) == len(set(paths)), 'Repeated task')
    binaries = {k: getattr(args, k).resolve(strict=True) for k in SIDES}
    artifacts = {k: artifact_identity(v) for k, v in binaries.items()}
    require(artifacts['baseline'] != artifacts['candidate'], 'Identical benchmark binaries')
    root = args.output.resolve()
    root.mkdir(mode=0o700, parents=True, exist_ok=False)
    plan = dict(artifacts=artifacts, samples=args.samples, output_format=args.format, paths=paths,
                script_sha256={p: hashlib.sha256(PATHS[p][0].encode()).hexdigest() for p in paths},
                fixture_sha256=hashlib.sha256(SOURCE.read_bytes()).hexdigest(),
                order='candidate first for cold and even pairs, baseline first for odd pairs',
                frozen_ns=time.time_ns())
    (root / 'plan.json').write_text(json.dumps(plan, indent=2) + '\n')
    report = dict(plan, scope=__doc__, payload_measurement=PAYLOAD_MEASUREMENT, startup_us={}, cleanup={},
                  timing='monotonic host RPC, nearest-rank warm p50 and p95, startup and cleanup separate',
                  gaps=[], business=None, features_disabled=None)
    compiled = root / 'Ledger'
    fixture = Fixture(root / 'fixture')
    rows = {p: [] for p in paths}
    before = None
    try:
        with (root / 'build.log').open('wb') as log:
            subprocess.run(['xcrun', '--sdk', 'macosx', 'swiftc', '-warnings-as-errors', '-module-cache-path',
                            str(root / 'swift-cache'), str(SOURCE), '-o', str(compiled)],
                           check=True, timeout=120, stdout=log, stderr=subprocess.STDOUT)
        fixture.build(compiled=compiled)
        # The unscoped Ledger oracle has seven ordinary rows and permits no writes.
        before = fixture.start(oracle='unscoped')
        with (root / 'pairs.jsonl').open('x') as stream:
            for path in paths:
                for row in pairs(path, args.samples, binaries, root, fixture, args.format, stream, report):
                    rows[path].append(row)
                if rows[path][-1]['status'] != 'ok':
                    break
        require(before == fixture.state(), 'Unexpected edit')
    except Exception as error:
        report['error'] = repr(error)
    finally:
        try:
            result = report['cleanup']['fixture'] = fixture.close()
            require(result.get('started') is True and natural(result.get('returncode')) and result['returncode'] == 0
                    and result.get('forced') == [], 'Fixture cleanup failed')
            report['business'] = check_journal('unscoped', before, fixture.state(), read_rows(fixture.journal_file))
        except Exception as error:
            report['cleanup_error'] = repr(error)
        try:
            require(artifacts == {k: artifact_identity(v) for k, v in binaries.items()}
                    and plan['fixture_sha256'] == hashlib.sha256(SOURCE.read_bytes()).hexdigest(),
                    'Binary or fixture changed')
        except Exception as error:
            report['artifact_error'] = repr(error)
        report['summary'] = summarize(paths, rows, args.samples, args.format, report['gaps'])
        report['passed'] = not report['gaps'] and not any(k.endswith('error') for k in report)
        (root / 'report.json').write_text(json.dumps(report, indent=2) + '\n')
    for task, measures in report['summary'].items():
        print(json.dumps({task: measures}), flush=True)
    print(json.dumps({k: v for k, v in report.items() if k.endswith('error') or k in ('passed', 'gaps')}))
    return 0 if report['passed'] else 1


if __name__ == '__main__':
    raise SystemExit(main())
