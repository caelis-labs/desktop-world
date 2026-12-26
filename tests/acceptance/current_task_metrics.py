"""Current apps/exec transcript checks; business effects require independent oracles."""
import json
import re

from browser_workbench_probe import PAYLOAD_MEASUREMENT, decode_tool_output, denied_route_attempt, json_bytes, record_rows
from app_client import require
from execution_evidence import attach_trace, identifier, image_pixels, natural, write_metrics


def selected_calls(calls, name):
    for number, call in enumerate(calls, 1):
        arguments = call.get('arguments') or {}
        if call.get('name') == 'call_mcp_tool' and arguments.get('ServerName') == name:
            yield number, call, arguments.get('ToolName'), arguments.get('Arguments')
        elif str(call.get('name', '')).startswith('mcp__' + name + '__'):
            yield number, call, call['name'][len('mcp__' + name + '__'):], arguments


def check_effects(effects):
    require(isinstance(effects, dict), 'Invalid effects')
    for field in ('dispatch', 'evidence'):
        if field in effects:
            require(isinstance(effects[field], dict) and all(
                type(count) is int and count >= 0 for count in effects[field].values()), 'Invalid effects counter')
    dispatch = effects.get('dispatch', {})
    require(set(dispatch) <= {'dispatched', 'not_dispatched', 'unknown'}, 'Unknown dispatch state')
    require(not dispatch.get('unknown') and not effects.get('interrupted'), 'Uncertain or interrupted effects')


def check_execution(data, arguments, allowed_apps):
    require(isinstance(arguments, dict) and set(arguments) == {'app', 'source'}, 'exec requires exactly app/source')
    require(arguments['app'] in allowed_apps, 'Unexpected target app')
    require(isinstance(arguments['source'], str) and len(arguments['source'].encode()) <= 65536, 'Invalid source')
    require(not ({'value', 'script', 'receipt'} & data.keys()), 'Historical execution payload')
    require(data.get('app') == arguments['app'], 'Execution app mismatch')
    require(isinstance(data.get('execution_id'), str) and data['execution_id'], 'Missing execution identity')
    require(data.get('status') == 'completed', 'Execution has not settled')
    if 'view' in data:
        require(isinstance(data['view'], dict), 'Invalid compact view')
    if 'effects' in data:
        effects = data['effects']
        check_effects(effects)
        if 'focus_preparation' in effects:
            check_effects(effects['focus_preparation'])
    require(not data.get('failure'), 'Operation failure retained')


def retain_diagnostics(data, sections):
    """Keep text and JSON receipts comparable in the execution and recovery reports."""
    for title, path in [('Action issues', ('effects', 'issues')),
                        ('Action acknowledgements', ('effects', 'acknowledgements')),
                        ('Selector candidates', ('failure', 'diagnostics', 'selector', 'candidates'))]:
        if title not in sections:
            continue
        parent = data
        for key in path[:-1]:
            parent = parent.get(key)
            require(isinstance(parent, dict), title + ' has no matching metadata')
        require(path[-1] not in parent, 'Duplicate diagnostic list: ' + title)
        parent[path[-1]] = record_rows(sections[title])


def check_catalog(data, model_text):
    require('version' not in data and isinstance(data.get('coverage'), dict)
            and 'next' in data, 'Current application catalog missing')
    sections = set(model_text.sections) - {'Shutdown errors'} if model_text else set()
    if not sections:
        require(isinstance(data.get('apps'), list), 'Current application rows missing')
        for app in data['apps']:
            require(isinstance(app, dict) and isinstance(app.get('app'), str)
                    and isinstance(app.get('name'), str) and type(app.get('running')) is bool, 'Invalid app row')
        return
    require(sections == {'Apps'} and 'apps' not in data, 'Unexpected catalog sections')
    lines = model_text.sections['Apps']
    if lines == ['  (none)']:
        return
    decoder = json.JSONDecoder()
    for line in lines:
        app, end = decoder.raw_decode(line[2:])
        require(isinstance(app, str) and app.strip() == app and 0 < len(app.encode('utf-8')) <= 4096
                and all(ord(ch) >= 32 and ord(ch) != 127 for ch in app), 'Invalid textual app identity')
        rest = line[2 + end:]
        require(rest.startswith(' '), 'Missing textual app name')
        name, end = decoder.raw_decode(rest[1:])
        require(isinstance(name, str) and re.fullmatch(r' (?:running|stopped)(?: instances=[0-9]+)?',
                rest[1 + end:]) is not None, 'Invalid textual app name or state')


