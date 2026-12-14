#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check custody before a trusted offer reaches the broker's receive call."""

import argparse
from array import array
from contextlib import contextmanager
import errno
import fcntl
import json
import os
import pathlib
import select
import signal
import socket
import subprocess as sp
import sys
import tempfile
import time

WIDTH = 256 * 1024
TIMEOUT = 4
TOKEN = b'offer smoke test'


def require(condition, detail):
    if not condition:
        raise RuntimeError(detail)


@contextmanager
def payload(path, sealed):
    if sealed:
        flags = os.MFD_CLOEXEC | os.MFD_ALLOW_SEALING
        fd = os.memfd_create('tidefs-queued-custody-probe', flags)
    else:
        fd = os.open(path, os.O_CREAT | os.O_EXCL | os.O_RDWR, 0o600)
    try:
        if not sealed:
            os.unlink(path)
        require(os.write(fd, b'W' * WIDTH) == WIDTH, 'short body preparation')
        if sealed:
            seals = fcntl.F_SEAL_WRITE | fcntl.F_SEAL_GROW | fcntl.F_SEAL_SHRINK | fcntl.F_SEAL_SEAL
            fcntl.fcntl(fd, fcntl.F_ADD_SEALS, seals)
        yield fd
    finally:
        os.close(fd)


def sender(fd, directory, sealed):
    with socket.socket(fileno=fd) as channel, (directory / 'record').open('rb') as guard:
        channel.settimeout(TIMEOUT)
        fcntl.flock(guard, fcntl.LOCK_SH | fcntl.LOCK_NB)
        with payload(directory / 'body', sealed) as body, (directory / 'member').open('rb') as member:
            files = array('i', [member.fileno(), guard.fileno(), body])
            require(channel.sendmsg([TOKEN], [(socket.SOL_SOCKET, socket.SCM_RIGHTS, files)]) == len(TOKEN),
                    'short body offer')
        # Do not unlock explicitly: the receiver will hold the same open
        # description after this process exits. No provider has started.
        sys.stdout.buffer.write(b'Q')
        sys.stdout.buffer.flush()
        require(sys.stdin.buffer.read(1) == b'', 'unexpected fixture input')


def locked(fd):
    try:
        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except OSError as error:
        if error.errno in (errno.EAGAIN, errno.EWOULDBLOCK):
            return True
        raise
    fcntl.flock(fd, fcntl.LOCK_UN)
    return False


def settle(fd):
    end = time.monotonic() + TIMEOUT
    while locked(fd):
        require(time.monotonic() < end, 'old import description did not release')
        time.sleep(0.005)


