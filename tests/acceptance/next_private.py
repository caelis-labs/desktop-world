"""Check supervisor directories without changing an existing user's permissions."""
import os
import stat


def private_directory(path):
    try:
        info = path.lstat()
    except OSError:
        return False
    if not stat.S_ISDIR(info.st_mode):
        return False
    if os.name != 'nt':
        return not info.st_mode & 0o077
    if info.st_file_attributes & stat.FILE_ATTRIBUTE_REPARSE_POINT:
        return False
    return _windows_private(path)


def _windows_private(path):
    """Only the current user, LocalSystem and Administrators may have grants."""
    import ctypes as c

    security = c.WinDLL('advapi32')
    kernel = c.WinDLL('kernel32')
    pointer = c.c_void_p
    owner, acl, descriptor = pointer(), pointer(), pointer()
    # SE_FILE_OBJECT, OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION.
    if security.GetNamedSecurityInfoW(str(path), 1, 5, c.byref(owner), None,
                                      c.byref(acl), None, c.byref(descriptor)):
        return False
    try:
        return _trusted_acl(security, owner, acl)
    finally:
        kernel.LocalFree(descriptor)


def _trusted_acl(security, owner, acl):
    import ctypes as c
    from ctypes.wintypes import DWORD, HANDLE, WORD

    pointer = c.c_void_p
    if not owner or not acl or not security.IsValidAcl(acl):
        return False
    # GetCurrentProcessToken() is a pseudo-handle. TOKEN_USER starts
    # with the user's SID pointer, backed by the same result buffer.
    size = DWORD()
    token = HANDLE(-4)
    security.GetTokenInformation(token, 1, None, 0, c.byref(size))
    user = c.create_string_buffer(size.value)
    if not security.GetTokenInformation(token, 1, user, size, c.byref(size)):
        return False
    current = pointer.from_buffer(user)

    def trusted(sid):
        return (security.EqualSid(sid, current) or security.IsWellKnownSid(sid, 22)
                or security.IsWellKnownSid(sid, 26))

    if not trusted(owner):
        return False
    # ACL.AceCount follows the revision, reserved byte and WORD size.
    count = WORD.from_address(acl.value + 4).value
    for index in range(count):
        ace = pointer()
        if not security.GetAce(acl, index, c.byref(ace)):
            return False
        kind = c.c_ubyte.from_address(ace.value).value
        if kind == 1:  # ACCESS_DENIED_ACE cannot expand permissions.
            continue
        # ACCESS_ALLOWED_ACE.SidStart follows ACE_HEADER and ACCESS_MASK.
        # Reject unfamiliar grants, including object and callback ACEs.
        if kind != 0 or not trusted(pointer(ace.value + 8)):
            return False
    return True
