# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Open raw frame ports with CAP_NET_RAW, then seal the process."""

import ctypes as c
import os

from packet import open_packet


CAP_VERSION = 0x20080522
CAP_NET_RAW = 13
PR_SET_NO_NEW_PRIVS = 38
PR_GET_NO_NEW_PRIVS = 39
PR_CAP_AMBIENT = 47
PR_CAP_AMBIENT_CLEAR_ALL = 4


class Header(c.Structure):
    _fields_ = [('version', c.c_uint32), ('pid', c.c_int)]


class Caps(c.Structure):
    _fields_ = [(name, c.c_uint32) for name in ('effective', 'permitted', 'inheritable')]


def checked(result):
    if result < 0:
        code = c.get_errno()
        raise OSError(code, os.strerror(code))
    return result


def prctl(libc, command, argument=0):
    return checked(libc.prctl(command, c.c_ulong(argument), c.c_ulong(0), c.c_ulong(0), c.c_ulong(0)))


def names(config):
    ports = [config[side] for side in ('block', 'file')]
    interfaces = [port.get('frame_interface') for port in ports]
    if (any(not isinstance(name, str) or not name or len(name.encode()) > 15 or '\0' in name
            for name in interfaces) or interfaces[0] == interfaces[1]
            or any('frame_fd' in port or 'frame_tap' in port for port in ports)):
        raise ValueError('expected two distinct configured Ethernet interfaces without frame descriptors')
    return ports, interfaces


def open_then_drop(stack, config):
    ports, interfaces = names(config)
    if 0 in os.getresuid():
        raise ValueError('raw port startup requires an unprivileged service account')
    libc = c.CDLL(None, use_errno=True)
    header = Header(CAP_VERSION, 0)
    caps = (Caps * 2)()
    checked(libc.capget(c.byref(header), caps))
    allowed = 1 << CAP_NET_RAW
    if any(getattr(word, name) & ~(allowed if i == 0 else 0)
           for i, word in enumerate(caps) for name, _ in Caps._fields_):
        raise ValueError('raw port startup accepts only CAP_NET_RAW')
    prctl(libc, PR_SET_NO_NEW_PRIVS, 1)
    frames = [open_packet(stack, name) for name in interfaces]
    prctl(libc, PR_CAP_AMBIENT, PR_CAP_AMBIENT_CLEAR_ALL)
    checked(libc.capset(c.byref(header), (Caps * 2)()))
    checked(libc.capget(c.byref(header), caps))
    if any(bytes(caps)) or prctl(libc, PR_GET_NO_NEW_PRIVS) != 1:
        raise OSError('could not seal raw port startup')
    for port, frame in zip(ports, frames, strict=True):
        port['frame_fd'] = frame.fileno()
