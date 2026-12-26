"""Two-tool acceptance client. No model, result polling or Agent Session API.

Uses owned stdio transports on each platform. Windows packages include only
the current transport helper, without the historical execution/result helpers.
"""
import base64
import hashlib
import json
import os
from pathlib import Path
import time


METHODS = ['look', 'capture', 'readText', 'wait', 'waitForNewWindow', 'click', 'setValue', 'invokeMenu', 'showMenu', 'selectOption', 'move', 'drag', 'typeText', 'keypress', 'scroll', 'focus', 'quit', 'getByRole']


def require(condition, detail):
    if not condition:
        raise AssertionError(detail)


def json_tool_params(name, arguments):
    """Direct acceptance clients compare structured records, including their row arrays."""
    return {'name': name, 'arguments': arguments, '_meta': {'dev.caelis.dtw/output': 'json'}}


def scoped_refusals(execute, observe, *, platform, button, editor, title):
    """Require the platform's exact refusal for each guarded operation.

    The names deliberately match real controls. Dropping the guard could
    otherwise silently turn a refused operation into a successful broad write.
    Each original outcome must be explicit and independently effect-free.
    """
    require(platform in ('linux', 'windows'), 'Unsupported refusal fixture')
    baseline = observe()
    require(isinstance(baseline, dict) and baseline, 'Missing independent fixture baseline')
    attempts = []
    for scope, options in [('within', {'role': 'group', 'name': 'Missing owned group'}),
                           ('inWindow', {'title': title})]:
        for role, name, operation in [('button', button, 'click({timeout:0})'),
                                      ('text_field', editor, 'setValue("unexpected 中文", {timeout:0})')]:
            selector = {'name': name, 'exact': True, scope: options}
            # WinForms supports the exact grouped button path. A missing
            # parent with a zero read budget must fail in that lookup.
            grouped_button = platform == 'windows' and scope == 'within' and role == 'button'
            code, stage = ('wait_timeout', 'within') if grouped_button else ('unsupported_capability', 'window')
            source = f'await app.getByRole({json.dumps(role)}, {json.dumps(selector)}).{operation};'
            data, response = execute(source)
            after = observe()
            require(after == baseline, {'scope': scope, 'before': baseline, 'after': after})
            execution = data.get('execution_id')
            require(isinstance(execution, str) and execution
                    and all(row['execution_id'] != execution for row in attempts), data)
            failure = data.get('failure', {})
            require(response.get('isError') is True
                    and data.get('error', {}).get('code') == failure.get('code') == code
                    and failure.get('dispatch') == 'not_dispatched'
                    and failure.get('diagnostics', {}).get('stage') == stage
                    and not failure['diagnostics'].get('focus_preparation'), data)
            effects = data.get('effects', {})
            dispatch = effects.get('dispatch')
            require(dispatch == {'not_dispatched': 1} and type(dispatch['not_dispatched']) is int
                    and not effects.get('focus_preparation') and not effects.get('interrupted')
                    and not effects.get('issues_omitted')
                    and all(issue.get('dispatch') == 'not_dispatched' and issue.get('code') == code
                            for issue in effects.get('issues', []))
                    and not data.get('execution_unsettled') and not data.get('payload_expired')
                    and not data.get('shutdown_error') and not data.get('shutdown_errors')
                    and 'image' not in data.get('view', {})
                    and not any(b.get('type') == 'image' for b in response.get('content', [])), data)
            attempts.append({'scope': scope, 'role': role, 'execution_id': execution,
                             'code': failure['code'], 'stage': stage, 'dispatch': dispatch})
    return {'unchanged': True, 'attempts': attempts}


def package_layout(package):
    """Select names from distribution/stage metadata, never from Skill paths."""
    package = Path(package)
    if (package / 'BUILD.json').is_file():
        metadata = json.loads((package / 'BUILD.json').read_text(encoding='utf-8'))
        require(type(metadata.get('schema')) is int and metadata['schema'] == 1
                and metadata.get('kind') == 'unpublished-rewrite-candidate',
                'Expected an unpublished rewrite candidate BUILD manifest')
    else:
        metadata = json.loads((package / 'build-info.json').read_text(encoding='utf-8'))
        require(metadata.get('layout') == 'multi-agent-plugin'
                and metadata.get('distribution') == 'local-development-stage',
                'Expected local development stage metadata')
    # Both recognized formats predate package_store_schema; their original
    # layout is legacy 1. Explicit unknown or malformed schema values fail.
    schema = metadata.get('package_store_schema', 1)
    require(type(schema) is int and schema in (1, 2), 'Unsupported BUILD package_store_schema')
    return ('desktop-world', 'desktop-world') if schema == 1 else ('dtw', 'dtw')


