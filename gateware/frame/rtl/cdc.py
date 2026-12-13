# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Synchronize a level or independent slot toggles, not a binary word."""

from migen import If, Signal


def synchronize(module, bits, domain, reset):
    attrs = {('ASYNC_REG', 'TRUE'), ('SHREG_EXTRACT', 'NO')}
    first, second = Signal(len(bits), attr=attrs), Signal(len(bits), attr=attrs)
    clock = getattr(module.sync, domain)
    clock += If(reset, first.eq(0), second.eq(0)).Else(first.eq(bits), second.eq(first))
    return second
