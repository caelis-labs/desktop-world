#!/usr/bin/env python3
"""Pure transcript/cleanup tests. No Agent, MCP, native process, or GUI is started."""
import base64
import copy
import hashlib
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

from app_client import artifact_identity, package_layout
import browser_workbench_probe as probe


APP = 'com.google.Chrome'
NAME = 'owned-test'


def completed():
    return {'version': 1, 'app': APP, 'execution_id': 'execution-test',
            'status': 'completed', 'error': None, 'payload_expired': False,
            'value': {'result': '核对 🐦', 'last_capture': None},
            'script': {'state_committed': True, 'failure': None, 'shutdown_error': None,
                       'summary': {'steps': 1, 'failed': 0, 'pending': 0}}}


def call(output, images=0):
    return {'name': f'mcp__{NAME}__exec', 'arguments': {'app': APP, 'source': 'return true;'},
            'output': output, 'status': 'completed', 'image_bytes': images}


def measure(output, images=0):
    return probe.metrics([call(output, images)], NAME)


def metadata_miss_events():
    parameters = {'Path':str(Path.home()/'.gemini/config/plugins'/NAME/'SKILL.md')}
    base = {'conversation_id':'5fd1c99e-31e0-4804-9131-580fd99ef54e',
            'step_index':2,'tool_name':'read_file','step_type':'tool'}
    return [
        {'step_update':{**base,'state':'ACTIVE','tool_info':{'name':'read_file','parameters':parameters}}},
        {'step_update':{**base,'state':'ERROR','duration_seconds':0.053335,
            'tool_info':{'name':'read_file','parameters':parameters,
                         'error':{'type':'TOOL_ERROR','message':'file does not exist'}}}},
    ]


def normalized_agy(events):
    with tempfile.TemporaryDirectory() as directory:
        path = Path(directory)/'agent.jsonl'
        path.write_text('\n'.join(map(json.dumps, events)))
        return probe.normalize_agy(path)[0]


def denied_command_events():
    # Observed AGY shape: the displayed command is cut inside an open quote,
    # while the client's pre-execution denial quotes the complete request.
    command = 'python3 -c "' + 'from PIL import Image\n\n' + '# inspect screenshot pixels\n' * 25 + '"'
    parameters = {'CommandLine':command[:512]+'…'}
    base = {'conversation_id':'5fd1c99e-31e0-4804-9131-580fd99ef54e',
            'step_index':46,'tool_name':'run_command','step_type':'tool'}
    permission_display = command.replace('\n\n', '\n')
    denial = ('permission check failed for unsandboxed '+json.dumps(command)
              +': Permission denied for unsandboxed('+permission_display+'). Matches user-configured deny rule.')
    return [
        {'step_update':{**base,'state':'ACTIVE','tool_info':{'name':'run_command','parameters':parameters}}},
        {'step_update':{**base,'state':'ERROR','duration_seconds':0.705011,
            'tool_info':{'name':'run_command','parameters':parameters,
                         'error':{'type':'TOOL_ERROR','message':denial}}}},
    ]


class InstalledPackageTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.package = self.root/'candidate'
        self.package.mkdir()
        self.output = self.root/'run'; self.output.mkdir()
        self.repo = self.root/'different-development-tree'
        self.repo.mkdir()
        self.binary = self.put('bin/dtw', b'candidate executable')
        self.binary.chmod(0o755)
        self.canonical_skill = '---\nname: desktop-world\ndescription: Candidate only\n---\nCandidate instructions.\n'
        self.put('skills/desktop-world/SKILL.md', self.canonical_skill)
        self.put('skills/desktop-world/support.txt', 'Package-owned resource')
        self.put('.claude-plugin/plugin.json', json.dumps({'name':'desktop-world','version':'0.2.0','description':'Package metadata'}))
        self.build = {'schema':1, 'package_store_schema':1, 'kind':'unpublished-rewrite-candidate', 'version':'0.2.0',
                      'target':'aarch64-apple-darwin', 'binary':{'path':'bin/dtw','sha256':probe.file_sha256(self.binary)},
                      'skill_sha256':probe.file_sha256(self.package/'skills/desktop-world/SKILL.md'),
                      'source':{'commit':'a'*40,'tree':'b'*40,'cargo_lock_sha256':'c'*64},
                      'source_archive_sha256':'d'*64}
        self.put('BUILD.json', json.dumps(self.build))
        self.checksums()

    def put(self, name, content):
        path = self.package/name; path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(content if isinstance(content, bytes) else content.encode())
        return path

    def checksums(self):
        files = sorted(path for path in self.package.rglob('*') if path.is_file() and path.name != 'SHA256SUMS')
        self.put('SHA256SUMS', ''.join(hashlib.sha256(path.read_bytes()).hexdigest()+'  '
                                    +path.relative_to(self.package).as_posix()+'\n' for path in files))

    def test_installed_runtime_and_skill_use_package_without_copying_binary_or_developer_stage(self):
        with patch.object(probe.subprocess, 'run', side_effect=AssertionError('No developer staging subprocess')):
            binary, identity = probe.prepare_runtime(self.repo, self.output, self.binary, self.package)
            stage, skill = probe.stage_agent_plugin(self.repo, self.output, binary, NAME, self.package)
        self.assertEqual(binary, self.binary.resolve())
        self.assertFalse((self.output/'dtw').exists())
        self.assertFalse((stage/'bin').exists())
        self.assertFalse((stage/'.mcp.json').exists())
        self.assertEqual(skill.read_text(), self.canonical_skill.replace('name: desktop-world','name: '+NAME))
        self.assertEqual((skill.parent/'support.txt').read_text(), 'Package-owned resource')
        manifest = json.loads((stage/'.claude-plugin/plugin.json').read_text())
        self.assertEqual(manifest, {'name':NAME,'version':'0.2.0','description':'Package metadata'})
        self.assertEqual((self.package/'skills/desktop-world/SKILL.md').read_text(), self.canonical_skill)
        self.assertEqual((self.output/'installed-BUILD.json').read_bytes(), (self.package/'BUILD.json').read_bytes())
        self.assertEqual((self.output/'installed-SHA256SUMS').read_bytes(), (self.package/'SHA256SUMS').read_bytes())
        self.assertTrue(identity['installed_artifact'])
        self.assertFalse(identity['release_artifact'])
        self.assertEqual(identity['artifact_kind'], 'unpublished-rewrite-candidate')
        self.assertEqual(identity['installed_package']['source'], self.build['source'])
        self.assertTrue(probe.recheck_installed_package(identity)['unchanged'])

    def use_schema2(self):
        (self.package/'skills/desktop-world').rename(self.package/'skills/dtw')
        self.canonical_skill = self.canonical_skill.replace('name: desktop-world', 'name: dtw')
        self.put('skills/dtw/SKILL.md', self.canonical_skill)
        self.build.update(package_store_schema=2,
                          skill_sha256=probe.file_sha256(self.package/'skills/dtw/SKILL.md'))
        self.put('BUILD.json', json.dumps(self.build)); self.checksums()

    def test_schema2_runtime_and_dynamic_skill_copy_preserve_package_identity(self):
        self.use_schema2()
        with patch.object(probe.subprocess, 'run', side_effect=AssertionError('No developer staging')):
            binary, identity = probe.prepare_runtime(self.repo, self.output, self.binary, self.package)
            stage, skill = probe.stage_agent_plugin(self.repo, self.output, binary, NAME, self.package)
        self.assertEqual(package_layout(self.package), ('dtw', 'dtw'))
        self.assertEqual(skill.read_text(), self.canonical_skill.replace('name: dtw', 'name: '+NAME))
        self.assertEqual((skill.parent/'support.txt').read_text(), 'Package-owned resource')
        self.assertEqual((self.package/'skills/dtw/SKILL.md').read_text(), self.canonical_skill)
        self.assertFalse((stage/'skills/dtw').exists())
        self.assertTrue(probe.recheck_installed_package(identity)['unchanged'])

    def test_layout_rejects_invalid_schema_instead_of_guessing_from_existing_paths(self):
        for schema in (None, True, '2', 3):
            with self.subTest(schema=schema):
                self.build['package_store_schema'] = schema
                self.put('BUILD.json', json.dumps(self.build)); self.checksums()
                with self.assertRaisesRegex(AssertionError, 'package_store_schema'):
                    probe.verify_installed_package(self.package, self.binary)
        self.build['package_store_schema'] = 2
        self.put('BUILD.json', json.dumps(self.build)); self.checksums()
        with self.assertRaisesRegex(AssertionError, 'required candidate assets'):
            probe.verify_installed_package(self.package, self.binary)

    def test_legacy_candidate_without_store_schema_keeps_original_layout(self):
        del self.build['package_store_schema']
        self.put('BUILD.json', json.dumps(self.build)); self.checksums()
        self.assertEqual(package_layout(self.package), ('desktop-world', 'desktop-world'))
        identity = probe.verify_installed_package(self.package, self.binary)
        _, skill = probe.stage_agent_plugin(self.repo, self.output, self.binary, NAME, self.package)
        self.assertEqual(skill.read_text(), self.canonical_skill.replace('name: desktop-world', 'name: '+NAME))
        self.assertTrue(probe.recheck_installed_package(identity)['unchanged'])
        self.build['schema'] = 2
        self.put('BUILD.json', json.dumps(self.build))
        with self.assertRaisesRegex(AssertionError, 'BUILD manifest'):
            package_layout(self.package)

    def test_local_stage_identity_selects_schema2_and_recognized_legacy_metadata(self):
        (self.package/'BUILD.json').unlink()
        metadata = {'layout':'multi-agent-plugin', 'distribution':'local-development-stage'}
        self.put('build-info.json', json.dumps(metadata))
        self.assertEqual(package_layout(self.package), ('desktop-world', 'desktop-world'))
        (self.package/'skills/desktop-world').rename(self.package/'skills/dtw')
        metadata['package_store_schema'] = 2
        self.put('build-info.json', json.dumps(metadata))
        for guide in ('API.md', 'PATTERNS.md'):
            self.put('skills/dtw/'+guide, guide)
        identity = artifact_identity(self.binary, self.package)
        self.assertEqual(set(identity['package_files']), {
            'skills/dtw/SKILL.md', 'skills/dtw/API.md', 'skills/dtw/PATTERNS.md', 'build-info.json'})
        for key, value in (('layout','other'), ('distribution','other'),
                           ('package_store_schema',None), ('package_store_schema',True),
                           ('package_store_schema','2'), ('package_store_schema',3)):
            with self.subTest(key=key, value=value):
                malformed = {**metadata, key:value}
                self.put('build-info.json', json.dumps(malformed))
                with self.assertRaises(AssertionError):
                    artifact_identity(self.binary, self.package)

    def test_current_artifact_identity_hashes_each_schema_selected_skill(self):
        for schema, name in ((1, 'desktop-world'), (2, 'dtw')):
            with self.subTest(schema=schema):
                if schema == 2:
                    self.use_schema2()
                for guide in ('API.md', 'PATTERNS.md'):
                    self.put('skills/'+name+'/'+guide, guide)
                identity = artifact_identity(self.binary, self.package)
                expected = {'skills/'+name+'/'+guide: probe.file_sha256(self.package/'skills'/name/guide)
                            for guide in ('SKILL.md', 'API.md', 'PATTERNS.md')}
                self.assertEqual(identity['package_files'], expected)

    def test_same_bytes_at_another_path_and_output_inside_package_are_rejected(self):
        other = self.root/'same-dtw'; other.write_bytes(self.binary.read_bytes()); other.chmod(0o755)
        with self.assertRaisesRegex(AssertionError, '--dtw'):
            probe.verify_installed_package(self.package, other)
        output = self.package/'run'; output.mkdir()
        with self.assertRaisesRegex(AssertionError, 'outside'):
            probe.prepare_runtime(self.repo, output, self.binary, self.package)
        self.assertEqual(list(output.iterdir()), [])

    def test_development_mode_still_copies_binary_and_uses_repository_skill(self):
        skill = self.repo/'skills/dtw/SKILL.md'
        skill.parent.mkdir(parents=True); skill.write_text('Different development Skill')
        binary, identity = probe.prepare_runtime(self.repo, self.output, self.binary)
        self.assertEqual(binary, self.output/'dtw')
        self.assertEqual(binary.read_bytes(), self.binary.read_bytes())
        self.assertFalse(identity['installed_artifact'])
        self.assertEqual(identity['skill_sha256'], probe.file_sha256(skill))
        self.assertNotEqual(identity['skill_sha256'], self.build['skill_sha256'])

    def test_candidate_mode_does_not_claim_an_arbitrary_manifest_is_a_release(self):
        self.build['kind'] = 'release'
        self.put('BUILD.json', json.dumps(self.build)); self.checksums()
        with self.assertRaisesRegex(AssertionError, 'unpublished rewrite candidate'):
            probe.verify_installed_package(self.package, self.binary)

    def test_changed_bytes_and_unlisted_or_missing_files_are_rejected(self):
        original = self.binary.read_bytes()
        self.binary.write_bytes(b'modified executable')
        with self.assertRaisesRegex(AssertionError, 'hash mismatch'):
            probe.verify_installed_package(self.package, self.binary)
        self.binary.write_bytes(original)
        extra = self.put('unlisted.txt', 'Unexpected file')
        with self.assertRaisesRegex(AssertionError, 'inventory'):
            probe.verify_installed_package(self.package, self.binary)
        extra.unlink()
        support = self.package/'skills/desktop-world/support.txt'; support.unlink()
        with self.assertRaisesRegex(AssertionError, 'inventory'):
            probe.verify_installed_package(self.package, self.binary)

    def test_recomputed_checksums_do_not_bypass_build_binary_or_skill_identity(self):
        for key, file in (('binary','bin/dtw'), ('Skill','skills/desktop-world/SKILL.md')):
            with self.subTest(asset=key):
                path = self.package/file; original = path.read_bytes()
                path.write_bytes(original+b'changed'); self.checksums()
                with self.assertRaisesRegex(AssertionError, 'BUILD '+key):
                    probe.verify_installed_package(self.package, self.binary)
                path.write_bytes(original); self.checksums()

    def test_final_recheck_rejects_consistently_rewritten_inventory_and_keeps_initial_evidence(self):
        _, identity = probe.prepare_runtime(self.repo, self.output, self.binary, self.package)
        original_sums = (self.output/'installed-SHA256SUMS').read_bytes()
        self.put('skills/desktop-world/support.txt', 'Changed after acceptance'); self.checksums()
        # The new package is internally consistent but is not the one admitted.
        probe.verify_installed_package(self.package, self.binary)
        evidence = {'passed':True,'business_passed':True}
        probe.cleanup_steps(evidence, [('installed_package_integrity', lambda:probe.recheck_installed_package(identity), None)])
        self.assertFalse(evidence['passed'])
        self.assertIn('identity changed', evidence['cleanup'][0]['error']['message'])
        self.assertEqual((self.output/'installed-SHA256SUMS').read_bytes(), original_sums)

    def test_symlink_and_duplicate_or_unsafe_manifest_paths_are_rejected(self):
        checksums = (self.package/'SHA256SUMS').read_text()
        for appended in (checksums.splitlines()[0]+'\n', 'e'*64+'  ../outside\n'):
            self.put('SHA256SUMS', checksums+appended)
            with self.assertRaises(AssertionError):
                probe.verify_installed_package(self.package, self.binary)
        self.put('SHA256SUMS', checksums)
        (self.package/'alias').symlink_to(self.binary)
        with self.assertRaisesRegex(AssertionError, 'symlink'):
            probe.verify_installed_package(self.package, self.binary)