def artifact_identity(binary, package=None):
    binary = Path(binary).resolve(strict=True)
    result = {'binary_sha256': hashlib.sha256(binary.read_bytes()).hexdigest(),
        'scope': 'development binary; no installed-package claim'}
    if package is not None:
        package = Path(package).resolve(strict=True)
        executable = package / 'bin' / ('dtw.exe' if os.name == 'nt' else 'dtw')
        require(executable.resolve(strict=True) == binary, 'binary is not this installed package executable')
        skill_name, _ = package_layout(package)
        files = ['skills/' + skill_name + '/' + name for name in ['SKILL.md', 'API.md', 'PATTERNS.md']]
        if (package / 'build-info.json').is_file():
            files.append('build-info.json')
        result.update(scope='exact installed binary/Skill bytes; signing and source receipts verified separately',
            package=str(package), package_files={name: hashlib.sha256((package / name).read_bytes()).hexdigest() for name in files})
    return result


class AppClient:
    def __init__(self, binary, output):
        self.output = Path(output)
        self.metrics = []
        self.output.mkdir(parents=True, exist_ok=True)
        self.transport = None
        try:
            if os.name == 'nt':
                from windows.transport import Mcp
                self.transport = Mcp(binary, self.output / 'mcp')
            else:
                from standard_agent_probe import Mcp
                self.output.mkdir(parents=True, exist_ok=True)
                self.transport = Mcp(binary, self.output)
                self.transport.rpc('initialize', {'protocolVersion': '2025-06-18', 'capabilities': {},
                    'clientInfo': {'name': 'dtw-app-protocol-acceptance', 'version': '1'}})
                self.transport.notify('notifications/initialized')
            tools = self.transport.rpc('tools/list', {})['tools']
            require([t['name'] for t in tools] == ['apps', 'exec'], tools)
            execution = tools[1]['inputSchema']
            require(execution['required'] == ['app', 'source'], execution)
            require(set(execution['properties']) == {'app', 'source'}, execution)
        except BaseException:
            if self.transport:
                self.transport.close()
            raise

    def tool(self, name, arguments):
        started = time.monotonic()
        started_unix_ms = time.time() * 1000
        # Both transports retain the original wire frames. Decode the same
        # envelope here rather than using legacy execute()/receipt() helpers.
        response = self.transport.rpc('tools/call', json_tool_params(name, arguments))
        data = response.get('structuredContent')
        texts = [c['text'] for c in response.get('content', []) if c.get('type') == 'text']
        require(isinstance(data, dict) and len(texts) == 1 and json.loads(texts[0]) == data, response)
        self.metrics.append({'tool': name, 'seconds': time.monotonic() - started,
            'started_unix_ms': started_unix_ms, 'ended_unix_ms': time.time() * 1000,
            'source_bytes': len(arguments.get('source', '').encode()),
            'json_bytes': len(json.dumps(data, ensure_ascii=False, separators=(',', ':')).encode()),
            'image_count': sum(c.get('type') == 'image' for c in response.get('content', [])),
            'is_error': response.get('isError') is True,
            'execution_id': data.get('execution_id'), 'error_code': data.get('error', {}).get('code'),
            'effects': data.get('effects', {})})
        return data, response

    def execute(self, app, source, *, allow_error=False):
        data, response = self.tool('exec', {'app': str(app), 'source': source})
        if not allow_error:
            require(response.get('isError') is not True and data.get('status') == 'completed', data)
        return data, response

    def capture(self, app, name):
        data, response = self.execute(app, 'await app.capture({full:true});')
        require('error' not in data.get('view', {}).get('image', {}), data)
        images = [c for c in response['content'] if c['type'] == 'image']
        require(len(images) == 1, response)
        payload = base64.b64decode(images[0]['data'], validate=True)
        require(payload.startswith(b'\x89PNG\r\n\x1a\n'), 'invalid PNG')
        (self.output / (name + '.png')).write_bytes(payload)
        return data

    def begin_execute(self, app, source):
        return self.transport.begin('tools/call', json_tool_params('exec', {'app': str(app), 'source': source}))

    def cancel(self, request_id):
        params = {'requestId': request_id, 'reason': 'owned acceptance interruption'}
        if os.name == 'nt':
            self.transport.send({'jsonrpc': '2.0', 'method': 'notifications/cancelled', 'params': params})
        else:
            self.transport.notify('notifications/cancelled', params)

    def close(self):
        try:
            (self.output / 'protocol-metrics.json').write_text(json.dumps(self.metrics, indent=2) + '\n')
        finally:
            result = self.transport.close()
        return result
