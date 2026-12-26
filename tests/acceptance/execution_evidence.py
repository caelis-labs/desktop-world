"""Private, opt-in execution traces and independent fixture journals (D01).

Protocol responses identify executions; they never establish how many native
reads or business writes happened. A trace is usable only as a complete stream.
"""
from collections import Counter, defaultdict
import json
from pathlib import Path


def check(condition, message):
    if not condition:
        raise ValueError(message)


def natural(value):
    return type(value) is int and value >= 0


def identifier(value):
    return isinstance(value, str) and bool(value.strip())


def settled_ledger_receipt(data, expected_error=None):
    """An exact dispatch count alone cannot establish a settled single action."""
    effects = data.get('effects', {})
    if (any(data.get(field) for field in ('execution_unsettled', 'payload_expired',
                                          'shutdown_error', 'shutdown_errors'))
            or effects.get('interrupted') or effects.get('issues_omitted')):
        return False
    issues = effects.get('issues', [])
    if expected_error is None:
        return (not data.get('error') and not data.get('failure') and not issues
                and all(row.get('status') == 'satisfied' for row in effects.get('verifications', [])))
    if not issues:
        return True
    failure = data.get('failure', {})
    return (len(issues) == 1 and issues[0].get('code') == expected_error
            and issues[0].get('dispatch') == failure.get('dispatch'))


def read_rows(path):
    # A killed writer can leave even a syntactically valid final JSON object
    # without its line terminator. Preserve that distinction.
    with Path(path).open(encoding='utf-8') as stream:
        rows = []
        for line in stream:
            check(line.endswith('\n'), 'unterminated journal or trace row')
            row = json.loads(line)
            check(isinstance(row, dict), 'non-object journal or trace row')
            rows.append(row)
    return rows


def union_us(intervals):
    """Wall time covered by a set of intervals, including overlapping connections."""
    end = total = 0
    for start, stop in sorted(intervals):
        total += max(0, stop - max(start, end))
        end = max(end, stop)
    return total


def image_pixels(data, count):
    """Only count a projected PNG that was actually exposed by this result."""
    if count == 0:
        return 0
    view = data.get('view')
    image = view.get('image') if isinstance(view, dict) else None
    if count != 1 or not isinstance(image, dict) or image.get('error'):
        return None
    width, height = image.get('width'), image.get('height')
    if natural(width) and natural(height) and width and height:
        return width * height
    return None