class RouteTests(unittest.TestCase):
    def test_error_only_root_skill_lookup_is_measured_without_replacing_real_skill_loading(self):
        root = Path('/tmp/owned-case')
        miss, = normalized_agy(metadata_miss_events())
        self.assertEqual(miss['client_error'], {'type':'TOOL_ERROR','message':'file does not exist'})
        self.assertTrue(miss['client_error_no_data'])
        self.assertIsNone(miss['output'])
        self.assertEqual(miss['duration_seconds'], 0.053335)
        probe.check_routes([miss], NAME, root)
        with self.assertRaisesRegex(AssertionError, 'not successfully loaded'):
            probe.check_skill_loaded([miss], NAME, root)
        loaded = {'name':'read_file','arguments':{'Path':str(
            Path.home()/'.gemini/config/plugins'/NAME/'skills'/NAME/'SKILL.md')},
            'status':'DONE','output':'201 lines, 19563 bytes'}
        value = completed(); value['value']['calls'] = 3
        ordinary = [loaded, call(value)]
        calls = [miss, *ordinary]
        probe.check_routes(calls, NAME, root)
        probe.check_skill_loaded(calls, NAME, root)
        measured = probe.metrics(calls, NAME); baseline = probe.metrics(ordinary, NAME)
        self.assertEqual(measured['agent_tool_calls'], baseline['agent_tool_calls'] + 1)
        self.assertEqual(measured['metadata_discovery_misses'], [{
            'agent_call':1,'path':miss['arguments']['Path'],'client_error':miss['client_error'],
            'duration_seconds':0.053335}])
        for key in ('mcp_calls','exec_calls','script_host_calls','mcp_json_bytes','image_bytes','issues'):
            self.assertEqual(measured[key], baseline[key], key)
        self.assertEqual(baseline['metadata_discovery_misses'], [])
        broken = completed(); broken['error'] = {'code':'native_failure'}
        self.assertTrue(probe.metrics([miss, call(broken)], NAME)['issues'])

    def test_missing_task_files_or_other_plugin_aliases_are_not_metadata_exceptions(self):
        root = Path('/tmp/owned-case')
        alias = str(Path.home()/'.gemini/config/plugins'/NAME/'SKILL.md')
        for path in ('/tmp/owned-case/DTW-Report.txt', '/tmp/owned-case/data.json',
                     alias.replace(NAME, NAME+'-other'), alias+'.bak',
                     alias.replace('/'+NAME+'/', '/'+NAME+'/../'+NAME+'/'),
                     '~/.gemini/config/plugins/'+NAME+'/SKILL.md'):
            events = metadata_miss_events()
            events[-1]['step_update']['tool_info']['parameters'] = {'Path':path}
            miss, = normalized_agy(events)
            with self.subTest(path=path), self.assertRaises(AssertionError):
                probe.check_routes([miss], NAME, root)
            self.assertEqual(probe.metrics([miss], NAME)['metadata_discovery_misses'], [])

    def test_root_alias_requires_exact_client_error_and_no_output_evidence(self):
        root = Path('/tmp/owned-case')
        changes = [
            ('state', 'DONE'), ('state', 'ACTIVE'),
            ('error', None), ('error', {'type':'TOOL_ERROR','message':'permission denied'}),
            ('error', {'type':'OTHER','message':'file does not exist'}),
            ('error', {'type':'TOOL_ERROR','message':'file does not exist','data':'task text'}),
            ('name', 'another_tool'), ('parameters', {'Path':str(
                Path.home()/'.gemini/config/plugins'/NAME/'SKILL.md'),'StartLine':1}),
            ('content', 'unexpected data'),
        ] + [('output', output) for output in (None, '', '0 lines, 0 bytes', 'task text', [], {})]
        for key, value in changes:
            events = metadata_miss_events()
            destination = events[-1]['step_update']
            if key != 'state': destination = destination['tool_info']
            destination[key] = value
            miss, = normalized_agy(events)
            with self.subTest(key=key, value=value), self.assertRaises(AssertionError):
                probe.check_routes([miss], NAME, root)
        miss, = normalized_agy(metadata_miss_events())
        for key in ('client_error', 'client_error_no_data'):
            absent = {k:v for k,v in miss.items() if k != key}
            with self.assertRaises(AssertionError): probe.check_routes([absent], NAME, root)
        with self.assertRaises(AssertionError):
            probe.check_routes([{**miss, 'name':'Read'}], NAME, root)
        events = metadata_miss_events()
        success = events[-1]['step_update']; success['state'] = 'DONE'
        del success['tool_info']['error']
        success['tool_info']['output'] = '201 lines, 19563 bytes'
        loaded_alias, = normalized_agy(events)
        with self.assertRaises(AssertionError): probe.check_routes([loaded_alias], NAME, root)
        with self.assertRaises(AssertionError): probe.check_skill_loaded([loaded_alias], NAME, root)

    def test_earlier_read_output_cannot_be_erased_by_later_error_update(self):
        root = Path('/tmp/owned-case')
        events = metadata_miss_events()
        events[0]['step_update']['tool_info']['output'] = 'earlier exposed data'
        events[-1]['step_update']['tool_info']['output'] = None
        miss, = normalized_agy(events)
        self.assertIsNone(miss['output'])
        self.assertFalse(miss['client_error_no_data'])
        with self.assertRaises(AssertionError): probe.check_routes([miss], NAME, root)
        self.assertEqual(probe.metrics([miss], NAME)['metadata_discovery_misses'], [])

    def test_skill_loading_requires_exact_identity_success_and_observed_acknowledgement(self):
        root = Path('/tmp/owned-case')
        skill = {'name':'Skill', 'arguments':{'skill':NAME}, 'status':'completed',
                 'output':'Launching skill: '+NAME}
        probe.check_skill_loaded([skill], NAME, root)
        for path in probe.skill_paths(NAME, root):
            read = {'name':'read_file', 'arguments':{'Path':path}, 'status':'DONE',
                    'output':'125 lines, 13019 bytes'}
            probe.check_routes([read], NAME, root)
            probe.check_skill_loaded([read], NAME, root)
            for changed in ({'status':'ERROR'}, {'status':'RUNNING'}, {'output':None},
                            {'output':'0 lines, 0 bytes'}, {'output':'Error reading file'}):
                with self.assertRaises(AssertionError):
                    probe.check_skill_loaded([{**read, **changed}], NAME, root)
        for changed in ({'status':'failed'}, {'status':None}, {'output':'Unknown skill'},
                        {'arguments':{'skill':'other'}}, {'output':'Launching skill: other'}):
            with self.assertRaises(AssertionError):
                probe.check_skill_loaded([{**skill, **changed}], NAME, root)
        metadata = Path.home()/'.gemini/antigravity-cli/mcp'/NAME/'instructions.md'
        decoy = {'name':'read_file', 'arguments':{'Path':str(metadata),'description':'load skill'},
                 'status':'DONE', 'output':'125 lines, 13019 bytes'}
        probe.check_routes([decoy], NAME, root)
        with self.assertRaises(AssertionError): probe.check_skill_loaded([decoy], NAME, root)

    def test_normal_agy_discovery_is_scoped_to_exact_metadata_and_skill(self):
        root = Path('/tmp/owned-case')
        metadata = Path.home()/'.gemini/antigravity-cli/mcp'/NAME
        calls = [{'name':'run_command', 'arguments':{'CommandLine':'ls -la '+str(metadata)}}]
        calls += [{'name':'read_file', 'arguments':{'Path':str(metadata/file)}}
                  for file in ('instructions.md','apps.json','exec.json')]
        calls.append({'name':'Skill','arguments':{'skill':NAME}})
        probe.check_routes(calls, NAME, root)
        for command in ('ls -la '+str(metadata)+'; echo replay',
                        'cat '+str(metadata/'exec.json'), 'ls -la /tmp', "python3 -c '"):
            with self.assertRaises(AssertionError):
                probe.check_routes([{'name':'run_command','arguments':{'CommandLine':command}}], NAME, root)
        for path in (str(metadata/'../other/exec.json'), '/tmp/'+NAME+'/SKILL.md'):
            with self.assertRaises(AssertionError):
                probe.check_routes([{'name':'read_file','arguments':{'Path':path}}], NAME, root)

    def test_output_read_requires_this_runs_own_mcp_step(self):
        path = '/tmp/owned-output.txt'
        call = {'name':'call_mcp_tool','arguments':{'ServerName':NAME},'owned_output_path':path,'owned_image_paths':['/tmp/owned-media_0.png']}
        read = {'name':'read_file','arguments':{'Path':path}}
        probe.check_routes([call, read, {'name':'read_file','arguments':{'Path':'/tmp/owned-media_0.png'}}], NAME, Path('/tmp/case'))
        with self.assertRaises(AssertionError):
            probe.check_routes([call, {'name':'read_file','arguments':{'Path':'/tmp/owned-media_1.png'}}], NAME, Path('/tmp/case'))
        with self.assertRaises(AssertionError):
            probe.check_routes([read], NAME, Path('/tmp/case'))
        with self.assertRaises(AssertionError):
            probe.check_routes([{'name':'Skill','arguments':{'skill':'another'}}], NAME, Path('/tmp/case'))

    def test_metadata_listing_accepts_directory_slash_without_expanding_shell_access(self):
        root = Path('/tmp/owned-case')
        metadata = str(Path.home()/'.gemini/antigravity-cli/mcp'/NAME)
        with patch.object(probe.Path, 'resolve', side_effect=AssertionError('Must not resolve paths')):
            for prefix in ('ls', 'ls -la'):
                for suffix in ('', '/'):
                    probe.check_routes([{'name':'run_command', 'arguments':{
                        'CommandLine':prefix+' '+metadata+suffix}}], NAME, root)
            for command in ('ls -la '+metadata+'/../'+NAME+'/',
                            'ls -la '+metadata+'/ | cat', 'ls -la '+metadata+'/; echo changed',
                            'ls -la '+metadata+'/ > /tmp/output', 'ls -la '+metadata+'/ /tmp',
                            'ls -la '+metadata+'/ --', 'ls -l '+metadata+'/',
                            'ls -la '+metadata+'-other/', 'ls -la', '',
                            'cat '+metadata+'/exec.json'):
                with self.subTest(command=command), self.assertRaises(AssertionError):
                    probe.check_routes([{'name':'run_command', 'arguments':{'CommandLine':command}}], NAME, root)


