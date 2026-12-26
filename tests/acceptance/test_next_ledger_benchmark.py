"""Offline Ledger benchmark controls. No native fixture, MCP process or GUI."""
import contextlib
import io
import json
from pathlib import Path
import queue
import tempfile
import unittest
from unittest.mock import Mock, patch

import next_ledger_benchmark as bench


def receipt(task='wait', fmt='model', execution='exe-1'):
    data = dict(execution_id=execution, app='Ledger', status='completed')
    if task == 'look':
        view = data['view'] = dict(kind='full', running=True, coverage=dict(complete_within_scope=True),
                                   semantics=dict(window_id='w1', complete=True, query=dict(role='button')))
        if fmt == 'model':
            text = json.dumps(data) + '\n\nWindows\n  w1 "Ledger desk" visible bounds=[0,0,1,1]\n\nElements\n'
            text += '\n'.join(f'  w1.e{i} button "Reviewed" [press]' for i in range(7))
            return dict(content=[dict(type='text', text=text)], isError=False)
        view['windows'] = [dict(id='w1', title='Ledger desk', visible=True)]
        view['elements'] = [dict(id=f'w1.e{i}', name='Reviewed', role='button', enabled=True, actions=['press'])
                            for i in range(7)]
    else:
        data['result'] = 'group-verified'
    return dict(content=[dict(type='text', text=json.dumps(data, indent=2))], structuredContent=data, isError=False)


def measure(reply, task='wait', fmt='model'):
    client = Mock()
    client.transport.rpc.return_value = reply
    if isinstance(reply, Exception):
        client.transport.rpc.side_effect = reply
    with patch.object(bench.time, 'monotonic_ns', side_effect=[1000, 52000]):
        result = bench.sample(client, 'Ledger', task, fmt)
    client.transport.rpc.assert_called_once()
    return result


def synthetic(n=100):
    rows = []
    now = 1
    for i in range(n + 1):
        order = ('baseline', 'candidate') if i % 2 else ('candidate', 'baseline')
        row = dict(index=i, order=order[0] + '_first', start='warm' if i else 'cold',
                   output_format='model', task='wait', status='ok')
        for key in order:
            elapsed = 50000 if i == 0 else i * 10
            row[key] = dict(status='ok', start_ns=now, end_ns=now + elapsed * 1000, elapsed_us=elapsed,
                            execution_id=key + str(i), outcome_sha256='ok', images=0, pixels=0, model_rounds=0,
                            text_bytes=0, json_bytes=100, payload_format='json', fixed_text_bytes=100,
                            script_bytes=len(bench.PATHS['wait'][0].encode()))
            now = row[key]['end_ns']
        rows.append(row)
    return rows


def grade(rows, count=100):
    gaps = []
    report = bench.summarize(['wait'], {'wait': rows}, count, 'model', gaps)
    return report['wait'], gaps


