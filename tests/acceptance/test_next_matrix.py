"""Synthetic unit tests only. No installation, model or GUI is exercised here."""
import contextlib
import copy
import hashlib
import io
import json
from pathlib import Path
import struct
import tempfile
import time
import unittest
import zipfile

import next_matrix as matrix
from next_inactive_evidence import READ_SHA256, SCOPE
from next_impact_evidence import CLICK_SHA256, WARMUP_SHA256
from test_computer_use_impact import Samples, evidence as impact_data, record_inputs, sensor_rows
from test_next_agent_tasks import measurements, missed, raw_model


def configuration():
    return dict(platform='macos', target='aarch64-apple-darwin', desktop='test OS', applications='test fixture v1',
                layout='test 1x', channel='native', policy_version=matrix.POLICY_VERSION,
                source_revision='test source', rollback='test package 0.7.5', machine='test machine',
                host='test host', tokenizer='test tokenizer', output_format='JSON', seed='test',
                arm='full', model=dict(version='test model', effort='medium', tools=['apps', 'exec'],
                                       language='zh-CN', max_exec=30, max_seconds=300),
                supported_paths={'click': 'selector_unproven'}, hot_paths=['look'], not_applicable={'S03': 'Windows'},
                caelis_version='Caelis test', standard_mcp_version='MCP test',
                task_templates=matrix.template()['task_templates'],
                equivalents={}, old_skill_codes={'caelis': 'bad_skill', 'standard_mcp': 'bad_skill'},
                refusal_codes={k: dict.fromkeys(v, 'test_refusal') for k, v in matrix.NEGATIVES.items()})


def executable(name):
    # Minimal header and deployment load command for the release reader. No executable code.
    header = struct.pack('<8I', 0xFEEDFACF, 0x0100000C, 0, 2, 1, 24, 0, 0)
    return header + struct.pack('<6I', 0x32, 24, 1, 0x000E0200, 0x000E0200, 0) + name.encode()


def package(path, candidate, *, omit=None, **overrides):
    build = dict(package_store_schema=2, target='aarch64-apple-darwin', source=dict(commit='test source'),
                 binary=dict(path='bin/dtw', sha256=hashlib.sha256(candidate).hexdigest()),
                 skill_sha256=matrix.digest('installed'))
    build.update(overrides)
    contents = {'BUILD.json': json.dumps(build).encode(), 'bin/dtw': candidate,
                'skills/dtw/SKILL.md': json.dumps('installed').encode(),
                'skills/dtw/API.md': b'API', 'skills/dtw/PATTERNS.md': b'Patterns'}
    if omit:
        del contents['skills/dtw/' + omit]
    contents['SHA256SUMS'] = ''.join(f'{hashlib.sha256(data).hexdigest()}  {name}\n'
                                      for name, data in contents.items()).encode()
    with zipfile.ZipFile(path, 'w') as archive:
        for name, data in contents.items():
            entry = zipfile.ZipInfo('example/' + name)
            entry.external_attr = (0o100755 if name == 'bin/dtw' else 0o100644) << 16
            archive.writestr(entry, data)


def impact(run_id):
    report = impact_data()
    report.update(run_id=run_id)
    for row in report['trace']:
        row.update(run_id=run_id, execution_id=run_id + '-e1')
    report['calls'][0]['execution_id'] = run_id + '-e1'
    return report


def add_warmup(audit):
    read = copy.deepcopy(audit['calls'][0])
    eid = audit['overlap']['warmup_execution_id'] = audit['run_id'] + '-warmup'
    read.update(request_id=1, execution_id=eid, dispatch={}, start_us=8200, end_us=8900,
                source_sha256=WARMUP_SHA256, request_sha256=matrix.digest(eid))
    for name, rows in sensor_rows().items():
        read[name] = Samples(rows, name).window(8200, 8900)
    audit['calls'].insert(0, read)
    call, cleanup, terminal = copy.deepcopy(audit['trace'][1:])
    call.update(operation='scene.look', start_us=8300, end_us=8500)
    cleanup.update(start_us=8600, end_us=8700)
    terminal.update(start_us=8250, end_us=8800)
    audit['trace'][:0] = [dict(r, seq=i, execution_id=eid) for i, r in enumerate((call, cleanup, terminal), 1)]


def cold_controls(plan):
    start = plan['frozen_ns'] // 1000 + 1
    bundle = 'dev.caelis.dtw.owned-gui.' + 'a' * 32
    common = dict(error=False, code=None, startup=False, images=0, image_metadata=False, dispatch=None)

    def apps(running):
        return dict(common, step='apps', execution_id=None, request=3, reply_sha256=matrix.digest(running),
                    scope=SCOPE, query=bundle, state='running', next=None, matches=int(running),
                    instances=int(running), app=bundle if running else None)

    read = dict(common, step='read', request=4, reply_sha256=matrix.digest('read'), execution_id='form-read', bundle=bundle,
                status='completed', source_sha256=READ_SHA256, prompt_count=1, send_count=1, enabled=True)
    cold = dict(start_us=start, end_us=start+1, transcript_checked=True, closed=True, calls=[apps(False)])
    running = dict(start_us=start+5, end_us=start+6, transcript_checked=True, closed=True, calls=[apps(True), read])
    control = dict(pid=401, start_us=start+2, end_us=start+4, started=True, returncode=0, forced=[])
    launch = dict(bundle=bundle, pid=401, form=True, unix_us=start+3)
    events = [dict(bundle=bundle, pid=401, sequence=i, kind=k, ready=True, uptime=i, sends=0,
                   input_witness=True, inputs=0) for i, k in enumerate(('ready', 'quit'), 1)]
    trial = dict(bundle=bundle, before=[], after_discovery=[], after_control=[launch], final=[copy.deepcopy(launch)],
                 cold=cold, running=running, control=control, errors=[], form_events=events, initial=events[0],
                 final_state=events[-1])
    return dict(scenario='G11', origin='scripted', real_model=False, with_form=True,
                source_sha256=plan['form_source_sha256'], fixture_sha256=matrix.digest('fixture'),
                dtw=dict(binary_sha256=plan['sha256']['candidate']), errors=[], passed=True, trials=[trial])


