"""Local, supervised validation package. Never modifies release Skill files.

The supervisor holds the expected file list independently. Comparing a
self-reported version or an in-package checksum alone cannot detect a mixed
installation. Byte checks here assume a private, non-concurrently-writable
directory. They do not establish signing, provenance or provider readiness.
"""
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys

from app_client import require
from next_matrix import SKILL_FILES, fingerprint


ROOT = Path(__file__).resolve().parents[2]
EXECUTABLE = 'bin/dtw.exe' if os.name == 'nt' else 'bin/dtw'
SKILL = 'skills/dtw/SKILL.md'
BOUND = (EXECUTABLE, *('skills/dtw/' + name for name in SKILL_FILES.values()))
REFUSAL = 'incompatible_skill'


class IncompatiblePackage(ValueError):
    """An observed file set cannot be paired with the approved build."""


def inventory(root):
    if root.is_symlink() or not root.is_dir():
        raise IncompatiblePackage('invalid package root')
    files = {}
    for entry in sorted(root.rglob('*')):
        if entry.is_symlink() or not (entry.is_dir() or entry.is_file()):
            raise IncompatiblePackage('unsupported package entry')
        if entry.is_file():
            files[entry.relative_to(root).as_posix()] = fingerprint(entry)
    return files


def admit(root, expected, open_client):
    """Only the externally retained manifest may authorize process creation."""
    actual = inventory(root)
    if (not all(key in expected for key in BOUND) or actual != expected
            or not os.access(root / EXECUTABLE, os.X_OK)):
        raise IncompatiblePackage('package bytes or executable access changed')
    return open_client(root / EXECUTABLE)


def assemble(root, binary, log, old_skill):
    stage = root / 'stage'
    if stage.exists() or stage.is_symlink():
        raise FileExistsError('expected a new stage')
    approved = fingerprint(binary)
    subprocess.run([sys.executable, str(ROOT / 'scripts/stage-agent-plugin.py'),
                    '--binary', str(binary), '--output', str(stage)],
                   cwd=ROOT, check=True, timeout=150, stdout=log, stderr=subprocess.STDOUT)
    base = inventory(stage)
    metadata = json.loads((stage / 'build-info.json').read_text(encoding='utf-8'))
    require(base[EXECUTABLE] == metadata['binary_sha256'] == approved
            and metadata['binary'] == EXECUTABLE
            and metadata['distribution'] == 'local-development-stage', 'unexpected local package')
    for key in BOUND[1:]:
        require(base[key] == fingerprint(ROOT / key), 'unexpected source Skill')
    # Exercise the production stage verbatim. Only the isolated negative
    # control below may replace one file.
    expected = base
    require(fingerprint(old_skill) != expected[SKILL], 'negative control must be a different Skill')
    with (root / 'expected.json').open('x', encoding='utf-8') as stream:
        json.dump(expected, stream, sort_keys=True, indent=2)
        stream.write('\n')
    old = root / 'mismatched'
    shutil.copytree(stage, old)
    shutil.copyfile(old_skill, old / SKILL)
    require(inventory(old) == dict(expected, **{SKILL: fingerprint(old_skill)}),
            'negative control must differ only in the Skill')
    return expected


def installation(files):
    return {'executable_sha256': files[EXECUTABLE],
            **{key: files['skills/dtw/' + name] for key, name in SKILL_FILES.items()}}


def reject_old(root, expected):
    """Standard client negative control, without spawning a server."""
    old = root / 'mismatched'
    observed = inventory(old)
    require(observed.get(SKILL) and observed[SKILL] != expected[SKILL]
            and observed == dict(expected, **{SKILL: observed[SKILL]}),
            'missing isolated Skill mismatch')

    def unexpected(_):
        raise AssertionError('mixed installation reached the process launcher')

    try:
        admit(old, expected, unexpected)
    except IncompatiblePackage:
        return dict(installation(expected),
                    incompatible_skill_sha256=observed[SKILL], rejected_before_exec=True,
                    code=REFUSAL, exec_calls=0)
    raise AssertionError('unexpected package approval')