class ReceiptTests(unittest.TestCase):
    def test_one_projection_charge_including_explicit_json_returns(self):
        for task in bench.PATHS:
            for fmt in ('model', 'json'):
                with self.subTest(task=task, fmt=fmt):
                    reply = receipt(task, fmt)
                    result = measure(reply, task, fmt)
                    self.assertEqual(result['status'], 'ok', result)
                    size = len(reply['content'][0]['text'].encode())
                    self.assertEqual(result['wire_text_bytes'], size)
                    if task == 'look' and fmt == 'model':
                        self.assertEqual((result['json_bytes'], result['text_bytes']), (0, size))
                    else:
                        self.assertEqual((result['text_bytes'], result['json_bytes']),
                                         (0, bench.json_bytes(reply['structuredContent'])))
                    self.assertEqual(result['fixed_text_bytes'], result['json_bytes'] + result['text_bytes'])
                    self.assertEqual((result['images'], result['pixels'], result['model_rounds']), (0, 0, 0))
                    self.assertIsNone(result['text_tokens'])
                    self.assertEqual(result['elapsed_us'], 51)

    def test_text_marker_cannot_hide_unsettled_receipt_partial_view_or_wrong_receiver(self):
        for old, new in [('completed', 'pending'), ('Ledger"', 'Other"'), ('"complete": true', '"complete": false'),
                         ('"Ledger desk"', '"Other"'), ('w1.e3', 'w1.e2'), ('w1.e2', 'w2.e2'),
                         ('button', 'link'), ('[press]', 'disabled'), ('"Reviewed"', '"Reviewed later"')]:
            with self.subTest(change=new):
                r = receipt('look')
                r['content'][0]['text'] = r['content'][0]['text'].replace(old, new, 1)
                self.assertNotEqual(measure(r, 'look')['status'], 'ok')

    def test_error_unconfirmed_dispatch_and_malformed_payloads_do_not_qualify(self):
        for changes, expected in [
                ({'failure': {'code': 'stale'}}, 'failed'),
                ({'error': {'code': 'wait_timeout'}}, 'timeout'),
                ({'shutdown_errors': ['failure']}, 'failed'),
                ({'effects': {'dispatch': {'unknown': 1}}}, 'uncertain'),
                ({'effects': {'dispatch': {'dispatched': 1}}}, 'uncertain'),
                ({'context_reset': True}, 'uncertain'), ({'execution_id': ''}, 'uncertain'),
                ({'status': 'interrupted'}, 'uncertain'), ({'result': 'other'}, 'not_equivalent')]:
            with self.subTest(changes=changes):
                r = receipt()
                r['structuredContent'].update(changes)
                r['content'][0]['text'] = json.dumps(r['structuredContent'])
                self.assertEqual(measure(r)['status'], expected)
        self.assertEqual(measure(dict(receipt(), _meta={bench.SUMMARY: {}}))['status'], 'uncertain')
        self.assertEqual(measure(dict(receipt(), isError=True))['status'], 'failed')
        r = receipt()
        r['structuredContent']['status'] = 'invalid'
        self.assertEqual(measure(r)['status'], 'uncertain')
        r = receipt()
        r['content'].append(dict(type='image', mimeType='image/png', data='YWJj'))
        result = measure(r)
        self.assertEqual((result['status'], result['images'], result['image_bytes']), ('not_equivalent', 1, 3))
        self.assertEqual(measure(receipt('look', 'json'), 'look')['status'], 'not_equivalent')

    def test_transport_timeout_and_disconnect_leave_a_costed_first_attempt(self):
        for error in (TimeoutError(), queue.Empty(), EOFError()):
            result = measure(error)
            self.assertEqual(result['status'], 'uncertain' if isinstance(error, EOFError) else 'timeout')
            self.assertEqual(result['elapsed_us'], 51)
            self.assertGreater(result['script_bytes'], 0)
            self.assertIsNone(result['images'])

    def test_json_census_rejects_partial_or_wrong_look(self):
        for change in (dict(enabled=1), dict(enabled=False), dict(role='link'), dict(actions=[]),
                       dict(name='other Reviewed'), dict(id='w2.e1')):
            r = receipt('look', 'json')
            r['structuredContent']['view']['elements'][0].update(change)
            r['content'][0]['text'] = json.dumps(r['structuredContent'])
            self.assertEqual(measure(r, 'look', 'json')['status'], 'not_equivalent')


class BenchmarkTests(unittest.TestCase):
    def test_only_warm_samples_nearest_rank_and_exact_regression_boundaries(self):
        rows = synthetic()
        for row in rows[1:]:
            sample = row['candidate']
            sample['elapsed_us'] = sample['elapsed_us'] * 110 // 100
            sample['end_ns'] = sample['start_ns'] + 1000 * sample['elapsed_us']
            sample.update(json_bytes=105, fixed_text_bytes=105)
        # Keep the longer candidate intervals in the original call order.
        end = 0
        for row in rows:
            for key in bench.order_at(row['index']):
                row[key]['start_ns'] = end
                end += row[key]['elapsed_us'] * 1000
                row[key]['end_ns'] = end
        stats, gaps = grade(rows)
        self.assertEqual(gaps, [])
        self.assertEqual((stats['cold_n'], stats['hot_n']), (1, 100))
        self.assertEqual(stats['baseline']['cold_us'], 50000)
        self.assertEqual(stats['baseline']['p50_us'], 500)
        self.assertEqual(stats['baseline']['p95_us'], 950)
        self.assertEqual(stats['candidate']['p95_us'], 1045)
        self.assertEqual(stats['candidate']['accepted_costs']['json_bytes'], 10600)
        rows[20]['candidate'].update(json_bytes=106, fixed_text_bytes=106)
        rows[95]['candidate']['start_ns'] -= 1000
        rows[95]['candidate']['elapsed_us'] += 1
        rows[95]['baseline']['end_ns'] -= 1000
        rows[95]['baseline']['elapsed_us'] -= 1
        self.assertEqual(grade(rows)[1], ['wait p95 regression over 10%', 'wait fixed text regression over 5%'])

    def test_missing_short_repeated_mixed_or_overlapping_data_is_never_passing(self):
        for rows in ([], synthetic(99), synthetic()[1:], synthetic(101)):
            self.assertTrue(grade(rows)[1])
        self.assertTrue(grade(synthetic(99), 99)[1])
        for change in (dict(status='timeout'), dict(execution_id='baseline1'), dict(elapsed_us=True),
                       dict(start_ns=1), dict(outcome_sha256='wrong'), dict(script_bytes=1),
                       dict(text_bytes=100), dict(payload_format='text'), dict(images=1)):
            with self.subTest(change=change):
                rows = synthetic()
                rows[40]['candidate'].update(change)
                self.assertTrue(grade(rows)[1])
        for change in (dict(start='cold'), dict(index=5), dict(order='baseline_first'),
                       dict(output_format='json'), dict(status='uncertain')):
            rows = synthetic()
            rows[40].update(change)
            self.assertTrue(grade(rows)[1])