def model_admission(executions, host_exposure):
    """Join a supervisor's model-input record, never infer admission from MCP bytes."""
    result = {'model_image_count': None, 'model_image_pixels': None,
              'model_tokens': None, 'tokenizer': None,
              'image_unavailable_calls': sum(row.get('image_unavailable') is True for row in executions)}
    if host_exposure is None:
        return result
    require(isinstance(host_exposure, list) and len(host_exposure) == len(executions)
            and executions, 'Incomplete model exposure')
    tokens, tokenizers = [], set()
    images = pixels = 0
    for execution, observed in zip(executions, host_exposure):
        require(isinstance(observed, dict) and natural(observed.get('agent_call'))
                and observed['agent_call'] == execution['agent_call']
                and identifier(observed.get('execution_id'))
                and observed['execution_id'] == execution.get('execution_id'), 'Model exposure identity mismatch')
        count, area = observed.get('images'), observed.get('image_pixels')
        require(natural(count) and natural(area) and count <= 1 and bool(count) == bool(area)
                and (not count or execution.get('image_count') == 1)
                and not (count and execution.get('image_unavailable')), 'Invalid model image admission')
        images += count
        pixels += area
        if observed.get('tokens') is not None:
            require(natural(observed['tokens']) and identifier(observed.get('tokenizer')),
                    'Invalid model token measurement')
            tokens.append(observed['tokens'])
            tokenizers.add(observed['tokenizer'])
    result.update(model_image_count=images, model_image_pixels=pixels)
    if (len(tokens) == len(executions) and len(tokenizers) == 1
            and len({row.get('payload_format') for row in executions}) == 1):
        result.update(model_tokens=sum(tokens), tokenizer=tokenizers.pop())
    return result


