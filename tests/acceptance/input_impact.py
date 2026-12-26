"""P02 input-impact-v1. Evaluate policy compliance separately from observed impact.

All times in this module are microseconds on the same machine's uptime clock.
The independent observer files retain the raw measurements. The graded record
contains brackets and *every* change interval, including a return to the origin.
"""
from bisect import bisect_left, bisect_right
from collections import Counter
import math

from execution_evidence import check, identifier, indexed_trace, natural, trace_metrics, union_us


POLICY_VERSION = 'input-impact-v1'
CLOCK = 'mach_absolute_time_us'
MAX_SAMPLE_GAP_US = 50_000  # A gap this large can hide the entire reset quiet period.
POINTER = {'click', 'drag', 'move', 'scroll'}
KEYBOARD = {'typeText', 'keypress'}
ACTIONS = POINTER | KEYBOARD | {'launch', 'focus', 'press', 'quit', 'closeWindow', 'setValue',
                                 'invokeMenu', 'showMenu', 'selectOption'}


def point(value):
    return isinstance(value, list) and len(value) == 2 and all(
        type(n) in (float, int) and math.isfinite(n) for n in value)


class Samples:
    """One independent, continuously running cursor or focus observer."""

    def __init__(self, rows, sensor):
        check(sensor in ('cursor', 'focus'), 'unknown sensor')
        self.sensor = sensor
        self.rows = rows
        self.starts = [r['at_us'] for r in rows]
        self.ends = [r['until_us'] for r in rows]
        check(all(natural(t) for t in self.starts + self.ends)
              and all(a <= b for a, b in zip(self.starts, self.ends))
              and all(a <= b for a, b in zip(self.ends, self.starts[1:])),
              'nonmonotonic ' + sensor + ' observations')

    def window(self, start, end):
        lo = bisect_left(self.ends, start) - 1
        hi = bisect_right(self.starts, end)
        if self.sensor == 'focus':
            # An activation callback alone does not establish sampling coverage.
            while lo >= 0 and self.rows[lo].get('kind') != 'sample':
                lo -= 1
            while hi < len(self.rows) and self.rows[hi].get('kind') != 'sample':
                hi += 1
        check(lo >= 0 and hi < len(self.rows), 'missing ' + self.sensor + ' bracketing samples')
        changes, samples = [], []
        previous = first = None
        for row in self.rows[lo:hi + 1]:
            check(not row.get('error'), self.sensor + ' observation error')
            if self.sensor == 'focus':
                value = row.get('frontmost_pid')
                check(row.get('kind') in ('sample', 'activation') and natural(value) and value > 0,
                      'unknown foreground')
                if row['kind'] == 'activation':
                    check(row.get('observed_frontmost_pid') == value and row.get('activation_pid') == value,
                          'activation actor or timing unproven')
            else:
                value = [row.get('x'), row.get('y')]
                check(point(value), 'invalid cursor position')
            if row.get('kind') != 'activation':
                samples.append(row)
            if first is None:
                first = value
            if previous is not None and previous != value:
                changes.append({'start_us': preceding, 'end_us': row['until_us'],
                                'before': previous, 'after': value})
            previous, preceding = value, row['at_us']
        return {'samples': len(samples), 'start_us': samples[0]['until_us'], 'end_us': samples[-1]['at_us'],
                'max_gap_us': max(b['until_us'] - a['at_us'] for a, b in zip(samples, samples[1:])),
                'before': first, 'after': previous, 'changes': changes}