class DeniedRouteTests(unittest.TestCase):
    def test_truncated_pre_execution_denial_is_counted_without_claiming_a_clean_route(self):
        denied, = normalized_agy(denied_command_events())
        with self.assertRaises(ValueError): probe.shlex.split(denied['arguments']['CommandLine'])
        probe.check_routes([denied], NAME, Path('/tmp/owned-case'))
        baseline = probe.metrics([call(completed())], NAME)
        measured = probe.metrics([denied, call(completed())], NAME)
        self.assertEqual(measured['denied_route_attempts'], 1)
        self.assertEqual(measured['denied_route_attempt_details'], [
            {'agent_call':1,'tool':'run_command','duration_seconds':0.705011}])
        self.assertEqual(measured['issues'], [
            {'kind':'denied_route_attempt','agent_call':1,'tool':'run_command','duration_seconds':0.705011}])
        self.assertFalse(probe.usability_passed(measured))
        self.assertEqual(measured['agent_tool_calls'], baseline['agent_tool_calls'] + 1)
        for key in ('mcp_calls','exec_calls','script_host_calls','mcp_json_bytes','image_bytes','result_queries'):
            self.assertEqual(measured[key], baseline[key], key)

    def test_only_a_correlated_exact_client_denial_can_bypass_shell_parsing(self):
        denied, = normalized_agy(denied_command_events())
        error = denied['client_error']
        changes = [
            {'status':'DONE'}, {'status':'UNKNOWN'}, {'status':None},
            {'output':'permission denied'}, {'output':''}, {'output':{}},
            {'client_error_no_data':False}, {'client_preflight_only':False},
            {'client_error':{'type':'TOOL_ERROR','message':'Permission denied'}},
            {'client_error':{'type':'OTHER','message':error['message']}},
            {'client_error':{**error,'data':'possible command output'}},
            {'client_error':{**error,'message':'Tool failed: '+error['message']}},
            {'client_error':{**error,'message':error['message']+' extra output'}},
            {'client_error':{**error,'message':error['message'].replace(
                'Matches user-configured deny rule.', 'Operation failed.')}},
            {'client_error':{**error,'message':error['message'].split(': Permission denied for unsandboxed(')[0]
                +': Permission denied for unsandboxed(unrelated request). Matches user-configured deny rule.'}},
            {'arguments':{'CommandLine':"python3 -c 'different request"}},
            {'arguments':{'CommandLine':'…'}},
            {'arguments':{**denied['arguments'],'extra':'unknown execution option'}},
            {'name':'another_tool'},
        ]
        for changed in changes:
            candidate = {**denied, **changed}
            with self.subTest(changed=changed), self.assertRaises(AssertionError):
                probe.check_routes([candidate], NAME, Path('/tmp/owned-case'))
            self.assertEqual(probe.metrics([candidate], NAME)['denied_route_attempts'], 0)
        for missing in ('client_error', 'client_error_no_data', 'client_preflight_only'):
            candidate = {k:v for k,v in denied.items() if k != missing}
            with self.subTest(missing=missing), self.assertRaises(AssertionError):
                probe.check_routes([candidate], NAME, Path('/tmp/owned-case'))

    def test_earlier_success_unknown_state_or_output_cannot_be_erased_by_denial(self):
        for state, output in [('DONE', None), ('UNKNOWN', None), ('ACTIVE', ''),
                              ('ACTIVE', 'earlier output'), ('ACTIVE', {})]:
            events = denied_command_events()
            events[0]['step_update']['state'] = state
            if output is not None: events[0]['step_update']['tool_info']['output'] = output
            candidate, = normalized_agy(events)
            with self.subTest(state=state,output=output), self.assertRaises(AssertionError):
                probe.check_routes([candidate], NAME, Path('/tmp/owned-case'))
        for output in (None, '', [], {}):
            events = denied_command_events()
            events[-1]['step_update']['tool_info']['output'] = output
            candidate, = normalized_agy(events)
            with self.subTest(output=output), self.assertRaises(AssertionError):
                probe.check_routes([candidate], NAME, Path('/tmp/owned-case'))


