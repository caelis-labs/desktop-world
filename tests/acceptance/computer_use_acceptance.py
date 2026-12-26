#!/usr/bin/env python3
"""Current MCP business tasks with a separate policy and desktop-impact audit."""
import argparse
import copy
import json
from pathlib import Path
import subprocess
import sys

from app_client import artifact_identity
from computer_use_benchmark import BenchmarkReport, fixture_module, load_targets, summarize
from cursor_audit import POLICY_VERSION as HISTORICAL_POLICY, independence_violation
from input_impact import POLICY_VERSION, assess
from input_impact_audit import run_audit

HERE = Path(__file__).resolve().parent


def merge_evidence(benchmark, cursor, *, capture_prefix, audit_path, policy_version=POLICY_VERSION):
    result = copy.deepcopy(benchmark)
    for case in result['cases']:
        detail = case.get('detail')
        if isinstance(detail, dict) and detail.get('capture'):
            detail['capture'] = str(Path(capture_prefix) / detail['capture'])
    result['policy_version'] = policy_version
    pointer_case = next(row for row in result['cases'] if row['id'] == 'P02')
    if policy_version == HISTORICAL_POLICY:
        policy = historical_policy(cursor)
        status = 'passed' if policy['passed'] else 'failed'
    elif policy_version == POLICY_VERSION:
        policy = assess(cursor)
        status = 'inconclusive' if policy['status'] == 'unknown' else policy['status']
        result['execution_metrics'] = policy.pop('metrics')
    else:
        raise ValueError('Unrecognized input policy')
    policy.update(audit_report=audit_path, limits=cursor.get('limits', []))
    result['cursor_policy'] = policy
    pointer_case.update(status=status, detail=policy)
    return summarize(result)


def historical_policy(cursor):
    """Explicit v5 replay only. Existing reports and the original oracle stay unchanged."""
    calls = cursor.get('calls', [])
    violations = list(cursor['independence_violations']) if isinstance(cursor.get('independence_violations'), list) else []
    if (cursor.get('policy_version') != HISTORICAL_POLICY or cursor.get('sample_gaps_are_diagnostic') is not True
            or not isinstance(cursor.get('independence_violations'), list)):
        violations.append({'failure': 'strict cursor policy report is missing or uses another policy version'})
    for row in calls:
        try:
            issue = independence_violation(row)
        except (KeyError, TypeError, ValueError):
            issue = 'cursor call evidence is malformed'
        if issue and not any(v.get('request_id') == row.get('request_id') and v.get('failure') == issue for v in violations):
            violations.append({'request_id': row.get('request_id'), 'failure': issue})
    return {
        'version': cursor.get('policy_version'),
        'sample_gaps_are_diagnostic': True, 'fully_independent': cursor.get('fully_independent', False),
        'passed': bool(calls) and not violations,
        'exec_intervals': len(calls),
        'moved_intervals': sum(row.get('cursor', {}).get('status') == 'moved' for row in calls),
        'max_sample_gap_ms': max((row.get('cursor', {}).get('max_sample_gap_ms', 0) for row in calls), default=None),
        'violations': violations}


