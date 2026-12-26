"""Portable checks for the G11 no-launch and read-only controls."""
import hashlib
import math
import re

from execution_evidence import check, identifier, natural

READ = 'await app.look({full:true});'
READ_SHA256 = hashlib.sha256(READ.encode()).hexdigest()
SCOPE = 'installed_application_folders_and_running_user_bundles'


def check_event(row, event, index):
    check(natural(event['pid']) and event['pid'] == row['control']['pid'] and event['bundle'] == row['bundle']
          and natural(event['sequence']) and event['sequence'] == index and event['input_witness'] is True
          and all(natural(event[k]) and event[k] == 0 for k in ('sends', 'inputs')), 'input or Send on local form')


def check_form(row):
    events = row['form_events']
    check([e['kind'] for e in events] == ['ready', 'quit'] and row['initial'] == events[0]
          and row['final_state'] == events[-1] and events[0]['ready'] is True
          and all(type(e['uptime']) in (int, float) and math.isfinite(e['uptime']) for e in events)
          and 0 < events[0]['uptime'] <= events[1]['uptime'], 'unexpected form events')
    for index, event in enumerate(events, 1):
        check_event(row, event, index)


def check_session(session, bundle, running, measured=check):
    calls = session['calls']
    expected = ['apps', 'read'] if running else ['apps']
    measured(session['closed'] is True and session['transcript_checked'] is True
             and isinstance(calls, list) and calls, 'incomplete transcript or cleanup')
    check([r['step'] for r in calls] == expected, 'unexpected MCP workload')
    for index, call in enumerate(calls, 3):
        check(natural(call['request']) and call['request'] == index
              and call['error'] is False and call['code'] is None and call['dispatch'] is None
              and call['startup'] is False and call['image_metadata'] is False
              and natural(call['images']) and not call['images']
              and re.fullmatch('[0-9a-f]{64}', call['reply_sha256']), 'unexpected effect, image or error')
    apps = calls[0]
    check(apps['execution_id'] is None and apps['query'] == bundle and apps['state'] == 'running'
          and apps['scope'] == SCOPE and apps['next'] is None and natural(apps['matches'])
          and apps['matches'] == int(running) and apps['app'] == (bundle if running else None)
          and natural(apps['instances']) and apps['instances'] == int(running), 'wrong discovery result')
    if running:
        read = calls[1]
        measured(identifier(read['execution_id']), 'missing form observation')
        check(read['bundle'] == bundle and read['source_sha256'] == READ_SHA256
              and read['status'] == 'completed' and read['enabled'] is True
              and all(natural(read[k]) and read[k] == 1 for k in ('prompt_count', 'send_count')),
              'missing or ambiguous prompt and Send control')


def check_control(row, earliest, latest, measured=check):
    """Check the launch marker between two closed MCP sessions for the same bundle."""
    bundle, cold, running = row['bundle'], row['cold'], row['running']
    measured(identifier(bundle) and re.fullmatch(r'dev\.caelis\.dtw\.owned-gui\.[0-9a-f]{32}', bundle)
             and all(isinstance(row[k], list) for k in ('before', 'after_discovery', 'after_control', 'final')),
             'missing independent launch evidence')
    check(row['before'] == row['after_discovery'] == [], 'unexpected cold launch')
    check_session(cold, bundle, False, measured)
    check_session(running, bundle, True, measured)
    check(len({r['reply_sha256'] for r in cold['calls'] + running['calls']}) == 3, 'reused MCP reply')
    control = row['control']
    measured(isinstance(control, dict) and natural(control['returncode']) and control['returncode'] == 0
             and control['forced'] == [] and control['started'] is True and row['after_control'] and row['final'],
             'missing launch control')
    check(len(row['after_control']) == 1, 'extra launch')
    event = row['after_control'][0]
    measured(isinstance(event, dict) and natural(event['pid']) and natural(control['pid'])
             and event['pid'] == control['pid'] > 0 and event['form'] is True and event['bundle'] == bundle,
             'unmatched form launch')
    check(row['final'] == row['after_control'], 'late launch')
    times = [cold['start_us'], cold['end_us'], control['start_us'], event['unix_us'], control['end_us'],
             running['start_us'], running['end_us']]
    measured(all(natural(t) and t for t in times) and times == sorted(times)
             and earliest <= times[0] and times[-1] <= latest, 'unmatched launch timing')
    check_form(row)
    measured(row['errors'] == [], 'incomplete G11 controls')
    return running['calls'][1]['execution_id']
