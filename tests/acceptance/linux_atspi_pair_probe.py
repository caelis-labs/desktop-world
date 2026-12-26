#!/usr/bin/env python3
"""D08 GTK 3 siblings in a new private Xvfb and accessibility bus.

Use --binary <next-native dtw> --output <new directory>. Use --disabled for
an ordinary build. --repeat N selects N total independent trials, alternating
cold and warm, starting cold. Both initialize MCP and discover the running
fixture with apps. Only warm does one preceding read-only exec on the same MCP.
There is no OS cache flush, inherited desktop, real KDE, or Wayland coverage.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import signal
import subprocess
import sys
import tempfile
import uuid

from app_client import require
from linux_atspi_probe import dbus, poll, start_fixture, x11


TITLES = ['DTW account', 'DTW archive']
VALUES = ['Account 137 😀', 'Archived 137 Ω']
PHASES = {
    'two': TITLES,
    'renamed': [TITLES[0], 'DTW history'],
    'duplicate': [TITLES[0], TITLES[0]],
    'crossed': TITLES,
    'restored': TITLES,
    'single': TITLES[:1],
}


def check_refusal(view, phase):
    windows = view['windows']
    require(len(windows) == len({w['id'] for w in windows}) == 2
            and all(w['visible'] is True for w in windows)
            and sorted(w['title'] for w in windows) == sorted(PHASES[phase])
            and view['elements'] == [] and view['semantics']['complete'] is False
            and view['semantics']['reason'] == 'atspi_window_unproven', view)


def fixture(state_file, ready_fd):
    os.set_inheritable(ready_fd, False)
    import gi
    gi.require_version('Gtk', '3.0')
    from gi.repository import GLib, Gtk

    windows, entries = [], []
    state = {'pid': os.getpid(), 'phase': 'two', 'sequence': 0, 'changes': [0, 0], 'clicks': [0, 0], 'keys': [0, 0]}

    def record(field, index):
        def update(*_):
            state[field][index] += 1
            return False
        return update

    for index, title in enumerate(TITLES):
        window = Gtk.Window(title=title, default_width=350 + 40 * index, default_height=170 + 25 * index)
        layout = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=8)
        field = Gtk.Entry()
        field.set_text(VALUES[index])
        field.get_accessible().set_name('Summary')
        field.connect('changed', record('changes', index))
        button = Gtk.Button(label='Reviewed')
        button.connect('clicked', record('clicks', index))
        layout.add(field)
        layout.add(button)
        window.add(layout)
        window.connect('key-press-event', record('keys', index))
        window.get_accessible().set_name(title)
        window.move(45 + index * 445, 80 + index * 100)
        windows.append(window)
        entries.append(field)
        window.show_all()

    def publish():
        command = state_file.with_suffix('.phase')
        if command.exists():
            phase = command.read_text()
            if phase != state['phase']:
                if phase == 'single':
                    windows.pop().destroy()
                    entries.pop()
                else:
                    for i, window in enumerate(windows):
                        title = PHASES[phase][i]
                        window.set_title(title)
                        # X11 and AT-SPI titles deliberately disagree in one
                        # round. The two windows keep their original geometry.
                        window.get_accessible().set_name(TITLES[1 - i] if phase == 'crossed' else title)
                state['phase'] = phase
        state['sequence'] += 1
        current = dict(state, values=[e.get_text() for e in entries],
                       accessible=[w.get_accessible().get_name() for w in windows])
        temp = state_file.with_suffix('.tmp')
        temp.write_text(json.dumps(current))
        temp.replace(state_file)
        if state['sequence'] == 1:
            os.write(ready_fd, b'R')
            os.close(ready_fd)
        return GLib.SOURCE_CONTINUE

    GLib.timeout_add(50, publish)
    GLib.MainLoop().run()


def check_state(state, pid, phase):
    require(state['pid'] == pid and state['phase'] == phase and type(state['sequence']) is int
            and state['sequence'] > 0 and state['values'] == VALUES[:len(PHASES[phase])]
            and state['accessible'] == (TITLES[::-1] if phase == 'crossed' else PHASES[phase]), state)
    for field in ('clicks', 'changes', 'keys'):
        require(state[field] == [0, 0] and all(type(value) is int for value in state[field]), state)


def check_document(result, index):
    windows = result['windows']
    require(len(windows) == 2 and {w['title'] for w in windows} == set(TITLES)
            and all(w['visible'] is True for w in windows) and windows[0]['title'] == TITLES[index], result)
    require(result['semantics']['complete'] is True
            and result['semantics']['window_id'] == windows[0]['id'], result)
    elements = result['elements']
    require(all(row['actions'] == [] and row['id'].startswith(windows[0]['id'] + '.') for row in elements), elements)
    buttons = [e['id'] for e in elements if e['role'] == 'button' and e['name'] == 'Reviewed']
    fields = [e['id'] for e in elements if e['role'] == 'text_field' and e['name'] == 'Summary']
    require(len(buttons) == len(fields) == 1, elements)
    page = result['page']
    require(page['text'] == VALUES[index] and page['offset'] == 0 and page['next_offset'] is None
            and page['unit'] == 'utf16' and page['total_length'] == len(VALUES[index].encode('utf-16-le')) // 2, page)
    return fields[0], buttons[0]


PAIR_LOOK = 'await app.look({full:true,interactive:true});'
SINGLE_LOOK = 'await app.look({full:true});'
# An ordinary write must not poll through the disappearance of one sibling
# and then act on a different window with an identically named control.
PAIR_WRITES = tuple(
    f"try {{ {operation} }} catch (e) {{ {PAIR_LOOK} throw e; }}"
    for operation in (
        "await app.getByRole('button',{name:'Reviewed',exact:true}).click();",
        "await app.getByRole('text_field',{name:'Summary',exact:true}).setValue('forbidden');",
    )
)


def read_script(index):
    return f"""
                const view = await app.wait({{title:{json.dumps(TITLES[index])}, timeout_ms:4000}});
                const fields = view.elements.filter(row => row.role === 'text_field' && row.name === 'Summary');
                if (fields.length !== 1) throw Error('Summary not uniquely observed');
                const page = await app.readText({{target:fields[0].id}});
                return {{windows:view.windows, semantics:view.semantics, elements:view.elements, page}};
            """


def click_script(button):
    return (f"try {{ await app.click({json.dumps(button)}) }} catch (e) {{ "
            "await app.look({full:true,interactive:true}); throw e; }")


def stale_script(retained):
    return f"await app.readText({{target:{json.dumps(retained)}}})"


def edit_script(retained):
    return f"await app.setValue({{target:{json.dumps(retained)},value:'forbidden'}})"


def check_single(view):
    require(len(view['windows']) == 1 and view['windows'][0]['title'] == TITLES[0]
            and view['windows'][0]['visible'] is True and view['semantics']['complete'] is True
            and view['semantics']['window_id'] == view['windows'][0]['id']
            and any(row.get('name') == 'Summary' and 'setValue' in row['actions']
                    for row in view['elements']), view)


def check_outcome(data, error=None, denied=False):
    effects = data.get('effects', {})
    dispatch = effects.get('dispatch', {})
    require(data.get('status') == 'completed'
            and not any(data.get(key) for key in ('execution_unsettled', 'payload_expired',
                                                  'shutdown_error', 'shutdown_errors'))
            and dispatch == ({'not_dispatched': 1} if denied else {})
            and not effects.get('interrupted') and not effects.get('focus_preparation')
            and not effects.get('issues_omitted'), data)
    if error is None:
        require(not data.get('error') and not data.get('failure') and not effects.get('issues'), data)
    else:
        require(data.get('error', {}).get('code') == data.get('failure', {}).get('code') == error, data)
    if denied:
        require(type(dispatch['not_dispatched']) is int
                and data['failure']['dispatch'] == 'not_dispatched'
                and all(issue.get('dispatch') == 'not_dispatched' and issue.get('code') == error
                        for issue in effects.get('issues', [])), data)
    else:
        require(not effects.get('issues'), data)


def private_display(owned, env, log):
    env['DISPLAY'] = x11.start_xvfb(owned, env, log('xvfb.log'))
    updated = x11.command(['dbus-update-activation-environment', 'DISPLAY'], env)
    require(updated['status'] == 0, updated)
    helpers = '/usr/libexec:/usr/lib/at-spi2-core:/usr/libexec/at-spi2-core'
    launcher = shutil.which('at-spi-bus-launcher', path=helpers)
    if launcher:
        owned.start([launcher], env, stdout=log('launcher.log'), stderr=subprocess.STDOUT)
        poll(lambda: dbus(env, None, 'org.freedesktop.DBus', '/org/freedesktop/DBus',
                          'org.freedesktop.DBus.NameHasOwner', 'org.a11y.Bus'),
             lambda reply: reply['status'] == 0 and 'true' in reply['stdout'], 'private bus launcher')
    wm = x11.start_ewmh_wm(owned, env, log, need_dbus=False)
    x11.emit('display', display=env['DISPLAY'], wm=wm, scope='private Xvfb only')
    poll(lambda: x11.command(['xprop', '-root', '_NET_SUPPORTING_WM_CHECK'], env),
         lambda row: row['status'] == 0 and 'window id #' in row['stdout'], 'EWMH window manager')
    reply = dbus(env, None, 'org.a11y.Bus', '/org/a11y/bus', 'org.a11y.Bus.GetAddress')
    require(reply['status'] == 0, reply)
    address = reply['stdout'].split("'")[1]
    require(address.startswith("unix:path=" + env['XDG_RUNTIME_DIR'] + "/"), 'Expected a private accessibility bus')
    env['AT_SPI_BUS_ADDRESS'] = address
    registry = shutil.which('at-spi2-registryd', path=helpers)
    require(registry, 'Missing at-spi2-registryd')
    owned.start([registry], env, stdout=log('registry.log'), stderr=subprocess.STDOUT)
    poll(lambda: dbus(env, address, 'org.freedesktop.DBus', '/org/freedesktop/DBus',
                      'org.freedesktop.DBus.NameHasOwner', 'org.a11y.atspi.Registry'),
         lambda data: data['status'] == 0 and 'true' in data['stdout'], 'private registry ownership')

    def roots():
        return dbus(env, address, 'org.a11y.atspi.Registry', '/org/a11y/atspi/accessible/root',
                    'org.a11y.atspi.Accessible.GetChildren')

    poll(roots, lambda data: data['status'] == 0, 'private AT-SPI registry')
    return roots


def acceptance(binary, output, root, disabled, warm):
    env = os.environ.copy()
    owned = x11.Children()
    logs = []
    client = None

    def log(name):
        handle = (output / name).open('w')
        logs.append(handle)
        return handle

    try:
        roots = private_display(owned, env, log)
        executable = root / ('DtwGtkPair' + uuid.uuid4().hex)
        shutil.copy2(sys.executable, executable)
        state_file = output / 'fixture.json'
        command = [str(executable), str(Path(__file__).resolve()), '--fixture', str(state_file)]
        child = start_fixture(owned, command, env, log('fixture.log'))
        poll(roots, lambda reply: reply['status'] == 0 and 'objectpath' in reply['stdout'], 'GTK registration')

        def state():
            require(child.poll() is None, 'GTK fixture exited')
            return json.loads(state_file.read_text())

        def titles():
            managed = x11.command(['xprop', '-root', '_NET_CLIENT_LIST'], env)
            if managed['status'] or 'window id #' not in managed['stdout']:
                return []
            actual = []
            for xid in managed['stdout'].split('#', 1)[1].strip().split(', '):
                if not xid.startswith('0x'):
                    return []
                prop = x11.command(['xprop', '-id', xid, '_NET_WM_NAME'], env)
                parts = prop['stdout'].split('"')
                if prop['status'] or len(parts) != 3:
                    return []
                actual.append(parts[1])
            return sorted(actual)

        def phase(name):
            temp = state_file.with_suffix('.command')
            temp.write_text(name)
            temp.replace(state_file.with_suffix('.phase'))
            poll(state, lambda row: row['phase'] == name, name)
            poll(titles, lambda shown: shown == sorted(PHASES[name]), 'exact EWMH managed titles')
            witness(name)

        def keyboard():
            return subprocess.check_output(['xmodmap', '-pke'], env=env, timeout=5)

        keymap = keyboard()
        require(keymap, 'Missing X11 keyboard map')
        (output / 'keymap.before').write_bytes(keymap)

        def witness(name):
            sequence = state()['sequence']
            fresh = poll(state, lambda row: row['sequence'] > sequence, 'independent GTK readback')
            current = keyboard()
            (output / 'keymap.after').write_bytes(current)
            x11.emit('gtk', **fresh, keymap_sha256=hashlib.sha256(current).hexdigest())
            check_state(fresh, child.pid, name)
            require(current == keymap, 'Keyboard map changed')

        phase('two')
        client = x11.connect(binary, env, owned, log, output, 'pair')
        x11.emit('session', start='warm' if warm else 'cold', disabled=disabled,
                 display=env['DISPLAY'], xvfb_pid=owned.owned[0].pid, fixture_pid=child.pid,
                 mcp_pid=client.p.pid, app=str(executable),
                 dbus=hashlib.sha256(env['DBUS_SESSION_BUS_ADDRESS'].encode()).hexdigest(),
                 atspi=hashlib.sha256(env['AT_SPI_BUS_ADDRESS'].encode()).hexdigest())
        apps = client.tool('apps', {'query': executable.name, 'state': 'running'})['structuredContent']['apps']
        require(not client.last_images and [app['app'] for app in apps] == [str(executable)], apps)

        def execute(source, error=None, denied=False):
            reply = client.tool('exec', {'app': str(executable), 'source': source}, error_code=error)
            data = reply['structuredContent']
            require(not client.last_images, data)
            check_outcome(data, error, denied)
            return data

        def read(index):
            result = execute(read_script(index))['result']
            return check_document(result, index)

        def rejected_pair(name):
            view = execute(PAIR_LOOK)['view']
            check_refusal(view, name)

        if warm:
            if disabled:
                rejected_pair('two')
            else:
                read(0)
            witness('two')
        x11.emit('start', first_exec=client.serial + 1)

        if disabled:
            rejected_pair('two')
        else:
            first, _ = read(0)
            second, button = read(1)
            require(first.split('.')[0] != second.split('.')[0], 'Both reads resolved to one window')
            # Suppress the ordinary automatic visual follow-up for a rejected
            # press by explicitly obtaining an interactive-only semantic view.
            execute(click_script(button), 'element_not_pressable', True)
            witness('two')
            retained, _ = read(0)
            phase('renamed')
            execute(stale_script(retained), 'stale_observation')
            for name in ('duplicate', 'crossed'):
                phase(name)
                rejected_pair(name)
            phase('restored')
            for source in PAIR_WRITES:
                execute(source, 'unsupported_capability', True)
            retained, _ = read(0)
            phase('single')
            execute(edit_script(retained),
                    'unsupported_capability', True)
            current = execute(SINGLE_LOOK)['view']
            check_single(current)
    finally:
        # EOF and a fresh witness are also attempted on the first failure.
        # A timeout before this block cannot turn an incomplete trial green.
        signal.alarm(0)
        try:
            if client is not None:
                try:
                    x11.finish(client)
                finally:
                    witness(state()['phase'])
        finally:
            try:
                owned.close()
            finally:
                for handle in logs:
                    handle.close()


def audit_trial(output, start, disabled, seen):
    """Recheck per-process evidence after the private D-Bus session exits."""
    events = [json.loads(line) for line in (output / 'events.jsonl').read_text().splitlines()]

    def rows(kind):
        return [row for row in events if row['kind'] == kind]

    session, = rows('session')
    display, = rows('display')
    first, = rows('start')
    exit_row, = rows('mcp_exit')
    cleanup, = rows('cleanup')
    require(session['start'] == start and session['disabled'] is disabled
            and session['display'] == display['display'], session)
    # Xvfb's -displayfd proves this server bound its own display. A display
    # number can be reused after teardown. Never use that number as identity.
    for key in ('dbus', 'atspi', 'app'):
        identity = session[key]
        require(isinstance(identity, str) and identity and (key, identity) not in seen,
                'Missing or reused private ' + key)
        seen.add((key, identity))
    pids, statuses = cleanup['owned_leaders'], cleanup['statuses']
    require(len(set(pids)) == len(pids) == len(statuses)
            and all(type(p) is int and p > 0 for p in pids)
            and all(type(code) is int for code in statuses), cleanup)
    terminated = dict(zip(pids, statuses))
    leaders = [session[key] for key in ('xvfb_pid', 'fixture_pid', 'mcp_pid')]
    require(len(set(leaders)) == 3 and all(pid in terminated for pid in leaders)
            and all(terminated[pid] in (0, -signal.SIGTERM) for pid in leaders[:2])
            and terminated[session['mcp_pid']] == 0 and exit_row['status'] == 0
            and exit_row['label'] == 'pair', cleanup)
    warm = start == 'warm'
    discovery, *calls = rows('mcp')
    require(discovery['tool'] == 'apps' and len(calls) == (1 if disabled else 10 + len(PAIR_WRITES)) + int(warm)
            and all(c['tool'] == 'exec' and c['args']['app'] == session['app'] and not c['images']
                    and c['call_id'] == discovery['call_id'] + i + 1 for i, c in enumerate(calls))
            and first['first_exec'] == calls[int(warm)]['call_id'], 'Incomplete or unexpected MCP sequence')
    require(not discovery['is_error'] and not discovery['error'] and not discovery['images']
            and [row['app'] for row in discovery['structured']['apps']] == [session['app']], discovery)
    # Walk the first receipt and every subsequent receipt in the same order
    # as the live trial. A GTK sample must fall on its own side of each call.
    timeline = iter(row for row in events if row['kind'] in ('gtk', 'start', 'mcp', 'mcp_exit', 'cleanup'))

    def take(kind):
        row = next(timeline, None)
        require(row and row['kind'] == kind, f'Expected {kind} in trial')
        return row

    def witness(name):
        require(take('gtk')['phase'] == name, 'GTK witness out of sequence')

    def execute(script, error=None, denied=False):
        row = take('mcp')
        data = row['structured']
        identifier = data.get('execution_id')
        require(row['args'] == {'app': session['app'], 'source': script}
                and row['is_error'] is (error is not None) and not row['error']
                and data.get('app') == session['app'] and isinstance(identifier, str)
                and identifier and ('execution', identifier) not in seen, 'Unexpected or repeated exec')
        seen.add(('execution', identifier))
        check_outcome(data, error, denied)
        return data

    def read(index):
        return check_document(execute(read_script(index))['result'], index)

    def initial_read():
        if disabled:
            check_refusal(execute(PAIR_LOOK)['view'], 'two')
            return None
        return read(0)[0]

    witness('two')
    take('mcp')
    if warm:
        initial_read()
        witness('two')
    take('start')
    left = initial_read()
    if not disabled:
        right, button = read(1)
        require(left.split('.')[0] != right.split('.')[0], 'Read the same window twice')
        execute(click_script(button), 'element_not_pressable', True)
        witness('two')
        retained, _ = read(0)
        witness('renamed')
        execute(stale_script(retained), 'stale_observation')
        for name in ('duplicate', 'crossed'):
            witness(name)
            check_refusal(execute(PAIR_LOOK)['view'], name)
        witness('restored')
        for source in PAIR_WRITES:
            execute(source, 'unsupported_capability', True)
        retained, _ = read(0)
        witness('single')
        execute(edit_script(retained), 'unsupported_capability', True)
        check_single(execute(SINGLE_LOOK)['view'])
    take('mcp_exit')
    witness('two' if disabled else 'single')
    take('cleanup')
    require(next(timeline, None) is None, 'Unexpected events after cleanup')
    samples = rows('gtk')
    before = (output / 'keymap.before').read_bytes()
    require(before and before == (output / 'keymap.after').read_bytes(), 'Keyboard map changed')
    digest = hashlib.sha256(before).hexdigest()
    sequence = 0
    for sample in samples:
        check_state(sample, session['fixture_pid'], sample['phase'])
        require(sample['sequence'] > sequence and sample['keymap_sha256'] == digest, sample)
        sequence = sample['sequence']
    return dict(session=session, mcp_exit=exit_row['status'], first_exec=first['first_exec'],
                gtk_samples=len(samples), keymap_sha256=digest, successful_writes=0)


def private_trial(binary, output, disabled, start):
    with tempfile.TemporaryDirectory(prefix='dtw-pair-') as directory:
        root = Path(directory)
        (root / 'runtime').mkdir(mode=0o700)
        env = os.environ.copy()
        for key in ('DISPLAY', 'WAYLAND_DISPLAY', 'DBUS_SESSION_BUS_ADDRESS', 'AT_SPI_BUS_ADDRESS',
                    'DBUS_STARTER_ADDRESS', 'DBUS_STARTER_BUS_TYPE',
                    'XAUTHORITY', 'SESSION_MANAGER', 'XDG_SESSION_ID'):
            env.pop(key, None)
        env.update(HOME=directory, XDG_RUNTIME_DIR=str(root / 'runtime'), XDG_CONFIG_HOME=str(root / 'config'),
                   XDG_CACHE_HOME=str(root / 'cache'), XDG_DATA_HOME=str(root / 'data'),
                   XDG_SESSION_TYPE='x11', GDK_BACKEND='x11', GTK_USE_PORTAL='0', GTK_A11Y='atspi',
                   GSETTINGS_BACKEND='memory', GIO_USE_VFS='local', QT_QPA_PLATFORM='xcb', KWIN_COMPOSE='N')
        command = ['dbus-run-session', '--', sys.executable, str(Path(__file__).resolve()),
                   '--private', directory, '--binary', str(binary), '--output', str(output)]
        if disabled:
            command.append('--disabled')
        if start == 'warm':
            command.append('--warm')
        with (output / 'events.jsonl').open('x') as events, (output / 'session.log').open('x') as errors:
            return subprocess.run(command, env=env, stdout=events, stderr=errors, timeout=180).returncode


def run_trials(binary, output, repeat, disabled):
    require(type(repeat) is int and repeat > 0, '--repeat must be a positive integer')
    output.mkdir(mode=0o700, parents=True, exist_ok=False)
    digest = hashlib.sha256(binary.read_bytes()).hexdigest()
    x11.emit('candidate', sha256=digest, disabled=disabled)
    trials = [dict(trial=i + 1, start='warm' if i % 2 else 'cold', status='pending',
                   directory='.' if repeat == 1 else f'trial-{i + 1:04d}') for i in range(repeat)]
    summary = dict(sha256=digest, scope='scripted private Xvfb only', disabled=disabled, total=repeat,
                   starts='After initialize, tools/list and apps: cold = first exec; '
                          'warm = one preceding identical read-only exec on the same MCP.',
                   trials=trials)
    seen = set()

    def save():
        for start in ('cold', 'warm'):
            group = [row for row in trials if row['start'] == start]
            summary[start] = dict(total=len(group), passed=sum(row['status'] == 'passed' for row in group))
        summary['passed'] = summary['cold']['passed'] + summary['warm']['passed']
        temp = output / 'summary.tmp'
        temp.write_text(json.dumps(summary, indent=2) + '\n')
        temp.replace(output / 'summary.json')

    # Persist the entire requested denominator before starting the first bus.
    save()
    for trial in trials:
        path = output / trial['directory']
        try:
            if repeat > 1:
                path.mkdir(mode=0o700)
            require(hashlib.sha256(binary.read_bytes()).hexdigest() == digest, 'Candidate changed')
            trial['exit'] = private_trial(binary, path, disabled, trial['start'])
            require(trial['exit'] == 0, 'Private session failed; see session.log and events.jsonl')
            trial.update(audit_trial(path, trial['start'], disabled, seen))
            trial['status'] = 'passed'
        except Exception as error:
            trial.update(status='failed', error=f'{type(error).__name__}: {error}')
        save()
        if repeat == 1 and (path / 'events.jsonl').is_file():
            sys.stdout.write((path / 'events.jsonl').read_text())
        x11.emit('trial', **trial)
    if summary['passed'] != repeat:
        x11.emit('failed', passed=summary['passed'], total=repeat)
        return 1
    x11.emit('pass', scope='private Xvfb only', pair_reads=not disabled, successful_writes=0,
             cold=summary['cold'], warm=summary['warm'])
    return 0


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary', type=Path)
    parser.add_argument('--output', type=Path)
    parser.add_argument('--disabled', action='store_true')
    parser.add_argument('--repeat', type=int, default=1, help='total alternating trials, starting cold (default 1)')
    parser.add_argument('--fixture', type=Path, help=argparse.SUPPRESS)
    parser.add_argument('--ready-fd', type=int, help=argparse.SUPPRESS)
    parser.add_argument('--private', type=Path, help=argparse.SUPPRESS)
    parser.add_argument('--warm', action='store_true', help=argparse.SUPPRESS)
    args = parser.parse_args()
    if not sys.platform.startswith('linux'):
        parser.error('Requires Linux and the isolated Xvfb/GTK dependencies')
    if args.fixture:
        fixture(args.fixture, args.ready_fd)
        return 0
    if not args.binary or not args.output:
        parser.error('--binary and --output are required')
    if args.repeat < 1 or (args.warm and not args.private):
        parser.error('--repeat must be positive; warm starts are assigned automatically')
    binary, output = args.binary.resolve(strict=True), args.output.resolve()
    if args.private:
        require(os.environ.get('XDG_RUNTIME_DIR') == str(args.private / 'runtime')
                and 'DISPLAY' not in os.environ and 'WAYLAND_DISPLAY' not in os.environ
                and os.environ.get('DBUS_SESSION_BUS_ADDRESS'), 'Requires a new private bus')
        def timeout(*_):
            raise TimeoutError('Private pair trial timed out')

        signal.signal(signal.SIGALRM, timeout)
        signal.alarm(120)
        acceptance(binary, output, args.private, args.disabled, args.warm)
        return 0
    return run_trials(binary, output, args.repeat, args.disabled)


if __name__ == '__main__':
    raise SystemExit(main())
