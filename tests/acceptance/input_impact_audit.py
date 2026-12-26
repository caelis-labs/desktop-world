"""Owned macOS P02 supervisor. Importing this file does not access the desktop."""
from contextlib import ExitStack
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import time
import uuid

from computer_use_focus import _ready, _wait
from execution_evidence import check, image_pixels, natural, read_rows
from input_impact import CLOCK, MAX_SAMPLE_GAP_US, POLICY_VERSION, Samples, assess, point, validate_window, witness_verified


def now():
    return time.monotonic_ns() // 1000


def start_observer(stack, binary, path, gaps):
    child = subprocess.Popen([str(binary.resolve()), str(path)], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                             stderr=stack.enter_context(path.with_suffix('.log').open('wb')))

    def stop():
        try:
            child.communicate(input=b'\n', timeout=5)
        except (OSError, subprocess.TimeoutExpired):
            gaps.append(path.stem + ' observer required forced cleanup')
            child.kill()
            child.communicate(timeout=5)
        if child.returncode:
            gaps.append(path.stem + ' observer failed')

    stack.callback(stop)
    _ready(child)
    return child


def check_witness(events, pid, start):
    check(events and all(natural(r.get('sequence')) and r['sequence'] == i
                         and natural(r.get('at_us')) for i, r in enumerate(events, 1))
          and all(a['at_us'] <= b['at_us'] for a, b in zip(events, events[1:])),
          'incomplete witness journal')
    check(events[0]['kind'] == 'launch' and events[0]['at_us'] >= start, 'missing witness launch')
    birth = events[0]['process_birth']
    check(natural(birth) and birth > 0 and natural(pid) and pid > 0
          and all(r['pid'] == pid and r['process_birth'] == birth for r in events)
          and all(r['kind'] != 'launch' for r in events[1:])
          and all(r['kind'] != 'quit' for r in events[:-1]), 'witness process changed')
    for event in events:
        if event['kind'] == 'calibration_unavailable':
            raise ValueError('witness calibration unavailable: ' + event.get('reason', 'unknown'))
    return birth


def witness_proof(events, pid, start, reset, sensors):
    birth = check_witness(events, pid, start)
    checks = [row for row in events if row['kind'] == 'calibration']
    check(len(checks) == 1, 'missing or repeated witness calibration')
    calibration = checks[0]
    inputs = [row for row in events if row['kind'] not in ('launch', 'calibration', 'quit')]
    proof = {'start_us': start, 'reset_us': reset, 'calibration_us': calibration['at_us'],
             'pid': pid, 'process_birth': birth, 'origin': calibration['origin'], 'destination': calibration['destination'],
             'keys': [row for row in inputs if row['at_us'] < reset],
             **{name: sensor.window(start, reset) for name, sensor in sensors.items()}}
    witness_verified(proof)
    return proof, [row for row in inputs if row['at_us'] >= reset]


def stable_observations(sensors, pid, start, end):
    windows = {name: sensor.window(start, end) for name, sensor in sensors.items()}
    for name in ('focus', 'cursor'):
        validate_window(windows[name], name, start, end)
    focus = windows['focus']
    check(focus['after'] == pid and len(focus['changes']) == 1
          and focus['changes'][0]['end_us'] < end, 'witness did not acquire and retain focus')
    check(not windows['cursor']['changes'], 'pointer moved during witness setup')
    return windows


def preflight_proof(events, pid, start, end, sensors):
    check_witness(events, pid, start)
    check([row['kind'] for row in events] == ['launch', 'preflight', 'quit']
          and events[1]['at_us'] < end < events[-1]['at_us'], 'unexpected input or incomplete preflight')
    windows = stable_observations(sensors, pid, start, end)
    check(windows['cursor']['after'] == events[1]['origin']
          and windows['focus']['changes'][0]['end_us'] <= events[1]['at_us'],
          'preflight observer mismatch')
    return windows


def live_sensors(paths, cutoff):
    # Ignore only the in-flight line. An activation callback does not replace
    # the post-boundary focus sample. Re-read strictly after shutdown.
    def bracketed():
        sensors = {}
        for name, path in paths.items():
            rows = [json.loads(line) for line in path.read_bytes().split(b'\n')[:-1]]
            if not any(r['at_us'] > cutoff and r.get('kind', 'sample') == 'sample' for r in reversed(rows)):
                return None
            sensors[name] = Samples(rows, name)
        return sensors
    return _wait(bracketed, timeout=5)