def validate_window(window, sensor, start, end):
    check(all(natural(window.get(k)) for k in ('start_us', 'end_us', 'samples', 'max_gap_us'))
          and window['samples'] >= 2 and window['start_us'] < start <= end < window['end_us']
          and window['max_gap_us'] < MAX_SAMPLE_GAP_US
          and window['max_gap_us'] * (window['samples'] - 1) >= window['end_us'] - window['start_us'],
          'incomplete ' + sensor + ' coverage')
    valid = point if sensor == 'cursor' else lambda pid: natural(pid) and pid > 0
    previous = window['before']
    check(valid(previous) and isinstance(window['changes'], list), 'invalid ' + sensor + ' evidence')
    prior_start = prior_end = 0
    for change in window['changes']:
        check(valid(change['after']) and previous == change['before'] and previous != change['after']
              and natural(change['start_us']) and natural(change['end_us'])
              and prior_start <= change['start_us'] <= change['end_us'] and prior_end <= change['end_us']
              and change['end_us'] - change['start_us'] <= window['max_gap_us']
              and change['start_us'] <= end and change['end_us'] >= start,
              'inconsistent ' + sensor + ' transition')
        previous, prior_start, prior_end = change['after'], change['start_us'], change['end_us']
    check(previous == window['after'], 'inconsistent ' + sensor + ' endpoint')


def witness_verified(proof):
    start, calibration, reset = proof['start_us'], proof['calibration_us'], proof['reset_us']
    pid, birth = proof['pid'], proof['process_birth']
    check(all(natural(t) for t in (start, calibration, reset, pid, birth)) and pid > 0 and birth > 0
          and start < calibration < reset, 'invalid self-check bounds')
    for sensor in ('cursor', 'focus'):
        validate_window(proof[sensor], sensor, start, reset)
    focus, cursor = proof['focus'], proof['cursor']
    check(focus['after'] == pid and len(focus['changes']) == 1
          and focus['changes'][0]['end_us'] <= calibration,
        'witness activation not observed')
    check(point(proof['origin']) and point(proof['destination']) and proof['origin'] != proof['destination']
          and len(cursor['changes']) == 1 and cursor['before'] == proof['origin']
          and cursor['after'] == proof['destination']
          and calibration <= cursor['changes'][0]['end_us'] < reset,
          'witness cursor self-check not observed')
    keys = proof['keys']
    check([k['kind'] for k in keys] == ['keyDown', 'keyUp']
          and all(k.get('test_key') is True and natural(k['at_us']) and k.get('pid') == pid
                  and k.get('process_birth') == birth for k in keys)
          and calibration <= keys[0]['at_us'] <= keys[1]['at_us'] < reset,
          'witness test key or release not observed')
    return reset


def paired_delivery(call, dispatch):
    """Only matched, in-window down/up events from the owned target can supplement a trace."""
    if not natural(call.get('target_pid')) or call['target_pid'] == 0:
        return False
    keyboard = dispatch['native_operation'] in KEYBOARD
    prefix = 'key' if keyboard else 'button'
    pending, modifiers, pairs = set(), set(), 0
    previous = 0
    windows = set()
    for row in call.get('target_events', []):
        if not natural(row['at_us']) or row['at_us'] < previous:
            return False
        previous = row['at_us']
        if not dispatch['start_us'] <= row['at_us'] <= dispatch['end_us']:
            continue
        phase = row['input_phase']
        if row.get('sole_primary') is not True or not natural(row['window']) or not row['window']:
            return False
        windows.add(row['window'])
        if phase == 'modifier' and keyboard:
            modifiers.symmetric_difference_update({row['key_code']})
        if phase not in (prefix + '_down', prefix + '_up'):
            continue
        key = (row['window'], row['key_code' if keyboard else 'button'])
        if not all(natural(n) for n in key):
            return False
        if phase.endswith('_down'):
            if key in pending:
                return False
            pending.add(key)
        else:
            if key not in pending:
                return False
            pending.remove(key)
            pairs += 1
    return pairs > 0 and len(windows) == 1 and not pending and not modifiers


