# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Whole TideFS Ethernet frames on a dedicated Linux interface."""

import socket


ETHERTYPE = 0x88b5
SOL_PACKET = 263
PACKET_VNET_HDR = 15
PACKET_IGNORE_OUTGOING = 23
ARPHRD_ETHER = 1


def open_packet(stack, name, protocol=ETHERTYPE, ignore_outgoing=True):
    frame = stack.enter_context(socket.socket(socket.AF_PACKET, socket.SOCK_RAW, 0))
    frame.setsockopt(SOL_PACKET, PACKET_IGNORE_OUTGOING, int(ignore_outgoing))
    if name is not None:
        frame.bind((name, protocol))
    return frame


def bound_packet(frame, name, mac):
    if (frame.family, frame.type) != (socket.AF_PACKET, socket.SOCK_RAW):
        return False
    observed, protocol, _, hardware, address = frame.getsockname()
    return (bool(observed) and observed == name and protocol == ETHERTYPE
            and hardware == ARPHRD_ETHER and address == mac
            and frame.getsockopt(SOL_PACKET, PACKET_VNET_HDR) == 0
            and frame.getsockopt(SOL_PACKET, PACKET_IGNORE_OUTGOING) == 1)
