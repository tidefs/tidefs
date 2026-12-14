#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Probe a disposable per-use pipe into a broker-private input buffer."""

import argparse
from array import array
import enum
import errno
import fcntl
import json
import os
import socket
import sys
import termios


class State(enum.Enum):
    Pending = 'pending'
    Exact = 'exact'
    Short = 'short'
    Long = 'long'


class Input:
    """One read end and a private destination the caller keeps alive."""

    def __init__(self, fd, destination):
        os.set_blocking(fd, False)
        self.fd = fd
        self.destination = memoryview(destination)
        self.used = 0
        self.state = State.Pending

    def close(self):
        if self.fd is not None:
            os.close(self.fd)
            self.fd = None

    def poll(self):
        if self.fd is None:
            raise RuntimeError('input reader is retired')
        try:
            if self.used < len(self.destination):
                count = os.readv(self.fd, [self.destination[self.used:]])
                self.used += count
                if not count:
                    self.state = State.Short
            else:
                self.state = State.Long if os.read(self.fd, 1) else State.Exact
        except BlockingIOError:
            pass
        if self.state is not State.Pending:
            self.close()
        return self.state


def probe_capacity():
    """A writable endpoint is not a read-only view of the capacity setting."""
    reader, writer = os.pipe()
    try:
        page = os.sysconf('SC_PAGESIZE')
        original = fcntl.fcntl(reader, fcntl.F_GETPIPE_SZ)
        small = fcntl.fcntl(reader, fcntl.F_SETPIPE_SZ, page)
        observed_by_writer = fcntl.fcntl(writer, fcntl.F_GETPIPE_SZ)
        if not (small == observed_by_writer == page):
            raise RuntimeError('one-page read-side setting not visible to writer')
        # Change only this anonymous pipe. The guest can refuse expansion
        # under its existing per-user quota or configured maximum.
        try:
            changed = fcntl.fcntl(writer, fcntl.F_SETPIPE_SZ, 2 * page)
        except PermissionError as error:
            observed = fcntl.fcntl(reader, fcntl.F_GETPIPE_SZ)
            if observed != small:
                raise RuntimeError('failed resize changed pipe capacity') from error
            return dict(original=original, initial=small, writer_resize_errno=error.errno,
                        result='guest-policy-denied-resize')
        observed = fcntl.fcntl(reader, fcntl.F_GETPIPE_SZ)
        if not (changed == observed and observed > small):
            raise RuntimeError('writer-side setting did not change read-side capacity')
        os.set_blocking(writer, False)
        sent = os.write(writer, b'P' * observed)
        if sent <= small:
            raise RuntimeError('expanded pipe did not hold more than the original budget')
        return dict(original=original, initial=small, after=observed, accepted=sent,
                    result='writer-expanded-capacity')
    finally:
        os.close(writer)
        os.close(reader)


def probe_retirement():
    """Closing the reader isolates the input without proving memory release."""
    reader, writer = os.pipe()
    try:
        marker = b'retired input'
        if os.write(writer, marker) != len(marker):
            raise RuntimeError('short write to fresh pipe')
        os.close(reader)
        reader = None
        try:
            os.write(writer, b'!')
        except BrokenPipeError as error:
            if error.errno != errno.EPIPE:
                raise
        else:
            raise RuntimeError('old writer still accepted input')
        queued = array('i', [0])
        fcntl.ioctl(writer, termios.FIONREAD, queued, True)
        if queued[0] != len(marker):
            raise RuntimeError(f'expected queued bytes after read-side close, got {queued[0]}')
        return dict(retired_write_errno=errno.EPIPE, retained_bytes=queued[0])
    finally:
        os.close(writer)
        if reader is not None:
            os.close(reader)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--disposable-host', required=True)
    args = parser.parse_args()
    if sys.platform != 'linux' or socket.gethostname() != args.disposable_host:
        parser.error('requires the named disposable Linux guest')
    print(json.dumps(dict(capacity=probe_capacity(), retirement=probe_retirement()), sort_keys=True), flush=True)


if __name__ == '__main__':
    main()