def metrics(calls, name, *, allowed_apps, trace=None, run_id=None, writes=None,
            expected_writes=None, host_exposure=None):
    issues = [{'agent_call': number, 'kind': 'denied_route_attempt'}
              for number, call in enumerate(calls, 1) if denied_route_attempt(call)]
    executions = []; total_json = total_text = total_images = image_count = source_bytes = 0
    images_complete = True; selected = list(selected_calls(calls, name)); previous_failed = False
    durations = []
    for number, call, method, arguments in selected:
        row = {'agent_call': number, 'execution_id': None, 'follows_failed_exec': previous_failed}
        if method == 'exec' and isinstance(arguments, dict) and isinstance(arguments.get('source'), str):
            # Failed attempts consumed these bytes too, including a lost reply.
            source_bytes += len(arguments['source'].encode('utf-8', errors='replace'))
        if call.get('image_unavailable'):
            row['image_unavailable'] = True
        failed = False
        shutdown_errors = None
        try:
            require(not call.get('normalization_error'), call.get('normalization_error'))
            scope = call.get('acp_image_scope')
            require(scope is None or scope['namespace'] == name, 'Image namespace mismatch')
            data, is_error, images, model_text = decode_tool_output(call.get('payload_output', call.get('output')), scope)
            shutdown_errors = data.get('shutdown_errors')
            if shutdown_errors:
                row['shutdown_errors'] = shutdown_errors
            row['payload_format'] = 'json' if model_text is None else 'text'
            if model_text is None:
                total_json += json_bytes(data)
            else:
                total_text += len(model_text.text.encode('utf-8'))
            if images is None:
                images = call.get('image_bytes')
            if call.get('image_unavailable') or images is None:
                images_complete = False
            else:
                require(natural(images), 'Invalid image byte count')
                row['image_count'] = int(bool(images))
                row['image_pixels'] = image_pixels(data, row['image_count'])
                total_images += images
            # Image bytes/count describe exposed payloads, not model admission.
            if images:
                image_count += 1
            if method == 'exec':
                row.update(execution_id=data.get('execution_id'), status=data.get('status'),
                           error=data.get('error'), failure=data.get('failure'), effects=data.get('effects'))
                if model_text:
                    require('Apps' not in model_text.sections, 'Unexpected app catalog in execution')
                    if {'Windows', 'Elements'}.intersection(model_text.sections):
                        require(isinstance(data.get('view'), dict), 'Textual scene lacks view metadata')
                    retain_diagnostics(row, model_text.sections)
                check_execution(data, arguments, allowed_apps)
            elif method == 'apps':
                require(isinstance(arguments, dict) and set(arguments) <= {'query', 'state', 'offset', 'limit', 'snapshot'}, 'Invalid apps arguments')
                check_catalog(data, model_text)
            else:
                raise AssertionError('Non-current MCP method: ' + str(method))
            require(not is_error and not data.get('error') and not data.get('shutdown_error')
                    and not data.get('shutdown_errors'), 'Tool or cleanup failure')
            require(call.get('status') in ('completed', 'DONE'), 'Agent tool call did not complete')
        except (AssertionError, ValueError, TypeError, KeyError, UnicodeError) as error:
            failed = True
            row['normalization_error'] = str(error)
            issue = {'agent_call': number, 'method': method, 'invalid_output': str(error)}
            if shutdown_errors:
                issue['shutdown_errors'] = shutdown_errors
            issues.append(issue)
            images_complete = False
        duration = call.get('duration_seconds')
        if type(duration) in (int, float) and 0 <= duration < float('inf'):
            durations.append(duration)
        if method == 'exec':
            row['failed'] = failed
            previous_failed = failed
            executions.append(row)
    if not executions:
        issues.append({'kind': 'missing_task_execution'})
    result = {'protocol': 'apps/exec', 'agent_tool_calls': len(calls), 'mcp_calls': len(selected),
            'exec_calls': len(executions), 'mcp_json_bytes': total_json, 'mcp_text_bytes': total_text,
            'mcp_payload_bytes': total_json + total_text, 'source_bytes': source_bytes,
            'payload_measurement': PAYLOAD_MEASUREMENT,
            'image_bytes': total_images if images_complete else None,
            'image_bearing_calls': image_count,
            'mcp_image_count': image_count if images_complete else None,
            'mcp_image_pixels': sum(row['image_pixels'] for row in executions) if images_complete
                and all(natural(row.get('image_pixels')) for row in executions) else None,
            'image_measurement': 'exposed payload; model admission requires harness evidence',
            'mcp_call_seconds': sum(durations) if len(durations) == len(selected) else None,
            'timing_measurement': 'cumulative harness tool durations including transport, wall time unknown without intervals',
            'read_refreshes': None, 'script_host_calls': None,
            'counter_boundary': 'compact output has no method/read-refresh counters; do not infer them from source',
            'duplicate_business_writes': None, 'write_measurement': 'independent fixture journal, never dispatch counts',
            'executions': executions, 'issues': issues}
    if trace is not None or run_id is not None:
        attach_trace(result, trace, run_id)
    if expected_writes is not None:
        result.update(write_metrics(writes, expected_writes))
        if result['business_write_predicate'] is not True:
            issues.append({'kind': 'business_write_mismatch' if writes is not None else 'missing_business_journal'})
    try:
        result.update(model_admission(executions, host_exposure))
    except AssertionError as error:
        result.update(model_admission(executions, None))
        issues.append({'kind': 'invalid_model_exposure', 'reason': str(error)})
    return result


def recovery_metrics(calls, name):
    apps = {arguments.get('app') for _, _, method, arguments in selected_calls(calls, name)
            if method == 'exec' and isinstance(arguments, dict) and isinstance(arguments.get('app'), str)}
    rows = metrics(calls, name, allowed_apps=apps)['executions']
    for row in rows:
        # Recovery diagnostics remain comparable across wire projections.
        for field in ('payload_format', 'image_count', 'image_pixels'):
            row.pop(field, None)
    return {'executions': rows, 'attempted_exec': len(rows),
            'failed_exec': sum(row['failed'] for row in rows),
            'successful_exec': sum(not row['failed'] for row in rows),
            'followup_exec_after_failure': sum(row['follows_failed_exec'] for row in rows),
            'retry_measurement': 'Following a failure is a review candidate, not proof of replay; inspect source and independent journal.'}