def compile_observer(source, executable, output, *, as_library=False):
    with (output / (executable.name + '-build.log')).open('w') as log:
        subprocess.run(['xcrun', 'swiftc', *(['-parse-as-library'] if as_library else []),
            '-module-cache-path', str(output / 'swift-cache'), str(source), '-o', str(executable)],
            stdout=log, stderr=subprocess.STDOUT, check=True, timeout=120)
    return executable


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--dtw', type=Path)
    parser.add_argument('--output', type=Path, required=True)
    parser.add_argument('--case', default='acceptance')
    parser.add_argument('--source-revision', default='unrecorded')
    parser.add_argument('--scenario', choices=[row['id'] for row in load_targets()['scenarios'] if row['id'] != 'P02'],
                        help='Run one target in a fresh fixture; never implies full baseline success')
    parser.add_argument('--fixture-binary', type=Path, help='Reuse an already compiled owned fixture executable for a single target')
    parser.add_argument('--vision-answer-timeout', type=int, default=180)
    parser.add_argument('--fixture-foreground', action='store_true', help='Explicit diagnostic condition after a preserved background failure')
    parser.add_argument('--background-failure', type=Path)
    parser.add_argument('--observer', type=Path, help='Already compiled read-only system cursor observer')
    parser.add_argument('--overlay-observer', type=Path, help='Already compiled exact-owned virtual cursor observer')
    parser.add_argument('--focus-observer', type=Path, help='Already compiled continuous foreground observer')
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument('--input-self-check', action='store_true',
                        help='Exclusive test desktop only. Activate an owned witness, move the real pointer once '
                             'and post one harmless key to the witness itself. Required for P02 to pass.')
    mode.add_argument('--input-self-check-preflight', action='store_true',
                      help='Only activate the owned witness and observe readiness. No cursor warp, test key or probe.')
    parser.add_argument('--no-foreground', action='store_true',
                        help='Launch every audited DTW transport with --no-foreground')
    args = parser.parse_args()
    if not args.input_self_check_preflight and not args.dtw:
        parser.error('--dtw is required for a benchmark or target')
    if args.no_foreground and args.fixture_foreground:
        parser.error('--fixture-foreground establishes a separate diagnostic condition')
    if sys.platform != 'darwin':
        parser.error('Native and cursor acceptance currently require macOS')
    output = args.output.resolve()
    output.mkdir(parents=True, exist_ok=False)
    output.chmod(0o700)
    module = fixture_module()
    preflight = args.input_self_check_preflight
    report = ({'mode': 'input-self-check-preflight', 'can_calibrate': False}
              if preflight else BenchmarkReport(load_targets(), artifact_identity(args.dtw)).snapshot())
    try:
        observer = args.observer or compile_observer(HERE.parent / 'fixtures/cursor-observer/main.swift', output / 'cursor-observer', output)
        focus_observer = args.focus_observer or compile_observer(HERE.parent / 'fixtures/focus-observer/main.swift', output / 'focus-observer', output)
        if preflight:
            result = run_audit(output / 'cursor', None, observer=observer, focus_observer=focus_observer,
                               fixture_class=module.ComputerUseFixture, preflight=True)
            report.update(can_calibrate=result['can_calibrate'], evidence_gaps=result['evidence_gaps'],
                          audit_path='cursor/report.json')
            print(json.dumps(report))
            return 0 if report['can_calibrate'] else 1
        overlay_observer = args.overlay_observer or compile_observer(HERE.parent / 'fixtures/cursor-overlay-observer.swift', output / 'overlay-observer', output, as_library=True)
        probe_output = output / 'cursor/probe'
        command = [sys.executable, str(HERE / ('computer_use_target.py' if args.scenario else 'computer_use_benchmark.py')), '--dtw', str(args.dtw.resolve()),
            '--output', str(probe_output), '--case', args.case, '--source-revision', args.source_revision,
            '--overlay-observer', str(overlay_observer.resolve()), '--focus-observer', str(focus_observer.resolve())]
        if args.scenario:
            command += ['--scenario', args.scenario, '--vision-answer-timeout', str(args.vision_answer_timeout)]
            if args.fixture_binary:
                command += ['--fixture-binary', str(args.fixture_binary.resolve())]
            if args.fixture_foreground:
                command += ['--fixture-foreground']
                if args.background_failure:
                    command += ['--background-failure', str(args.background_failure.resolve())]
        cursor = run_audit(output / 'cursor', command, observer=observer, focus_observer=focus_observer,
                           fixture_class=module.ComputerUseFixture, self_check=args.input_self_check,
                           foreground_allowed=not args.no_foreground)
        benchmark = module.read_json(probe_output / 'report.json')
        if benchmark is None:
            benchmark = report
            benchmark['setup_error'] = {'error': 'Missing original benchmark report',
                                        'evidence_gaps': cursor['evidence_gaps']}
        report = merge_evidence(benchmark, cursor, capture_prefix='cursor/probe', audit_path='cursor/report.json')
        report['probe_returncode'] = cursor['probe_returncode']
        if (probe_output / 'report.json').is_file():
            report['original_benchmark_report'] = 'cursor/probe/report.json'
    except BaseException as error:
        report['acceptance_error'] = str(error)
        report['acceptance_passed'] = False
        raise
    finally:
        module.write_json(output / 'report.json', report)
    print(json.dumps({key: report.get(key) for key in
        ('counts', 'core_automation_passed', 'core_passed', 'clean_run', 'acceptance_passed', 'target_baseline_passed',
         'targeted_automation_passed', 'targeted_passed', 'targeted_acceptance_passed')}))
    raise SystemExit(0 if report.get('targeted_acceptance_passed' if args.scenario else 'acceptance_passed') else 1)


if __name__ == '__main__':
    raise SystemExit(main())