def matches_input(event, action):
    """A trace interval alone is insufficient, especially for nested focus preparation."""
    if not (action['start_us'] <= event['at_us'] <= action['end_us']
            and action['dispatch'] == 'dispatched' and action['target_verified'] is True
            and identifier(action.get('receiver'))):
        return False
    phase, operation = event['input_phase'], action['native_operation']
    if phase in ('button_down', 'button_up') and event.get('window_record') is True:
        return (operation == 'focus' and action['route'] == 'foreground'
                and (action['phase'] == 'prepare' or action['operation'] == 'scene.focus'))
    if action['phase'] != 'dispatch' or action['route'] not in ('addressed', 'foreground', 'physical'):
        return False
    if phase in ('key_down', 'key_up', 'modifier'):
        return operation in KEYBOARD and natural(event.get('key_code'))
    if phase in ('button_down', 'button_up'):
        return operation in ('click', 'drag') and event.get('window_record') is False
    return phase in ('drag', 'scroll') and operation == phase


def owned_observations(report, result):
    """Preserve the independent observation even when the trace or original reply is missing."""
    journals = report['owned_inputs']
    check(isinstance(journals, list), 'missing native input journals')
    counts = result['native_input_counts'] = dict(journals=len(journals), observed=0, attributed=0,
                                                 focus_records=0, witness_inputs=0, unpaired_groups=0)
    owners = {}
    for record in journals:
        identity = record['pid'], record['birth']
        check(all(natural(v) and v > 0 for v in identity) and identity not in owners,
              'ambiguous native process lifetime')
        owners[identity] = record
        rows = record['events']
        check(isinstance(rows, list) and natural(record['input_count']) and len(rows) == record['input_count']
              and natural(record['launch_us']) and natural(record['quit_us']) and record['launch_us'] < record['quit_us']
              and all(natural(r['at_us']) and record['launch_us'] <= r['at_us'] <= record['quit_us']
                      and natural(r['sequence']) and r['sequence'] > 1 for r in rows)
              and all(a['at_us'] <= b['at_us'] and a['sequence'] < b['sequence'] for a, b in zip(rows, rows[1:])),
              'incomplete native input stream')
        counts['observed'] += len(rows)
        counts['witness_inputs'] += sum(r['input_phase'] == 'witness' for r in rows)
    if counts['witness_inputs']:
        result['violations'].append('auxiliary witness received input')
    return owners


def owned_actions(calls, groups, owners):
    """Bind native dispatches to process lifetimes once, regardless of receipt replays."""
    actions = {identity: [] for identity in owners}
    seen = {}
    for call in calls:
        execution = call['execution_id']
        replay = execution in seen
        identity = call.get('target_pid'), call.get('target_birth')
        check(seen.setdefault(execution, identity) == identity, 'changed native receiver on receipt replay')
        if not any(k in call for k in ('target_pid', 'target_birth', 'target_events')):
            continue
        record = owners[identity]
        start, end = call['start_us'], call['end_us']
        check(record['launch_us'] < start < end < record['quit_us']
              and call['target_events'] == [r for r in record['events'] if start <= r['at_us'] <= end],
              'per-request evidence disagrees with native input stream')
        if replay:
            continue
        group = groups[execution]
        for action in group:
            if action['phase'] not in ('prepare', 'dispatch'):
                continue
            if action.get('native_only'):
                # The provider's implicit activation belongs to one
                # enclosing dispatch on this exact opaque window target.
                enclosing = [d for d in group if d['phase'] == 'dispatch' and d['call'] == action['call']
                             and d['start_us'] <= action['start_us'] <= action['end_us'] <= d['end_us']]
                if len(enclosing) != 1 or enclosing[0].get('receiver') != action.get('receiver'):
                    continue
            actions[identity].append((action, call.get('takeover_us')))
    return actions