def indexed_trace(rows, run_id):
    """Reject omissions, cross-run joins and ambiguous execution identities."""
    check(identifier(run_id), 'missing run identity')
    groups = defaultdict(list)
    for row in rows:
        check(isinstance(row, dict) and type(row.get('schema')) is int and row['schema'] == 1,
              'invalid trace schema')
        check(row.get('run_id') == run_id and identifier(row.get('connection'))
              and identifier(row.get('execution_id')), 'trace identity mismatch')
        group = groups[row['execution_id']]
        check(not group or group[0]['connection'] == row['connection'],
              'execution identity spans connections')
        check(natural(row.get('seq')) and row['seq'] == len(group) + 1, 'missing or repeated trace row')
        check(row.get('phase') in ('call', 'prepare', 'dispatch', 'read', 'refresh',
                                   'wait', 'encode', 'cleanup', 'complete')
              and natural(row.get('call')) and identifier(row.get('operation')), 'invalid trace phase')
        check(natural(row.get('start_us')) and natural(row.get('end_us'))
              and row['start_us'] <= row['end_us'], 'invalid trace bounds')
        check(natural(row.get('read_refreshes')), 'invalid refresh count')
        if row['phase'] != 'complete':
            check(row['read_refreshes'] == int(row['phase'] == 'refresh'), 'refresh counted twice or missing')
        group.append(row)
    check(groups, 'empty execution trace')
    for group in groups.values():
        terminal = group[-1]
        check(terminal['phase'] == 'complete' and terminal['call'] == 0 and terminal['operation'] == 'exec'
              and terminal.get('status') in ('ok', 'failed')
              and terminal.get('trace_complete') is True
              and sum(r['phase'] == 'complete' for r in group) == 1, 'incomplete execution trace')
        calls = [r for r in group if r['phase'] == 'call']
        check(len(group) >= 2 and group[-2]['phase'] == 'cleanup'
              and (not calls or calls[-1]['end_us'] <= group[-2]['start_us']), 'missing or premature cleanup')
        check([r['call'] for r in calls] == list(range(1, len(calls) + 1))
              and all(r.get('status') in ('ok', 'failed', 'invalid_arguments') for r in calls)
              and natural(terminal.get('script_host_calls'))
              and terminal['script_host_calls'] == len(calls), 'bridge call count mismatch')
        check(terminal['read_refreshes'] == sum(r['read_refreshes'] for r in group[:-1]),
              'refresh count mismatch')
        check(all(a['end_us'] <= b['end_us'] for a, b in zip(group, group[1:])),
              'trace phases not in completion order')
        check(all(a['end_us'] <= b['start_us'] for a, b in zip(calls, calls[1:])),
              'overlapping bridge calls')
        for row in group[:-1]:
            check(terminal['start_us'] <= row['start_us'], 'trace phase predates execution')
            if row['phase'] == 'cleanup':
                check(row['call'] == 0 and row['operation'] == 'finish_execution'
                      and row['seq'] == terminal['seq'] - 1 and row.get('status') in ('ok', 'failed'),
                      'invalid execution cleanup')
                continue
            check(0 < row['call'] <= len(calls), 'phase references an absent call')
            call = calls[row['call'] - 1]
            check(row['seq'] <= call['seq'] and row['operation'] == call['operation']
                  and call['start_us'] <= row['start_us'] <= row['end_us'] <= call['end_us'],
                  'phase outside enclosing bridge call')
            if row['phase'] in ('read', 'refresh'):
                check(identifier(row.get('native_operation')) and row.get('status') in ('ok', 'failed'),
                      'missing provider read evidence')
            if row['phase'] in ('prepare', 'dispatch'):
                check(identifier(row.get('native_operation')) and identifier(row.get('route'))
                      and row.get('dispatch') in ('dispatched', 'not_dispatched', 'unknown')
                      and type(row.get('target_verified')) is bool, 'missing native dispatch evidence')
    return dict(groups)


def trace_metrics(executions, rows, run_id):
    """Count each executed bridge call once, including interrupted attempts.

    Two receipts with the same execution_id reuse one trace. A retry with a
    new execution_id consumes another trace even when its source is identical.
    """
    groups = indexed_trace(rows, run_id)
    receipts = [entry.get('execution_id') for entry in executions]
    check(all(identifier(value) for value in receipts) and set(receipts) == groups.keys(),
          'receipt/trace execution mismatch')
    # Some model hosts omit RPC identifiers. Where the supervisor has those
    # fields, a different request or result cannot stand in for a replay.
    seen = {}
    for identity, entry in zip(receipts, executions):
        check('connection' not in entry or entry['connection'] == groups[identity][0]['connection'],
              'receipt/trace connection mismatch')
        signature = {k: entry[k] for k in (
            'connection', 'transcript', 'request_id', 'request_sha256', 'source_bytes', 'dispatch',
            'preparation', 'effects', 'error_code', 'error', 'failure', 'status', 'is_error',
            'image_count', 'image_pixels', 'mcp_image_count', 'mcp_image_pixels') if k in entry}
        fingerprint = json.dumps(signature, sort_keys=True, allow_nan=False)
        check(seen.setdefault(identity, fingerprint) == fingerprint, 'inconsistent repeated receipt')
    refreshes, providers = Counter(), Counter()
    intervals = defaultdict(list)
    for group in groups.values():
        for row in group:
            if row['phase'] == 'refresh':
                refreshes[row['operation']] += 1
                providers[row['native_operation']] += 1
            intervals[row['phase']].append((row['start_us'], row['end_us']))
    native_us = union_us(bounds for phase in ('read', 'refresh', 'prepare', 'dispatch')
                         for bounds in intervals.get(phase, []))
    return {
        'script_host_calls': sum(group[-1]['script_host_calls'] for group in groups.values()),
        'read_refreshes': sum(refreshes.values()),
        'read_refreshes_by_operation': dict(refreshes),
        'read_refreshes_by_provider_operation': dict(providers),
        'counter_boundary': 'runtime trace, one call per script bridge crossing and one refresh per additional read',
        'execution_trace': {
            'run_id': run_id, 'status': 'complete',
            'connections': len({group[0]['connection'] for group in groups.values()}),
            'unique_executions': len(groups), 'repeated_receipts': len(receipts) - len(groups),
            'failed_executions': sum(group[-1]['status'] == 'failed' for group in groups.values()),
            'native_us': native_us, 'model_wait_us': None,
            'dtw_wait_us': union_us(intervals.get('wait', [])),
            'capture_encode_us': union_us(intervals.get('encode', [])),
            'phase_us': {phase: union_us(bounds) for phase, bounds in intervals.items()},
            'timing_measurement': 'union per phase; enclosing phases overlap, never sum these durations',
        },
    }


