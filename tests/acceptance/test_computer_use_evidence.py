"""Supervisor-only counters. No DTW runtime, desktop or model is launched."""
import copy
import json
from pathlib import Path
import tempfile
import unittest

from current_task_metrics import metrics
from execution_evidence import indexed_trace, ledger_writes, trace_metrics, union_us, write_metrics


def receipt(execution, **extra):
    data = {'execution_id': execution, 'status': 'completed', 'app': 'owned', **extra}
    return {'name': 'mcp__dtw__exec', 'status': 'completed', 'duration_seconds': .1,
            'arguments': {'app': 'owned', 'source': 'for(let i=0;i<3;i++)await x.click();if(false)await app.move({});'},
            'output': {'structuredContent': data, 'content': [{'type': 'text', 'text': json.dumps(data)}]}}


def trace(execution='e1', calls=3, connection='c1'):
    rows = []
    for step in range(1, calls + 1):
        for phase in ('read', 'refresh', 'call'):
            rows.append({'phase': phase, 'operation': 'scene.look', 'call': step,
                         'native_operation': 'observe', 'status': 'ok',
                         'start_us': step * 10, 'end_us': step * 10 + 2, 'read_refreshes': int(phase == 'refresh')})
    rows.append({'phase': 'cleanup', 'operation': 'finish_execution', 'status': 'ok',
                 'call': 0, 'start_us': 80, 'end_us': 81, 'read_refreshes': 0})
    rows.append({'phase': 'complete', 'operation': 'exec', 'call': 0, 'start_us': 5, 'end_us': 90,
                 'status': 'ok', 'trace_complete': True, 'script_host_calls': calls, 'read_refreshes': calls})
    return [dict(row, schema=1, run_id='trial', connection=connection, execution_id=execution, seq=seq)
            for seq, row in enumerate(rows, 1)]


def measured(calls, rows, **options):
    return metrics(calls, 'dtw', allowed_apps=['owned'], trace=rows, run_id='trial', **options)