def calibrate(witness, paths, report, *, preflight=False):
    # Launch only the witness, without a web server or a target app.
    witness.output.mkdir(mode=0o700)
    (witness.output / 'config.json').write_text(json.dumps({
        'case': witness.case, 'role': 'witness', 'activate': True,
        'input_impact_self_check': True, 'input_impact_preflight': preflight}))
    witness.build()
    # The first Swift build can briefly saturate both observer run loops.
    # Finish setup and let those workers settle before launching any GUI.
    # The entire activation, command and quiet period must remain observable.
    time.sleep(.5)
    start = now()
    witness.start()
    pid = witness.child.pid
    journal = witness.output / 'native-events.jsonl'
    _wait(lambda: witness.state()['environment']['frontmost_pid'] == pid, timeout=5)
    # WindowServer can publish the new active PID before the window has
    # settled in the hit-test stack. Audit the entire settling interval and
    # perform a single ownership check chain before any active input.
    time.sleep(.3)
    settled = now()
    windows = stable_observations(live_sensors(paths, settled), pid, start, settled)
    events = read_rows(journal)
    check_witness(events, pid, start)
    check(len(events) == 1, 'input during witness setup')
    x, y = windows['cursor']['after']
    command = 'preflight' if preflight else 'calibrate'
    (witness.output / 'command').write_text(f'{command} {x} {y}')
    done = 'preflight' if preflight else 'keyUp'
    _wait(lambda: any(r['kind'] in (done, 'calibration_unavailable') for r in read_rows(journal)), timeout=5)
    time.sleep(.05)
    reset = now()
    sensors = live_sensors(paths, reset)
    if preflight:
        report['preflight'] = {'start_us': start, 'end_us': reset}
    else:
        report['self_check'], inputs = witness_proof(read_rows(journal), pid, start, reset, sensors)
        check(not inputs, 'unexpected input after calibration')


def is_window_record(event):
    """make_key_window_record is non-positional. It cannot release a real click."""
    return (event['type'] in (1, 2) and event['button'] == 0
            and event['x'] is None and event['y'] is None
            and (event['type'] == 2 or event['click_count'] == 0))


def target_journal(path):
    """Retain all input from launch through quit, including gaps between calls."""
    events = read_rows(path)
    check(events and events[0]['kind'] == 'launch' and events[-1]['kind'] == 'quit'
          and all(e['kind'] not in ('launch', 'quit') for e in events[1:-1]), 'incomplete owned journal')
    pid, birth = events[0]['pid'], events[0]['process_birth']
    check(natural(pid) and pid > 0 and natural(birth) and birth > 0
          and all(natural(r['pid']) and r['pid'] == pid and natural(r['process_birth'])
                  and r['process_birth'] == birth and natural(r['sequence'])
                  and r['sequence'] == i and natural(r['at_us']) for i, r in enumerate(events, 1))
          and all(a['at_us'] <= b['at_us'] for a, b in zip(events, events[1:])),
          'missing events or changed target identity')
    # Tokens are meaningful only inside this journal. Never copy raw key
    # codes, data entered in an editor, coordinates or native window handles.
    phases = {1: 'button_down', 2: 'button_up', 3: 'button_down', 4: 'button_up', 6: 'drag',
              10: 'key_down', 11: 'key_up', 12: 'modifier', 22: 'scroll', 25: 'button_down', 26: 'button_up'}
    tokens = {}
    rows = []
    for event in events:
        if event['kind'] in ('keyDown', 'keyUp', 'flagsChanged', 'pointer'):
            # The P03 witness is independent of the calibrated P02 witness.
            # Its receipt alone is sufficient to block acceptance.
            rows.append({'at_us': event['at_us'], 'sequence': event['sequence'], 'input_phase': 'witness'})
            continue
        if event['kind'] not in ('input', 'impact-input'):
            check('input_phase' not in event and 'type' not in event, 'unclassified owned event')
            continue
        kind = event['type']
        check(natural(kind) and kind in phases and (event['kind'] == 'impact-input') == (kind in (11, 12, 25, 26))
              and (kind in (6, 22) and 'input_phase' not in event or event.get('input_phase') == phases[kind]),
              'unclassified owned input')
        row = {'at_us': event['at_us'], 'input_phase': phases[kind], 'sequence': event['sequence'],
               'sole_primary': event['sole_primary'] is True}
        if kind in (1, 2, 3, 4, 25, 26):
            button_class = {1: 0, 2: 0, 3: 1, 4: 1, 25: 2, 26: 2}
            check(natural(event['button']) and min(2, event['button']) == button_class[kind],
                  'button disagrees with native event type')
            row['window_record'] = is_window_record(event)
            check(row['window_record'] or point([event['x'], event['y']]), 'unknown pointer event')
        for field in ('window', 'key_code', 'button'):
            if natural(event.get(field)) and (field != 'window' or event[field] != 0):
                row[field] = tokens.setdefault((field, event[field]), len(tokens) + 1)
        rows.append(row)
    return {'pid': pid, 'birth': birth, 'launch_us': events[0]['at_us'], 'quit_us': events[-1]['at_us'],
            'input_count': len(rows), 'events': rows}