class OfflineDriverTests(unittest.TestCase):
    def run_stub(self, *, interrupt=None, close_failure=False, version='0.7.5', journal_error=False):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        base = Path(temporary.name)
        for side in bench.SIDES:
            (base / side).write_text(side)
        output = base / 'out'
        argv = ['benchmark', '--baseline', str(base / 'baseline'), '--candidate', str(base / 'candidate'),
                '--output', str(output), '--samples', '100', '--path', 'wait']
        calls = []

        def client(binary, directory):
            directory.mkdir(parents=True)
            server = dict(name='dtw', version=version, description='dtw-macos-native')
            with (directory / 'mcp.jsonl').open('w') as stream:
                for m in (dict(method='initialize', id=1), dict(id=1, result=dict(serverInfo=server))):
                    stream.write(json.dumps(dict(message=m)) + '\n')

            def rpc(method, params):
                calls.append(binary.name)
                if len(calls) == 1 and isinstance(interrupt, dict):
                    return interrupt
                if len(calls) == 4 and interrupt:
                    raise interrupt
                return receipt(execution='exe-' + str(len(calls)))

            stub = Mock()
            stub.transport.rpc.side_effect = rpc
            stub.close.return_value = dict(returncode=0, native_workers_reaped=not close_failure, forced=[])
            return stub

        initial = dict(pid=42, ready=True, sequence=1, mode='unscoped', titles=['Ledger desk'], writes=[],
                       receipt='No reviews', reordered=False,
                       rows=[dict(key=i, document=0, name=f'Ledger {i}', summary='') for i in range(134, 141)])
        fixture = Mock(bundle='Ledger', journal_file=base / 'events.jsonl')
        fixture.start.return_value = initial
        fixture.state.return_value = initial

        def close():
            fixture.state.return_value = dict(initial, sequence=2)
            events = [dict(kind='launch', mode='unscoped', pid=42, sequence=1, uptime=1),
                      dict(kind='quit', pid=43 if journal_error else 42, sequence=2, uptime=2)]
            fixture.journal_file.write_text(''.join(json.dumps(row) + '\n' for row in events))
            return dict(started=True, returncode=0, forced=[])

        fixture.close.side_effect = close
        with patch.object(bench.sys, 'argv', argv), patch.object(bench.sys, 'platform', 'darwin'), \
                patch.dict(bench.os.environ, {}, clear=True), patch.object(bench.subprocess, 'run'), \
                patch.object(bench, 'Fixture', return_value=fixture), patch.object(bench, 'AppClient', client), \
                patch.object(bench.time, 'monotonic_ns', side_effect=range(0, 100000000, 100000)), \
                contextlib.redirect_stdout(io.StringIO()):
            code = bench.main()
        self.assertEqual(fixture.close.call_count, 1)
        report = json.loads((output / 'report.json').read_text())
        self.assertEqual(report['passed'], code == 0)
        self.assertTrue((output / 'plan.json').is_file())
        return report, bench.read_rows(output / 'pairs.jsonl'), calls

    def test_fixed_order_one_cold_one_hundred_warm_pairs(self):
        report, pairs, calls = self.run_stub()
        self.assertTrue(report['passed'], report)
        self.assertEqual(len(pairs), 101)
        self.assertEqual(calls, ['candidate', 'baseline'] + ['baseline', 'candidate', 'candidate', 'baseline'] * 50)
        self.assertTrue(report['business']['business_write_predicate'])
        self.assertEqual(report['summary']['wait']['hot_n'], 100)

    def test_timeout_after_one_side_keeps_both_attempts_no_replacement(self):
        report, pairs, calls = self.run_stub(interrupt=queue.Empty())
        self.assertFalse(report['passed'])
        self.assertEqual((len(calls), len(pairs)), (4, 2))
        self.assertEqual(pairs[-1]['candidate']['status'], 'timeout')
        self.assertEqual(pairs[-1]['baseline']['status'], 'ok')
        self.assertEqual(report['summary']['wait']['not_run_pairs'], 99)
        self.assertEqual(report['summary']['wait']['hot_n'], 0)

    def test_first_cold_failure_preserves_the_unattempted_partner(self):
        for reply, status in [(dict(receipt(), isError=True), 'failed'),
                              (dict(receipt(), _meta={bench.SUMMARY: {}}), 'uncertain')]:
            report, pairs, calls = self.run_stub(interrupt=reply)
            self.assertFalse(report['passed'])
            self.assertEqual(calls, ['candidate'])
            self.assertEqual(pairs[0]['status'], status)
            self.assertEqual(pairs[0]['baseline']['status'], 'not_run')
            self.assertIsNone(report['summary']['wait']['candidate']['cold_us'])

    def test_wrong_baseline_or_missing_cleanup_and_journal_proof_block_qualification(self):
        for opts in (dict(version='0.7.4'), dict(close_failure=True), dict(journal_error=True)):
            report, pairs, calls = self.run_stub(**opts)
            self.assertFalse(report['passed'])
            if 'version' in opts:
                self.assertFalse(calls or pairs)
            else:
                self.assertEqual(len(pairs), 101)


if __name__ == '__main__':
    unittest.main()