class RuntimeEvidenceTests(unittest.TestCase):
    def test_repeated_receipts_do_not_repeat_execution_but_fresh_work_counts(self):
        calls = [receipt('e1'), receipt('e1'), receipt('e2')]
        result = measured(calls, trace() + trace('e2', 2, 'c2'))
        self.assertEqual(result['issues'], [])
        self.assertEqual((result['exec_calls'], result['script_host_calls'], result['read_refreshes']), (3, 5, 5))
        self.assertEqual(result['read_refreshes_by_operation'], {'scene.look': 5})
        self.assertEqual(result['read_refreshes_by_provider_operation'], {'observe': 5})
        self.assertEqual(result['execution_trace']['native_us'], 6)
        self.assertEqual(result['execution_trace']['repeated_receipts'], 1)
        self.assertEqual(result['execution_trace']['connections'], 2)
        self.assertEqual(result['execution_trace']['phase_us']['call'], 6)
        self.assertEqual(union_us([(40, 45), (0, 4), (1, 20), (2, 3)]), 25)

    def test_same_execution_id_with_a_different_request_or_receipt_is_not_a_replay(self):
        original = dict(execution_id='e1', request_id=1, request_sha256='first', connection='c1',
                        source_bytes=13, dispatch={'dispatched': 1})
        for change in (dict(request_id=2), dict(request_id=True), dict(connection='c2'),
                       dict(request_sha256='other'), dict(dispatch={'unknown': 1}), dict(source_bytes=12)):
            with self.subTest(change=change), self.assertRaises(ValueError):
                trace_metrics([original, dict(original, **change)], trace(), 'trial')
        result = measured([receipt('e1'), receipt('e1', effects=dict(dispatch={'unknown': 1}))], trace())
        self.assertIsNone(result['script_host_calls'])
        self.assertEqual(result['execution_trace']['status'], 'unknown')

    def test_dead_code_is_zero_only_with_complete_trace(self):
        result = measured([receipt('e1')], trace(calls=0))
        self.assertEqual((result['script_host_calls'], result['read_refreshes']), (0, 0))
        for missing in ([], None, trace()[:-1]):
            result = measured([receipt('e1')], missing)
            self.assertIsNone(result['script_host_calls'])
            self.assertIsNone(result['read_refreshes'])
            self.assertTrue(result['issues'])

    def test_final_counter_does_not_replace_missing_cleanup_or_call_status(self):
        for rows in [trace(calls=0), trace(calls=2)]:
            rows.pop(-2)
            rows[-1]['seq'] -= 1
            with self.assertRaisesRegex(ValueError, 'cleanup'):
                indexed_trace(rows, 'trial')
        rows = trace(calls=1)
        rows[-3].pop('status')
        with self.assertRaisesRegex(ValueError, 'bridge'):
            indexed_trace(rows, 'trial')

    def test_overlapping_wait_and_encode_spans_are_not_provider_refreshes(self):
        rows = trace(calls=1)
        rows[1:1] = [dict(rows[0], phase='wait'), dict(rows[0], phase='wait'), dict(rows[0], phase='encode')]
        for number, row in enumerate(rows, 1):
            row['seq'] = number
        result = measured([receipt('e1')], rows)
        self.assertEqual(result['execution_trace']['dtw_wait_us'], 2)
        self.assertEqual(result['execution_trace']['capture_encode_us'], 2)
        self.assertEqual(result['read_refreshes'], 1)

    def test_interruption_retains_actual_calls_and_first_failure(self):
        result = measured([receipt('e1', error={'code': 'cancelled'}), receipt('e2')],
                          trace(calls=1) + trace('e2', 1))
        self.assertEqual(result['script_host_calls'], 2)
        self.assertTrue(result['executions'][0]['failed'])
        self.assertTrue(result['executions'][1]['follows_failed_exec'])
        self.assertTrue(result['issues'])

    def test_truncated_receipt_and_missing_interior_trace_never_get_zero_filled(self):
        lost = receipt('e1')
        lost['output'] = '{'
        result = measured([lost], trace())
        self.assertGreater(result['source_bytes'], 0)
        self.assertIsNone(result['script_host_calls'])
        self.assertEqual(result['execution_trace']['status'], 'unknown')
        rows = trace()
        for candidate in [rows[:3] + rows[4:], rows[1:], rows + rows, list(reversed(rows))]:
            with self.assertRaises(ValueError):
                indexed_trace(candidate, 'trial')

    def test_malformed_and_cross_run_traces_are_ineligible(self):
        for index, changes in [(0, {'schema': True}), (0, {'call': -1}), (1, {'read_refreshes': 0}),
                               (0, {'start_us': 111}), (0, {'start_us': False}), (0, {'seq': True}),
                               (0, {'execution_id': 'other'}), (0, {'run_id': 'other'}),
                               (1, {'connection': 'other'}), (1, {'operation': None}),
                               (0, {'start_us': 8}), (0, {'status': 'benevolent'}),
                               (0, {'native_operation': ''}), (-2, {'call': 1}), (-1, {'start_us': 20}),
                               (2, {'call': 0}), (-1, {'read_refreshes': 1}),
                               (-1, {'script_host_calls': 2}), (-1, {'trace_complete': 1})]:
            with self.subTest(changes=changes), self.assertRaises(ValueError):
                rows = trace()
                rows[index].update(changes)
                indexed_trace(rows, 'trial')
        with self.assertRaisesRegex(ValueError, 'receipt/trace'):
            trace_metrics([{'execution_id': 'e1'}], trace() + trace('unrelated'), 'trial')

    def test_exposed_png_is_not_model_admission_and_tokenizers_never_mix(self):
        request = receipt('e1')
        request['output']['content'].append({'type': 'image', 'mimeType': 'image/png', 'data': 'YWJj'})
        base = measured([request], trace())
        self.assertEqual((base['image_bytes'], base['image_bearing_calls']), (3, 1))
        self.assertIsNone(base['mcp_image_pixels'])
        self.assertIsNone(base['model_image_count'])
        exposure = {'agent_call': 1, 'execution_id': 'e1', 'images': 0, 'image_pixels': 0,
                    'tokens': 12, 'tokenizer': 'test'}
        result = measured([request], trace(), host_exposure=[exposure])
        self.assertEqual((result['model_image_count'], result['model_image_pixels'], result['model_tokens']),
                         (0, 0, 12))
        result = measured([request, receipt('e2')], trace() + trace('e2'),
                          host_exposure=[exposure, dict(exposure, agent_call=2, execution_id='e2', tokenizer='other')])
        self.assertIsNone(result['model_tokens'])
        rejected = copy.deepcopy(request)
        rejected['image_unavailable'] = 'model declined'
        result = measured([rejected], trace(), host_exposure=[dict(exposure, images=1, image_pixels=100)])
        self.assertEqual(result['image_unavailable_calls'], 1)
        self.assertTrue(result['issues'])

    def test_capture_pixels_and_model_admission_need_distinct_evidence(self):
        request = receipt('e1', view={'image': {'width': 100, 'height': 64}})
        exposure = {'agent_call': 1, 'execution_id': 'e1', 'images': 1, 'image_pixels': 1600}
        lost = measured([request], trace(), host_exposure=[exposure])
        self.assertEqual(lost['mcp_image_count'], 0)
        self.assertIsNone(lost['model_image_count'])
        self.assertTrue(lost['issues'])
        request['output']['content'].append({'type': 'image', 'mimeType': 'image/png', 'data': 'YWJj'})
        result = measured([request], trace(), host_exposure=[exposure])
        self.assertEqual((result['mcp_image_count'], result['mcp_image_pixels']), (1, 6400))
        self.assertEqual((result['model_image_count'], result['model_image_pixels']), (1, 1600))


