# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
import os
from pathlib import Path
import subprocess as sp


def elf_runtime_paths(cli):
    # The kernel uses the interpreter in PT_INTERP, not the default loader
    # chosen by the host's ldd. Nix outputs encode an absolute store path.
    env = {key: value for key, value in os.environ.items() if not key.startswith('LD_')}
    env['LC_ALL'] = 'C'
    headers = sp.check_output(['readelf', '-lW', cli], text=True, env=env)
    prefix = '[Requesting program interpreter: '
    candidates = [line.strip().removeprefix(prefix).removesuffix(']')
                  for line in headers.splitlines() if line.strip().startswith(prefix)]
    if not candidates and not any(line.split()[:1] == ['INTERP'] for line in headers.splitlines()):
        return []
    if len(candidates) != 1 or not Path(candidates[0]).is_absolute():
        raise RuntimeError('invalid executable interpreter')
    loader = Path(candidates[0])
    paths = {loader}
    listing = sp.check_output([loader, '--list', cli], text=True, env=env)
    for line in listing.splitlines():
        if 'not found' in line:
            raise RuntimeError(line)
        resolved = line.rsplit('=>', 1)[-1].strip().rsplit(' (', 1)[0]
        if resolved.startswith('/'):
            paths.add(Path(resolved))
    return sorted(paths)