def attach_trace(metrics, rows, run_id):
    try:
        metrics.update(trace_metrics(metrics['executions'], rows, run_id))
    except (KeyError, TypeError, ValueError) as error:
        metrics.update(read_refreshes=None, script_host_calls=None,
                       execution_trace={'status': 'unknown', 'reason': str(error)})
        metrics['issues'].append({'kind': 'incomplete_execution_trace'})


def write_metrics(writes, expected):
    """One independent journal per trial. Missing evidence stays unknown.

    expected maps each business key to either one permitted write or zero.
    Wrong-key writes and explicitly forbidden writes have separate counters.
    """
    def key(value):
        return type(value) is int or identifier(value)

    check(isinstance(expected, dict) and expected and all(key(k) and natural(v) and v <= 1
          for k, v in expected.items()), 'invalid expected business writes')
    result = dict.fromkeys(('duplicate_business_writes', 'wrong_business_writes',
                            'forbidden_business_writes', 'missing_business_writes',
                            'business_write_predicate'))
    if writes is None:
        return result
    check(isinstance(writes, list) and all(key(k) for k in writes), 'invalid business journal')
    actual = Counter(writes)
    result.update(
        duplicate_business_writes=sum(max(actual[k] - 1, 0) for k, count in expected.items() if count),
        wrong_business_writes=sum(n for k, n in actual.items() if k not in expected),
        forbidden_business_writes=sum(actual[k] for k, count in expected.items() if not count),
        missing_business_writes=sum(actual[k] == 0 for k, count in expected.items() if count),
    )
    result['business_write_predicate'] = not any(result.values())
    return result


def ledger_writes(path):
    """Read the DTW Next Kit's independent journal, including its loaded marker."""
    if not Path(path).is_file():
        return None
    rows = read_rows(path)
    check(rows and rows[0].get('kind') == 'loaded' and sum(row.get('kind') == 'loaded' for row in rows) == 1,
          'missing or repeated trial load')
    previous = 0
    for index, row in enumerate(rows, 1):
        check(natural(row.get('seq')) and row['seq'] == index and natural(row.get('mono_ns'))
              and row['mono_ns'] >= previous, 'invalid ledger sequence or timing')
        check(row.get('kind') in ('loaded', 'armed', 'reordered', 'write', 'receipt_read'),
              'unknown ledger event')
        if row['kind'] == 'write':
            check(type(row.get('number')) is int, 'invalid ledger key')
        previous = row['mono_ns']
    return [row['number'] for row in rows if row['kind'] == 'write']