def target_evidence(root, app, start, end, cache):
    """Project per-exec evidence from the same lifetime journal used for the independent check."""
    if not isinstance(app, str) or not Path(app).is_absolute():
        return {}
    bundle = Path(app).resolve()
    if not bundle.is_relative_to(root.resolve()) or bundle.name != 'ComputerUse.app':
        return {}
    path = bundle.parent / 'native-events.jsonl'
    if path.is_symlink():
        return {}
    if path not in cache:
        try:
            cache[path] = target_journal(path)
        except (OSError, ValueError, TypeError, KeyError):
            return {}
    record = cache[path]
    if not record or not record['launch_us'] < start <= end < record['quit_us']:
        return {}
    return {'target_pid': record['pid'], 'target_birth': record['birth'],
            'target_events': [r for r in record['events'] if start <= r['at_us'] <= end]}


def split_teardown(root, sensors, report):
    """Only a completed, reaped test client can precede fixture teardown.

    Never infer the end by searching for a quiet region in the observations.
    Keep all samples after the prospective end marker as separate evidence.
    """
    cleanup = json.loads((root / 'report.json').read_text())['cleanup']
    timing = cleanup.get('supervisor')
    if not timing:
        return  # No marker. Retain the whole run including fixture exit.
    mcp, fixture = cleanup['mcp'], cleanup['fixture']
    pid, reaped, teardown = (timing[key] for key in ('fixture_pid', 'reaped_us', 'teardown_us'))
    end = report['measurement_end_us']
    check(timing['run_id'] == report['run_id'] and cleanup['passed'] is True
          and mcp['returncode'] == 0 and mcp['forced'] == [] and mcp['native_workers_reaped'] is True
          and fixture['passed'] is True and fixture['native']['pid'] == pid
          and all(natural(v) for v in (pid, reaped, teardown)) and pid > 0
          and report['self_check']['reset_us'] < reaped < teardown < end
          and teardown - reaped >= 100_000, 'incomplete cleanup marker')
    events = read_rows(root / 'fixture/native-events.jsonl')
    check(events and events[-1]['kind'] == 'quit' and events[-1]['pid'] == pid
          and teardown <= events[-1]['at_us'] < end, 'teardown not confirmed by fixture')
    # Bracket the end in the quiet period, at least 50 ms from teardown.
    boundary = reaped + 50_000
    tail = {name: sensor.window(boundary, end) for name, sensor in sensors.items()}
    report['supervisor_teardown'] = dict(timing, end_us=end, quit_us=events[-1]['at_us'], **tail)
    report['measurement_end_us'] = boundary