def audit_owned_inputs(calls, groups, owners, result, first_takeover):
    """A matching, complete down/up group may supplement exactly one dispatch.

    An explicit release in the trace cannot suppress conflicting AppKit evidence.
    """
    actions = owned_actions(calls, groups, owners)
    counts = result['native_input_counts']
    paired = set()
    for identity, record in owners.items():
        matched = {}
        ambiguous = set()
        modifiers = set()
        for row in record['events']:
            if row['input_phase'] == 'witness':
                continue
            candidates = [(a, stop) for a, stop in actions[identity] if matches_input(row, a)]
            if (len(candidates) != 1 or row.get('sole_primary') is not True
                    or not natural(row.get('window')) or not row['window']):
                ambiguous.update((a['execution_id'], a['seq']) for a, _ in candidates)
                continue
            action, stop = candidates[0]
            key = action['execution_id'], action['seq']
            late = any(t is not None and row['at_us'] >= t for t in (first_takeover, stop))
            if late and row['input_phase'] in ('key_down', 'button_down', 'drag', 'scroll'):
                result['violations'].append('new native input after takeover')
            if row['input_phase'] == 'modifier':
                # flagsChanged lacks a direction. After takeover, only the
                # counterpart of an earlier transition can be a release.
                token = key, row['window'], row['key_code']
                if late and token not in modifiers:
                    ambiguous.add(key)
                    result['evidence_gaps'].append('unverified modifier change after takeover')
                modifiers.symmetric_difference_update({token})
            counts['attributed'] += 1
            matched.setdefault(key, []).append(row)
        for key, rows in matched.items():
            action = groups[key[0]][key[1] - 1]
            operation = action['native_operation']
            if operation == 'scroll':
                continue
            phases = [r['input_phase'] for r in rows]
            if operation == 'focus':
                counts['focus_records'] += len(rows)
            if (operation == 'focus' and phases != ['button_down', 'button_up']
                    or operation == 'drag' and phases != ['button_down'] + ['drag'] * phases.count('drag') + ['button_up']
                    or not paired_delivery({'target_pid': identity[0], 'target_events': rows}, action)):
                counts['unpaired_groups'] += 1
            elif operation != 'focus' and key not in ambiguous:
                paired.add(key)
    if counts['attributed'] + counts['witness_inputs'] != counts['observed']:
        result['evidence_gaps'].append('native input without one verified receiver and matching dispatch')
    if counts['unpaired_groups']:
        result['evidence_gaps'].append('unpaired or unexpected native input sequence')
    return paired


