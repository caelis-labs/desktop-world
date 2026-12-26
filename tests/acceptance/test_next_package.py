"""Pure stage and supervisor checks. The staged dummy must never execute."""
from pathlib import Path
import os
import tempfile
import unittest
from unittest.mock import Mock

import next_package as package


@unittest.skipUnless(os.name == 'posix', 'POSIX file tests')
class StageTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.binary = self.root / 'dummy'
        self.binary.write_bytes(b'not runnable\n')
        self.binary.chmod(0o700)
        self.old = package.ROOT / package.SKILL
        self.before = self.old.read_bytes()
        self.log = (self.root / 'stage.log').open('wb')
        self.addCleanup(self.log.close)
        self.expected = package.assemble(self.root, self.binary, self.log, self.old)
        self.stage = self.root / 'stage'

    def test_exact_positive_and_isolated_negative_in_same_run(self):
        callback = Mock(return_value='accepted')
        self.assertEqual(package.admit(self.stage, self.expected, callback), 'accepted')
        callback.assert_called_once_with(self.stage / package.EXECUTABLE)
        measurement = package.reject_old(self.root, self.expected)
        self.assertTrue(measurement['rejected_before_exec'])
        self.assertEqual(measurement['code'], 'incompatible_skill')
        self.assertEqual(measurement['exec_calls'], 0)
        self.assertNotEqual(measurement['incompatible_skill_sha256'], measurement['skill_sha256'])
        self.assertEqual(measurement['executable_sha256'], package.fingerprint(self.binary))
        self.assertEqual(self.before, self.old.read_bytes())
        self.assertIn('Local validation only', (self.stage / package.SKILL).read_text())
        for name, source in package.EXTRAS.items():
            self.assertIn((package.ROOT / 'docs' / source).read_text(),
                          (self.stage / 'skills/dtw' / name).read_text())
        with self.assertRaises(FileExistsError):
            package.assemble(self.root, self.binary, self.log, self.old)

    def test_any_mixed_file_blocks_launch(self):
        callback = Mock()
        for key in [*package.BOUND, 'mcp.json', 'build-info.json', 'unexpected']:
            with self.subTest(key=key):
                path = self.stage / key
                original = path.read_bytes() if path.exists() else None
                path.write_bytes(b'changed')
                with self.assertRaises(package.IncompatiblePackage):
                    package.admit(self.stage, self.expected, callback)
                if original is None:
                    path.unlink()
                else:
                    path.write_bytes(original)
        callback.assert_not_called()

    def test_matching_content_via_symlink_is_rejected(self):
        binary = self.stage / package.EXECUTABLE
        binary.unlink()
        binary.symlink_to(self.binary)
        callback = Mock()
        with self.assertRaises(package.IncompatiblePackage):
            package.admit(self.stage, self.expected, callback)
        callback.assert_not_called()

    def test_mismatch_control_cannot_pass_with_damaged_binary(self):
        (self.root / 'mismatched' / package.EXECUTABLE).write_bytes(b'changed')
        with self.assertRaises(AssertionError):
            package.reject_old(self.root, self.expected)