def capture_requests(root, sensors, report):
    """Pair raw transport frames. A lost receipt never becomes a successful read."""
    cache = {}
    connections = set()
    report['owned_inputs'] = []
    for path in sorted(root.resolve().rglob('native-events.jsonl')):
        try:
            check(not path.is_symlink() and path.resolve().is_relative_to(root.resolve()), 'external journal')
            cache[path] = target_journal(path)
            report['owned_inputs'].append(cache[path])
        except (OSError, ValueError, TypeError, KeyError):
            cache[path] = None
            report['evidence_gaps'].append('invalid owned input journal')
    if report.get('self_check') and natural(report.get('measurement_end_us')):
        # Use the same observations for both partitions. Per-exec windows
        # alone omit transient departures between requests and in cleanup.
        start = report['self_check']['reset_us']
        report['continuous'] = {}
        for name, sensor in sensors.items():
            try:
                report['continuous'][name] = sensor.window(start, report['measurement_end_us'])
            except (KeyError, ValueError, TypeError) as error:
                report['evidence_gaps'].append('incomplete continuous window: ' + str(error))
    for path in sorted(root.rglob('mcp.jsonl')):
        transcript = str(path.relative_to(root))
        offset = len(report['calls'])
        pending = {}
        saw_exec = False
        for frame in read_rows(path):
            message = frame['message']
            request_id = message.get('id')
            if frame['direction'] == 'request':
                params = message.get('params', {})
                if message.get('method') != 'tools/call' or params.get('name') != 'exec':
                    continue
                check(type(request_id) in (int, str) and request_id not in pending, 'duplicate pending request')
                pending[request_id] = frame
                saw_exec = True
                continue
            if frame['direction'] != 'response' or request_id not in pending:
                continue
            request = pending.pop(request_id)
            args = request['message']['params']['arguments']
            result = message.get('result', {})
            data = result.get('structuredContent', {})
            images = sum(block.get('type') == 'image' for block in result.get('content', []))
            effects = data.get('effects', {})
            summary = result.get('_meta', {}).get('dev.caelis.dtw/action-summary')
            expected = {'execution_id': data.get('execution_id'), 'effects': effects} if 'effects' in data else None
            if ('error' in message or data.get('app') != args.get('app')
                    or json.dumps(summary, sort_keys=True) != json.dumps(expected, sort_keys=True)
                    or data.get('shutdown_error') or data.get('shutdown_errors') or data.get('execution_unsettled')):
                report['evidence_gaps'].append('untrusted action or cleanup receipt at ' + transcript)
            preparation = effects.get('focus_preparation', {})
            code = (data.get('error') or {}).get('code')
            start, end = request['at_us'], frame['at_us']
            check(natural(start) and natural(end) and start < end, 'invalid request timestamps')
            target = target_evidence(root, args.get('app'), start, end, cache)
            if not target and isinstance(args.get('app'), str) and Path(args['app']).name == 'ComputerUse.app':
                report['evidence_gaps'].append('unproven target journal or lifetime')
            row = {'request_id': request_id, 'transcript': transcript,
                   'execution_id': data.get('execution_id'), 'start_us': start, 'end_us': end,
                   'request_sha256': hashlib.sha256(json.dumps(args, sort_keys=True).encode()).hexdigest(),
                   'source_sha256': hashlib.sha256(args['source'].encode()).hexdigest(),
                   'status': data.get('status'), 'is_error': result.get('isError'),
                   'source_bytes': len(args['source'].encode()),
                   'mcp_json_bytes': len(json.dumps(data, ensure_ascii=False, separators=(',', ':')).encode())
                       if 'structuredContent' in result else None,
                   'mcp_image_count': images, 'mcp_image_pixels': image_pixels(data, images),
                   'error_code': code if result.get('isError') is True and isinstance(code, str)
                       and re.fullmatch('[a-z][a-z0-9_]{0,63}', code) else None,
                   'dispatch': effects.get('dispatch', {}), 'preparation': preparation.get('dispatch', {}),
                   'interrupted': bool(effects.get('interrupted') or preparation.get('interrupted')),
                   **target}
            for name, sensor in sensors.items():
                try:
                    row[name] = sensor.window(start, end)
                except (KeyError, ValueError, TypeError) as error:
                    report['evidence_gaps'].append(str(error))
            report['calls'].append(row)
        for identity in pending:
            report['evidence_gaps'].append('missing original reply at ' + transcript + ' request ' + str(identity))
        trace_path = path.parent / 'execution-trace/events.jsonl'
        if trace_path.is_file():
            rows = read_rows(trace_path)
            report['trace'].extend(rows)
            if rows:
                identity = rows[0]['connection']
                if (identity in connections or any(r['connection'] != identity for r in rows)
                        or {r['execution_id'] for r in rows}
                        != {c['execution_id'] for c in report['calls'][offset:]}):
                    report['evidence_gaps'].append('trace and wire connection mismatch at ' + transcript)
                connections.add(identity)
                for call in report['calls'][offset:]:
                    call['connection'] = identity
        elif saw_exec:
            report['evidence_gaps'].append('missing runtime trace at ' + transcript)