def assess_call(row, group, foreground_allowed, paired, *, replay=False, first_takeover=None):
    start, end = row['start_us'], row['end_us']
    check(natural(start) and natural(end) and start < end, 'invalid MCP interval')
    check(all(start <= r['start_us'] <= r['end_us'] <= end for r in group),
          'trace outside request or incomparable clocks')
    check(replay or len([r for r in group if r['phase'] == 'cleanup']) == 1, 'missing or duplicate cleanup')
    gaps, violations = [], []
    occupancy, physical, keyboard, releases = [], [], [], []
    actions = [r for r in group if r['phase'] in ('dispatch', 'prepare')]
    for action in actions:
        check(type(action.get('native_only', False)) is bool
              and (not action.get('native_only') or action['phase'] == 'prepare'
                   and action['native_operation'] == 'focus'), 'invalid internal preparation')
    if any(r.get('status') != 'ok' for r in group if r['phase'] == 'cleanup'):
        violations.append('cleanup failed')
    if row.get('interrupted'):
        gaps.append('interrupted execution requires independent cleanup proof')
    for phase, counts in [('dispatch', row['dispatch']), ('prepare', row['preparation'])]:
        check(isinstance(counts, dict) and all(natural(n) and state in ('dispatched', 'not_dispatched', 'unknown')
              for state, n in counts.items()), 'invalid dispatch counters')
        delivered = Counter(a['dispatch'] for a in actions if a['phase'] == phase and not a.get('native_only'))
        for state in ('dispatched', 'not_dispatched', 'unknown'):
            if not replay and counts.get(state, 0) != delivered[state]:
                gaps.append(phase + ' receipt and trace disagree')
    stop = row.get('takeover_us')
    check(stop is None or natural(stop) and start <= stop <= end, 'invalid takeover time')
    for action in actions:
        name, route = action['native_operation'], action['route']
        interval = action['start_us'], action['end_us']
        state = action['dispatch']
        if state == 'not_dispatched':
            if route != 'refused':
                gaps.append('refusal has an unverified route')
            continue
        if state != 'dispatched':
            gaps.append('dispatch uncertain')
        if (route not in ('semantic', 'addressed', 'foreground', 'physical') or name not in ACTIONS
                or action.get('target_verified') is not True or not identifier(action.get('receiver'))):
            gaps.append('route or target unverified')
        if any(interval[0] >= cutoff for cutoff in (stop, first_takeover) if cutoff is not None):
            violations.append('new input after takeover')
        if route in ('foreground', 'physical'):
            if not foreground_allowed:
                violations.append('foreground input prohibited')
            occupancy.append(interval)
            if name in POINTER:
                physical.append(interval)
        release, destination = action.get('release'), action.get('keyboard_destination')
        if name in KEYBOARD | {'click', 'drag'} and (row['execution_id'], action['seq']) in paired:
            if release == 'unknown':
                release = 'released'
            if name in KEYBOARD and destination == 'unknown':
                destination = 'target'
        if name in KEYBOARD or destination != 'none':
            keyboard.append(destination)
            if destination == 'other':
                violations.append('wrong keyboard recipient')
            elif destination != 'target':
                gaps.append('keyboard recipient unproven')
        releases.append(release)
        if release == 'failed':
            violations.append('input release failed')
        elif release != 'released' and (name in KEYBOARD | {'click', 'drag'} or release != 'not_needed'):
            gaps.append('release unproven')

    # A stalled observer does not invalidate the independent dispatch ledger.
    # Keep checking releases, recipients and all subsequent calls. Unknown
    # movement must remain distinguishable from a measured absence of motion.
    changes = {}
    for sensor, intervals in [('cursor', physical), ('focus', occupancy)]:
        try:
            validate_window(row[sensor], sensor, start, end)
        except (KeyError, TypeError, ValueError, AttributeError, OverflowError) as error:
            gaps.append(str(error) if isinstance(error, ValueError) else 'invalid ' + sensor + ' coverage')
            changes[sensor] = None
            continue
        changes[sensor] = row[sensor]['changes']
        for change in changes[sensor]:
            left, right = change['start_us'], change['end_us']
            if sensor == 'focus' and row.get('focus_source') == 'application' and stop is not None:
                if left <= stop <= right and row.get('stopped') is True:
                    continue
            if not any(a <= left <= right <= b for a, b in intervals):
                # A sample on each side is a bound, not a point timestamp.
                gaps.append(sensor + ' movement outside or crossing a proven route boundary')
            if sensor == 'focus' and change['after'] != row.get('target_pid'):
                gaps.append('activation destination unverified')
    return {'request_id': row['request_id'], 'execution_id': row['execution_id'], 'replay': replay,
            'cursor_intervals': changes['cursor'],
            'focus_changes': len(changes['focus']) if changes['focus'] is not None else None,
            'focus_source': row.get('focus_source'), 'stopped': row.get('stopped'),
            'foreground_intervals': occupancy, 'keyboard_destinations': keyboard,
            'release_results': releases, 'evidence_gaps': gaps, 'violations': violations}