class OutputTests(unittest.TestCase):
    def test_unrecovered_incomplete_reads_and_invalid_counters_fail_but_old_logs_remain_valid(self):
        self.assertEqual(measure(completed())['issues'], [])
        zero = completed(); zero['script']['summary']['incomplete_reads'] = 0
        self.assertEqual(measure(zero)['issues'], [])
        for counter in (1, 12, -1, True, False, 0.0, '0', None, {}, []):
            value = completed(); value['script']['summary']['incomplete_reads'] = counter
            with self.subTest(counter=counter):
                issues = measure(value)['issues']
                self.assertTrue(issues)
                self.assertIn('incomplete', issues[0]['invalid_output'])

    def recovered(self):
        value = completed()
        value['script']['summary'].update(steps=3, incomplete_reads=1, recovered_incomplete_reads=1,
            last_issue={'number':1,'operation':'observe','status':'completed','error':None,'receipt':None,
                        'discovery':{'complete':False,'reason':'node_unavailable','visited':20,
                                     'has_more':False,'window_ref':'w1','observation_ref':'o1'}})
        return value

    def test_proven_read_refresh_is_retained_as_diagnostic_without_claiming_no_partial_read(self):
        value = self.recovered(); measured = measure(value)
        self.assertEqual(measured['issues'], [])
        self.assertEqual(measured['read_refreshes'], [{'call':1,'execution_id':'execution-test',
                         'count':1,'diagnostic':value['script']['summary']['last_issue']}])
        self.assertEqual(value['script']['summary']['incomplete_reads'], 1)
        self.assertEqual(measure(completed())['read_refreshes'], [])

    def test_recovery_does_not_admit_inventory_gaps_missing_proof_or_invalid_counters(self):
        variants=[]
        for count in (0, 2, -1, True, 1.0, '1', None):
            value=self.recovered();value['script']['summary']['recovered_incomplete_reads']=count;variants.append(value)
        value=self.recovered();value['script']['summary']['incomplete_reads']=2;variants.append(value)
        for changed in ({'operation':'windows'}, {'status':'pending'}, {'error':{'code':'native_error'}},
                        {'receipt':{}}, {'inventory':{}}, {'discovery':None}):
            value=self.recovered();value['script']['summary']['last_issue'].update(changed);variants.append(value)
        for changed in ({'complete':True}, {'has_more':True}, {'visited':True},
                        {'window_ref':None}, {'observation_ref':''}):
            value=self.recovered();value['script']['summary']['last_issue']['discovery'].update(changed);variants.append(value)
        for value in variants:
            with self.subTest(value=value):self.assertTrue(measure(value)['issues'])

    def test_read_recovery_never_clears_script_native_or_input_failure(self):
        variants=[]
        for key in ('failed','pending'):
            value=self.recovered();value['script']['summary'][key]=1;variants.append(value)
        value=self.recovered();value['error']={'code':'script_exception'};variants.append(value)
        value=self.recovered();value['script']['failure']={'kind':'exception'};variants.append(value)
        for key,kind in (('dispatch','unknown'),('provider_dispatch','unknown'),
                         ('evidence','mismatch'),('provider_evidence','unrecorded')):
            value=self.recovered();actions={k:{} for k in ('dispatch','provider_dispatch','evidence','provider_evidence')}
            actions.update(interrupted=0);actions[key][kind]=1;value['script']['summary']['actions']=actions;variants.append(value)
        for value in variants:
            with self.subTest(value=value):self.assertTrue(measure(value)['issues'])

    def test_objects_and_strings_count_the_same_compact_utf8_payload(self):
        value = completed()
        expected = len(json.dumps(value, ensure_ascii=False, separators=(',', ':')).encode())
        for output in (value, json.dumps(value, ensure_ascii=True, indent=4)):
            measured = measure(output)
            self.assertEqual(measured['mcp_json_bytes'], expected)
            self.assertEqual(measured['issues'], [])
        value['value']['result'] = 'x' * (41 * 1024)
        self.assertGreater(measure(value)['mcp_json_bytes'], 40 * 1024)

    def test_mixed_lists_count_toward_the_full_payload_budget(self):
        data = completed()
        text = json.dumps(data) + '\n\nScript output\n  "' + '表' * (14 * 1024) + '"'
        measured = probe.metrics([call(data), call({'content': [{'type': 'text', 'text': text}]})], NAME)
        self.assertEqual(measured['issues'], [])
        self.assertEqual(measured['mcp_json_bytes'], probe.json_bytes(data))
        self.assertEqual(measured['mcp_text_bytes'], len(text.encode()))
        self.assertEqual(measured['mcp_payload_bytes'], measured['mcp_json_bytes'] + measured['mcp_text_bytes'])
        self.assertFalse(probe.usability_passed(measured))

    def test_original_four_false_pass_shapes_are_rejected(self):
        failed = completed(); failed['error'] = {'code': 'cancelled'}
        cleanup = completed(); cleanup['shutdown_error'] = {'code': 'input_cleanup_failed'}
        envelope = {'structuredContent': completed(), 'content': [], 'isError': True}
        for output in (failed, json.dumps(envelope), 'not-json', json.dumps(cleanup)):
            with self.subTest(output_type=type(output).__name__):
                self.assertTrue(measure(output)['issues'])

    def test_missing_summary_and_each_failure_channel_are_rejected(self):
        variants = []
        value = completed(); del value['script']['summary']; variants.append(value)
        value = completed(); value['script']['state_committed'] = False; variants.append(value)
        value = completed(); value['script']['failure'] = {'kind': 'exception'}; variants.append(value)
        value = completed(); value['script']['shutdown_error'] = {'code': 'failed'}; variants.append(value)
        value = completed(); value['shutdown_errors'] = [{'code': 'failed'}]; variants.append(value)
        value = completed(); value['status'] = 'running'; variants.append(value)
        value = completed(); value['execution_unsettled'] = True; variants.append(value)
        for counter in ('failed', 'pending'):
            value = completed(); value['script']['summary'][counter] = 1; variants.append(value)
        for source, kind in (('dispatch', 'unknown'), ('provider_dispatch', 'unknown'),
                             ('evidence', 'mismatch'), ('provider_evidence', 'unrecorded')):
            value = completed()
            actions = {'dispatch': {}, 'provider_dispatch': {}, 'evidence': {},
                       'provider_evidence': {}, 'interrupted': 0}
            actions[source][kind] = 1
            value['script']['summary']['actions'] = actions
            variants.append(value)
        for value in variants:
            with self.subTest(value=value):
                self.assertTrue(measure(value)['issues'])

    def test_mcp_envelope_is_unwrapped_and_images_are_counted_once(self):
        data = completed(); data['value']['last_capture'] = {'step': 1}
        envelope = {'structuredContent': data, 'isError': False, 'content': [
            {'type': 'text', 'text': json.dumps(data)},
            {'type': 'image', 'data': base64.b64encode(b'png-test').decode(), 'mimeType': 'image/png'}]}
        result = measure(envelope, images=8)
        self.assertEqual(result['issues'], [])
        self.assertEqual(result['mcp_json_bytes'], probe.json_bytes(data))
        self.assertEqual(result['image_bytes'], 8)
        self.assertEqual(result['image_measurement'], 'complete')
        wrapped = {'jsonrpc': '2.0', 'id': 1, 'result': envelope}
        self.assertEqual(measure(wrapped)['mcp_json_bytes'], probe.json_bytes(data))
        envelope['content'][0]['text'] = json.dumps({'error': {'code': 'failed'}})
        self.assertTrue(measure(envelope)['issues'])

    def test_missing_image_bytes_are_unknown_even_without_capture_in_source(self):
        data = completed(); data['value']['last_capture'] = {'step': 1}
        result = measure(data, images=None)
        self.assertIsNone(result['image_bytes'])
        self.assertNotEqual(result['image_measurement'], 'complete')
        self.assertEqual(result['issues'], [])
        self.assertEqual(measure(completed(), images=None)['image_bytes'], 0)

    def test_opaque_json_and_non_json_constants_do_not_pass(self):
        for output in ('null', '[]', '{"bad":NaN}', {}, {'content': [{'type': 'text', 'text': 'failure'}]}):
            self.assertTrue(measure(output)['issues'])

    def test_script_calls_use_actual_field_and_missing_is_not_zero(self):
        data = completed(); data['value']['calls'] = 5
        result = measure(data)
        self.assertEqual(result['script_host_calls'], 5)
        self.assertEqual(result['script_calls_by_exec'][0]['calls'], 5)
        self.assertIsNone(measure(completed())['script_host_calls'])
        mixed = probe.metrics([call(data), call(completed())], NAME)
        self.assertIsNone(mixed['script_host_calls'])
        self.assertEqual(mixed['script_calls_by_exec'][0]['calls'], 5)
        for count in (True, -1, '5', None):
            data['value']['calls'] = count
            self.assertTrue(measure(data)['issues'])