def run_audit(output, command, *, observer, focus_observer, fixture_class, self_check=False,
              preflight=False, candidate=None):
    """Run the original command at most once, with no remediation or replay."""
    check(not preflight or (command is None and not self_check), 'preflight must run alone')
    output.mkdir(parents=True, mode=0o700, exist_ok=False)
    paths = {'cursor': output / 'cursor.jsonl', 'focus': output / 'focus.jsonl'}
    report = {'policy_version': POLICY_VERSION, 'clock': CLOCK, 'run_id': uuid.uuid4().hex,
              'foreground_allowed': True, 'self_check': None, 'witness_events': None,
              'witness_end_us': None, 'evidence_gaps': [], 'calls': [], 'trace': [],
              'probe_returncode': None, 'requested_sample_interval_ms': 2,
              'maximum_gap_exclusive_us': MAX_SAMPLE_GAP_US,
              'limits': ['Sample coverage is bounded by observed gaps. Shorter excursions can be missed.',
                         'Window-server focus and an owned key witness cannot establish all native recipients.']}
    witness = None
    gaps = report['evidence_gaps']
    try:
        if candidate is not None:
            report['binary_sha256'] = hashlib.sha256(candidate.read_bytes()).hexdigest()
        with ExitStack() as stack:
            workers = [start_observer(stack, binary, paths[name], gaps)
                       for name, binary in [('cursor', observer), ('focus', focus_observer)]]
            if self_check or preflight:
                witness = fixture_class(output / 'witness', 'input-impact')
                def close_witness():
                    cleanup = witness.close()
                    if cleanup.get('passed') is not True:
                        gaps.append('witness cleanup failed')
                stack.callback(close_witness)
                calibrate(witness, paths, report, preflight=preflight)
            check(all(child.poll() is None for child in workers), 'observer stopped before measurement')
            if not preflight:
                env = dict(os.environ, DTW_ACCEPTANCE_RUN_ID=report['run_id'])
                report['probe_returncode'] = subprocess.run(command, env=env, check=False).returncode
                time.sleep(.05)
                report['measurement_end_us'] = now()
                # Both observers must supply a full sample past the fixed
                # endpoint before the supervisor closes either pipe.
                live_sensors(paths, report['measurement_end_us'])
            if witness:
                witness.state()  # Check for any observer write error.
            check(all(child.poll() is None for child in workers), 'observer stopped during measurement')
    except Exception as error:
        gaps.append('observer setup or measurement: ' + str(error))
    # Hash outside the measurement interval so disk I/O cannot stall the observers.
    if 'binary_sha256' in report:
        try:
            if hashlib.sha256(candidate.read_bytes()).hexdigest() != report['binary_sha256']:
                gaps.append('candidate changed during the input audit')
        except OSError:
            gaps.append('candidate unavailable after the input audit')
    try:
        sensors = {name: Samples(read_rows(path), name) for name, path in paths.items()}
        if not preflight:
            if report.get('self_check') and report.get('measurement_end_us'):
                try:
                    split_teardown(output / 'probe', sensors, report)
                except (OSError, TypeError, KeyError, ValueError, IndexError) as error:
                    gaps.append('unverified supervisor teardown: ' + str(error))
            capture_requests(output / 'probe', sensors, report)
        if preflight and report.get('preflight'):
            info = report['preflight']
            info['observations'] = preflight_proof(read_rows(witness.output / 'native-events.jsonl'),
                witness.child.pid, info['start_us'], info['end_us'], sensors)
        elif witness and report['self_check']:
            events = read_rows(witness.output / 'native-events.jsonl')
            proof = report['self_check']
            check(events[-1]['kind'] == 'quit', 'missing witness cleanup event')
            report['witness_end_us'] = events[-1]['at_us']
            report['self_check'], report['witness_events'] = witness_proof(
                events, witness.child.pid, proof['start_us'], proof['reset_us'], sensors)
    except (OSError, TypeError, ValueError, KeyError, AttributeError, IndexError) as error:
        gaps.append('incomplete private audit: ' + str(error))
    if preflight:
        report['can_calibrate'] = not gaps and 'observations' in report.get('preflight', {})
    else:
        report['assessment'] = assess(report)
    (output / 'report.json').write_text(json.dumps(report, ensure_ascii=False, indent=2) + '\n')
    return report
