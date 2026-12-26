#!/usr/bin/env python3
"""Stage DTW and exercise a local Caelis checkout against owned AppKit fixtures.

Requires a trusted, clean checkout with cached modules, Go and Xcode. The only
Go overlays add tests. The host uses t.TempDir(), the candidate is copied to
an empty stage, and the receipt oracle reads only the new fixture directory.
No user plugin store, model, browser, live service or release pin is involved.
"""
import argparse
import json
import os
from pathlib import Path
import subprocess
import sys
import time

from app_client import artifact_identity, require
from execution_evidence import read_rows
from macos_ledger_probe import SOURCE, Trial, check_journal
from macos_owned_gui_probe import Fixture
from next_package import EXECUTABLE, admit, assemble, installation, reject_old


HERE = Path(__file__).resolve().parent
REPO = HERE.parents[1]
PACKAGES = {'plugin': 'control/plugin', 'projection': 'control/appserver/projection'}
CASES = ('verified', 'lost', 'frame')


def overlays(checkout, parent):
    overlay = parent / 'go-overlay.json'
    replacements = {}
    for key, package in PACKAGES.items():
        source, = (HERE / 'caelis' / key).glob('*_test.go')
        target = checkout / package / ('dtw_' + source.name)
        require(target.parent.is_dir() and not target.exists(), 'Overlay must only add a new test')
        replacements[str(target)] = str(source)
    overlay.write_text(json.dumps({'Replace': replacements}, indent=2) + '\n')
    return overlay


def run_go(checkout, overlay, key, tests, log, env):
    command = ['go', 'test', '-mod=readonly', '-count=1', '-timeout=150s',
               '-overlay=' + str(overlay), '-run', '^(' + '|'.join(tests) + ')$', '-v', './' + PACKAGES[key]]
    with log.open('xb') as stream:
        subprocess.run(command, cwd=checkout, env=env, check=True, timeout=240,
                       stdout=stream, stderr=subprocess.STDOUT)
    lines = log.read_text().splitlines()
    for name in tests:
        require(any(line.startswith('--- PASS: ' + name + ' (') for line in lines),
                f'Missing Go test {name}')
    require(not any('--- SKIP:' in line for line in lines), 'Skipped host test')


class StandardTrial(Trial):
    def __init__(self, root, mode, expected):
        self.stage = root / 'stage'
        self.expected = expected
        super().__init__(root / ('standard-' + mode), self.stage / EXECUTABLE, mode)

    def connect(self):
        def start(binary):
            require(binary == self.binary, 'unexpected server')
            super(StandardTrial, self).connect()
        admit(self.stage, self.expected, start)


    def exercise(self):
        if self.mode == 'verified':
            # A deliberate overlapping read is solely a cancellation barrier.
            # There can be no app write in either request.
            app = self.fixture.bundle
            start = time.monotonic()
            request = self.client.begin_execute(app, "await app.wait(10000); return 'late';")
            time.sleep(.2)
            probe = "return (await app.look({full:true,role:'button'})).elements.some(e=>e.name==='Reviewed');"
            blocked, _ = self.client.execute(app, probe, allow_error=True)
            require(blocked.get('error', {}).get('code') == 'busy' and not blocked.get('execution_id'),
                    'no confirmed pending call before cancellation')
            self.client.cancel(request)
            while time.monotonic() - start < 5:
                fresh, reply = self.client.execute(app, probe, allow_error=True)
                if fresh.get('error', {}).get('code') != 'busy':
                    require(fresh.get('result') is True and not fresh.get('effects') and not reply.get('isError')
                            and time.monotonic() - start < 5, 'fresh read failed or reply was late')
                    break
                time.sleep(.05)
            else:
                raise AssertionError('cancelled wait did not release connection')
            self.report['cancellation'] = dict(confirmed_busy=True, request=request,
                                               fresh_read=True, elapsed_ms=round((time.monotonic() - start)*1000))
            self.close()
            self.connect()
        super().exercise()