@contextmanager
def receive_offer(channel):
    files = array('i')
    data, messages, flags, _ = channel.recvmsg(len(TOKEN), socket.CMSG_SPACE(3 * files.itemsize),
                                                getattr(socket, 'MSG_CMSG_CLOEXEC', 0))
    try:
        for level, kind, message in messages:
            if (level, kind) == (socket.SOL_SOCKET, socket.SCM_RIGHTS):
                files.frombytes(message[:len(message) // files.itemsize * files.itemsize])
        require(data == TOKEN and len(messages) == 1 and len(files) == 3
                and not flags & (socket.MSG_TRUNC | socket.MSG_CTRUNC), 'inexact queued offer')
        yield files
    finally:
        for fd in files:
            os.close(fd)


def probe(mode, kind, sealed):
    require(mode in ('receive', 'discard'), 'unknown probe mode')
    with tempfile.TemporaryDirectory(prefix='tidefs-offer-') as name:
        directory = pathlib.Path(name)
        (directory / 'record').write_bytes(b'exact import record')
        (directory / 'member').write_bytes(b'disposable member')
        receiver, outbound = socket.socketpair(socket.AF_UNIX, kind)
        with receiver, outbound, (directory / 'record').open('rb') as takeover:
            receiver.settimeout(TIMEOUT)
            with sp.Popen([sys.executable, str(pathlib.Path(__file__).resolve()), '--sender',
                           str(outbound.fileno()), name, str(int(sealed))],
                          pass_fds=(outbound.fileno(),), stdin=sp.PIPE, stdout=sp.PIPE) as child:
                outbound.close()
                try:
                    ready, _, _ = select.select([child.stdout], [], [], TIMEOUT)
                    require(ready and os.read(child.stdout.fileno(), 1) == b'Q', 'sender did not queue its offer')
                    require(locked(takeover), 'sender did not hold import custody')
                    child.kill()
                    require(child.wait(timeout=TIMEOUT) == -signal.SIGKILL, 'sender did not die at the cut')
                finally:
                    if child.poll() is None:
                        child.kill()
                    child.wait(timeout=TIMEOUT)
            require(locked(takeover), 'takeover passed while the socket still holds the old offer')
            if mode == 'receive':
                with receive_offer(receiver) as (member, record, body):
                    require(os.fstat(record).st_ino == os.fstat(takeover.fileno()).st_ino,
                            'queued custody is not the import record')
                    require(os.pread(member, 32, 0) == b'disposable member', 'wrong member')
                    require(os.pread(body, WIDTH, 0) == b'W' * WIDTH, 'wrong body')
                    require(locked(takeover), 'receive made the old custody disappear')
            receiver.close()
            settle(takeover)
    return dict(mode=mode, surviving_queue_after_sender_death=True, takeover_after_release=True,
                checked_body_bytes=WIDTH if mode == 'receive' else 0)


def busy_probe(kind, sealed, early):
    """Check the exact reply boundary with the normal sender's copies gone."""
    with tempfile.TemporaryDirectory(prefix='tidefs-busy-') as name:
        directory = pathlib.Path(name)
        record = directory / 'record'
        record.touch()
        (directory / 'member').touch()
        broker, submitter = socket.socketpair(socket.AF_UNIX, kind)
        with broker, submitter, record.open('rb') as takeover:
            broker.settimeout(TIMEOUT)
            submitter.settimeout(TIMEOUT)
            with record.open('rb') as guard, (directory / 'member').open('rb') as member, \
                    payload(directory / 'body', sealed) as body:
                fcntl.flock(guard, fcntl.LOCK_SH | fcntl.LOCK_NB)
                files = array('i', [member.fileno(), guard.fileno(), body])
                require(submitter.sendmsg([TOKEN], [(socket.SOL_SOCKET, socket.SCM_RIGHTS, files)]) == len(TOKEN),
                        'short offer before Busy')
            with receive_offer(broker), record.open('rb') as custody:
                fcntl.flock(custody, fcntl.LOCK_SH | fcntl.LOCK_NB)
                require(locked(takeover), 'broker never held import custody')
                if early:
                    broker.sendall(b'B')
                    require(submitter.recv(1) == b'B', 'missing early Busy')
                    require(locked(takeover), 'early Busy did not leave custody outstanding')
            if not early:
                # The sender could now prepare another offer without the
                # broker holding a second lodged copy of the rejected one.
                broker.sendall(b'B')
                require(submitter.recv(1) == b'B', 'missing Busy after release')
                require(not locked(takeover), 'Busy preceded receipt-side release')
            settle(takeover)
    return dict(mode='busy-before-release' if early else 'busy-after-release', locked_at_reply=early)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--disposable-host', required=True)
    args = parser.parse_args()
    if sys.platform != 'linux' or socket.gethostname() != args.disposable_host:
        parser.error('requires the named disposable Linux guest')
    for mode in ('receive', 'discard'):
        print(json.dumps(probe(mode, socket.SOCK_SEQPACKET, sealed=True), sort_keys=True), flush=True)
    for early in (True, False):
        print(json.dumps(busy_probe(socket.SOCK_SEQPACKET, sealed=True, early=early), sort_keys=True), flush=True)


if __name__ == '__main__':
    if len(sys.argv) == 5 and sys.argv[1] == '--sender':
        sender(int(sys.argv[2]), pathlib.Path(sys.argv[3]), sys.argv[4] == '1')
    else:
        main()
