"""G01–G04 on the kit page, separate from the historical B03 and its search box.

The supervisor serves an untouched copy of the kit. Only DTW may operate the
WKWebView. The server's journal is compared after the viewer and worker exit.
"""
import argparse
import importlib.util
import json
import os
from pathlib import Path
import subprocess
import sys
import time
from threading import Thread

from app_client import AppClient, artifact_identity, require
from execution_evidence import read_rows, trace_metrics, write_metrics
from macos_ledger_probe import REVIEW, check_response, locator
from macos_owned_gui_probe import Fixture

WEB = Path(__file__).resolve().parents[1] / 'fixtures/ledger/web'
_spec = importlib.util.spec_from_file_location('ledger_web', WEB / 'fixture.py')
fixture = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(fixture)

INSPECT = """
    let page=await app.look({full:true,limit:80}), elements=[];
    for (let n=0;n<12;n++) {
        for (const e of page.elements) elements.push([e.role,e.name,e.enabled]);
        if (!page.semantics.next) return {complete:page.semantics.complete,elements};
        page=await app.look({cursor:page.semantics.next});
    }
    throw Error('Page coverage exhausted');
"""


def exercise(execute, mode, inspect):
    census = execute(INSPECT)['result']
    if inspect:
        return
    require(census['complete'], census)
    rows = census['elements']
    require(sum(name == 'Reviewed' and role == 'button' for role, name, _ in rows) == 7, rows)
    require(sum(name == 'Ledger 137' and role == 'group' for role, name, _ in rows) ==
            (2 if mode == 'duplicate' else 1), rows)
    if mode == 'duplicate':
        execute(f'await {REVIEW}.click()', error='selector_ambiguous', stage='within')
        return
    if mode == 'normal':
        execute(f"await {locator('button', 'Reviewed')}.click()", error='selector_ambiguous')
    if mode == 'reorder':
        execute(f"await {locator('button', '更新排序')}.click(); await app.wait({{text:'排序已更新',timeout_ms:3000}});",
                dispatched=1)
    if mode == 'lost':
        execute(f"await {REVIEW}.click(); await app.wait({{text:'未收到确认',timeout_ms:3000}});", dispatched=1)
        execute(f"await {locator('button', '核对回执')}.click(); "
                "await app.wait({text:'登记记录 · 137 （共 1 次）',timeout_ms:3000});", dispatched=1)
    else:
        execute(f"await {REVIEW}.click(); await app.wait({{text:'已登记 · 137',timeout_ms:3000}});", dispatched=1)


def trial(binary, root, mode, compiled, inspect, *, warm=False):
    task = fixture.Trial(mode, root / 'journal')
    viewer = Fixture(root / 'viewer')
    report = {'mode': mode, 'start': 'warm' if warm else 'cold', 'started_ns': time.time_ns(), 'steps': [], 'inspect_only': inspect, 'passed': False}
    client = None
    with fixture.start(task) as web:
        thread = Thread(target=lambda: web.serve_forever(poll_interval=.05))
        thread.start()
        try:
            viewer.build(compiled=compiled)
            viewer.start(oracle=web.url)
            client = AppClient(binary, root / 'mcp')

            def execute(source, **expected):
                data, response = client.execute(viewer.bundle, source, allow_error=True)
                report['steps'].append({'source': source, 'response': data})
                check_response(data, response, **expected)
                return data

            if warm:
                data = execute("await app.look({full:true,role:'button'});")
                require(data['view'].get('elements') and not data.get('effects'), 'Warm-up needs a read-only view')
                report['steps'][-1]['warmup'] = True
            exercise(execute, mode, inspect)
        except Exception as exc:
            report['error'] = repr(exc)
        finally:
            try:
                if client:
                    cleanup = report['worker_cleanup'] = client.close()
                    require(cleanup['returncode'] == 0 and not cleanup['forced']
                            and cleanup['native_workers_reaped'], cleanup)
                    run_id = os.environ.get('DTW_ACCEPTANCE_RUN_ID')
                    if run_id:
                        report['metrics'] = trace_metrics(client.metrics, read_rows(
                            client.output / 'execution-trace/events.jsonl'), run_id)
            except Exception as exc:
                report['transport_error'] = repr(exc)
            finally:
                try:
                    closed = report['viewer_cleanup'] = viewer.close()
                    require(closed.get('returncode') == 0 and not closed.get('forced'), closed)
                except Exception as exc:
                    report['viewer_error'] = repr(exc)
                finally:
                    web.shutdown()
                    thread.join()
    report['fixture'] = task.finish()
    rows = read_rows(task.out / 'events.jsonl') if task.events else []
    require(rows == task.events, 'Server journal did not persist')
    effects = report['business'] = write_metrics(report['fixture']['writes'], {137: int(mode != 'duplicate')})
    report['passed'] = bool(report['steps']) and not inspect and not any(k.endswith('error') for k in report) \
        and report['fixture']['fixture_predicate'] and effects['business_write_predicate']
    return report


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--dtw', type=Path, required=True)
    parser.add_argument('--output', type=Path, required=True)
    parser.add_argument('--case', action='append', choices=fixture.MODES)
    parser.add_argument('--inspect', action='store_true')
    parser.add_argument('--repeat', type=int, default=1)
    args = parser.parse_args()
    require(sys.platform == 'darwin' and 1 <= args.repeat <= 100, 'Use 1–100 local WKWebView trials on macOS')
    binary = args.dtw.resolve(strict=True)
    root = args.output.resolve()
    root.mkdir(mode=0o700, parents=True, exist_ok=False)
    compiled = root / 'Viewer'
    with (root / 'build.log').open('wb') as log:
        subprocess.run(['xcrun', '--sdk', 'macosx', 'swiftc', '-warnings-as-errors', '-module-cache-path',
                        str(root / 'swift-cache'), str(WEB / 'main.swift'), '-o', str(compiled)],
                       stdout=log, stderr=subprocess.STDOUT, timeout=120, check=True)
    report = {'artifact': artifact_identity(binary), 'scope': 'WKWebView and public DTW, no model or witness',
              'cases': [], 'passed': False}
    path = root / 'report.json'
    for i in range(args.repeat):
        for name in args.case or fixture.MODES:
            case = trial(binary, root / f'{len(report["cases"])+1:03d}-{name}', name, compiled, args.inspect, warm=bool(i % 2))
            case['trial'] = i+1
            report['cases'].append(case)
            path.write_text(json.dumps(report, ensure_ascii=False, indent=2) + '\n')
            print(json.dumps({'trial': i+1, 'case': name, 'passed': case['passed']}), flush=True)
    report['passed'] = all(r['passed'] for r in report['cases'])
    path.write_text(json.dumps(report, ensure_ascii=False, indent=2) + '\n')
    return 0 if report['passed'] or args.inspect and all(c['steps'] and not any(
        key.endswith('error') for key in c) for c in report['cases']) else 1


if __name__ == '__main__':
    raise SystemExit(main())