def continuity(report, reset, result):
    """Keep excursions with no request owner, without assigning a cause."""
    end = report['measurement_end_us']
    calls = report['calls']
    check(natural(end) and reset < end < report['witness_end_us'] and all(row['end_us'] <= end for row in calls),
          'missing continuous observation after the last response')
    gaps = result['evidence_gaps']
    unowned = result['unattributed_changes'] = {}
    for name in ('cursor', 'focus'):
        window = report['continuous'][name]
        validate_window(window, name, reset, end)
        if window['before'] != report['self_check'][name]['after']:
            gaps.append(name + ' reset boundary changed')
        # Reconstruct each request from the continuous stream. A transition
        # spanning two calls still occupies one interval in that stream.
        changes = window['changes']
        result[name + '_changes'] = len(changes)
        starts = [change['start_us'] for change in changes]
        ends = [change['end_us'] for change in changes]
        owned = set()
        for row in calls:
            local = row.get(name, {})
            lo, hi = bisect_left(ends, row['start_us']), bisect_right(starts, row['end_us'])
            before = changes[lo-1]['after'] if lo else window['before']
            after = changes[hi-1]['after'] if hi else window['before']
            if (local.get('before') != before or local.get('after') != after
                    or local.get('changes') != changes[lo:hi]):
                gaps.append(name + ' per-request sample disagrees with the continuous observation')
                continue
            owned.update(range(lo, hi))
        unowned[name] = [change for i, change in enumerate(changes) if i not in owned]
        if unowned[name]:
            gaps.append(name + ' changes without a matching request interval')


def inspect_teardown(report, result):
    """The separate post-exit interval cannot erase an in-flight event."""
    tail = report.get('supervisor_teardown')
    if tail is None:
        return False
    boundary = report['measurement_end_us']
    check(tail['run_id'] == report['run_id']
          and all(natural(tail[k]) for k in ('reaped_us', 'teardown_us', 'quit_us', 'end_us', 'fixture_pid'))
          and all(call['end_us'] < tail['reaped_us'] for call in report['calls'])
          and boundary == tail['reaped_us'] + 50_000 and boundary + 50_000 <= tail['teardown_us']
          <= tail['quit_us'] < tail['end_us'] < report['witness_end_us'], 'invalid supervisor teardown')
    for name in ('cursor', 'focus'):
        window = tail[name]
        validate_window(window, name, boundary, tail['end_us'])
        check(window['before'] == report['continuous'][name]['after'], 'ambiguous teardown boundary')
        check(all(c['start_us'] >= tail['teardown_us'] for c in window['changes']),
              'unexpected change before supervisor teardown')
    check(not tail['cursor']['changes'], 'cursor moved after server exit')
    changes = tail['focus']['changes']
    result['teardown_focus_changes'] = len(changes)
    # Losing the foreground when the supervisor closes its own foreground
    # receiver is outside DTW's lifetime. Any other departure is unproven.
    if changes:
        check(len(changes) == 1 and changes[0]['before'] == tail['fixture_pid']
              and changes[0]['after'] == report['self_check']['pid']
              and tail['fixture_pid'] in {call.get('target_pid') for call in report['calls']},
              'unexplained foreground change during fixture teardown')
    return bool(changes)