class TerminalAndNormalizationTests(unittest.TestCase):
    def claude_image_fixture(self, home, directory):
        session = 'abdf93be-f7e7-45b8-a7b0-49433a95e77c'
        data = completed(); data['value']['last_capture'] = {'step': 1}; data['value']['calls'] = 3
        project = probe.re.sub(r'[^A-Za-z0-9]', '-', str(directory))
        image = home/'.claude/projects'/project/session/'tool-results'/f'mcp-{NAME}-blob-1793204637587-71rge1.png'
        blocks = [{'type': 'image', 'source': {'type': 'base64', 'media_type': 'image/png',
                                             'data': base64.b64encode(b'inline-png').decode()}},
                  {'type': 'text', 'text': '[Image: source: '+str(image)+']'},
                  {'type': 'text', 'text': json.dumps(data)}]
        events = [{'id': 1, 'method': 'session/new', 'params': {'cwd': str(directory)}},
                  {'id': 1, 'result': {'sessionId': session}},
                  {'params': {'sessionId': session, 'update': {
                      'sessionUpdate': 'tool_call', 'toolCallId': 'image-call',
                      'name': f'mcp__{NAME}__exec', 'status': 'completed',
                      'rawInput': {'app': APP, 'source': 'return true;'}, 'rawOutput': blocks}}}]
        return data, image, events

    def test_claude_inline_image_and_scoped_caption_count_once_without_file_read(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory); home = root/'home'
            data, image, events = self.claude_image_fixture(home, root)
            path = root/'agent.jsonl'; path.write_text('\n'.join(map(json.dumps, events)))
            self.assertFalse(image.exists())
            with patch.object(probe.Path, 'home', return_value=home), \
                 patch.object(probe.Path, 'read_bytes', side_effect=AssertionError('No image file reads')):
                calls, _ = probe.normalize_acp(path)
                result = probe.metrics(calls, NAME)
            self.assertEqual(result['issues'], [])
            self.assertEqual(result['image_bytes'], len(b'inline-png'))
            self.assertEqual(result['mcp_json_bytes'], probe.json_bytes(data))
            self.assertEqual(result['script_host_calls'], 3)
            self.assertEqual(calls[0]['output'], events[-1]['params']['update']['rawOutput'])

    def test_claude_caption_cannot_hide_foreign_paths_missing_images_or_extra_output(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory); home = root/'home'
            _, image, original = self.claude_image_fixture(home, root)
            blocks = original[-1]['params']['update']['rawOutput']
            variants = []
            for old, new in ((NAME, 'another-server'),
                             ('abdf93be-f7e7-45b8-a7b0-49433a95e77c', 'ba7a444b-9cd4-4e58-bab6-ec70d2f72c57'),
                             (str(image.parent), str(image.parent.parent/'other')),
                             ('/tool-results/', '/tool-results/../tool-results/')):
                bad = copy.deepcopy(blocks); bad[1]['text'] = bad[1]['text'].replace(old, new); variants.append(bad)
            variants.append(copy.deepcopy(blocks[1:]))
            bad = copy.deepcopy(blocks); bad[0]['source']['data'] = 'not base64'; variants.append(bad)
            bad = copy.deepcopy(blocks); bad[0]['source']['type'] = 'url'; variants.append(bad)
            variants.append(copy.deepcopy(blocks)+[{'type': 'text', 'text': 'arbitrary non-JSON text'}])
            variants.append(copy.deepcopy(blocks)+[copy.deepcopy(blocks[-1])])
            variants.append({'content': copy.deepcopy(blocks), 'isError': True})
            path = root/'agent.jsonl'
            for output in variants:
                events = copy.deepcopy(original); events[-1]['params']['update']['rawOutput'] = output
                path.write_text('\n'.join(map(json.dumps, events)))
                with patch.object(probe.Path, 'home', return_value=home):
                    calls, _ = probe.normalize_acp(path)
                    self.assertTrue(probe.metrics(calls, NAME)['issues'])
            # A plausible path is insufficient without the matching session/new RPC.
            for events in (original[1:], copy.deepcopy(original)):
                if len(events) == len(original): events[0]['params']['cwd'] = str(root/'other-cwd')
                path.write_text('\n'.join(map(json.dumps, events)))
                with patch.object(probe.Path, 'home', return_value=home):
                    calls, _ = probe.normalize_acp(path)
                    self.assertTrue(probe.metrics(calls, NAME)['issues'])

    def test_only_observed_success_terminal_shapes_pass(self):
        probe.check_terminal('claude', {'stopReason': 'end_turn'}, 0)
        probe.check_terminal('agy', {'event': 'result', 'result': {'status': 'SUCCESS'}}, 0)
        for client, terminal, code in (
                ('claude', None, 0), ('claude', {'stopReason': 'max_tokens'}, 0),
                ('claude', {'stopReason': 'max_turn_requests'}, 0),
                ('claude', {'stopReason': 'end_turn'}, 1),
                ('agy', {'event': 'done'}, 0),
                ('agy', {'event': 'result', 'result': {'status': 'ERROR'}}, 0),
                ('agy', {'event': 'result', 'result': {'status': 'SUCCESS', 'error': 'late failure'}}, 0)):
            with self.subTest(client=client, terminal=terminal), self.assertRaises(AssertionError):
                probe.check_terminal(client, terminal, code)

    def test_agy_print_timeout_overrides_success_and_zero_exit(self):
        terminal = {'event':'result', 'result':{'status':'SUCCESS', 'response':''}}
        for warning in ('[agy] print timeout after 4m0s with turn in progress; returning partial output',
                        '  [agy] print timeout after 10m0s\n',
                        '[agy] turn in progress; returning partial output'):
            with self.subTest(warning=warning), self.assertRaisesRegex(AssertionError, 'unfinished turn'):
                probe.check_terminal('agy', terminal, 0, warning)
        probe.check_terminal('agy', terminal, 0, '[agy] ordinary shutdown complete')
        probe.check_terminal('agy', terminal, 0, 'documentation mentions print timeout')

    def test_acp_partial_updates_keep_original_arguments_and_object_output(self):
        events = [
            {'params': {'update': {'sessionUpdate': 'tool_call', 'toolCallId': 'call-1',
                                  'name': f'mcp__{NAME}__exec', 'content': [],
                                  'rawInput': {'app': APP, 'source': 'return true;'}}}},
            {'params': {'update': {'sessionUpdate': 'tool_call_update', 'toolCallId': 'call-1',
                                  'status': 'completed', 'rawOutput': completed()}}},
            {'result': {'stopReason': 'end_turn'}}]
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory)/'agent.jsonl'
            path.write_text('\n'.join(map(json.dumps, events)))
            calls, terminal = probe.normalize_acp(path)
        self.assertEqual(len(calls), 1)
        self.assertEqual(probe.metrics(calls, NAME)['issues'], [])
        probe.check_terminal('claude', terminal, 0)

    def test_agy_partial_updates_and_owned_cache_match_actual_stream_shape(self):
        conversation = '5fd1c99e-31e0-4804-9131-580fd99ef54e'
        first = {'conversation_id': conversation, 'step_index': 10, 'state': 'ACTIVE',
                 'tool_name': 'call_mcp_tool', 'tool_info': {'parameters': {
                     'ServerName': NAME, 'ToolName': 'exec', 'Arguments': {'app': APP, 'source': 'return true;'}}}}
        events = [{'step_update': first},
                  {'step_update': {'conversation_id': conversation, 'step_index': 10, 'state': 'DONE'}},
                  {'event': 'result', 'result': {'status': 'SUCCESS'}}]
        with tempfile.TemporaryDirectory() as directory:
            home = Path(directory)
            cache = home/'.gemini/antigravity-cli/brain'/conversation/'.system_generated/steps/10/output.txt'
            cache.parent.mkdir(parents=True); cache.write_text(json.dumps(completed()))
            path = home/'agent.jsonl'; path.write_text('\n'.join(map(json.dumps, events)))
            with patch.object(probe.Path, 'home', return_value=home):
                calls, terminal = probe.normalize_agy(path)
        self.assertEqual(len(calls), 1)
        self.assertEqual(probe.metrics(calls, NAME)['issues'], [])
        probe.check_terminal('agy', terminal, 0)

    def test_agy_observed_image_trailer_is_scoped_measured_and_original_retained(self):
        conversation = '5fd1c99e-31e0-4804-9131-580fd99ef54e'
        data = completed(); data['value']['last_capture'] = {'step': 1}
        payload = json.dumps(data)
        with tempfile.TemporaryDirectory() as directory:
            home = Path(directory)
            step = home/'.gemini/antigravity-cli/brain'/conversation/'.system_generated/steps/16'
            step.mkdir(parents=True)
            image = step/'media_0.png'; image.write_bytes(b'png-test')
            output = payload+'\n[Resource offloaded to '+image.as_uri()+']'
            event = {'step_update': {'conversation_id': conversation, 'step_index': 16,
                     'state': 'DONE', 'tool_name': 'call_mcp_tool', 'tool_info': {
                         'parameters': {'ServerName': NAME, 'ToolName': 'exec',
                                        'Arguments': {'app': APP, 'source': 'return true;'}},
                         'output': output}}}
            path = home/'agent.jsonl'; path.write_text(json.dumps(event))
            with patch.object(probe.Path, 'home', return_value=home):
                calls, _ = probe.normalize_agy(path)
            result = probe.metrics(calls, NAME)
            self.assertEqual(result['issues'], [])
            self.assertEqual(result['image_bytes'], 8)
            self.assertEqual(result['mcp_json_bytes'], probe.json_bytes(data))
            self.assertEqual(calls[0]['output'], output)
            image.unlink()
            with patch.object(probe.Path, 'home', return_value=home):
                calls, _ = probe.normalize_agy(path)
            self.assertIsNone(probe.metrics(calls, NAME)['image_bytes'])
            for invalid in (output+'\nnot-json', payload+'\nnot-json',
                            output.replace('/steps/16/', '/steps/17/'),
                            output.replace('/media_0.png', '/../../private.png')):
                event['step_update']['tool_info']['output'] = invalid
                path.write_text(json.dumps(event))
                with patch.object(probe.Path, 'home', return_value=home):
                    calls, _ = probe.normalize_agy(path)
                self.assertTrue(probe.metrics(calls, NAME)['issues'])