def test_case(checkout, overlay, root, env, mode, result, expected):
    case = root / mode
    case.mkdir(mode=0o700)
    fixture = Fixture(case / 'fixture')
    fixture.build(compiled=root / 'Ledger')
    environment = dict(env, CAELIS_DTW_TEST_APP=str(fixture.bundle), DTW_OWNED_CASE=mode, DTW_OWNED_PATH=str(case))
    result.update(mode=mode, passed=False)
    try:
        initial = fixture.start(oracle=mode)
        tests = ['TestDesktopWorldNextOwned']
        if mode == 'verified':
            tests.append('TestDesktopWorldStandardCandidateInstallAndProtocol')
        admit(root / 'stage', expected, lambda _: run_go(
            checkout, overlay, 'plugin', tests, case / 'install.log', environment))
    finally:
        result['cleanup'] = fixture.close()
    require(result['cleanup'] == {'started': True, 'forced': [], 'returncode': 0}, 'Unclean fixture exit')
    result['installed'] = json.loads((case / 'installed.json').read_text())
    require(result['installed'] == installation(expected), 'resolved installation differs')
    final = fixture.state()
    result['business'] = check_journal(mode, initial, final, read_rows(fixture.journal_file))
    run_go(checkout, overlay, 'projection', ['TestDesktopWorldNextProjection'],
           case / 'projection.log', environment)
    if mode == 'verified':
        result['cancellation'] = json.loads((case / 'cancellation.json').read_text())
        require(result['cancellation']['confirmed_busy'] is True and result['cancellation']['fresh_read'] is True
                and 0 < result['cancellation']['elapsed_ms'] < 5000, 'cancellation test incomplete')
    result['titles'] = json.loads((case / 'titles.json').read_text())
    calls = json.loads((case / 'transport.json').read_text())
    expected_calls = ['forged'] + (['image'] if mode == 'frame' else []) + ['review']
    if mode == 'lost':
        expected_calls.extend(['observe', 'lookup'])
    require([call['id'] for call in calls] == expected_calls and set(result['titles']) == set(expected_calls),
            'Incomplete host audit')
    result['calls'] = calls
    result['passed'] = True


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ['dtw', 'output', 'caelis']:
        parser.add_argument('--' + name, type=Path, required=True)
    parser.add_argument('--case', action='append', choices=CASES)
    parser.add_argument('--old-skill', type=Path, help='Earlier SKILL.md for isolated mismatch')
    parser.add_argument('--compile-only', action='store_true', help='Compile the overlays without starting any app')
    args = parser.parse_args()
    if not args.compile_only and args.old_skill is None:
        parser.error("provide --old-skill from a previous release for the mismatch check")
    require(sys.platform == 'darwin', 'This fixture requires AppKit')
    cases = args.case or CASES
    require(len(cases) == len(set(cases)), 'Duplicate case')
    checkout = args.caelis.resolve(strict=True)
    binary = args.dtw.resolve(strict=True)
    root = args.output.resolve()
    root.mkdir(mode=0o700, parents=True, exist_ok=False)

    def git(*argv):
        return subprocess.check_output(['git', *argv], cwd=checkout, text=True).strip()

    require(not git('status', '--porcelain'), 'Use a clean, trusted Caelis checkout')
    stage = root / 'stage'
    env = dict(os.environ, GOWORK='off', GOPROXY='off', GOFLAGS='', CAELIS_DTW_CANDIDATE_ROOT=str(stage),
               DTW_VALIDATION_DIR=str(root))
    for key in ('DTW_ACCEPTANCE_RUN_ID', 'DTW_EXECUTION_TRACE_FILE', 'DTW_EXECUTION_RUN_ID'):
        env.pop(key, None)
    report = dict(artifact=artifact_identity(binary), host_revision=git('rev-parse', 'HEAD'),
                  scope='local development stage, temporary Caelis plugin store, scripted, no model',
                  model_exposure=None, runtime_approval=None, compile_only=args.compile_only,
                  skill_guard='validation supervisor and test overlay, no production integration claim',
                  cases=[], standard_mcp=[], passed=False)
    try:
        overlay = overlays(checkout, root)
        if args.compile_only:
            for key in PACKAGES:
                run_go(checkout, overlay, key, [], root / (key + '.log'), env)
            report['compiled'] = True
            return 0
        with (root / 'build.log').open('xb') as log:
            digests = assemble(root, binary, log, args.old_skill.resolve(strict=True))
            subprocess.run(['xcrun', '--sdk', 'macosx', 'swiftc', '-warnings-as-errors', '-module-cache-path',
                            str(root / 'swift-cache'), str(SOURCE), '-o', str(root / 'Ledger')],
                           cwd=REPO, check=True, timeout=150, stdout=log, stderr=subprocess.STDOUT)
        report['staged_sha256'] = digests
        report['standard_package'] = artifact_identity(stage / EXECUTABLE, stage)
        report['negative'] = {'standard_mcp': reject_old(root, digests)}
        negative_env = dict(env, CAELIS_DTW_CANDIDATE_ROOT=str(root / 'mismatched'))
        run_go(checkout, overlay, 'plugin', ['TestDesktopWorldNextIncompatibleSkill'],
               root / 'negative.log', negative_env)
        report['negative']['caelis'] = json.loads((root / 'caelis-negative.json').read_text())
        require(report['negative']['caelis'] == report['negative']['standard_mcp'], 'Skill refusal differs')
        for mode in cases:
            standard = StandardTrial(root, mode, digests).run(root / 'Ledger')
            report['standard_mcp'].append(standard)
            print(json.dumps(dict(mode=mode, host='standard_mcp', passed=standard['passed'])), flush=True)
            result = {}
            report['cases'].append(result)
            try:
                test_case(checkout, overlay, root, env, mode, result, digests)
            except Exception as error:
                result['error'] = repr(error)
            print(json.dumps({k: result.get(k) for k in ('mode', 'passed', 'error')}), flush=True)
        require(git('rev-parse', 'HEAD') == report['host_revision'] and not git('status', '--porcelain'),
                'Host source changed during run')
        admit(stage, digests, lambda _: None)
        report['passed'] = all(case.get('passed') for case in report['cases'] + report['standard_mcp'])
        return 0 if report['passed'] else 1
    except Exception as error:
        report['error'] = repr(error)
        raise
    finally:
        (root / 'report.json').write_text(json.dumps(report, indent=2) + '\n')


if __name__ == '__main__':
    sys.exit(main())