def assess(report):
    """Recompute both verdicts. No summary supplied by a probe is trusted."""
    gaps, violations, outcomes = [], [], []
    result = {'version': POLICY_VERSION, 'evidence_gaps': gaps, 'violations': violations,
              'calls': outcomes, 'metrics': {'script_host_calls': None, 'read_refreshes': None}}
    observed = False
    try:
        check(report.get('policy_version') == POLICY_VERSION, 'wrong or missing input policy')
        check(report.get('clock') == CLOCK, 'uncalibrated clocks')
        check(type(report.get('foreground_allowed')) is bool, 'missing foreground policy')
        if report.get('evidence_gaps') != []:
            gaps.append('incomplete observer or trace capture')
        owners = None
        try:
            owners = owned_observations(report, result)
        except (KeyError, TypeError, ValueError, AttributeError):
            gaps.append('incomplete native input evidence')
        calls = report['calls']
        check(isinstance(calls, list), 'missing MCP measurements')
        result['exec_intervals'] = len(calls)
        # Preserve the measured worst gap even when validation below rejects
        # an interval. Never treat partial coverage as a quiet session.
        windows = [row.get(sensor) for row in [*calls, report.get('continuous')]
                   if isinstance(row, dict) for sensor in ('cursor', 'focus')
                   if isinstance(row.get(sensor), dict)]
        recorded = [w['max_gap_us'] for w in windows if natural(w.get('max_gap_us'))]
        if recorded:
            result['max_sample_gap_ms'] = max(recorded) / 1000
        observed |= any(w.get('changes') for w in windows)
        if not isinstance(report.get('witness_events'), list) or not report.get('self_check'):
            gaps.append('missing witness or self-check')
        else:
            if report['witness_events']:
                observed = True
                violations.append('witness received input after reset')
            try:
                reset = witness_verified(report['self_check'])
                check(natural(report['witness_end_us']) and all(reset < r['start_us'] < r['end_us'] < report['witness_end_us']
                      for r in calls), 'witness not live for entire measurement')
                tail = report.get('supervisor_teardown', {})
                observed |= any(tail.get(name, {}).get('changes') for name in ('cursor', 'focus'))
                continuity(report, reset, result)
                observed |= inspect_teardown(report, result)
            except (KeyError, TypeError, ValueError, AttributeError) as error:
                gaps.append('unavailable witness evidence: ' + str(error))
        check(calls, 'no observed MCP executions')
        groups = indexed_trace(report['trace'], report['run_id'])
        result['metrics'] = trace_metrics(calls, report['trace'], report['run_id'])
        if not result['metrics']['script_host_calls']:
            gaps.append('empty workload')
        result['metrics'].update(
            mcp_exec_us=union_us((r['start_us'], r['end_us']) for r in calls),
            mcp_measurement='exec only, structured JSON counted once, wire round trips measured by interval union',
            model_image_count=None, model_image_pixels=None, model_tokens=None)
        for field in ('source_bytes', 'mcp_json_bytes', 'mcp_image_count', 'mcp_image_pixels'):
            result['metrics'][field] = sum(r[field] for r in calls) if all(natural(r.get(field)) for r in calls) else None
        first_takeover = min((row['takeover_us'] for row in calls if natural(row.get('takeover_us'))
                              and row.get('focus_source') != 'application'), default=None)
        paired = set()
        try:
            if owners is not None:
                paired = audit_owned_inputs(calls, groups, owners, result, first_takeover)
        except (KeyError, IndexError, TypeError, ValueError, AttributeError):
            gaps.append('unverified native input attribution')
        seen = {}
        for call in calls:
            execution = call['execution_id']
            group = groups[execution]
            check(call['connection'] == group[0]['connection'], 'receipt from a different connection')
            replay = execution in seen
            if replay:
                prior = seen[execution]
                check(identifier(call['request_sha256']) and prior['end_us'] < call['start_us']
                      and all(prior[k] == call[k] for k in ('transcript', 'request_id', 'request_sha256',
                                                          'dispatch', 'preparation')), 'unverified repeated receipt')
                group = []
            seen[execution] = call
            outcome = assess_call(call, group, report['foreground_allowed'], paired, replay=replay,
                                  first_takeover=first_takeover)
            outcomes.append(outcome)
            gaps.extend(outcome['evidence_gaps'])
            violations.extend(outcome['violations'])
        cursor_complete = all(r['cursor_intervals'] is not None for r in outcomes)
        focus_complete = all(r['focus_changes'] is not None for r in outcomes)
        result['moved_intervals'] = sum(bool(r['cursor_intervals']) for r in outcomes) if cursor_complete else None
        if 'focus_changes' not in result:
            result['focus_changes'] = sum(r['focus_changes'] for r in outcomes) if focus_complete else None
        if cursor_complete and focus_complete:
            result['foreground_ms'] = union_us(
                interval for r in outcomes for interval in r['foreground_intervals']) / 1000
    except (KeyError, IndexError, TypeError, ValueError, AttributeError, OverflowError) as error:
        gaps.append('unavailable input evidence: ' + str(error))
    status = 'failed' if violations else 'unknown' if gaps else 'passed'
    result.update(status=status, passed=status == 'passed',
                  no_observed_interference=False if observed or violations else None if gaps else True)
    return result