class JournalEvidenceTests(unittest.TestCase):
    def test_duplicate_wrong_key_and_zero_write_contracts_are_independent(self):
        journal = [137, 137, 137, 139, 140, 140]
        result = write_metrics(journal, {137: 1, 138: 1, 139: 0})
        self.assertEqual(result['duplicate_business_writes'], 2)
        self.assertEqual(result['wrong_business_writes'], 2)
        self.assertEqual(result['forbidden_business_writes'], 1)
        self.assertEqual(result['missing_business_writes'], 1)
        self.assertFalse(result['business_write_predicate'])
        self.assertTrue(write_metrics([], {137: 0})['business_write_predicate'])
        self.assertIsNone(write_metrics(None, {137: 0})['duplicate_business_writes'])
        with self.assertRaises(ValueError):
            write_metrics([True], {1: 1})
        result = measured([receipt('e1')], trace(), expected_writes={137: 1}, writes=[137, 137])
        self.assertEqual(result['duplicate_business_writes'], 1)
        self.assertTrue(result['issues'])

    def test_ledger_trial_requires_a_complete_sequence_with_one_load(self):
        with tempfile.TemporaryDirectory() as root:
            path = Path(root) / 'events.jsonl'
            self.assertIsNone(ledger_writes(path))
            rows = [{'seq': 1, 'kind': 'loaded', 'mono_ns': 99},
                    {'seq': 2, 'kind': 'write', 'number': 137, 'mono_ns': 100},
                    {'seq': 3, 'kind': 'receipt_read', 'mono_ns': 101}]
            def save(events):
                path.write_text(''.join(json.dumps(e) + '\n' for e in events))
            save(rows)
            self.assertEqual(ledger_writes(path), [137])
            for invalid in [[], rows[1:], [rows[0], rows[-1]], rows + rows, rows + [{'kind': 'oops'}]]:
                save(invalid)
                with self.assertRaises(ValueError):
                    ledger_writes(path)
            save(rows)
            path.write_text(path.read_text().rstrip())
            with self.assertRaisesRegex(ValueError, 'unterminated'):
                ledger_writes(path)