def full_record(value, action=False):
    record = completed()
    record.update(context_reset=False, state_reset=False)
    record['value']['result'] = value
    record['script'].pop('summary')
    receipt = {'interruption':None, 'outcome':{'dispatch':'dispatched', 'error':None,
                                            'evidence':{'kind':'unverified'}}} if action else None
    record['script']['steps'] = [{'status':'completed', 'error':None, 'receipt':receipt}]
    return record


def inventory(*windows):
    return full_record({'coverage':{'status':'available' if windows else 'empty_within_scope', 'complete_within_scope':True},
                        'windows':list(windows)})


class CleanupClient:
    def __init__(self, inventories, dispatch=None):
        self.inventories = iter(inventories)
        self.dispatch = dispatch if dispatch is not None else full_record(True, action=True)
        self.sources = []
        self.context_epochs = {}

    def execute(self, app, case, source):
        self.sources.append(source)
        return (self.dispatch if 'app.keypress' in source else next(self.inventories)), None


class WindowCleanupTests(unittest.TestCase):
    def test_complete_empty_inventory_proves_last_window_closed(self):
        original = {'window_ref':'window-owned', 'title':'Owned task'}
        client = CleanupClient([inventory(original), inventory()])
        self.assertTrue(probe.close_owned_window(client, APP, 'window-owned', {}, epoch=0)['closed'])
        contradictory = inventory(original)
        contradictory['value']['result']['coverage']['status'] = 'empty_within_scope'
        with self.assertRaisesRegex(AssertionError, 'contradicts'):
            probe.checked_windows(contradictory, APP)

    def test_close_once_then_prove_same_ref_absent_not_title_absent(self):
        original = {'window_ref':'window-owned', 'title':'Owned task'}
        renamed = {**original, 'title':'Save changes?'}
        client = CleanupClient([inventory(original), inventory(renamed)])
        proof = {}
        with self.assertRaisesRegex(AssertionError, 'still present'):
            probe.close_owned_window(client, APP, 'window-owned', proof, timeout=0, epoch=0)
        self.assertEqual(sum('app.keypress' in source for source in client.sources), 1)
        self.assertEqual(len(proof['inventories']), 2)
        self.assertIs(proof['dispatch'], client.dispatch)
        self.assertFalse(proof['closed'])
        # A delayed close may finish; all subsequent requests stay read-only.
        client = CleanupClient([inventory(original), inventory(renamed), inventory()])
        with patch.object(probe.time, 'sleep'):
            result = probe.close_owned_window(client, APP, 'window-owned', {}, epoch=0)
        self.assertTrue(result['closed'])
        self.assertEqual(client.sources[2:], ['return await app.windows();'] * 2)

    def test_incomplete_or_reset_inventory_cannot_prove_absence(self):
        original = {'window_ref':'window-owned', 'title':'Owned task'}
        variants = []
        partial = inventory(); partial['value']['result']['coverage']['status'] = 'partial'; variants.append(partial)
        incomplete = inventory(); incomplete['value']['result']['coverage']['complete_within_scope'] = False; variants.append(incomplete)
        for flag in ('context_reset', 'state_reset'):
            reset = inventory(); reset[flag] = True; variants.append(reset)
        missing = inventory(); del missing['context_reset']; variants.append(missing)
        for record in variants:
            for before_dispatch in (True, False):
                client = CleanupClient([record] if before_dispatch else [inventory(original), record])
                with self.assertRaises(AssertionError):
                    probe.close_owned_window(client, APP, 'window-owned', {}, epoch=0)
                self.assertEqual(sum('app.keypress' in source for source in client.sources),
                                 0 if before_dispatch else 1)

    def test_unknown_close_is_retained_without_replay_or_fictitious_confirmation(self):
        original = {'window_ref':'window-owned', 'title':'Owned task'}
        unknown = full_record(True, action=True)
        unknown['script']['steps'][0]['receipt']['outcome']['dispatch'] = 'unknown'
        client = CleanupClient([inventory(original)], unknown); proof = {}
        with self.assertRaises(AssertionError):
            probe.close_owned_window(client, APP, 'window-owned', proof, epoch=0)
        self.assertIs(proof['dispatch'], unknown)
        self.assertEqual(len(client.sources), 2)
        self.assertFalse(proof['closed'])
        client = CleanupClient([inventory()])
        self.assertTrue(probe.close_owned_window(client, APP, 'window-owned', {}, epoch=0)['closed'])
        self.assertEqual(client.sources, ['return await app.windows();'])

    def test_prior_reset_stays_visible_after_later_calls_report_false(self):
        client = probe.SupervisorMcp.__new__(probe.SupervisorMcp)
        client.context_epochs = {}
        other_reset = inventory(); other_reset.update(app='com.apple.TextEdit', context_reset=True)
        reset = inventory(); reset['context_reset'] = True
        with patch.object(probe.Mcp, 'execute', side_effect=[
                (inventory(), None), (other_reset, None), (reset, None), (inventory(), None)]):
            client.execute(APP, 'setup', '')
            client.execute('com.apple.TextEdit', 'other', '')
            self.assertEqual(client.context_epochs.get(APP, 0), 0)
            client.execute(APP, 'native-reset', '')
            client.execute(APP, 'later-stable', '')
        self.assertEqual(client.context_epochs[APP], 1)
        with patch.object(probe.Mcp, 'execute') as execute:
            with self.assertRaisesRegex(AssertionError, 'setup context changed'):
                probe.close_owned_window(client, APP, 'window-owned', {}, epoch=0)
            execute.assert_not_called()
        with patch.object(probe.Mcp, 'execute', side_effect=RuntimeError('receipt missing')):
            with self.assertRaises(RuntimeError): client.execute(APP, 'transport-error', '')
        self.assertEqual(client.context_epochs[APP], 2)


def business_state(case):
    items = []
    for i in range(1, 241):
        sku = f'DTW-{i:04}'
        items.append({'sku':sku, 'name':f'Field kit {i:03}',
                      'warehouse':['North','South','Central'][i % 3],
                      'quantity':probe.QUANTITIES.get(sku, 10+i%25),
                      'reviewed':sku in probe.QUANTITIES, 'note':probe.NOTES.get(sku, '')})
    return {'case':case, 'ready':True, 'items':items, 'events':[],
            'saves':[{**row, 'unix_ms':123} for row in items if row['sku'] in probe.QUANTITIES]}


