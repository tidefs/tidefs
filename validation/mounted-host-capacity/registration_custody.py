# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""TIO5 registration custody fixture; disposable Linux guest with no active TideFS."""

import argparse
import array
import contextlib
import errno
import fcntl
import os
from pathlib import Path
import shutil
import signal
import socket
import stat
import struct
import subprocess
import sys
import time

DIRECTORY = Path('/run/tidefs/host-io')
ADDRESS = DIRECTORY / 'register'
REFUSED = b'\xff'


def require(condition, reason):
    if not condition:
        raise RuntimeError(reason)


def waiting(probe):
    deadline = time.monotonic() + 5
    while True:
        value = probe()
        if value:
            return value
        require(time.monotonic() < deadline, 'registration custody probe timed out')
        time.sleep(0.02)


def connect():
    conn = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    conn.settimeout(3)
    try:
        conn.connect(str(ADDRESS))
    except BaseException:
        conn.close()
        raise
    return conn


def peer(conn):
    pid, uid, _ = struct.unpack('=iII', conn.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12))
    require(uid == 0, 'unexpected registration UID')
    return pid


@contextlib.contextmanager
def provider(cli):
    process = subprocess.Popen(['tidefs-io'], executable=cli, stdin=subprocess.DEVNULL)
    try:
        def ready():
            require(process.poll() is None, 'provider exited before admission')
            try:
                with connect() as conn:
                    return peer(conn) == process.pid
            except OSError as error:
                if error.errno in (errno.ENOENT, errno.ECONNREFUSED):
                    return False
                raise
        waiting(ready)
        yield process
    finally:
        if process.poll() is None:
            process.kill()
        process.wait(timeout=5)


def register(process, width, admitted, stack):
    # The fixture owns successful descriptors through the caller's stack.
    # Refusals must not carry even a first endpoint.
    with connect() as conn:
        require(peer(conn) == process.pid, 'wrong registration provider')
        mask = [0xf0 | width, 40, 48, 8, 16, 178, 6, 1, 138, 6, 2, 66]
        conn.sendall(b'TIO5' + bytes(mask))
        lanes = [lane for lane in range(7) for _ in range(width if lane in (0, 1, 2) else 1)]
        bank = []
        for lane in lanes:
            reply, ancillary, flags, _ = conn.recvmsg(1, socket.CMSG_SPACE(16), socket.MSG_CMSG_CLOEXEC)
            rights = []
            for level, kind, value in ancillary:
                require((level, kind) == (socket.SOL_SOCKET, socket.SCM_RIGHTS), 'unexpected ancillary record')
                decoded = array.array('i', value)
                for fd in decoded:
                    stack.callback(os.close, fd)
                    rights.append(fd)
            require(not flags & socket.MSG_CTRUNC, 'incomplete descriptor reception')
            if not admitted:
                require(not bank and reply == REFUSED and not rights and conn.recv(1) == b'',
                        'expected a complete initial refusal with no rights')
                return []
            require(reply == bytes([lane]), 'wrong endpoint lane')
            require(len(rights) == (1 if lane != 6 else (3 if width <= 5 else 4)), 'wrong final grant width')
            require(stat.S_ISSOCK(os.fstat(rights[0]).st_mode), 'first right is not a socket')
            bank.extend(rights[1:])
        keys = {(os.fstat(fd).st_dev, os.fstat(fd).st_ino) for fd in bank}
        require(len(keys) == len(bank), 'capacity descriptors alias')
        paths = [path for path in DIRECTORY.glob('return-*')
                 if (path.stat().st_dev, path.stat().st_ino) in keys]
        require(len(paths) == len(keys), 'capacity descriptions did not come from the provider bank')
        return paths


def locks_held(paths):
    for path in paths:
        with path.open('rb') as slot:
            try:
                fcntl.flock(slot, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError:
                continue
            return False
    return True


def locks_free(paths):
    with contextlib.ExitStack() as stack:
        for path in paths:
            slot = stack.enter_context(path.open('rb'))
            try:
                fcntl.flock(slot, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError:
                return False
    return True


def exercise(cli, width):
    policy = DIRECTORY / 'transient-mib'
    policy.write_text('128\n' if width <= 5 else '192\n')
    policy.chmod(0o600)

    # Kill the actual provider with the old owner descriptions live. The
    # replacement's first complete refusal proves it did not reuse them.
    with contextlib.ExitStack() as owner:
        with provider(cli) as first:
            paths = register(first, width, True, owner)
            with contextlib.ExitStack() as refused:
                register(first, width, False, refused)
        require(locks_held(paths), 'provider death released an owner-held description')
        with provider(cli) as replacement:
            with contextlib.ExitStack() as refused:
                register(replacement, width, False, refused)
            owner.close()
            waiting(lambda: locks_free(paths))
            with contextlib.ExitStack() as newcomer:
                register(replacement, width, True, newcomer)

    # Freeze the provider only after it has published the first roster.
    # Dropping the owner while frozen leaves the provider descriptions
    # observable before its workers retire the disconnected rows.
    with provider(cli) as current:
        with contextlib.ExitStack() as owner:
            paths = register(current, width, True, owner)
            with contextlib.ExitStack() as refused:
                register(current, width, False, refused)
            os.kill(current.pid, signal.SIGSTOP)
            _, status = os.waitpid(current.pid, os.WUNTRACED)
            require(os.WIFSTOPPED(status), 'provider did not stop')
        require(locks_held(paths), 'owner close released provider-held descriptions')
        os.kill(current.pid, signal.SIGCONT)
        waiting(lambda: locks_free(paths))
        with contextlib.ExitStack() as newcomer:
            register(current, width, True, newcomer)


def main():
    args = argparse.ArgumentParser(description=__doc__)
    args.add_argument('--ctl', type=Path, required=True)
    cli = args.parse_args().ctl.resolve(strict=True)
    require(sys.platform == 'linux' and os.geteuid() == 0, 'requires a disposable root Linux guest')
    # Never replace, clean or stop a pre-existing runtime directory.
    DIRECTORY.mkdir(mode=0o700, parents=True, exist_ok=False)
    try:
        for width in (5, 6):
            exercise(cli, width)
            print(f'TIO5 width {width}: refusal and both last-description orders held')
    finally:
        shutil.rmtree(DIRECTORY)


if __name__ == '__main__':
    main()
