"""Offline supervisor storage checks. No changes to existing directory ACLs."""
import os
from pathlib import Path
import tempfile
import unittest

import next_private as private


class PrivateDirectoryTests(unittest.TestCase):
    def test_reject_missing_paths_and_regular_files(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / 'file'
            self.assertFalse(private.private_directory(path))
            path.touch()
            self.assertFalse(private.private_directory(path))

    @unittest.skipUnless(os.name == 'posix', 'POSIX mode bits')
    def test_posix_rejects_group_access_and_links(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            child = root / 'private'
            child.mkdir(mode=0o700)
            self.assertTrue(private.private_directory(child))
            link = root / 'link'
            link.symlink_to(child)
            self.assertFalse(private.private_directory(link))
            child.chmod(0o750)
            self.assertFalse(private.private_directory(child))

    @unittest.skipUnless(os.name == 'nt', 'Windows security descriptors')
    def test_windows_rejects_other_users_and_inherited_grants(self):
        import ctypes as c
        security = c.WinDLL('advapi32')
        kernel = c.WinDLL('kernel32')
        for sddl, expected in [
            ('O:SYD:(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)', True),
            ('O:WDD:(A;;FA;;;SY)', False),
            ('O:SYD:(A;;FR;;;WD)', False),
            ('O:SYD:(A;;FA;;;SY)(A;OICIID;FR;;;BU)', False),
            ('O:SYD:NO_ACCESS_CONTROL', False),
        ]:
            with self.subTest(sddl=sddl):
                descriptor, owner, acl = c.c_void_p(), c.c_void_p(), c.c_void_p()
                present, defaulted = c.c_int(), c.c_int()
                self.assertTrue(security.ConvertStringSecurityDescriptorToSecurityDescriptorW(
                    sddl, 1, c.byref(descriptor), None))
                try:
                    self.assertTrue(security.GetSecurityDescriptorOwner(descriptor, c.byref(owner), c.byref(defaulted)))
                    self.assertTrue(security.GetSecurityDescriptorDacl(
                        descriptor, c.byref(present), c.byref(acl), c.byref(defaulted)))
                    self.assertEqual(private._trusted_acl(security, owner, acl), expected)
                finally:
                    kernel.LocalFree(descriptor)