class BusinessFinalTests(unittest.TestCase):
    def test_every_final_row_and_exact_save_journal_are_checked(self):
        good = business_state('case-owned')
        probe.check_business_state(good, 'case-owned')
        variants = []
        extra = copy.deepcopy(good); extra['saves'].append(extra['saves'][0]); variants.append(extra)
        target = copy.deepcopy(good); target['items'][87]['quantity'] = 99; variants.append(target)
        unrelated = copy.deepcopy(good); unrelated['items'][0]['note'] = 'changed'; variants.append(unrelated)
        missing = copy.deepcopy(good); missing['items'].pop(); variants.append(missing)
        duplicate = copy.deepcopy(good); duplicate['items'][0] = duplicate['items'][1]; variants.append(duplicate)
        wrong = copy.deepcopy(good); wrong['case'] = 'another'; variants.append(wrong)
        for value in variants:
            with self.assertRaises(AssertionError): probe.check_business_state(value, 'case-owned')

    def test_late_save_row_or_document_change_fails_gate_and_retains_initial_success(self):
        for change in ('extra_save', 'target_row', 'document', None):
            with self.subTest(change=change), tempfile.TemporaryDirectory() as directory:
                root = Path(directory); (root/'web').mkdir()
                state = business_state('case-owned'); path = root/'web/state.json'
                path.write_text(json.dumps(state)); document = root/'report.txt'; document.write_text(probe.REPORT)
                initial = probe.business_snapshot(root, document)
                probe.check_business_snapshot(initial, 'case-owned')
                evidence = {'passed':True, 'business_passed':True, 'business_initial_passed':True,
                            'business_initial':initial, 'usability_passed':True}
                def stop_server():
                    if change == 'extra_save': state['saves'].append(state['saves'][0])
                    if change == 'target_row': state['items'][87]['quantity'] = 99
                    if change == 'document': document.write_text('changed after initial check')
                    path.write_text(json.dumps(state))
                    return {'returncode':0, 'forced':[]}
                steps = [(resource, lambda:True, None) for resource in (APP, 'com.apple.TextEdit', 'mcp')]
                steps += [('server', stop_server, probe.process_cleaned),
                          ('final_business', lambda:probe.check_final_business(
                              evidence, root, document, 'case-owned', APP), None)]
                probe.cleanup_steps(evidence, steps)
                self.assertTrue(evidence['business_initial_passed'])
                self.assertEqual(evidence['business_initial'], initial)
                self.assertEqual(len(initial['browser']['saves']), 2)
                self.assertEqual(evidence['passed'], change is None)
                self.assertEqual(evidence['business_final_passed'], change is None)
                self.assertEqual(evidence['business_passed'], change is None)
                self.assertEqual(evidence['task_passed'], change is None)
                self.assertEqual(evidence['business_final']['browser'], state)

    def test_final_read_requires_confirmed_window_and_server_cleanup(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory); (root/'web').mkdir()
            (root/'web/state.json').write_text(json.dumps(business_state('case-owned')))
            document = root/'report.txt'; document.write_text(probe.REPORT)
            for failed in (APP, 'com.apple.TextEdit', 'mcp', 'server'):
                evidence = {'business_initial_passed':True,
                            'cleanup':[{'resource':resource, 'ok':resource != failed}
                                       for resource in (APP, 'com.apple.TextEdit', 'mcp', 'server')]}
                with self.assertRaisesRegex(AssertionError, 'quiescent'):
                    probe.check_final_business(evidence, root, document, 'case-owned', APP)
                self.assertIn('business_final', evidence)
                self.assertFalse(evidence['business_final_passed'])
                self.assertFalse(evidence['business_passed'])


class CleanupTests(unittest.TestCase):
    def test_business_success_is_separate_from_usability_and_cleanup(self):
        original = {'type': 'AssertionError', 'message': 'Usability gate not met'}
        evidence = {'passed': False, 'business_passed': True, 'usability_passed': False, 'failure': original}
        probe.cleanup_steps(evidence, [('mcp', lambda: {'returncode': 0, 'forced': []}, probe.process_cleaned)])
        self.assertTrue(evidence['task_passed'])
        self.assertTrue(evidence['business_passed'])
        self.assertTrue(evidence['cleanup_passed'])
        self.assertFalse(evidence['passed'])
        self.assertEqual(evidence['failure'], original)
        evidence = {'passed': True, 'business_passed': True, 'usability_passed': True}
        probe.cleanup_steps(evidence, [('mcp', lambda: {'returncode': 1, 'forced': []}, probe.process_cleaned)])
        self.assertTrue(evidence['task_passed'])
        self.assertFalse(evidence['cleanup_passed'])
        self.assertFalse(evidence['passed'])

    def test_usability_thresholds_are_unchanged(self):
        boundary = {'mcp_calls': 12, 'exec_calls': 8, 'mcp_json_bytes': 40 * 1024, 'issues': [], 'result_queries': 0}
        self.assertTrue(probe.usability_passed(boundary))
        for key, value in [('mcp_calls', 0), ('mcp_calls', 13), ('exec_calls', 9),
                           ('mcp_json_bytes', 40 * 1024 + 1), ('issues', [{'error': 'failed'}]), ('result_queries', 1)]:
            self.assertFalse(probe.usability_passed({**boundary, key: value}))

    def test_nonzero_and_forced_cleanup_cannot_pass_and_results_are_retained(self):
        for result in ({'returncode': 74, 'forced': []}, {'returncode': 0, 'forced': ['kill']},
                       {'returncode': 0, 'forced': [], 'native_workers_reaped': False}):
            evidence = {'passed': True}
            probe.cleanup_steps(evidence, [('mcp', lambda: result, probe.process_cleaned)])
            self.assertFalse(evidence['passed'])
            self.assertTrue(evidence['task_passed'])
            self.assertEqual(evidence['cleanup'][0]['result'], result)
            self.assertEqual(evidence['failure']['type'], 'CleanupFailure')

    def test_cleanup_exception_continues_other_owned_resources_and_keeps_original_failure(self):
        reached = []
        def broken():
            reached.append('broken')
            raise RuntimeError('cleanup failure')
        def healthy():
            reached.append('healthy')
            return {'returncode': 0, 'forced': []}
        original = {'type': 'AssertionError', 'message': 'original task failure'}
        evidence = {'passed': False, 'failure': copy.deepcopy(original)}
        probe.cleanup_steps(evidence, [('window', broken, None), ('server', healthy, probe.process_cleaned)])
        self.assertEqual(reached, ['broken', 'healthy'])
        self.assertFalse(evidence['passed'])
        self.assertEqual(evidence['failure'], original)
        self.assertFalse(evidence['cleanup'][0]['ok'])
        self.assertTrue(evidence['cleanup'][1]['ok'])

    def test_clean_task_and_cleanup_pass_and_cleanup_ledger_unknown_is_rejected(self):
        evidence = {'passed': True}
        probe.cleanup_steps(evidence, [('mcp', lambda: {'returncode': 0, 'forced': [], 'native_workers_reaped': True}, probe.process_cleaned)])
        self.assertTrue(evidence['passed'])
        full = completed(); full['script']['steps'] = [{'status': 'completed', 'error': None,
            'receipt': {'outcome': {'dispatch': 'unknown', 'evidence': {'kind': 'unverified'}}, 'interruption': None}}]
        with self.assertRaises(AssertionError):
            probe.check_execution(full, {'app': APP}, compact=False)


class DshIntegrationTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.skill = self.root/'.agents/skills'/NAME/'SKILL.md'
        self.skill.parent.mkdir(parents=True)
        self.body = '# Desktop World\n\nUse app + source.\nRead PATTERNS.md as needed.\n'
        self.skill.write_text('---\nname: '+NAME+'\ndescription: Generic desktop actions\n---\n'+self.body)

    def wrapped(self, text):
        return [{'type':'content', 'content':{'type':'text', 'text':text}}]

    def test_content_fallback_keeps_opaque_sessions_and_never_assigns_dsh_claude_scope(self):
        for session in ('dsh-session-opaque', 'abdf93be-f7e7-45b8-a7b0-49433a95e77c'):
            events = [
                {'id':1, 'method':'session/new', 'params':{'cwd':str(self.root)}},
                {'id':1, 'result':{'sessionId':session}},
                {'params':{'sessionId':session, 'update':{'sessionUpdate':'tool_call',
                    'toolCallId':'owned-call', 'title':f'mcp__{NAME}__exec',
                    'rawInput':{'app':APP, 'source':'return true;'}}}},
                {'params':{'sessionId':session, 'update':{'sessionUpdate':'tool_call_update',
                    'toolCallId':'owned-call', 'status':'completed',
                    'content':self.wrapped(json.dumps(completed()))}}},
                {'id':2, 'result':{'stopReason':'end_turn'}},
            ]
            path = self.root/'agent.jsonl'; original = '\n'.join(map(json.dumps, events))
            path.write_text(original)
            calls, terminal = probe.normalize_acp(path, 'dsh')
            self.assertEqual(calls[0]['output'], events[-2]['params']['update']['content'])
            self.assertNotIn('acp_image_scope', calls[0])
            self.assertEqual(probe.metrics(calls, NAME)['issues'], [])
            probe.check_terminal('dsh', terminal, 0)
            self.assertEqual(path.read_text(), original)
            if session == 'dsh-session-opaque':
                self.assertNotIn('acp_image_scope', probe.normalize_acp(path)[0][0])

    def test_skill_requires_exact_staged_body_base_directory_and_success(self):
        text = (f'<skill_content name="{NAME}">\n<skill_resources>\n'
                f'Base directory for this skill: {self.skill.parent}\n'
                'Resolve relative paths against the base directory.\n</skill_resources>\n\n'
                f'<skill_instructions>\n{self.body.rstrip()}\n</skill_instructions>\n</skill_content>')
        loaded = {'name':'skill', 'arguments':{'name':NAME}, 'status':'completed',
                  'output':self.wrapped(text)}
        probe.check_skill_loaded([loaded], NAME, self.root)
        probe.check_routes([loaded], NAME, self.root)
        for altered in (text.replace('Use app + source.', 'Different instructions.'),
                        text.replace(str(self.skill.parent), str(self.root/'other')),
                        text.replace(f'name="{NAME}"', 'name="other"'),
                        text.replace(self.body.rstrip(), '# Desktop World')):
            with self.assertRaises(AssertionError):
                probe.check_skill_loaded([{**loaded, 'output':self.wrapped(altered)}], NAME, self.root)
        with self.assertRaises(AssertionError):
            probe.check_skill_loaded([{**loaded, 'status':'failed'}], NAME, self.root)
        for path in (self.skill, self.skill.with_name('PATTERNS.md')):
            probe.check_routes([{'name':'read', 'arguments':{'file_path':str(path)}}], NAME, self.root)
        for path in (self.root/'saved.docx', self.root/'dsh-spill.txt', self.skill.parent/'other.md'):
            with self.assertRaises(AssertionError):
                probe.check_routes([{'name':'read', 'arguments':{'file_path':str(path)}}], NAME, self.root)

    def test_wrapper_is_required_and_stages_standard_skill_without_forcing_model(self):
        with self.assertRaisesRegex(AssertionError, '--acp-adapter'):
            probe.prepare_dsh_agent(self.root, self.skill, None, NAME, ['/bin/dtw', 'mcp'], 900)
        source = self.root/'source/SKILL.md'; source.parent.mkdir()
        source.write_text(self.skill.read_text())
        source.with_name('PATTERNS.md').write_text('Generic patterns')
        stage = self.root/'run'; stage.mkdir()
        command = probe.prepare_dsh_agent(stage, source, self.root/'isolated-wrapper', NAME,
                                          ['/bin/dtw', 'mcp'], 900)
        self.assertEqual(command[:3], ['acpx', '--agent', str(self.root/'isolated-wrapper')])
        self.assertEqual(command[-4:], ['--approve-all', '--no-fs', '--no-terminal', 'exec'])
        self.assertNotIn('--model', command)
        self.assertEqual((stage/'.agents/skills'/NAME/'SKILL.md').read_text(), source.read_text())
        self.assertEqual((stage/'.agents/skills'/NAME/'PATTERNS.md').read_text(), 'Generic patterns')
        self.assertEqual(json.loads((stage/'mcp.json').read_text()), {'mcpServers':[
            {'name':NAME, 'command':'/bin/dtw', 'args':['mcp'], 'env':[]}]})

    def normalized_outputs(self, rows):
        events = [{'params':{'sessionId':'dsh-owned-session', 'update':{
            'sessionUpdate':'tool_call', 'toolCallId':str(index), 'title':f'mcp__{NAME}__exec',
            'rawInput':{'app':APP, 'source':'return true;'}, 'status':status, 'content':output}}}
            for index, (status, output) in enumerate(rows)]
        path = self.root/'agent.jsonl'; original = '\n'.join(map(json.dumps, events))
        path.write_text(original)
        calls, _ = probe.normalize_acp(path, 'dsh')
        self.assertEqual(path.read_text(), original)
        return calls

    def test_dsh_preserves_model_text_for_bytes_and_preserves_missing_image_status(self):
        data = {'app': APP, 'execution_id': 'demo', 'status': 'completed', 'view': {'kind': 'full'}}
        text = json.dumps(data) + '\n\nElements\n  (none)'
        missing = probe.DSH_UNADMITTED_IMAGE
        failed = self.normalized_outputs([('failed', self.wrapped('Error: ' + text + '\n' + missing))])[0]
        self.assertEqual(failed['image_unavailable'], missing)
        payload, error, _, model_text = probe.decode_tool_output(failed['payload_output'])
        self.assertTrue(error)
        self.assertEqual(payload, data)
        self.assertEqual(model_text.text, text)
        notice = '[image unavailable: image/png; model "deepseek-v4-flash" does not declare image input; raw image data remains available to programmatic callers]'
        ok = self.normalized_outputs([('completed', self.wrapped(text) + self.wrapped(notice))])[0]
        self.assertEqual(ok['image_unavailable'], notice)
        self.assertEqual(probe.decode_tool_output(ok['payload_output'])[3].text, text)
        self.assertIn('normalization_error', self.normalized_outputs([('completed', self.wrapped(text + '\nunknown trailer'))])[0])

    def test_dsh_cleanup_errors_survive_text_only_successful_transport(self):
        text = json.dumps(completed()) + '\n\nShutdown errors\n  code="drain_failed" message="timed out"'
        calls = self.normalized_outputs([('completed', self.wrapped(text))])
        data, is_error, _ = probe.decode_output(calls[0]['payload_output'])
        self.assertFalse(is_error)
        errors = [{'code': 'drain_failed', 'message': 'timed out'}]
        self.assertEqual(data['shutdown_errors'], errors)
        result = probe.metrics(calls, NAME)
        self.assertEqual(result['issues'][0]['shutdown_errors'], errors)
        self.assertEqual(result['mcp_text_bytes'], len(text.encode()))
        data['shutdown_errors'][0]['details'] = {'app': 'editor'}
        self.assertEqual(measure(data)['issues'][0]['shutdown_errors'], data['shutdown_errors'])
        with self.assertRaisesRegex(AssertionError, 'Duplicate shutdown errors'):
            probe.decode_output(json.dumps(data) + '\n\nShutdown errors\n  (none)')

    def test_dsh_error_prefix_keeps_original_payload_failure_and_recovery_counts(self):
        from real_app_tasks import recovery_metrics
        failure = completed(); failure['error'] = {'code':'script_exception'}
        failure['script']['state_committed'] = False
        failure['value']['last_capture'] = {'step':1}
        with_image = self.wrapped('Error: '+json.dumps(failure)+'\n'+probe.DSH_UNADMITTED_IMAGE)
        without_image = self.wrapped('Error: '+json.dumps(failure))
        calls = self.normalized_outputs([('failed',with_image), ('failed',without_image),
                                         ('completed',self.wrapped(json.dumps(completed())))])
        for index in (0, 1):
            self.assertEqual(calls[index]['status'], 'failed')
            payload, error, _ = probe.decode_output(calls[index]['payload_output'])
            self.assertTrue(error)
            self.assertEqual(payload, failure)
        self.assertEqual(calls[0]['output'], with_image)
        self.assertEqual(calls[0]['image_unavailable'], probe.DSH_UNADMITTED_IMAGE)
        self.assertIsNone(calls[0]['image_bytes'])
        measured = recovery_metrics(calls, NAME)
        self.assertEqual((measured['failed_exec'], measured['successful_exec']), (2, 1))
        self.assertEqual(measured['executions'][0]['error'], failure['error'])
        self.assertEqual(measured['executions'][0]['execution_id'], failure['execution_id'])
        # Neither a completed ACP status nor an error-free DTW body overrides
        # an explicit Harness error marker / failed ACP status.
        for status, prefix in (('completed','Error: '), ('failed','')):
            row = self.normalized_outputs([(status,self.wrapped(prefix+json.dumps(completed())))])[0]
            self.assertTrue(row['payload_output']['isError'])
            self.assertEqual(recovery_metrics([row], NAME)['failed_exec'], 1)

    def test_dsh_missing_model_images_are_explicit_and_never_counted_as_exposed(self):
        data = completed(); data['value']['last_capture'] = {'step':1}
        for model in ('deepseek-v4-flash', 'deepseek-flash'):
            notice = ('[image unavailable: image/png; model "'+model+'" does not declare image input; '
                      'raw image data remains available to programmatic callers]')
            output = self.wrapped(json.dumps(data))+self.wrapped(notice)
            row = self.normalized_outputs([('completed',output)])[0]
            self.assertEqual(row['output'], output)
            self.assertEqual(row['image_unavailable'], notice)
            self.assertIsNone(row['image_bytes'])
            measured = probe.metrics([row], NAME)
            self.assertEqual(measured['issues'], [])
            self.assertIsNone(measured['image_bytes'])
            self.assertEqual(measured['image_measurement'], 'payload_not_fully_exposed')
            self.assertEqual(measured['mcp_json_bytes'], probe.json_bytes(data))

    def test_dsh_unknown_trailers_and_truncated_json_cannot_hide_output(self):
        payload = json.dumps(completed())
        notice = ('[image unavailable: image/png; model "deepseek-v4-flash" does not declare image input; '
                  'raw image data remains available to programmatic callers]')
        invalid = [
            self.wrapped('Error: '+payload+'\nunknown diagnostic'),
            self.wrapped('Error: '+payload+'\n'+probe.DSH_UNADMITTED_IMAGE+'\nextra'),
            self.wrapped('Error: '+payload[:30]+'\n[...]\n'+probe.DSH_UNADMITTED_IMAGE),
            self.wrapped(payload+'\n'+probe.DSH_UNADMITTED_IMAGE),
            self.wrapped(payload)+self.wrapped(notice.replace('image/png','image/jpeg')),
            self.wrapped(payload)+self.wrapped(notice+'\nread /tmp/spill for more'),
            self.wrapped(payload)+self.wrapped('another JSON or note'),
            self.wrapped(payload)+self.wrapped(notice)+self.wrapped(payload),
        ]
        for output in invalid:
            row = self.normalized_outputs([('completed',output)])[0]
            self.assertEqual(row['output'], output)
            self.assertNotIn('payload_output', row)
            self.assertIn('normalization_error', row)
            self.assertTrue(probe.metrics([row], NAME)['issues'])

    def test_truncated_harness_payload_remains_invalid_and_is_not_reconstructed(self):
        output = self.wrapped('{"methods": {\n\n[...]\n\nread spill file for more')
        result = probe.metrics([{'name':f'mcp__{NAME}__api', 'arguments':{},
                                 'output':output, 'status':'completed'}], NAME)
        self.assertEqual(len(result['issues']), 1)
        self.assertIn('invalid_output', result['issues'][0])
        for terminal in ({'stopReason':'max_tokens'}, {'stopReason':'end_turn', 'error':'failure'}):
            with self.assertRaises(AssertionError): probe.check_terminal('dsh', terminal, 0)
        with self.assertRaises(AssertionError): probe.check_terminal('dsh', {'stopReason':'end_turn'}, 1)


if __name__ == '__main__':
    unittest.main()