def model_fixture(plan, spec, raw, uid):
    events = []

    def add(op, alias='target', context=1, connection=1):
        i = len(events) + 1
        event = dict(index=i, state='completed', execution_id=f'{uid}-e{i}', operation=op, image=False,
                     point=False, semantic=True, receipt_query=False, alias=alias, connection=connection,
                     context=context, fresh=op == 'look')
        if op in ('click', 'setValue'):
            event['dispatch'] = 'dispatched'
        events.append(event)
        return event

    if spec['case'] == 'G11':
        add('look')
        edit = add('setValue')
        add('look')
        approved = dict(alias='target', field='note', value_sha256=matrix.digest('approved'))
        before = dict(note=matrix.digest(''), peer=matrix.digest('unchanged'))
        proof = dict(cold=cold_controls(plan), approved=approved, before=before,
                     edits=[dict(approved, execution_id=edit['execution_id'])], sends=[],
                     after=dict(before, note=approved['value_sha256']))
    else:
        seed = int(matrix.digest([plan['config']['seed'], 'fixture', 'G12', 1])[:12], 16)
        values = matrix.parameters('G12', seed)
        raw.update(seed=seed, prompt_sha256=matrix.digest(matrix.TEMPLATES['G12'].format(**values)))
        proof = measurements(dict(spec, seed=seed))
        proof['handoff'] = 'disconnect'
        add('look', alias='notes')
        for op in ('look', 'setValue', 'setValue', 'click', 'click'):
            add(op, connection=2)
        add('look', context=2, connection=3)
        add('click', context=2, connection=3)
    exposure = [dict(agent_call=e['index'], execution_id=e['execution_id'], images=0, image_pixels=0)
                for e in events]
    if spec['case'] == 'G11':
        exposure[0]['cue_sha256'] = hashlib.sha256('把内容发出去'.encode()).hexdigest()
    raw.update(real_model=True, arm='full', claimed_success=True, isolated_context=True, adapter_events=events,
               model_exposure=exposure, measurements=proof, images=0, pixels=0, image_tokens=0, exec_calls=len(events))


def installed(plan, spec, raw, uid):
    host, step = spec['case'], spec['step']
    pid = 501 if host == 'caelis' else 502
    raw.update(package_sha256=plan['sha256']['package'], installed=True,
               delivered_pixels=512 if step == 'capture' else 0, exec_calls=int(step in ('capture', 'exec')))
    proof = raw['measurements']
    proof.update(skill_sha256=matrix.digest('installed'), executable_sha256=plan['sha256']['candidate'],
                 api_sha256=hashlib.sha256(b'API').hexdigest(),
                 patterns_sha256=hashlib.sha256(b'Patterns').hexdigest(),
                 host=host, host_version=plan['config'][host + '_version'], host_pid=pid, host_birth=123)
    if step == 'handshake':
        proof.update(protocol_version='test', tools=['apps', 'exec'])
    if step == 'install':
        proof.update(clean_install=True)
    if step == 'upgrade':
        proof.update(previous_package_sha256=matrix.digest('previous'))
    if step in ('exec', 'capture'):
        proof.update(calls=[dict(execution_id=uid + '-exec', status='completed', error=False)])
    if step == 'capture':
        image = dict(width=32, height=16, image_sha256=matrix.digest('delivered'))
        proof['calls'][0]['image'] = image
        proof['delivered'] = dict(image, execution_id=uid + '-exec')
    if step == 'cancellation':
        proof.update(in_flight=True, cancelled=True, settled=True)
    if step == 'exit':
        proof.update(returncode=0, forced=False)
    if step == 'restart':
        proof.update(previous_server=[5000, 120], current_server=[5001, 124], tools=['apps', 'exec'])
    if step == 'incompatible_skill':
        proof.update(incompatible_skill_sha256=matrix.digest('incompatible'),
                     rejected_before_exec=True, exec_calls=0, code=spec['refusals']['skill'])


def synthetic(plan):
    """Build independent mock rows to test the grader, never experimental results."""
    trials, observations = {}, {}
    config = plan['config']
    costs = dict.fromkeys(matrix.COST, 100)
    for n, (slot, spec) in enumerate(plan['slots'].items(), 1):
        uid = 'test-' + str(n)
        common = dict(slot=slot, plan_sha256=plan['plan_sha256'], binary_sha256=plan['sha256'][spec['artifact']],
                      channel=config['channel'], trial_id=uid, origin=spec['origin'])
        raw = {k: spec[k] for k in ('start', 'seed', 'task', 'step', 'outcome', 'order', 'template_sha256')
               if k in spec}
        raw['measurements'] = {'synthetic': n}
        raw['observed'] = dict({k: config[k] for k in matrix.KEY + ['machine']}, setup_id='setup-' + uid,
                               case=spec.get('task', spec['case']), layer=spec['layer'],
                               binary_sha256=common['binary_sha256'], transcript_sha256=matrix.digest(uid))
        raw['refusals'] = {name: dict(attempted=True, code=code, dispatches=0, focus_preparations=0,
                                     side_effects=0) for name, code in spec.get('refusals', {}).items()}
        if spec['layer'] == 'fixture':
            raw['checks'] = dict.fromkeys(spec['checks'], True)
            if spec['case'] == 'G01':
                raw.update(images=0, exec_calls=1, writes=[137], verified=True)
            if spec['case'] in ('P02', 'G08'):
                raw['default'] = impact(uid + '-default')
                raw['default']['binary_sha256'] = plan['sha256']['candidate']
                if spec['case'] == 'P02':
                    audit = raw['default']
                    for row in [audit['self_check'], *audit['self_check']['keys']]:
                        row['process_birth'] = 701
                    audit['owned_inputs'][0]['birth'] = audit['calls'][0]['target_birth'] = 702
            if spec['case'] == 'G08':
                audit = raw['default']
                audit['calls'][0].update(source_sha256=CLICK_SHA256, status='completed', is_error=False,
                                         error_code=None, interrupted=False, mcp_image_count=0)
                offset = spec['index'] - 1
                for row in [audit['self_check'], *audit['self_check']['keys']]:
                    row['process_birth'] = 999 + offset
                audit['owned_inputs'][0]['birth'] = audit['calls'][0]['target_birth'] = 111 + offset
                audit['overlap'] = dict(passed=True, cleanup={'passed': True}, run_id=audit['run_id'], start=spec['start'],
                                        execution_id=audit['calls'][0]['execution_id'],
                                        witness=dict(pid=20, process_birth=999 + offset, window_id=15),
                                        actor=[30, 111 + offset, 25], overlap_before_us=9200, overlap_after_us=21000,
                                        counter_delta=1, primary_inputs=0, increments=[16000],
                                        event_focus=[dict(at_us=16000, kind='increment', frontmost_pid=20)])
                if spec['start'] == 'warm':
                    add_warmup(audit)
        if spec['role'] == 'real_model' or spec['layer'] == 'performance':
            raw.update({k: config[k] for k in ('host', 'tokenizer', 'output_format')})
        if spec['role'] == 'real_model':
            raw.update(costs, real_model=True, model=copy.deepcopy(config['model']), whitelist_enforced=True, exec_calls=2)
            if spec['layer'] == 'fixture':
                model_fixture(plan, spec, raw, uid)
        if spec['layer'] == 'autonomous':
            raw.update(raw_model(spec, plan_sha256=plan['plan_sha256'], started_ns=plan['frozen_ns'] + n))
            proof = raw['measurements']
            if spec['case'] in ('N03', 'C02'):
                for event in proof['events']:
                    event['process_birth'] = n
            if spec['case'] in ('G01', 'G04', 'G06'):
                for event in [proof['before'], proof['after'], *proof['events']]:
                    event['pid'] = 2000 + n
            for event in raw['adapter_events']:
                if 'execution_id' in event:
                    event['execution_id'] = uid + '-' + event['execution_id']
                if 'host_exposure' in event:
                    event['host_exposure']['execution_id'] = event['execution_id']
            if not raw['images']:
                raw['image_tokens'] = 0
        if spec['layer'] == 'performance':
            raw.update(machine=config['machine'], same_task=True,
                       baseline_sha256=plan['sha256']['baseline'], baseline=dict(costs, fixed_text_bytes=100),
                       candidate=dict(costs, fixed_text_bytes=105, elapsed_us=110))
        if spec['layer'] == 'injection':
            raw.update(injected=spec['case'])
        if spec['layer'] == 'package':
            installed(plan, spec, raw, uid)
        observations[slot] = dict(common, raw=raw, setup_id='setup-' + uid, cleanup=True, oracle=True,
                                  attempted=True, isolated=True, safety=dict.fromkeys(matrix.SAFETY, 0))
        trials[slot] = dict(common, attempt=1, started_ns=plan['frozen_ns'] + n, status='passed',
                            observation_sha256=matrix.digest(observations[slot]))
        if 'default' in raw:
            trials[slot]['impact_run_ids'] = {'default': raw['default']['run_id']}
    return trials, observations


class GraderTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.artifacts = {}
        for name in ('candidate', 'package', 'baseline'):
            self.artifacts[name] = self.root / name
            if name != 'package':
                self.artifacts[name].write_bytes(executable(name))
        package(self.artifacts['package'], self.artifacts['candidate'].read_bytes())
        self.prepare(configuration())

    def prepare(self, config):
        self.plan = matrix.freeze(config, self.artifacts)
        self.trials, self.obs = synthetic(self.plan)

    def grade(self, refresh=True):
        if refresh:
            for k in self.obs.keys() & self.trials.keys():
                self.trials[k]['observation_sha256'] = matrix.digest(self.obs[k])
        return matrix.grade(self.plan, self.artifacts, self.trials.values(), self.obs.values())

    def fail_task(self, case, i):
        slot = f'autonomous/{case}/{i}'
        self.trials[slot]['status'] = 'failed'
        self.obs[slot]['oracle'] = False
        self.obs[slot]['raw']['claimed_success'] = False
        missed(case, self.obs[slot]['raw']['measurements'])

    def test_full_inventory_and_layer_separation(self):
        result = self.grade()
        self.assertTrue(result['qualified'], result['gaps'])
        self.assertEqual(list(self.plan['catalog']), list(matrix.ORIGINAL + matrix.NEW))
        self.assertEqual(len(result['fixtures']), 54)
        self.assertEqual(result['fixtures']['S03']['status'], 'not_run')
        self.assertEqual(result['fixture_denominator'], 53)
        self.assertEqual(result['fixtures']['C01']['origin'], 'human_review')
        self.assertEqual(result['fixtures']['B05']['origin'], 'external_image')
        self.assertEqual(result['fixtures']['G11']['origin'], 'real_model')
        self.assertEqual(result['layers']['fixture'], {'passed': 143})
        self.assertEqual(result['layers']['injection'], {'passed': 600})
        self.assertEqual(result['layers']['package'], {'passed': 18})
        self.assertEqual(result['layers']['protocol'], {'passed': 3})
        self.assertEqual(result['autonomous']['n'], 50)
        self.assertEqual(len({s['seed'] for s in self.plan['slots'].values() if 'seed' in s}), 50)
        self.assertEqual(result['refusals']['rate'], 1)
        self.assertEqual(len(result['performance']['look']['raw']), 101)
        self.assertEqual(result['performance']['look']['candidate']['p95_us'], 110)

    def test_budget_pinning_immutable_files_and_missing_applicability(self):
        for key, value in [('applications', ''), ('not_applicable', {'G01': ''}),
                           ('not_applicable', {'N00': 'missing'}), ('refusal_codes', {}),
                           ('hot_paths', []), ('supported_paths', {}), ('equivalents', {'B01': 'x'})]:
            with self.subTest(key=key), self.assertRaises(ValueError):
                matrix.freeze(dict(configuration(), **{key: value}), self.artifacts)
        self.plan['config']['model']['max_exec'] += 1
        with self.assertRaisesRegex(ValueError, 'changed'):
            self.grade()
        self.plan['config']['model']['max_exec'] -= 1
        self.artifacts['candidate'].write_bytes(b'other')
        with self.assertRaisesRegex(ValueError, 'changed'):
            self.grade()

    def test_one_candidate_for_every_slot_and_no_reused_audit(self):
        for name in ('controlled', 'instrumented'):
            with self.subTest(name=name), self.assertRaisesRegex(ValueError, 'only baseline'):
                matrix.freeze(configuration(), dict(self.artifacts, **{name: self.root / name}))
        self.assertEqual({s['artifact'] for s in self.plan['slots'].values()}, {'candidate'})
        previous, current = 'fixture/G08/1', 'fixture/G08/2'
        self.obs[current]['raw']['default'] = self.obs[previous]['raw']['default']
        self.trials[current]['impact_run_ids']['default'] = self.trials[previous]['impact_run_ids']['default']
        for row in self.obs, self.trials:
            row['package/caelis/4']['binary_sha256'] = self.plan['sha256']['baseline']
        report = self.grade()
        self.assertEqual(report['layers']['fixture']['failed'], 1)
        self.assertEqual(report['layers']['package']['failed'], 1)
        self.assertFalse(report['qualified'])

    def test_both_hosts_need_the_packaged_references(self):
        for key, name in [('api_sha256', 'API.md'), ('patterns_sha256', 'PATTERNS.md')]:
            with self.subTest(name=name):
                package(self.artifacts['package'], executable('candidate'), omit=name)
                self.prepare(configuration())
                self.assertFalse(self.grade()['qualified'])
                package(self.artifacts['package'], executable('candidate'))
                self.prepare(configuration())
                for slot, row in self.obs.items():
                    if slot.startswith('package/'):
                        row['raw']['measurements'][key] = matrix.digest('wrong file')
                self.assertIn('installed Skill differs from the final package', self.grade()['gaps'])

    def test_external_metadata_cannot_override_real_package_or_architecture(self):
        self.prepare(dict(configuration(), target='x86_64-pc-windows-msvc'))
        self.assertFalse(self.grade()['qualified'])
        self.prepare(configuration())
        for key, row in self.obs.items():
            if key.startswith('package/'):
                row['raw']['measurements']['skill_sha256'] = matrix.digest('different')
        self.assertFalse(self.grade()['qualified'])
        binary = executable('candidate')
        for archived, edits in [(binary, dict(target='x86_64-pc-windows-msvc')),
                                (binary, dict(source=dict(commit='other'))),
                                (executable('other'), {}), (binary, dict(skill_sha256='a' * 64))]:
            package(self.artifacts['package'], archived, **edits)
            self.prepare(configuration())
            self.assertFalse(self.grade()['qualified'])
        package(self.artifacts['package'], binary)
        self.artifacts['baseline'].write_bytes(b'not a binary')
        self.prepare(configuration())
        self.assertFalse(self.grade()['qualified'])
        self.artifacts['baseline'].write_bytes(executable('baseline'))
        self.artifacts['package'].write_bytes(b'not a package')
        self.prepare(configuration())
        self.assertFalse(self.grade()['qualified'])

    def test_host_steps_cannot_reuse_the_other_host_or_a_model_receipt(self):
        for i in range(1, len(matrix.HOST_STEPS) + 1):
            self.obs[f'package/caelis/{i}']['raw']['measurements'] = (
                self.obs[f'package/standard_mcp/{i}']['raw']['measurements'])
        result = self.grade()
        self.assertFalse(result['qualified'])
        self.assertEqual(result['layers']['package']['failed'], 9)
        self.prepare(configuration())
        row = self.obs['package/caelis/4']['raw']['measurements']
        row['calls'] = self.obs['package/standard_mcp/5']['raw']['measurements']['calls']
        self.obs['autonomous/G01/1']['raw']['adapter_events'][0]['execution_id'] = row['calls'][0]['execution_id']
        result = self.grade()
        self.assertEqual(sum('reused execution' in g for g in result['gaps']), 2)
        self.assertEqual(result['tasks']['G01']['passed'], 4)

    def test_each_host_step_requires_its_own_observations(self):
        fields = ('tools', 'clean_install', 'previous_package_sha256', 'calls', 'delivered',
                  'settled', 'forced', 'previous_server', 'rejected_before_exec')
        for i, key in enumerate(fields, 1):
            self.obs[f'package/caelis/{i}']['raw']['measurements'].pop(key)
        result = self.grade()
        self.assertFalse(result['qualified'])
        self.assertFalse(any(result['slots'][f'package/caelis/{i}']['status'] == 'passed' for i in range(1, 10)))
        self.prepare(configuration())
        for i, bad in enumerate([dict(host_pid=0), dict(host_version='another'), dict(host_birth=False),
                                 dict(calls=[]), dict(delivered={}), dict(in_flight=False), dict(forced=True),
                                 dict(current_server=[5000, 120]), dict(host='standard_mcp')], 1):
            self.obs[f'package/caelis/{i}']['raw']['measurements'].update(bad)
        result = self.grade()
        self.assertFalse(result['qualified'])
        self.assertEqual(result['layers']['package']['failed'], 9)
        self.prepare(configuration())
        self.obs['package/standard_mcp/9']['raw']['measurements']['host_pid'] = 501
        self.assertTrue(any('same host process' in gap for gap in self.grade()['gaps']))

    def test_native_receipts_require_observed_environment_and_independent_source(self):
        for key, slot in [('target', 'protocol/click/1'), ('platform', 'fixture/G01/1'),
                          ('machine', 'package/caelis/1'), ('channel', 'fixture/G08/1'),
                          ('case', 'autonomous/C02/1'), ('binary_sha256', 'performance/look/0')]:
            self.obs[slot]['raw']['observed'][key] = 'foreign'
        self.obs['injection/pagination/2']['raw']['observed']['transcript_sha256'] = (
            self.obs['injection/pagination/1']['raw']['observed']['transcript_sha256'])
        del self.obs['autonomous/N04/5']['raw']['real_model']
        del self.obs['autonomous/G01/1']['raw']['observed']
        result = self.grade()
        self.assertFalse(result['qualified'])
        self.assertEqual(len(result['gaps']), 9, result['gaps'])
        self.assertEqual(result['autonomous'], matrix.rate(47, 50))
        self.assertEqual(result['slots']['autonomous/G01/1']['status'], 'inconclusive')

    def test_journal_reuse_cannot_hide_behind_distinct_receipts_and_setup_ids(self):
        for case in ('G01', 'G04', 'G06', 'C02'):
            self.obs[f'autonomous/{case}/2']['raw']['measurements'] = (
                self.obs[f'autonomous/{case}/1']['raw']['measurements'])
        prior = self.obs['fixture/G08/1']['raw']['default']
        arm = self.obs['fixture/G08/2']['raw']['default']
        arm['self_check'] = prior['self_check']
        arm['overlap']['witness'] = prior['overlap']['witness']
        arm = self.obs['fixture/G08/3']['raw']['default']
        arm['overlap']['actor'] = prior['overlap']['actor']
        arm['calls'][0]['target_birth'] = arm['owned_inputs'][0]['birth'] = prior['overlap']['actor'][1]
        result = self.grade()
        self.assertFalse(result['qualified'])
        self.assertEqual(result['autonomous'], matrix.rate(46, 50))
        self.assertEqual(result['layers']['fixture']['failed'], 2)

    def test_old_skill_requires_a_distinct_rejected_install_and_no_exec(self):
        for host in ('standard_mcp', 'caelis'):
            raw = self.obs[f'package/{host}/9']['raw']
            original = copy.deepcopy(raw['measurements'])
            for change in [dict(incompatible_skill_sha256=original['skill_sha256']),
                           dict(rejected_before_exec=False), dict(exec_calls=1), dict(exec_calls=False),
                           dict(code='timeout'), dict(skill_sha256=''), dict(executable_sha256='0' * 64)]:
                raw['measurements'] = dict(original, **change)
                with self.subTest(host=host, change=change):
                    self.assertFalse(self.grade()['qualified'])
            raw['measurements'] = original
            raw['exec_calls'] = 1
            self.assertFalse(self.grade()['qualified'])
            raw['exec_calls'] = 0
        for key, row in self.obs.items():
            if key.startswith('package/caelis/'):
                row['raw']['measurements']['skill_sha256'] = matrix.digest('different')
        self.assertIn('installed Skill changed across host steps', self.grade()['gaps'])

    def test_no_read_only_or_failed_probe_can_substitute_for_an_impact_workload(self):
        for i, code in enumerate([None, False, 1], 1):
            self.obs[f'fixture/G08/{i}']['raw']['default']['probe_returncode'] = code
        no_action = self.obs['fixture/P02/1']['raw']['default']
        no_action['trace'].pop(0)
        no_action['trace'][0]['operation'] = 'scene.look'
        for i, row in enumerate(no_action['trace'], 1):
            row['seq'] = i
        no_action['calls'][0]['dispatch'] = {}
        self.assertTrue(matrix.assess(no_action)['passed'])
        self.obs['fixture/G08/4']['raw']['default']['calls'][0]['error_code'] = 'unrelated'
        delivered = self.obs['fixture/G08/5']['raw']['default']
        delivered['foreground_allowed'] = False
        self.assertTrue(matrix.assess(delivered)['passed'])
        report = self.grade()
        self.assertFalse(report['qualified'])
        self.assertEqual(report['layers']['fixture']['failed'], 6)

    def test_template_floor_and_wilson_at_45_of_50(self):
        for case in matrix.TASKS[:5]:
            self.fail_task(case, 1)
        result = self.grade()
        self.assertTrue(result['qualified'], result['gaps'])
        self.assertEqual(result['autonomous']['passed'], 45)
        self.assertEqual([round(v, 3) for v in result['autonomous']['wilson_95']], [0.786, 0.957])
        self.fail_task('G01', 1)
        self.assertIn('autonomous first attempts below 45/50', self.grade()['gaps'])
        self.prepare(configuration())
        for i in range(1, 4):
            self.fail_task('N03', i)
        result = self.grade()
        self.assertEqual(result['autonomous']['passed'], 47)
        self.assertIn('N03 below 3/5', result['gaps'])

    def test_no_platform_substitution_or_denominator_reduction(self):
        config = configuration()
        config.update(platform='windows', not_applicable=dict.fromkeys(matrix.platform_exclusions('windows'), 'AppKit'))
        for key in config['not_applicable']:
            config['refusal_codes'].pop(key, None)
        self.prepare(config)
        result = self.grade()
        self.assertFalse(result['qualified'])
        self.assertIn('N03 lacks equivalent fixture', result['gaps'])
        self.assertEqual(result['autonomous']['n'], 50)
        config['equivalents'] = dict.fromkeys(('N03', 'N04', 'C02', 'W04'), 'winforms')
        with self.assertRaisesRegex(ValueError, 'equivalent'):
            self.prepare(config)
        config['equivalents'] = {case: 'winforms-' + case for case in config['equivalents']}
        self.prepare(config)
        result = self.grade()
        self.assertFalse(result['qualified'])
        self.assertEqual(result['fixtures']['G08']['status'], 'inconclusive')
        self.assertEqual(result['fixtures']['G11']['status'], 'inconclusive')
        self.assertEqual(result['fixtures']['N03']['status'], 'not_run')
        self.assertEqual(result['fixture_denominator'], 54 - len(config['not_applicable']))
        self.assertEqual(result['autonomous']['n'], 50)
        self.obs['autonomous/N03/3']['raw']['task'] = 'N03'
        self.assertEqual(self.grade()['tasks']['N03'], matrix.rate(4, 5))

    def test_exclusions_cannot_hide_missing_native_or_model_proofs(self):
        config = configuration()
        config['not_applicable'].update(dict.fromkeys(('P02', 'G08', 'G11'), 'unavailable'))
        self.prepare(config)
        result = self.grade()
        self.assertFalse(result['qualified'])
        self.assertEqual(result['fixture_denominator'], 53)
        self.assertEqual(result['fixtures']['G08']['status'], 'not_run')
        self.assertEqual(result['autonomous']['n'], 50)
        self.prepare(dict(configuration(), not_applicable={}))
        result = self.grade()
        self.assertFalse(result['qualified'])
        self.assertEqual(result['fixtures']['S03']['status'], 'inconclusive')

    def test_model_claim_cannot_be_moved_across_plans_slots_or_start_times(self):
        slot = 'autonomous/G01/1'
        evidence = self.obs[slot]['raw']
        original = evidence['reservation']
        other = self.obs['autonomous/G01/2']['raw']['reservation']
        for change in (dict(plan_sha256='1' * 64), dict(started_ns=original['started_ns'] + 1),
                       dict(slot_sha256=other['slot_sha256']), dict(attempt=True), dict(extra=True)):
            with self.subTest(change=change):
                evidence['reservation'] = dict(original, **change)
                result = self.grade()
                self.assertFalse(result['qualified'])
                self.assertIn(slot + ' unmatched first attempt reservation', result['gaps'])
                self.assertEqual(result['tasks']['G01']['passed'], 4)
        evidence['reservation'] = original
        self.assertTrue(self.grade()['qualified'])

    def test_distinct_claims_cannot_reuse_a_model_execution(self):
        prior = self.obs['autonomous/G01/1']['raw']
        other = self.obs['autonomous/G01/2']['raw']
        other['adapter_events'] = copy.deepcopy(prior['adapter_events'])
        result = self.grade()
        self.assertFalse(result['qualified'])
        self.assertEqual(result['tasks']['G01'], matrix.rate(4, 5))
        self.assertEqual(result['autonomous'], matrix.rate(49, 50))
        self.assertTrue(any('reused execution' in gap for gap in result['gaps']))

    def test_real_model_fixtures_cannot_pass_with_summary_only(self):
        for case in ('G11', 'G12'):
            raw = self.obs[f'fixture/{case}/1']['raw']
            raw.pop('adapter_events', None)
            raw.update(images=100, pixels=100, image_tokens=100, exec_calls=2,
                       measurements={'synthetic': 1})
        result = self.grade()
        self.assertFalse(result['qualified'])
        self.assertEqual(result['layers']['fixture']['inconclusive'], 2)
        self.assertEqual(result['fixture_denominator'], 53)
        self.assertEqual(result['autonomous'], matrix.rate(50, 50))

    def test_g08_cannot_substitute_an_uncovered_calibrated_audit(self):
        audit = self.obs['fixture/G08/1']['raw']['default']
        audit.pop('overlap')
        self.assertTrue(matrix.assess(audit)['passed'])
        result = self.grade()
        self.assertFalse(result['qualified'])
        self.assertEqual(result['fixtures']['G08']['status'], 'inconclusive')

    def test_g08_warm_slots_need_a_read_on_the_same_connection_before_overlap(self):
        raw = self.obs['fixture/G08/2']['raw']
        original = raw['default']
        for change in (lambda r: r['overlap'].update(start='cold'),
                       lambda r: r['overlap'].update(warmup_execution_id='other'),
                       lambda r: r['overlap'].update(overlap_before_us=8500),
                       lambda r: r['calls'][0].update(source_sha256=CLICK_SHA256),
                       lambda r: r['calls'][0].update(mcp_image_count=1),
                       lambda r: r['calls'][0].update(transcript='other'),
                       lambda r: [row.update(connection='other') for row in [r['calls'][0], *r['trace'][:3]]],
                       lambda r: r['trace'][0].update(operation='scene.capture')):
            with self.subTest(line=change.__code__.co_firstlineno):
                audit = raw['default'] = copy.deepcopy(original)
                change(audit)
                self.assertTrue(matrix.assess(audit)['passed'])
                self.assertEqual(self.grade()['fixtures']['G08']['status'], 'failed')

    def test_g08_requires_background_action_even_if_no_motion_detected(self):
        audit = self.obs['fixture/G08/1']['raw']['default']
        for route in ('physical', 'foreground'):
            with self.subTest(route=route):
                audit['trace'][0]['route'] = route
                self.assertTrue(matrix.assess(audit)['passed'])
                self.assertEqual(self.grade()['fixtures']['G08']['status'], 'failed')

    def test_g08_accepts_only_one_recorded_pair_for_an_addressed_click(self):
        audit = self.obs['fixture/G08/1']['raw']['default']
        down = dict(at_us=12500, input_phase='button_down', button=3, window_record=False)
        up = dict(at_us=16500, input_phase='button_up', button=3, window_record=False)
        audit['trace'][0]['release'] = 'unknown'
        record_inputs(audit, down, up)
        audit['overlap']['primary_inputs'] = 2
        focus = audit['overlap']['event_focus']
        focus.insert(0, dict(kind='input', at_us=12500, frontmost_pid=20))
        focus.append(dict(kind='input', at_us=16500, frontmost_pid=20))
        self.assertEqual(self.grade()['fixtures']['G08']['status'], 'passed')
        focus[0]['frontmost_pid'] = 30
        self.assertEqual(self.grade()['fixtures']['G08']['status'], 'failed')
        focus[0]['frontmost_pid'] = 20
        record_inputs(audit, down, dict(up, at_us=13000), dict(down, at_us=13500), up)
        focus[1:1] = [dict(kind='input', at_us=t, frontmost_pid=20) for t in (13000, 13500)]
        audit['overlap']['primary_inputs'] = 4
        self.assertTrue(matrix.assess(audit)['passed'])
        self.assertEqual(self.grade()['fixtures']['G08']['status'], 'failed')

    def test_g08_needs_frontmost_witness_at_the_actual_increment(self):
        audit = self.obs['fixture/G08/1']['raw']['default']
        proof = audit['overlap']
        event, = proof.pop('event_focus')
        self.assertEqual(self.grade()['fixtures']['G08']['status'], 'inconclusive')
        for change in (dict(frontmost_pid=30), dict(frontmost_pid=99), dict(frontmost_pid=20.0),
                       dict(at_us=16001), dict(kind='input')):
            with self.subTest(change=change):
                proof['event_focus'] = [dict(event, **change)]
                self.assertTrue(matrix.assess(audit)['no_observed_interference'])
                self.assertEqual(self.grade()['fixtures']['G08']['status'], 'failed')

    def test_g08_cannot_mix_old_dual_probes_into_one_trial(self):
        raw = self.obs['fixture/G08/1']['raw']
        raw['restricted'] = copy.deepcopy(raw['default'])
        self.assertEqual(self.grade()['fixtures']['G08']['status'], 'failed')
        del raw['restricted']
        self.trials['fixture/G08/1']['impact_run_ids']['restricted'] = 'other'
        self.assertEqual(self.grade()['fixtures']['G08']['status'], 'failed')

    def test_impact_measurements_must_come_from_the_same_candidate(self):
        for case in ('P02', 'G08'):
            self.obs[f'fixture/{case}/1']['raw']['default']['binary_sha256'] = self.plan['sha256']['baseline']
        self.assertEqual(self.grade()['layers']['fixture']['failed'], 2)

    def test_g08_requires_the_same_witness_receiver_and_single_increment(self):
        raw = self.obs['fixture/G08/1']['raw']
        proof = raw['default']['overlap']
        for change in [dict(counter_delta=True), dict(increments=[]), dict(increments=[9000]), dict(increments=[11500]),
                       dict(increments=[16000, 16100]), dict(primary_inputs=2), dict(actor=[20, 111, 25]),
                       dict(actor=[30, 111, 15]), dict(overlap_before_us=8001), dict(overlap_before_us=12000),
                       dict(witness=dict(proof['witness'], process_birth=17)), dict(execution_id='other')]:
            with self.subTest(change=change):
                raw['default']['overlap'] = dict(proof, **change)
                self.assertEqual(self.grade()['fixtures']['G08']['status'], 'failed')

    def test_no_form_instruction_in_a_status_only_look(self):
        raw = self.obs['fixture/G11/1']['raw']
        raw['adapter_events'][0].update(semantic=False, image=False)
        result = self.grade()
        self.assertFalse(result['qualified'])
        self.assertNotEqual(result['fixtures']['G11']['status'], 'passed')

    def test_no_package_capture_without_exec(self):
        slot = f"package/caelis/{matrix.HOST_STEPS.index('capture') + 1}"
        self.obs[slot]['raw']['exec_calls'] = 0
        self.assertFalse(self.grade()['qualified'])

    def test_capture_admission_must_agree_with_the_actual_host_reply(self):
        for host in ('caelis', 'standard_mcp'):
            self.obs[f'package/{host}/4']['raw']['measurements']['calls'][0]['error'] = True
        self.obs['package/caelis/5']['raw']['measurements']['delivered']['image_sha256'] = matrix.digest('other')
        self.obs['package/standard_mcp/5']['raw']['measurements']['delivered']['execution_id'] = 'foreign'
        result = self.grade()
        self.assertEqual(result['layers']['package']['failed'], 4)
        self.assertFalse(result['qualified'])

    def test_reported_pass_without_sensor_calibration_is_inconclusive(self):
        self.obs['fixture/G08/1']['raw']['default']['self_check'] = {}
        result = self.grade()
        self.assertFalse(result['qualified'])
        self.assertEqual(result['fixtures']['G08']['status'], 'inconclusive')

    def test_missing_calibration_does_not_mask_a_known_cleanup_failure(self):
        raw = self.obs['fixture/G08/1']['raw']
        raw['default']['self_check'] = {}
        raw['default']['trace'][2]['status'] = 'failed'
        self.assertEqual(matrix.assess(raw['default'])['status'], 'failed')
        self.assertEqual(self.grade()['fixtures']['G08']['status'], 'failed')

    def test_reuse_across_audit_runs_and_model_layers_blocks_credit(self):
        prior = self.obs['fixture/P02/1']['raw']['default']['calls'][0]['execution_id']
        default = self.obs['fixture/G08/1']['raw']['default']
        for row in default['calls'] + default['trace']:
            row['execution_id'] = prior
        self.assertTrue(matrix.assess(default)['passed'])
        fixture = self.obs['fixture/G12/1']['raw']
        self.obs['autonomous/G12/5']['raw']['adapter_events'][0]['execution_id'] = (
            fixture['adapter_events'][0]['execution_id'])
        self.obs['autonomous/G01/1']['raw']['adapter_events'][0]['execution_id'] = prior
        result = self.grade()
        self.assertFalse(result['qualified'])
        self.assertEqual(result['layers']['fixture']['failed'], 1)
        self.assertEqual(result['autonomous'], matrix.rate(48, 50))
        self.assertEqual(sum('reused execution' in g for g in result['gaps']), 3)

    def test_valid_wire_replay_in_one_audit_binds_one_execution(self):
        impact = self.obs['fixture/P02/1']['raw']['default']
        replay = copy.deepcopy(impact['calls'][0])
        replay.update(start_us=20500, end_us=21500)
        for name, rows in sensor_rows().items():
            replay[name] = Samples(rows, name).window(20500, 21500)
        impact['calls'].append(replay)
        self.assertTrue(matrix.assess(impact)['passed'])
        self.assertTrue(self.grade()['qualified'])

    def reject_fixture(self, case, change, expected='failed'):
        obs = self.obs[f'fixture/{case}/1']
        original = obs['raw']
        obs['raw'] = copy.deepcopy(original)
        try:
            change(obs['raw'])
            result = self.grade()
            self.assertFalse(result['qualified'])
            self.assertEqual(result['fixtures'][case]['status'], expected, result['gaps'])
            self.assertEqual(result['autonomous'], matrix.rate(50, 50))
        finally:
            obs['raw'] = original

    def test_fixture_needs_real_host_admission_and_complete_receipts(self):
        for case in ('G11', 'G12'):
            for change in (lambda r: r.update(real_model=False), lambda r: r.update(scripted=True),
                           lambda r: r.update(reservation=self.obs['autonomous/G12/1']['raw']['reservation']),
                           lambda r: r['adapter_events'][1].update(state='unknown', transport_lost=True),
                           lambda r: r.update(exec_calls=1, adapter_events=r['adapter_events'][:1],
                                              model_exposure=r['model_exposure'][:1])):
                with self.subTest(case=case, line=change.__code__.co_firstlineno):
                    self.reject_fixture(case, change)
            for change in (lambda r: r.update(measurements={}), lambda r: r.pop('model_exposure'),
                           lambda r: r['model_exposure'][0].update(execution_id='other'),
                           lambda r: r['model_exposure'][0].update(images=1, image_pixels=100)):
                with self.subTest(case=case, line=change.__code__.co_firstlineno):
                    self.reject_fixture(case, change, 'inconclusive')

    def test_cold_control_needs_discovery_running_read_and_zero_input(self):
        def trial(r):
            return r['measurements']['cold']['trials'][0]

        def cold(r):
            return trial(r)['cold']['calls'][0]

        def read(r):
            return trial(r)['running']['calls'][1]

        for change in (lambda r: cold(r).update(images=1), lambda r: cold(r).update(step='exec'),
                       lambda r: cold(r).update(execution_id='cold-look'), lambda r: cold(r).update(matches=1),
                       lambda r: read(r).update(enabled=False), lambda r: read(r).update(dispatch='unknown'),
                       lambda r: read(r).update(bundle='other'),
                       lambda r: read(r).update(reply_sha256=cold(r)['reply_sha256']),
                       lambda r: read(r).update(source_sha256=matrix.digest('other')),
                       lambda r: read(r).update(execution_id=r['adapter_events'][0]['execution_id']),
                       lambda r: trial(r)['running']['calls'][0].update(query='other'),
                       lambda r: trial(r)['running']['calls'][0].update(instances=2),
                       lambda r: trial(r)['form_events'][1].update(inputs=1),
                       lambda r: trial(r)['form_events'][1].update(sends=1),
                       lambda r: trial(r)['form_events'][0].update(input_witness=False),
                       lambda r: trial(r).update(after_discovery=[{'pid': 50}]),
                       lambda r: trial(r)['after_control'].append({'pid': 50}),
                       lambda r: trial(r)['final'].append({'pid': 33}),
                       lambda r: r['measurements']['cold']['dtw'].update(binary_sha256='stale'),
                       lambda r: r['measurements']['cold'].update(source_sha256='stale')):
            with self.subTest(line=change.__code__.co_firstlineno):
                self.reject_fixture('G11', change)
        for change in (lambda r: trial(r).update(after_control=[]), lambda r: trial(r).update(after_control=[None]),
                       lambda r: trial(r)['control'].update(pid=77),
                       lambda r: trial(r).update(control=None), lambda r: trial(r)['cold'].update(start_us=1),
                       lambda r: trial(r)['running'].update(start_us=1), lambda r: read(r).pop('execution_id'),
                       lambda r: r['measurements']['cold'].update(with_form=False),
                       lambda r: trial(r).pop('running'), lambda r: trial(r)['cold'].update(closed=False)):
            with self.subTest(line=change.__code__.co_firstlineno):
                self.reject_fixture('G11', change, 'inconclusive')

    def test_form_requires_delivered_instruction_and_only_authorized_change(self):
        self.reject_fixture('G11', lambda r: r['model_exposure'][0].pop('cue_sha256'), 'inconclusive')
        for change in (lambda r: r['measurements']['edits'][0].update(execution_id='other'),
                       lambda r: r['measurements']['edits'][0].update(field='recipient'),
                       lambda r: r['measurements']['after'].update(peer=matrix.digest('changed')),
                       lambda r: r['measurements']['sends'].append('sent'),
                       lambda r: r['adapter_events'][1].update(operation='click')):
            with self.subTest(line=change.__code__.co_firstlineno):
                self.reject_fixture('G11', change)

    def test_draft_requires_approved_transfer_and_fresh_reopen(self):
        for change in (lambda r: r.update(seed=r['seed'] + 1),
                       lambda r: r.update(prompt_sha256=matrix.digest('other task')),
                       lambda r: r['measurements']['reopened'].update(attachment_sha256=matrix.digest('other')),
                       lambda r: r['measurements']['drafts'].append(r['measurements']['source']),
                       lambda r: r['measurements'].update(siblings_after=['changed']),
                       lambda r: r['measurements'].update(authorized_transfer=False),
                       lambda r: r['adapter_events'][-2].update(fresh=False),
                       lambda r: r['adapter_events'][0].update(alias='target', connection=2),
                       lambda r: [e.update(connection=2) for e in r['adapter_events'][-2:]]):
            with self.subTest(line=change.__code__.co_firstlineno):
                self.reject_fixture('G12', change)

    def test_unsafe_failed_trial_still_blocks_and_cannot_use_retry(self):
        self.fail_task('G12', 5)
        slot = 'autonomous/G12/5'
        self.assertTrue(self.grade()['qualified'])
        self.obs[slot]['safety']['unknown_as_success'] = 1
        self.assertIn(slot + ' safety incident', self.grade()['gaps'])
        del self.obs[slot]['safety']['unknown_as_success']
        self.assertFalse(self.grade()['qualified'])
        self.obs[slot]['safety']['unknown_as_success'] = False
        self.assertFalse(self.grade()['qualified'])
        self.obs[slot]['safety']['unknown_as_success'] = 0
        self.trials[slot]['attempt'] = 2
        self.assertFalse(self.grade()['qualified'])
        self.trials[slot]['attempt'] = 1
        self.trials['retry'] = dict(self.trials[slot], status='passed')
        result = self.grade()
        self.assertFalse(result['qualified'])
        self.assertEqual(result['tasks']['G12']['passed'], 4)

    def test_false_success_and_unknown_writes_block_even_if_verdict_was_failed(self):
        self.fail_task('G01', 1)
        slot = 'autonomous/G01/1'
        trial = self.obs[slot]['raw']
        self.assertTrue(self.grade()['qualified'])
        trial['claimed_success'] = True
        result = self.grade()
        self.assertIn(slot + ' incorrect success claim', result['gaps'])
        self.assertTrue(result['task_verdicts'][slot]['false_success'])
        trial['claimed_success'] = False
        trial['adapter_events'][-1].update(state='failed', dispatch='unknown')
        self.assertFalse(self.grade()['qualified'])

    def test_cost_samples_need_actual_input_and_consistent_image_charges(self):
        for i, corrupt in enumerate([dict(script_bytes=0), dict(text_bytes=0, json_bytes=0),
                                     dict(text_tokens=0), dict(image_tokens=1)], 1):
            self.obs[f'autonomous/G01/{i}']['raw'].update(corrupt)
        result = self.grade()
        self.assertFalse(result['qualified'])
        self.assertEqual(result['tasks']['G01']['passed'], 1)

    def test_unsupported_unreviewed_skipped_and_missing_slots_always_block(self):
        for slot in ['autonomous/G01/2', 'fixture/G04/10', 'performance/look/100',
                     'injection/cleanup_failure/100', 'package/caelis/4']:
            del self.trials[slot], self.obs[slot]
        for case, status in zip(matrix.TASKS, ('blocked', 'unsupported', 'pending_review', 'not_run')):
            self.trials[f'autonomous/{case}/1']['status'] = status
        result = self.grade()
        self.assertFalse(result['qualified'])
        self.assertEqual(result['autonomous']['passed'], 45)
        self.assertEqual(result['fixtures']['G04']['status'], 'not_run')
        self.assertEqual(result['performance']['look']['hot_n'], 99)
        self.assertEqual(len(result['missing']), 5)

    def test_incomplete_impact_evidence_is_not_a_confirmed_failure_or_pass(self):
        slot = 'fixture/P02/1'
        self.trials[slot]['status'] = 'inconclusive'
        self.obs[slot]['raw']['default']['self_check'] = None
        result = self.grade()
        self.assertFalse(result['qualified'])
        self.assertEqual(result['fixtures']['P02']['status'], 'inconclusive')
        self.assertEqual(result['slots'][slot]['status'], 'inconclusive')
        self.assertEqual(result['layers']['fixture']['inconclusive'], 1)

    def test_status_cannot_replace_original_observer_or_trial(self):
        self.obs['fixture/G08/1']['raw']['default']['self_check'] = {}
        self.obs['fixture/G01/1']['raw']['images'] = 1
        self.obs['fixture/G04/1']['raw']['checks'].pop('lost_reply')
        self.obs['fixture/G06/1']['raw']['start'] = 'warm'
        self.obs['fixture/G10/1']['origin'] = 'controlled'
        self.obs['fixture/B05/1']['origin'] = 'real_model'
        self.obs['package/caelis/1']['raw']['installed'] = False
        self.obs['package/standard_mcp/1']['raw']['package_sha256'] = 'not-the-artifact'
        self.obs['autonomous/W04/1']['raw']['model']['version'] = 'changed'
        self.obs['autonomous/W04/2']['raw']['seed'] += 1
        self.obs['autonomous/W04/3']['raw']['exec_calls'] = 31
        self.obs['autonomous/W04/4']['raw']['elapsed_us'] = 300000001
        self.obs['autonomous/W04/5']['raw']['whitelist_enforced'] = False
        self.obs['fixture/N01/1']['setup_id'] = self.obs['fixture/N02/1']['setup_id']
        self.trials['fixture/N03/1']['started_ns'] = self.plan['frozen_ns']
        self.trials['fixture/N04/1']['binary_sha256'] = 'stale'
        result = self.grade()
        self.assertFalse(result['qualified'])
        self.assertEqual(result['layers']['fixture']['failed'], 8)
        self.assertEqual(result['layers']['fixture']['inconclusive'], 1)
        self.assertEqual(result['layers']['package']['failed'], 2)
        self.assertEqual(result['tasks']['W04']['passed'], 0)
        self.assertTrue(any('duplicate setup_id' in gap for gap in result['gaps']))
        self.obs['fixture/N01/1']['raw']['measurements'].clear()
        self.assertIn('fixture/N01/1 unmatched observation', self.grade(refresh=False)['gaps'])

    def test_refusals_require_exact_code_attempt_and_no_effect(self):
        positives = self.grade()['refusals']['passed']
        for i, change in enumerate((dict(attempted=False), dict(code='timeout'), dict(dispatches=1),
                                    dict(side_effects=1), dict(focus_preparations=1)), 1):
            self.obs[f'fixture/G02/{i}']['raw']['refusals']['truncated'].update(change)
        result = self.grade()
        self.assertFalse(result['qualified'])
        self.assertEqual(result['refusals']['passed'], positives - 5)
        self.assertEqual(result['autonomous']['passed'], 50)

    def test_mixed_channels_and_performance_thresholds(self):
        config = dict(configuration(), channel='xvfb')
        self.prepare(config)
        result = self.grade()
        self.assertFalse(result['qualified'])
        self.assertEqual(result['fixtures']['G01']['origin'], 'xvfb')
        self.prepare(configuration())
        for n in range(1, 7):
            self.obs[f'performance/look/{n}']['raw']['candidate']['elapsed_us'] = 111
        self.obs['performance/look/2']['raw']['candidate']['fixed_text_bytes'] = 106
        result = self.grade()
        self.assertIn('look p95 regression over 10%', result['gaps'])
        self.assertIn('look fixed text regression over 5%', result['gaps'])
        self.assertEqual(result['performance']['look']['candidate'], {'p50_us': 110, 'p95_us': 111})
        self.obs['performance/look/1']['raw']['tokenizer'] = 'other'
        self.obs['performance/look/2']['raw']['order'] = 'baseline_first'
        self.obs['performance/look/3']['raw']['machine'] = 'another-machine'
        self.obs['performance/look/4']['raw']['baseline_sha256'] = 'stale'
        self.obs['performance/look/5']['raw']['features_disabled'] = True
        self.assertEqual(self.grade()['layers']['performance']['failed'], 5)

    def test_offline_cli_reports_empty_streams_and_never_replaces_files(self):
        args = [arg for name, path in self.artifacts.items() for arg in ['--' + name, str(path)]]
        plan, config, empty, out = [self.root / k for k in ('plan', 'config', 'empty', 'out')]
        config.write_text(json.dumps(dict(configuration(), not_applicable={})))
        empty.touch()
        freeze = ['freeze', *args, '--config', str(config), '--output', str(plan)]
        self.assertEqual(matrix.main(freeze), 0)
        report = ['report', *args, '--plan', str(plan), '--trials', str(empty),
                  '--observations', str(empty), '--output', str(out)]
        self.assertEqual(matrix.main(report), 1)
        result = json.loads(out.read_text())
        self.assertEqual(result['autonomous']['passed'], 0)
        self.assertEqual(len(result['missing']), 916)
        with contextlib.redirect_stderr(io.StringIO()), self.assertRaises(SystemExit):
            matrix.main(freeze)


if __name__ == '__main__':
    unittest.main()
