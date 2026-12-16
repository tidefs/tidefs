#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Exercise installed three-voter admission and cold restart on real members."""
import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, contextmanager
import ctypes
import errno
import fcntl
import json
import os
import pwd
import re
from pathlib import Path
from queue import Empty, Queue
import runpy
import shutil
import signal
import socket
import struct
import subprocess as sp
import sys
import tempfile
import time
from threading import Event

from machine import (BLOCK, LABEL_AREA, allocator_frontier, applied_position,
                     committed_edits, filesystem_decisions, journal_commands, journal_edits,
                     root_generation, root_slots, windows)
from reply_cut import (EDIT, OBSERVE, RETURN_REPLIES, DelayedReply, DirectGrantReply, EditConnectCut, EditGate,
                       HeldReply, ObservationStreams, PausedReply, QueueReply, relays)
from mixed_cell import MixedCell, require_errno
from seed import DATA, FS, POOL, Lab, durable, fingerprint, require

SLOTS = (1, 2, 3)
ADDRS = [f'127.0.0.1:{port}' for port in (17651, 17652, 17653)]


def wait_for(test, reason, seconds=12, interval=.05):
    until = time.monotonic() + seconds
    while not test():
        require(time.monotonic() < until, reason)
        time.sleep(interval)


def check_retry_commands(path, expected):
    # An election can append a blank entry, not a second command. Compare
    # terms, indexes and payloads, including any not-yet-committed tail.
    require(tuple(journal_commands(path, committed_only=True)) == expected,
            f'{path}: committed commands changed during recovery')
    require(tuple(journal_commands(path, committed_only=False)) == expected,
            f'{path}: unexpected uncommitted command during recovery')


def common_leader(records):
    vote = records[0]['vote']
    term = vote['leader_id']['term']
    if vote['committed'] and all(r['vote'] == vote and r['committed']['leader_id'] == term
                                 for r in records):
        return vote['leader_id']['voted_for'], term
    return None


def capacity_index(slot, commit, term):
    require(commit['leader_id'] == term,
            f"voter {slot}: capacity term changed from {term} to {commit['leader_id']} "
            f"at index {commit['index']}")
    return commit['index']


def syncfs(fd):
    if ctypes.CDLL(None, use_errno=True).syncfs(fd) != 0:
        err = ctypes.get_errno()
        raise OSError(err, os.strerror(err))


def flagged_rename(fd, source, target, flags):
    renameat2 = ctypes.CDLL(None, use_errno=True).renameat2
    renameat2.argtypes = (ctypes.c_int, ctypes.c_char_p, ctypes.c_int, ctypes.c_char_p, ctypes.c_uint)
    renameat2.restype = ctypes.c_int
    if renameat2(fd, source, fd, target, flags) != 0:
        err = ctypes.get_errno()
        raise OSError(err, os.strerror(err))


def retained_names(fd):
    # fdopendir can stat the root first. Issue GETDENTS directly to test
    # READDIR without the root attribute recheck.
    read = ctypes.CDLL(None, use_errno=True).getdents64
    read.argtypes = (ctypes.c_int, ctypes.c_void_p, ctypes.c_size_t)
    read.restype = ctypes.c_ssize_t
    os.lseek(fd, 0, os.SEEK_SET)
    buf = ctypes.create_string_buffer(4096)
    size = read(fd, buf, len(buf))
    if size < 0:
        code = ctypes.get_errno()
        raise OSError(code, os.strerror(code))
    os.lseek(fd, 0, os.SEEK_SET)
    names = []
    at = 0
    while at < size:
        require(size - at >= 20, 'truncated getdents64 record')
        length = struct.unpack_from('=H', buf, at + 16)[0]
        require(19 < length <= size - at, 'invalid getdents64 record')
        name = os.fsdecode(buf[at + 19:at + length].split(b'\0', 1)[0])
        if name not in ('.', '..'):
            names.append(name)
        at += length
    return names


def sync_writes(fd, first, count, *, measure=False, traces=()):
    # Keep member and journal checks outside the timed interval. Measure
    # the same final writes regardless of when the voter stopped.
    samples = []
    start = time.monotonic_ns()
    for i in range(first, first + count):
        patch = (i + 1).to_bytes(4, 'little') + b'QA'
        t0 = time.monotonic_ns()
        written = os.pwrite(fd, patch, 7)
        t1 = time.monotonic_ns()
        require(written == len(patch), 'short measured write')
        os.fsync(fd)
        samples.append((t1 - t0, time.monotonic_ns() - t0))
    end = time.monotonic_ns()
    if traces:
        member_reads('overwrite+fsync pairs', count, traces, start, end)
    elif measure:
        elapsed = end - start
        rank = (95 * count + 99) // 100 - 1
        writes, pairs = map(sorted, zip(*samples))
        print(f'overwrite+fsync: {count * 1e9 / elapsed:.3f} pairs/s; '
              f'p95 {pairs[rank] / 1e6:.3f} ms', flush=True)
        print(f'pwrite p95: {writes[rank] / 1e6:.3f} ms', flush=True)
    return DATA[:7] + patch + DATA[13:]


def measure_observation(label, observe, expected, traces):
    # Keep tracing out of the latency sample. Trace all voters, not just
    # the expected leader: a request can change routes during a run.
    count = 64 if traces else 512
    samples = []
    start = time.monotonic_ns()
    for _ in range(count):
        before = time.monotonic_ns()
        result = observe()
        samples.append(time.monotonic_ns() - before)
        require(result == expected, f'wrong result during {label}')
    end = time.monotonic_ns()
    if not traces:
        samples.sort()
        print(f'{count} {label}: {count * 1e9 / (end - start):.1f}/s; '
              f'p50 {samples[count // 2 - 1] / 1e6:.3f} ms; '
              f'p95 {samples[(95 * count - 1) // 100] / 1e6:.3f} ms', flush=True)
        return
    member_reads(label, count, traces, start, end)


def member_reads(label, count, traces, start, end):
    # PREAD records from hosted-singleton/trace.c, in CLOCK_MONOTONIC time.
    calls = 0
    total = 0
    for trace in traces:
        for a, b, _, _, _, length, result, kind, _ in struct.iter_unpack('=6QqII', trace.read_bytes()):
            if kind == 3 and start <= a <= b <= end:
                require(result == length, 'short or failed member read')
                calls += 1
                total += result
    require(calls >= count, 'missing voter read trace')
    print(f'{count} {label}: {calls} member preads, {total} bytes', flush=True)


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('cli', type=lambda path: Path(path).resolve(strict=True))
    p.add_argument('work', type=lambda path: Path(path).resolve())
    p.add_argument('--virtiofs-recall', action='store_true', help='recall a live guest for a waiting FUSE writer')
    p.add_argument('--virtiofs-retry', action='store_true', help='resolve a lost edit reply with guest fsync')
    p.add_argument('--virtiofs-lost-reply', action='store_true', help='lose an edit reply, reset the guest and verify custody')
    p.add_argument('--virtiofs', action='store_true', help='attach a real ARM64 guest and hand back to host FUSE')
    p.add_argument('--guest-x86-kvm', action='store_true',
                   help='run the clustered virtiofs fixture with an x86-64 KVM guest')
    p.add_argument('--litex-card', type=lambda path: Path(path).resolve(strict=True), metavar='PROFILE',
                   help='boot the LiteX card model with an x86-64 guest and a matched owner/CLI profile')
    p.add_argument('--litex-card-lost-edit', action='store_true',
                   help='withhold an edit reply and check retained card and quorum custody')
    p.add_argument('--litex-card-file-guest-loss', action='store_true',
                   help='kill the mounted guest, then recover quorum virtio-fs or refuse an unresolved edit')
    p.add_argument('--litex-card-lost-return', action='store_true',
                   help='withhold a clean handback receipt and recover the original card history')
    p.add_argument('--litex-card-resize', action='store_true',
                   help='resize a file at the quorum payload boundary and verify it after cold handback')
    p.add_argument('--litex-card-unused', action='store_true',
                   help='reject a grant below the required index and let a new holder take over without a guest boot')
    p.add_argument('--litex-card-both', action='store_true',
                   help='boot both quorum-backed devices and hand each grant to a different holder')
    p.add_argument('--litex-card-packet', action='store_true',
                   help='open two raw Ethernet ports for the dual quorum card run')
    p.add_argument('--litex-card-failover', action='store_true',
                   help='sync the file during block majority loss, then restore a block majority')
    p.add_argument('--litex-card-cut-write', action='store_true',
                   help='stop the block leader without delivering its second write reply')
    p.add_argument('--litex-card-guest-loss', action='store_true',
                   help='kill the guest after syncing an ext4 rename and replay the journal on cold boot')
    p.add_argument('--litex-card-preboot', action='store_true',
                   help='verify unused block return on file refusal, then withhold the next BOOT acknowledgement')
    for name in ('guest-kernel', 'guest-busybox', 'guest-module'):
        p.add_argument('--' + name, type=lambda path: Path(path).resolve(strict=True))
    p.add_argument('--lost-grant', action='store_true',
                   help='lose all direct writer replies and check the reservation with a second holder')
    p.add_argument('--recover-lost-grant', action='store_true',
                   help='lose direct grant replies but allow the still-unused holder to return')
    p.add_argument('--stop-during-acquire', choices=('return', 'unconfirmed', 'kill'),
                   help='stop a direct writer while its original grant reply is held')
    p.add_argument('--kill-waiter', action='store_true',
                   help='kill a pending FUSE waiter before it receives the committed ticket')
    p.add_argument('--lost-ticket', action='store_true',
                   help='lose the first queue reply and first withdrawal confirmation')
    p.add_argument('--waiter-election', choices=('leader', 'minority'),
                   help='stop voters immediately before interrupting the queued writer')
    p.add_argument('--issue-cut', choices=('signal', 'timeout', 'kill'),
                   help='stop a queued FUSE writer after activation but before its offer arrives')
    p.add_argument('--waiter-pipe', choices=('ready', 'full', 'timeout'),
                   help='queue with stderr piped; timeout keeps a full pipe until withdrawal')
    p.add_argument('--waiter-log-full', action='store_true', help='send the queued writer diagnostics to /dev/full')
    p.add_argument('--replace-waiter-mountpoint', action='store_true',
                   help='require unused grant return if a queued writer\'s directory is replaced')
    p.add_argument('--interrupt-waiter', action='store_true',
                   help='stop a queued FUSE holder and require exact withdrawal')
    p.add_argument('--mount-refused', action='store_true',
                   help='require release of an unused grant after the kernel refuses FUSE setup')
    p.add_argument("--mounted", action="store_true", help="exercise real quorum FUSE I/O and clean handback")
    p.add_argument('--unprivileged-holder', type=int, metavar='UID',
                   help='test native mount and handback as an existing non-root Linux user')
    p.add_argument('--byte-mount-path', action='store_true',
                   help='use a non-UTF-8 pathname for the unprivileged SIGTERM holder')
    p.add_argument('--silent-mount-helper', action='store_true',
                   help='fail the first unprivileged mount with a silent helper (pure FUSE CLI only)')
    p.add_argument('--lose-mount-channel', action='store_true',
                   help='drop the first real helper reply after attachment (pure FUSE CLI only)')
    p.add_argument('--refuse-unmount-helper', action='store_true',
                   help='reject and record any attempt to call the unprivileged detach helper on SIGTERM')
    p.add_argument('--voter-stderr', choices=('full-pipe', 'dev-full'),
                   help='restart the mounted voters with blocked or failed diagnostics')
    p.add_argument('--reply-cut', choices=('retry', 'syncfs', 'stop', 'abandon', 'reopen', 'refill'),
                   help='withhold an edit reply; refill times out the write after O_TRUNC with --resize')
    p.add_argument('--delay-read-reply', action='store_true',
                   help='deliver a read after voter idle close and delay EOF on that connection')
    p.add_argument('--delay-edit-reply', action='store_true',
                   help='deliver the first overwrite reply only after the voter closes its idle stream')
    p.add_argument('--cut-edit-connect', action='store_true',
                   help='fail all edit connections before growth and, with --reply-cut retry, during recovery')
    p.add_argument('--stall-edit-followers', action='store_true',
                   help='pause both followers just before the leader checks the first overwrite')
    p.add_argument('--hold-follower-apply', action='store_true',
                   help='sync and overwrite again while both followers publish the first overwrite')
    election = p.add_mutually_exclusive_group()
    election.add_argument('--sync-election', action='store_true',
                          help='sync an acknowledged overwrite immediately after leader loss')
    election.add_argument('--sync-minority', action='store_true',
                          help='require sync EIO with one voter, then confirm on the original file or directory')
    p.add_argument('--check-sync-report', action='store_true',
                   help='check the first sync failure report after the minority test')
    election.add_argument('--statfs-refusal', action='store_true',
                          help='refuse unverified capacity with and without quorum')
    election.add_argument('--write-election', action='store_true',
                          help='overwrite or resize an open file immediately after leader loss')
    election.add_argument('--read-election', action='store_true',
                          help='read an acknowledged overwrite immediately after leader loss')
    election.add_argument('--stat-election', action='store_true',
                          help='stat a retained file descriptor immediately after leader loss')
    election.add_argument('--mount-election', choices=('majority', 'minority', 'replaced', 'nonempty', 'bind-cover'),
                          help='stop voters or change the target after grant acquisition but before mounting')
    election.add_argument('--open-election', choices=('majority', 'minority'),
                          help='stop voters after the kernel sends a non-truncating OPEN')
    election.add_argument('--opendir-election', choices=('majority', 'minority'),
                          help='stop voters after the kernel sends OPENDIR')
    election.add_argument('--rename-election', choices=('majority', 'minority'),
                          help='stop voters after the kernel sends a plain RENAME')
    election.add_argument('--lookup-election', choices=('present', 'absent'),
                          help='look up a name immediately after leader loss')
    election.add_argument('--lookup-minority', action='store_true',
                          help='stop voters after the kernel sends LOOKUP and check the failure report')
    election.add_argument('--directory-election', action='store_true',
                          help='list a retained directory immediately after leader loss')
    election.add_argument('--return-cut', choices=('leader', 'minority', *RETURN_REPLIES),
                          help='lose voters before unmount or withhold a recall or release reply')
    p.add_argument('--stop-holder', action='store_true',
                   help='kill the writer with a return reply withheld and restart only the followers')
    p.add_argument('--check-recovered-return', action='store_true',
                   help='replay the saved return and check the original release index')
    p.add_argument('--lose-slot-one', action='store_true',
                   help='require voter 1 as the leader to stop, leaving voters 2 and 3')
    p.add_argument('--observe-stream', action='store_true',
                   help='test bounded observation TLS reuse and force a warm stream closed')
    p.add_argument('--observation-phase', choices=('quorum', 'local-view'),
                   help='check the voter diagnostic for a refused file sync')
    p.add_argument('--check-read-report', action='store_true',
                   help='check the stopped holder reports the first failed range read')
    p.add_argument('--check-rename-report', action='store_true',
                   help='check the stopped holder reports the first failed rename stage')
    p.add_argument('--abort-full-stderr', action='store_true',
                   help='abort the test mount and verify handback with a full stderr pipe')
    p.add_argument('--signal-stop', action='store_true',
                   help='send SIGTERM to an attached holder instead of unmounting it')
    p.add_argument('--crash-pending-mount', action='store_true',
                   help='kill the FUSE writer with a lost edit reply; recover after all voters restart')
    p.add_argument('--move-pending-mount', action='store_true',
                   help='move the mount parent before stopping with an unresolved overwrite')
    p.add_argument('--stop-after-canceled-receive', action='store_true',
                   help='cancel a queued FUSE attribute query before the holder can receive it')
    p.add_argument('--stop-during-edit', action='store_true',
                   help='send SIGTERM while a committed overwrite reply is held')
    p.add_argument('--stop-during-setup', action='store_true',
                   help='send SIGTERM while the pre-mount quorum view reply is held')
    p.add_argument('--stop-before-init', action='store_true',
                   help='send SIGTERM after kernel attachment and before reading FUSE_INIT')
    p.add_argument('--stop-during-read', action='store_true',
                   help='send SIGTERM while a mounted range reply is held')
    p.add_argument('--stop-during-listing', action='store_true',
                   help='send SIGTERM while a retained directory listing waits for quorum')
    p.add_argument('--stop-during-opendir', action='store_true',
                   help='send SIGTERM while OPENDIR waits for the directory capture')
    p.add_argument('--stop-during-metadata', choices=('lookup', 'inode', 'root', 'open'),
                   help='send SIGTERM while a mounted metadata observation waits for quorum')
    p.add_argument('--stop-before-write', action='store_true',
                   help='send SIGTERM while WRITE waits for the read-only inode check')
    p.add_argument('--stop-before-edit', choices=('resize', 'truncate-open', 'rename'),
                   help='send SIGTERM while a size or name edit waits for its read-only check')
    p.add_argument('--stop-during-sync-barrier', choices=('file', 'directory', 'mount'),
                   help='send SIGTERM while a native sync waits for its final quorum reply')
    p.add_argument('--stop-during-sync-confirmation', action='store_true',
                   help='hold pending rename confirmation before allowing native sync to stop')
    p.add_argument('--fuse-device-preflight', action='store_true',
                   help='refuse a missing or incorrect FUSE device before acquiring a writer')
    p.add_argument('--mount-identity-preflight', action='store_true',
                   help='refuse an unavailable mount identity before acquiring a writer')
    stop_target = p.add_mutually_exclusive_group()
    stop_target.add_argument('--symlink-on-stop', action='store_true',
                             help='put a symlink to another mount at the moved holder’s old path')
    stop_target.add_argument('--replacement-on-stop', action='store_true',
                             help='mount an unrelated filesystem at the moved holder’s old path')
    p.add_argument('--symlink-stop-full-stderr', action='store_true',
                   help='require symlink-on-stop handback with an unread, full stderr pipe')
    p.add_argument('--observe-window', action='store_true',
                   help='interrupt inode and sync observations inside and beyond the recheck window')
    edit = p.add_mutually_exclusive_group()
    edit.add_argument('--overwrite', action='store_true', help='overwrite an existing range instead of renaming')
    p.add_argument('--check-append-refusal', action='store_true',
                   help='refuse O_APPEND at open and after a descriptor flag change')
    edit.add_argument('--resize', action='store_true', help='extend a file with ftruncate instead of renaming')
    edit.add_argument('--truncate-open', action='store_true', help='lose the reply to open with O_TRUNC')
    p.add_argument('--rename-preflight', action='store_true', help='check alias, occupied target and writes after name reuse')
    p.add_argument('--shared-directories', action='store_true', help='hold equal directory captures at the handle limit')
    p.add_argument('--directory-ram-pressure', choices=('control', 'bounded'),
                   help='hold the host RAM slot through recovery of a lost truncating open')
    p.add_argument('--measure-overwrite', type=int, choices=(24, 96),
                   help='measure durable overwrites of one range, then verify cold handback')
    p.add_argument('--trace-overwrite', action='store_true',
                   help='count member reads instead of timing --measure-overwrite')
    p.add_argument('--measure-read', choices=('time', 'trace'),
                   help='time reads, lookups, listings and sync or count their member reads before --overwrite')
    p.add_argument('--mixed-cell', choices=('snapshot', 'cluster'),
                   help='compete with a mounted local snapshot for the last node RAM cell')
    p.add_argument('--read-siblings', type=int, choices=range(14), default=0,
                   help='seed up to 13 unrelated files for --measure-read or --measure-overwrite')
    p.add_argument('--exhaust-overwrite', action='store_true', help='fill the append carrier through Linux pwrite')
    p.add_argument('--exhaust-reply-cut', action='store_true', help='also lose the first capacity refusal reply')
    p.add_argument('--stop-after-refusal-confirmation', action='store_true',
                   help='stop native fsync at the barrier after confirming the exact capacity refusal')
    p.add_argument('--small-follower', action='store_true',
                   help='with --exhaust-overwrite, constrain only follower 2 and cold-start without the leader')
    p.add_argument('--offline-writes', type=int, choices=(0, 24, 96),
                   help='measure the last 24 synced writes and replay through --small-follower')
    p.add_argument('--journal-cut', choices=('preflight', 'absent', 'replicated'),
                   help='resolve a failed overwrite across a cold election with --small-follower')
    p.add_argument('--one-short', action='store_true',
                   help='leave the small follower one frame short of seven protected overwrites')
    p.add_argument('--prior-bootstrap-cli', type=lambda path: Path(path).resolve(strict=True),
                   help='also check rejection of prior bootstrap requests in both directions')
    p.add_argument('--cold-takeover', choices=('overwrite', 'rename', 'torn', 'suffix-short', 'suffix-fit'),
                   help='check restart credit, damaged seals or a full replay suffix on follower 2')
    p.add_argument('--reclaim-follower', action='store_true',
                   help='run overwrite, cold catch-up and failover on a smaller reclaimable voter')
    p.add_argument('--reclaim-peak', choices=('short', 'fit'),
                   help='exercise the two-view peak on an 18- or 19-frame reclaimable arena')
    args = p.parse_args()
    if args.symlink_stop_full_stderr and not args.symlink_on_stop:
        p.error('--symlink-stop-full-stderr requires --symlink-on-stop')
    if args.symlink_on_stop or args.replacement_on_stop:
        mode = '--symlink-on-stop' if args.symlink_on_stop else '--replacement-on-stop'
        flags = ['--symlink-stop-full-stderr'] if args.symlink_stop_full_stderr else []
        standalone = p.parse_args([str(args.cli), str(args.work), '--mounted', mode, *flags])
        if args != standalone:
            p.error(f'{mode} requires its own --mounted run')
    if args.mount_identity_preflight:
        standalone = p.parse_args([str(args.cli), str(args.work), '--mounted', '--mount-identity-preflight'])
        if args != standalone:
            p.error('--mount-identity-preflight requires its own --mounted run')
    helper_faults = (args.silent_mount_helper, args.lose_mount_channel, args.refuse_unmount_helper)
    if sum(helper_faults) > 1:
        p.error('choose one mount helper failure')
    if any(helper_faults) and args.unprivileged_holder is None:
        p.error('mount helper failures require --unprivileged-holder')
    if args.byte_mount_path and args.unprivileged_holder is None:
        p.error('--byte-mount-path requires --unprivileged-holder')
    if args.unprivileged_holder is not None:
        flags = ['--silent-mount-helper'] if args.silent_mount_helper else []
        if args.lose_mount_channel:
            flags.append('--lose-mount-channel')
        if args.refuse_unmount_helper:
            flags.append('--refuse-unmount-helper')
        if args.byte_mount_path:
            flags.append('--byte-mount-path')
        standalone = p.parse_args([str(args.cli), str(args.work), '--mounted',
                                   '--unprivileged-holder', str(args.unprivileged_holder), *flags])
        if args.unprivileged_holder <= 0 or args != standalone:
            p.error('--unprivileged-holder UID requires its own --mounted run and a non-root UID')
    if args.voter_stderr and not (args.mounted and args.overwrite):
        p.error('--voter-stderr requires --mounted --overwrite')
    if args.waiter_pipe and (args.waiter_log_full or (args.waiter_pipe == 'timeout' and args.interrupt_waiter)):
        p.error('choose one waiter output sink and one reason to withdraw')
    waiter = args.interrupt_waiter or args.waiter_log_full or args.waiter_pipe
    if args.replace_waiter_mountpoint and (not args.mounted or waiter or args.issue_cut or args.lost_ticket):
        p.error('--replace-waiter-mountpoint requires a separate --mounted run')
    waiter = waiter or args.replace_waiter_mountpoint
    if args.issue_cut and waiter:
        p.error('--issue-cut needs a separate queued writer run')
    if args.waiter_election and not (args.issue_cut == 'signal' or
                                     (args.interrupt_waiter and not args.waiter_pipe and not args.waiter_log_full)):
        p.error('--waiter-election requires --issue-cut signal or --interrupt-waiter')
    if args.waiter_election == 'minority' and not args.issue_cut:
        p.error('minority requires --issue-cut signal')
    if (args.lost_ticket or args.kill_waiter) and (waiter or args.issue_cut or args.lost_ticket and args.kill_waiter):
        p.error('lost-ticket and killed-waiter tests need separate queued writer runs')
    if args.kill_waiter and not args.mounted:
        p.error('--kill-waiter requires --mounted')
    waiter = waiter or args.issue_cut or args.lost_ticket or args.kill_waiter
    if waiter and (args.mount_refused or args.virtiofs or args.overwrite or args.resize or args.rename_preflight
                   or args.reply_cut or args.observe_stream or args.shared_directories or args.exhaust_overwrite
                   or args.measure_overwrite or args.reclaim_follower):
        p.error('queued writer tests require a separate run')
    refill = args.reply_cut == 'refill'
    if refill and (not args.resize or args.mount_refused or args.observe_stream):
        p.error('--reply-cut refill needs its own --mounted --resize run')
    reopen = args.reply_cut == 'reopen'
    if args.directory_ram_pressure and not (reopen and args.truncate_open and args.mounted):
        p.error('--directory-ram-pressure needs --mounted --truncate-open --reply-cut reopen')
    if reopen and not args.truncate_open:
        p.error('--reply-cut reopen requires --truncate-open')
    if args.truncate_open:
        if (not args.mounted or args.mount_refused or waiter
                or not (args.reply_cut or args.exhaust_reply_cut)):
            p.error('--truncate-open needs --mounted and either --reply-cut or --exhaust-reply-cut')
        args.resize = not args.exhaust_reply_cut
    if args.observe_window:
        if not args.overwrite or args.reply_cut or waiter or args.mount_refused:
            p.error('--observe-window needs its own mounted overwrite')
        args.observe_stream = True
    if args.reclaim_peak:
        if args.reclaim_follower or args.mount_refused or waiter:
            p.error('--reclaim-peak needs its own --mounted scenario')
        args.reclaim_follower = True
    timed = args.offline_writes is not None
    if args.journal_cut and (timed or not args.small_follower or args.one_short or args.exhaust_reply_cut):
        p.error('--journal-cut requires its own --small-follower run')
    if timed and (not args.small_follower or args.one_short or args.exhaust_reply_cut):
        p.error('--offline-writes needs --small-follower without --one-short or --exhaust-reply-cut')
    if args.one_short and not args.small_follower:
        p.error('--one-short requires --small-follower')
    if args.cold_takeover and (not args.mounted or args.mount_refused or waiter
            or args.overwrite or args.resize or args.rename_preflight or args.shared_directories
            or args.reply_cut or args.observe_stream or args.exhaust_overwrite or args.measure_overwrite
            or args.reclaim_follower):
        p.error('--cold-takeover needs its own --mounted scenario')
    if sum((args.virtiofs, args.virtiofs_lost_reply, args.virtiofs_recall, args.virtiofs_retry,
            args.litex_card is not None)) > 1:
        p.error('select one virtiofs scenario')
    args.virtiofs |= args.virtiofs_lost_reply or args.virtiofs_recall or args.virtiofs_retry or args.litex_card is not None
    if args.guest_x86_kvm and (not args.virtiofs or args.litex_card):
        p.error('--guest-x86-kvm requires a clustered virtiofs scenario')
    if args.virtiofs and (args.mounted or args.reply_cut or args.observe_stream or args.overwrite
                          or args.resize or args.rename_preflight or args.measure_overwrite
                          or args.exhaust_overwrite or args.exhaust_reply_cut or args.reclaim_follower
                          or (not args.litex_card_unused and not args.guest_kernel)
                          or (not args.litex_card and not args.guest_busybox)):
        p.error('guest validation requires its own scenario with a kernel and matching guest tools')
    if args.litex_card:
        if (waiter or args.mount_refused or os.geteuid() != 0 or int(os.environ.get('SUDO_UID', '0')) <= 0
                or args.cli != (args.litex_card / 'bin/tidefsctl').resolve(strict=True)):
            p.error('run the card fixture with sudo and the same CLI from the card profile')
    card_scenarios = (args.litex_card_lost_edit, args.litex_card_unused, args.litex_card_lost_return,
                      args.litex_card_resize)
    if any(card_scenarios) and not args.litex_card:
        p.error('card scenarios require --litex-card')
    if args.litex_card_file_guest_loss and (not args.litex_card or args.litex_card_both or
            args.litex_card_unused or args.litex_card_lost_return or args.litex_card_resize):
        p.error('--litex-card-file-guest-loss requires an independent quorum file run, optionally with --litex-card-lost-edit')
    if sum(card_scenarios) > 1:
        p.error('select one card scenario')
    if args.litex_card_both and (not args.litex_card or any(card_scenarios)
                                 or args.guest_module):
        p.error('--litex-card-both requires a clean card run with built-in virtio-fs')
    if (args.litex_card_packet or args.litex_card_failover or args.litex_card_cut_write or args.litex_card_guest_loss or
            args.litex_card_preboot) and not args.litex_card_both:
        p.error('dual card variants require --litex-card-both')
    if (sum((args.litex_card_cut_write, args.litex_card_failover, args.litex_card_guest_loss, args.litex_card_preboot)) > 1 or
            (args.litex_card_preboot and args.litex_card_packet)):
        p.error('select one fault; --litex-card-preboot uses a private fixture socket')
    if args.reclaim_follower and (not args.mounted or args.exhaust_overwrite or args.overwrite or args.resize
                                  or args.rename_preflight or args.reply_cut or args.observe_stream
                                  or args.measure_overwrite):
        p.error('--reclaim-follower needs its own --mounted scenario')
    if args.exhaust_reply_cut and not args.exhaust_overwrite:
        p.error('--exhaust-reply-cut requires --exhaust-overwrite')
    if args.small_follower and (not args.exhaust_overwrite or waiter or args.mount_refused):
        p.error('--small-follower needs its own --mounted --exhaust-overwrite run')
    if args.exhaust_overwrite and (not args.mounted or args.overwrite or args.resize or args.rename_preflight
                                   or args.reply_cut or args.observe_stream or args.measure_overwrite):
        p.error('--exhaust-overwrite needs its own --mounted scenario')
    if args.measure_overwrite and (not args.mounted or args.overwrite or args.resize or args.rename_preflight
                                   or args.reply_cut or args.observe_stream):
        p.error('--measure-overwrite needs its own --mounted scenario')
    cut_leader = (args.sync_election or args.sync_minority or args.write_election or args.stat_election
                  or args.read_election or args.lookup_election or args.directory_election or args.return_cut)
    if args.measure_read and (not args.overwrite or cut_leader or args.reply_cut or args.observe_stream
                              or args.mount_refused or waiter):
        p.error('--measure-read requires a plain mounted overwrite')
    if args.mixed_cell and (not args.mounted or not args.overwrite or cut_leader or args.reply_cut
                            or args.measure_read or args.observe_stream or args.mount_refused or waiter):
        p.error('--mixed-cell needs its own plain mounted overwrite')
    if args.check_append_refusal and not (args.mounted and args.overwrite and not (
            cut_leader or args.reply_cut or args.measure_read or args.measure_overwrite
            or args.mount_refused or args.observe_stream or waiter)):
        p.error('--check-append-refusal requires a plain mounted overwrite')
    if args.trace_overwrite and not args.measure_overwrite:
        p.error('--trace-overwrite requires --measure-overwrite')
    if args.read_siblings and not (args.measure_read or args.measure_overwrite):
        p.error('--read-siblings requires --measure-read or --measure-overwrite')
    if args.stop_holder and args.return_cut not in RETURN_REPLIES:
        p.error('--stop-holder requires --return-cut recall or release')
    if args.check_recovered_return and not (args.stop_holder and args.return_cut == 'release'):
        p.error('--check-recovered-return requires --return-cut release --stop-holder')
    if args.lose_slot_one and not cut_leader:
        p.error('--lose-slot-one requires a leader loss scenario')
    pending_sync = args.reply_cut == 'retry' and (args.sync_election or args.sync_minority)
    if args.statfs_refusal and (not args.mounted or args.overwrite or args.resize or args.rename_preflight
                               or args.mount_refused or args.reply_cut or args.virtiofs or waiter):
        p.error('--statfs-refusal requires a separate --mounted run')
    pending_rename_sync = (args.mounted and args.sync_minority and pending_sync
                           and not (args.overwrite or args.resize or args.rename_preflight))
    if args.check_sync_report and not (args.mounted and args.sync_minority
                                       and (args.overwrite or pending_rename_sync)):
        p.error('--check-sync-report needs --mounted --sync-minority and either --overwrite or --reply-cut retry')
    if args.check_read_report and not (args.mounted and args.overwrite and not cut_leader
                                       and ((args.observe_stream and not args.reply_cut)
                                            or (args.reply_cut == 'retry' and not args.observe_stream))):
        p.error('--check-read-report needs a mounted overwrite with --observe-stream or --reply-cut retry')
    if args.check_rename_report and (not args.mounted or args.overwrite or args.resize
                                     or args.rename_preflight or args.truncate_open
                                     or not (args.rename_election == 'minority'
                                             or (args.reply_cut == 'retry' and not cut_leader))):
        p.error('--check-rename-report needs --mounted with --rename-election minority or --reply-cut retry')
    if args.abort_full_stderr and (not args.mounted or not args.overwrite or cut_leader or waiter
                                  or args.reply_cut or args.observe_stream):
        p.error('--abort-full-stderr requires a separate --mounted --overwrite run')
    if args.signal_stop and (not args.mounted or waiter or cut_leader or args.abort_full_stderr
                             or args.fuse_device_preflight or args.mount_refused or args.observe_stream
                             or args.reply_cut not in (None, 'stop', 'abandon')
                             or (args.reply_cut is None and (args.overwrite or args.resize or args.rename_preflight))):
        p.error('--signal-stop requires a separate --mounted run or --mounted --reply-cut stop/abandon')
    if args.crash_pending_mount and not (args.overwrite and args.reply_cut == 'abandon' and not args.signal_stop):
        p.error('--crash-pending-mount needs --mounted --overwrite --reply-cut abandon')
    if args.move_pending_mount and not (args.overwrite and args.signal_stop and args.reply_cut == 'abandon'):
        p.error('--move-pending-mount needs --mounted --overwrite --signal-stop --reply-cut abandon')
    if args.stop_during_edit and (not args.mounted or args.signal_stop or waiter or cut_leader
                                 or args.abort_full_stderr or args.fuse_device_preflight or args.mount_refused
                                 or args.overwrite or args.resize or args.rename_preflight or args.reply_cut
                                 or args.observe_stream or args.delay_read_reply or args.delay_edit_reply
                                 or args.cut_edit_connect or args.stall_edit_followers or args.return_cut):
        p.error('--stop-during-edit requires its own --mounted run')
    if args.stop_during_setup and (not args.mounted or args.signal_stop or args.stop_during_edit
                                  or waiter or cut_leader or args.mount_election or args.mount_refused
                                  or args.reply_cut or args.observe_stream or args.delay_read_reply
                                  or args.delay_edit_reply or args.cut_edit_connect
                                  or args.stall_edit_followers or args.fuse_device_preflight):
        p.error('--stop-during-setup requires its own --mounted run')
    if args.observation_phase and (not args.mounted or args.read_siblings or args.reply_cut
                                   or waiter or cut_leader or args.signal_stop or args.stop_during_edit
                                   or args.stop_during_setup or args.mount_refused or args.mount_election
                                   or args.measure_read or args.measure_overwrite):
        p.error('--observation-phase requires a separate --mounted run')
    metadata = args.stop_during_metadata
    gate_opcode = None
    if metadata:
        gate_opcode = {'lookup': 'LOOKUP', 'inode': 'GETATTR', 'root': 'GETATTR', 'open': 'OPEN'}[metadata]
    if args.stop_during_opendir:
        gate_opcode = 'OPENDIR'
    if args.stop_before_write:
        gate_opcode = 'WRITE'
    preflight = args.stop_before_edit
    if preflight:
        gate_opcode = {'resize': 'SETATTR', 'truncate-open': 'OPEN', 'rename': 'RENAME'}[preflight]
    sync_stop = args.stop_during_sync_barrier
    confirm_stop = args.stop_during_sync_confirmation
    if sync_stop:
        gate_opcode = {'file': 'FSYNC', 'directory': 'FSYNCDIR', 'mount': 'SYNCFS'}[sync_stop]
    if confirm_stop:
        gate_opcode = 'FSYNCDIR'
    observation_stops = (args.stop_during_read, args.stop_during_listing, args.stop_during_opendir,
                         metadata is not None, args.stop_before_write, preflight is not None,
                         sync_stop is not None, confirm_stop)
    stop_observation = any(observation_stops)
    if args.stop_after_refusal_confirmation and (not args.exhaust_reply_cut or args.small_follower
            or args.truncate_open or args.return_cut or stop_observation or args.signal_stop
            or args.stop_during_edit or args.stop_during_setup or args.mount_election or cut_leader or waiter):
        p.error('--stop-after-refusal-confirmation needs its own --mounted --exhaust-overwrite --exhaust-reply-cut run')
    canceled_receive = args.stop_after_canceled_receive
    if args.stop_before_init and (not args.mounted or args.signal_stop or args.stop_during_edit
            or args.stop_during_setup or stop_observation or waiter or cut_leader or args.mount_election
            or args.mount_refused or args.fuse_device_preflight or args.observation_phase
            or args.exhaust_overwrite or args.reply_cut or args.observe_stream or args.virtiofs):
        p.error('--stop-before-init requires a separate --mounted run')
    if canceled_receive and (not args.signal_stop or stop_observation or args.reply_cut
                             or args.stop_during_edit or args.stop_during_setup):
        p.error('--stop-after-canceled-receive requires a separate --mounted --signal-stop run')
    if sum(observation_stops) > 1:
        p.error('choose one mounted observation stop test')
    if stop_observation and (not args.mounted or args.signal_stop or args.stop_during_edit
                                 or args.stop_during_setup or waiter or cut_leader or args.mount_election
                                 or args.reply_cut or args.observe_stream or args.delay_read_reply
                                 or args.delay_edit_reply or args.cut_edit_connect
                                 or args.stall_edit_followers or args.fuse_device_preflight or args.mount_refused):
        p.error('a mounted observation stop test requires its own --mounted run')
    if args.fuse_device_preflight and (not args.mounted or args.overwrite or args.resize or cut_leader
                                      or waiter or args.reply_cut or args.abort_full_stderr):
        p.error('--fuse-device-preflight requires a separate --mounted run')
    interruptions = sum((args.delay_edit_reply, args.stall_edit_followers, args.hold_follower_apply,
                         args.cut_edit_connect, args.delay_read_reply))
    unsent_resize = args.cut_edit_connect and args.resize and not args.reply_cut
    if interruptions:
        if (not (args.overwrite or unsent_resize) or cut_leader or args.observe_stream or args.measure_read
                or (args.reply_cut and not (args.cut_edit_connect and args.reply_cut == 'retry'))
                or args.mount_refused or interruptions > 1):
            p.error('each interruption needs its own --mounted --overwrite run, or --resize --cut-edit-connect')
    resize_election = args.write_election and args.resize and not args.truncate_open
    request_cut = (args.open_election or args.opendir_election or args.rename_election
                   or ('minority' if args.lookup_minority else None))
    if (request_cut or args.mount_election) and (not args.mounted or args.overwrite or args.resize or args.rename_preflight
                     or args.cold_takeover or args.reclaim_follower or args.exhaust_overwrite
                     or args.reply_cut or args.observe_stream or args.shared_directories
                     or args.mount_refused or waiter):
        p.error('a gated kernel request needs its own --mounted scenario')
    if args.stat_election and not (args.mounted and args.resize):
        p.error('--stat-election requires --mounted --resize')
    size_election = resize_election or args.stat_election
    if args.directory_election and (not args.mounted or args.overwrite or args.resize or args.rename_preflight
                                    or args.truncate_open):
        p.error('--directory-election requires a mounted rename workload')
    if cut_leader and (not (args.overwrite or size_election or args.directory_election or pending_rename_sync)
                       or (args.reply_cut and not pending_sync)
                       or args.observe_stream or args.mount_refused or waiter):
        p.error('leader loss requires a mounted overwrite or --mounted --resize --write-election')
    if (args.overwrite or args.resize) and not args.mounted:
        p.error('--overwrite and --resize require --mounted')
    if args.rename_preflight and (not args.mounted or args.overwrite or args.resize):
        p.error('--rename-preflight requires a mounted rename workload')
    if args.shared_directories and (not args.mounted or any((args.overwrite, args.resize,
            args.exhaust_overwrite, args.measure_overwrite, args.reclaim_follower, args.reply_cut))):
        p.error('--shared-directories requires an ordinary mounted rename workload')
    if (args.reply_cut or args.observe_stream) and not args.mounted:
        p.error('--reply-cut and --observe-stream require --mounted')
    if sum((args.lost_grant, args.recover_lost_grant, args.stop_during_acquire is not None)) > 1:
        p.error('choose one direct grant-reply cut')
    if args.recover_lost_grant or args.stop_during_acquire:
        args.lost_grant = True
    if args.lost_grant and (args.mounted or args.mount_refused or args.virtiofs or waiter):
        p.error('--lost-grant needs a separate direct writer run')
    require(os.readlink('/proc/self/ns/net') != os.readlink('/proc/1/ns/net'),
            'run only in an isolated network namespace')
    if args.unprivileged_holder is not None:
        uid = args.unprivileged_holder
        gid = pwd.getpwuid(uid).pw_gid
        require(os.geteuid() == 0 and os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt'),
                'unprivileged holder test needs root and a private mount namespace')
        helper = Path(shutil.which('fusermount3') or '/usr/bin/fusermount3')
        require(helper.stat().st_uid == 0 and helper.stat().st_mode & 0o4000,
                'unprivileged holder test needs a root-owned setuid fusermount3')
        persona = dict(user=uid, group=gid, extra_groups=())
    sp.run(['ip', 'link', 'set', 'lo', 'up'], check=True, timeout=5)
    os.umask(0o077)
    args.work.mkdir()
    if args.move_pending_mount:
        args.work = args.work.resolve(strict=True)
        require(os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt')
                and sp.check_output(['findmnt', '-rnf', '-T', args.work, '-o', 'PROPAGATION'],
                                    text=True).strip() == 'private',
                'the moved-mount test needs a private mount namespace and private work path')
    if args.litex_card:
        runtime = Path('/run/tidefs').stat()
        require(runtime.st_uid == 0 and runtime.st_mode & 0o022 == 0,
                'the card fixture needs a trusted root-owned /run/tidefs with writable import and pools below it')
    ram_slot = Path('/run/tidefs/cache-ram/slot-0')
    if args.directory_ram_pressure:
        require(os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt')
                and not ram_slot.parent.exists()
                and sp.check_output(['findmnt', '-rnf', '-T', '/run', '-o', 'TARGET,FSTYPE,PROPAGATION'],
                                    text=True).split() == ['/run', 'tmpfs', 'private'],
                'directory RAM needs a fresh private tmpfs at /run')
        sp.run([args.cli, 'pool', 'cache-ram-slots', '1', '--initialize'], check=True, timeout=10)
    lab = Lab(args.cli, args.work)
    certs = args.work / 'certs'
    certs.mkdir()
    fixtures = Path(__file__).resolve().parents[1] / 'clustered-ublk-cut' / 'run.py'
    helpers = runpy.run_path(str(fixtures))
    helpers['certificates'](certs)

    def journal(i):
        return args.work / f'journal-{i}'

    def certificate(name):
        return certs / name

    # The first seal, two seven-frame retries and the next normal window.
    # Leave room for takeover and the suffix, or one frame less.
    suffix = args.cold_takeover in ('suffix-short', 'suffix-fit')
    tail = {'suffix-short': 11, 'suffix-fit': 12}.get(args.cold_takeover, 6)

    protected = 104 if timed or args.journal_cut else 7
    writes = protected - args.one_short
    siblings = {f'sibling-{n:02}': bytes([n + 1]) * 4032 for n in range(args.read_siblings)}
    if args.observation_phase == 'local-view':
        siblings['sibling-00'] = b'clustered filesystem observation fixture payload' * 13

    def enroll(i, slot):
        if (args.exhaust_overwrite and (not args.small_follower or i == 2)) or (args.cold_takeover and i == 2):
            _, common = lab.member(i)
            # Seed consumes 21 frames. General admission withholds 2 * 33.
            blocks = 21 + protected * 6 + 2 * 33 - args.one_short
            if args.cold_takeover:
                blocks = 21 + 32 + 2 * 7 + 32 + tail
            lab.run('pool', 'create', POOL, *common, '--file-devices',
                    '--member-bytes', str(2 * LABEL_AREA + blocks * BLOCK))
            lab.run('filesystem', 'create', f'{POOL}/{FS}', *common)
        elif args.reclaim_follower and (i == 2 or args.reclaim_peak == 'fit'):
            blocks = {'fit': 19, 'short': 18, None: 64}[args.reclaim_peak]
            _, common = lab.member(i)
            lab.run('pool', 'create', POOL, *common, '--file-devices', '--reclaimable',
                    '--member-bytes', str(2 * LABEL_AREA + blocks * BLOCK))
            lab.run('filesystem', 'create', f'{POOL}/{FS}', *common)
        else:
            lab.init(i)
        with lab.mounted(i) as mount:
            durable(mount / 'source', b'' if args.reclaim_peak else DATA)
            for name, contents in siblings.items():
                durable(mount / name, contents)
            if args.rename_preflight:
                os.link(mount / 'source', mount / 'alias')
                durable(mount / 'occupied', b'independent inode')
        root = lab.seed(i)
        member, common = lab.member(i)
        lab.run('cluster', 'filesystem-enroll', f'{POOL}/{FS}', *common,
                '--root', root, '--slot', str(slot), '--state-dir', journal(i), '--create')
        return root, (member, fingerprint(member))

    seeded = {i: enroll(i, i if i in SLOTS else 1) for i in (*SLOTS, 4)}
    root = seeded[1][0]
    require(all(seed == root for seed, _ in seeded.values()), 'not an identical seed')

    def command(slot, *, which=None, bootstrap=False, control=False, holders=False):
        which = slot if which is None else which
        member, _ = lab.member(slot)
        cmd = ['cluster', 'voter', '--pool-id', POOL, '--dataset-id', FS,
               '--root', root, '--slot', str(slot), '--state-dir', journal(which),
               '--ca', certificate('ca.der'), '--private-key', certificate(f'v{slot}.key'),
               '--peer-address', *ADDRS, '--peer-name', 'v1', 'v2', 'v3',
               '--peer-incarnation', '1', '1', '1', '--peer-certificate',
               *[certificate(f'v{i}.der') for i in SLOTS]]
        if control:
            return [*cmd, '--control-only']
        cmd.extend(['--filesystem-member', member, '--filesystem-member-id', f'{slot:02x}' * 16])
        if holders:
            cmd.extend(['--holder-service-address', f'127.0.0.1:{17660 + slot}',
                        '--holder-service-incarnation', '1',
                        '--holder-service-certificate', certificate(f's{slot}.der'),
                        '--holder-service-key', certificate(f's{slot}.key'),
                        '--writer-id', 'aa' * 16, 'bb' * 16, '--writer-incarnation', '1', '1',
                        '--writer-certificate', certificate('w1.der'), certificate('w2.der')])
            if waiter or args.unprivileged_holder is not None:
                for flag, value in (('--writer-id', 'cc' * 16),
                                    ('--writer-incarnation', '1'),
                                    ('--writer-certificate', certificate('w3.der'))):
                    cmd.insert(cmd.index(flag) + 3, value)
        return [*cmd, '--bootstrap-filesystem'] if bootstrap else cmd

    def refusal(slot, text, **kwargs):
        r = lab.run(*command(slot, **kwargs), check=False)
        message = r.stderr.decode(errors='replace')
        require(r.returncode == 1 and text in message and 'listening on' not in message
                and 'confirmed a fresh majority' not in message,
                f'expected {text}: {r.returncode} {r.stdout!r} {message}')

    def boundary(i):
        return json.loads((journal(i) / 'image').read_bytes()[40:])

    with socket.socket() as blocked:
        blocked.bind(('127.0.0.1', 17661))
        blocked.listen()
        refusal(1, 'No such file', which=5, holders=True)
    refusal(1, 'FilesystemBindingMismatch', which=4)
    refusal(1, 'invalid pool log or voter identity', control=True)
    refusal(2, 'pristine enrolled slot 1', bootstrap=True)
    require(not journal(5).exists() and all(boundary(i)['end'] == 0 for i in SLOTS),
            'a rejected start changed an enrolled journal')

    running = {}
    traces = {}
    if args.measure_read == 'trace' or args.trace_overwrite:
        trace = args.work / 'trace.so'
        source = Path(__file__).resolve().parents[1] / 'performance/hosted-singleton/trace.c'
        sp.run(['cc', '-O2', '-shared', '-fPIC', source, '-o', trace, '-ldl'], check=True)
        traces = {s: args.work / f'voter-{s}.trace' for s in SLOTS}
    inject = args.journal_cut in ('absent', 'replicated')
    if inject or args.hold_follower_apply:
        shim = args.work / 'cut-journal.so'
        sp.run(['cc', '-std=c11', '-O2', '-Wall', '-Wextra', '-Werror', '-shared', '-fPIC',
                Path(__file__).with_name('cut-journal.c'), '-o', shim, '-ldl'], check=True)

    def start(attempt, slot, *, cli=args.cli, stderr=None, **kwargs):
        log = args.work / f'{attempt}-{slot}.log'
        env = None
        if traces and attempt == 'mounted':
            env = dict(os.environ, LD_PRELOAD=str(trace), TIDEFS_QA_TRACE=str(traces[slot]),
                       TIDEFS_QA_MEMBER=str(seeded[slot][1][0]))
        if (inject or args.hold_follower_apply) and attempt == 'mounted':
            target = journal(slot) if args.journal_cut == 'replicated' else journal(slot) / 'image.next'
            env = dict(os.environ, LD_PRELOAD=str(shim), TIDEFS_TEST_CUT_TARGET=str(target),
                       TIDEFS_TEST_CUT_ARM=str(args.work / f'arm-{slot}'))
            if args.hold_follower_apply:
                env.update(TIDEFS_TEST_CUT_TARGET=str(seeded[slot][1][0]),
                           TIDEFS_TEST_APPLY_HELD=str(args.work / f'held-{slot}'))
        with log.open('wb') as out:
            proc = sp.Popen([cli, *command(slot, holders=True, **kwargs)],
                            stdout=out, stderr=out if stderr is None else stderr, env=env)
        running[slot] = (proc, log)

    def reported(slot, text):
        proc, log = running[slot]
        message = log.read_text(errors='replace')
        require(proc.poll() is None, f'voter {slot} exited: {message}')
        return text in message

    def stop():
        for proc, _ in running.values():
            if proc.poll() is None:
                proc.kill()
        for proc, _ in running.values():
            proc.wait(timeout=5)
        running.clear()

    def kill(slot):
        proc, _ = running.pop(slot)
        if proc.poll() is None:
            proc.kill()
        proc.wait(timeout=5)

    def ready(earlier, slots=SLOTS):
        return all(reported(i, 'holder service on') for i in slots) and any(
            reported(i, 'confirmed a fresh majority') for i in slots) and all(
            (record := boundary(i))['committed'] is not None
            and record['committed']['leader_id'] > earlier for i in slots)

    def current_leader(slots=SLOTS):
        # The CLI reports readiness only once. Its first leader may no
        # longer hold the term when this mount starts the cut.
        leader = common_leader([boundary(s) for s in slots])
        require(leader is not None, 'no common leader before cut')
        return leader

    def cut_leader_keep_voter_two(seconds=12):
        # The first readiness line can predate the suffix replay.
        leader, term = current_leader()
        require(leader != 2, 'caught-up voter 2 leads; cannot leave it in the surviving pair')
        print(f'cutting current leader {leader} in term {term} after voter 2 caught up', flush=True)
        kill(leader)
        stopped = boundary(leader)['vote']
        require(stopped['committed'] and stopped['leader_id']['term'] == term
                and stopped['leader_id']['voted_for'] == leader, 'leader changed during replay cut')
        wait_for(lambda: ready(term, (2, 4 - leader)),
                 'caught-up pair did not elect a new leader', seconds=seconds)

    @contextmanager
    def trace_election(leader, term):
        # Read only the atomically replaced images. No voter RPCs or
        # member reads while the application is blocked in the kernel.
        pair = tuple(s for s in SLOTS if s != leader)
        stop_trace = Event()
        started = None

        def sample():
            previous = {}
            while not stop_trace.wait(.005):
                if started is None:
                    continue
                for slot in pair:
                    r = boundary(slot)
                    vote = r['vote']
                    commit = r['committed']['leader_id']
                    if previous.get(slot) != (vote, commit):
                        previous[slot] = (vote, commit)
                        status = 'elected' if vote['committed'] else 'voted'
                        who = vote['leader_id']
                        print(f"{time.monotonic() - started:.3f}s voter {slot}: {status} "
                              f"{who['voted_for']} term {who['term']}, log term {commit}", flush=True)
                if all(commit > term for _, commit in previous.values()):
                    return

        # Start the worker before the cut, outside the timed call.
        with ThreadPoolExecutor(max_workers=1) as pool:
            trace = pool.submit(sample)
            try:
                kill(leader)
                if args.sync_minority or args.return_cut == 'minority':
                    kill(pair[1])
                started = time.monotonic()
                yield pair, started
            finally:
                stop_trace.set()
                trace.result()

    def applied(slot, count, index):
        # A takeover can advance the generation without applying a
        # write. Require the exact cursor in matching root copies.
        path = seeded[slot][1][0]
        roots = root_slots(path)
        return (roots[:2] == roots[2:]
                and applied_position(path, max(roots, key=root_generation)) == (count, index))

    def wait_after_eio(pair, term, started):
        for slot in pair:
            record = boundary(slot)
            vote = record['vote']['leader_id']
            print(f"at EIO: voter {slot} voted for {vote['voted_for']} in term {vote['term']}; "
                  f"committed term {record['committed']['leader_id']}", flush=True)
        if args.sync_minority:
            start('restore', pair[1])
        wait_for(lambda: all(boundary(s)['committed']['leader_id'] > term for s in pair),
                 'survivors did not commit a new term after EIO', interval=.005)
        print(f'both survivors recorded a newer commit by {time.monotonic() - started:.3f}s',
              flush=True)

    def check_blocked_writer(slots, *, recalled, grant=1):
        floor = max(boundary(s)['committed']['index'] for s in slots)
        wait_for(lambda: all(boundary(s)['committed']['index'] == floor for s in slots),
                 'voters did not settle before the replacement attempt')
        # In this fixture each writer receives its first grant in enrollment order.
        target, argv = mount_cmd(grant + 1)
        refused = lab.run(*argv, check=False)
        holder = ('aa' if grant == 1 else 'bb') * 16
        diagnostic = (f'outstanding reservations at applied index {floor + 1}:'
                      f' holder={holder} incarnation=1 grant={grant} mode=write '
                      f'recall-requested={str(recalled).lower()};')
        require(refused.returncode == 1 and not target.is_mount()
                and b'filesystem writer is blocked' in refused.stderr and diagnostic.encode() in refused.stderr,
                f'wrong reservation after unmount: {refused.stderr!r}')
        wait_for(lambda: all(boundary(s)['committed']['index'] == floor + 1 for s in slots),
                 'replacement proposed something besides the Busy attempt')
        print(diagnostic, flush=True)

    def recover_saved_return(release_index=None, *, fail_stdout=False):
        state = args.work / 'holder-1'
        files = tuple(state.iterdir())
        require(sum(p.suffix == '.returned' for p in files) == 1, 'holder did not save its drain')
        before = {p: fingerprint(p) for p in files}
        argv = ['cluster', 'filesystem-recover-return', '--grant', '1', *holder_options(1)]
        if fail_stdout:
            with open('/dev/full', 'wb') as full:
                result = sp.run([args.cli, *argv], stdout=full, stderr=sp.PIPE, timeout=15)
        else:
            result = lab.run(*argv, check=False)
        if release_index is None:
            require(result.returncode == 2 and not result.stdout
                    and b'return unconfirmed:' in result.stderr,
                    f'recovery without voters did not stay unconfirmed: {result.stderr!r}')
            print('saved return stayed unconfirmed without voters', flush=True)
        else:
            prefix = f'return confirmed: holder {"aa" * 16} incarnation 1 grant 1 committed at index {release_index}'
            receipt = re.escape(prefix) + r' \(voter [123]\)'
            if fail_stdout:
                require(result.returncode == 1 and re.fullmatch(
                    'cluster filesystem-recover-return: ' + receipt
                    + r'; could not deliver return receipt to stdout: [^\n]+; retry with the same saved checkpoint\n',
                    result.stderr.decode()), f'failed stdout hid the confirmed return: {result.stderr!r}')
                print(result.stderr.decode().strip(), flush=True)
            else:
                require(result.returncode == 0 and not result.stderr
                        and re.fullmatch(receipt + '\n', result.stdout.decode()),
                        f'recovery did not report the original release: {result.stdout!r} {result.stderr!r}')
                print(result.stdout.decode().strip(), flush=True)
        require({p: fingerprint(p) for p in state.iterdir()} == before, 'recovery changed saved holder state')

    def cut_return(leader, term):
        detach = ['umount', '-c', mount]
        if hold:
            cutting.set()
            detaching = time.monotonic()
            sp.run(detach, timeout=10, check=True)
            slot, size = dropped.get(timeout=6)
            require(slot == leader and size > 68 and client.poll() is None,
                    f'no protected return reply from leader {leader}: {slot}, {size} bytes')
            print(f'withheld {size} bytes from voter {slot}', flush=True)
        if args.stop_holder:
            client.kill()
            require(client.wait(timeout=5) == -signal.SIGKILL and time.monotonic() - detaching < 3,
                    'holder did not die within the first return RPC')
            stop()
            cutting.clear()
            hold.resume.set()
            if args.check_recovered_return:
                recover_saved_return()
            pair = tuple(s for s in SLOTS if s != leader)
            for s in pair:
                start('return-cold', s)
            print(f'holder killed before {args.return_cut} reply; restarted voters {pair}', flush=True)
            return pair

        with trace_election(leader, term) as (pair, started):
            if hold:
                # Stay inside the three-second per-RPC bound. A
                # slow test cannot claim it cut the first reply.
                require(started - detaching < 3 and client.poll() is None,
                        'holder may have retried before leader loss')
                cutting.clear()
                hold.resume.set()
            else:
                # No path canonicalization between leader loss and detach.
                sp.run(detach, timeout=10, check=True)
            status = client.wait(timeout=32)
            print(f'unmounted after losing voter {leader}: holder exit {status} '
                  f'in {time.monotonic() - started:.3f}s: {log.read_text().strip()}', flush=True)
        if args.return_cut == 'minority':
            require(status != 0 and 'unconfirmed' in log.read_text(),
                    'isolated holder did not report an unconfirmed return')
            start('restore', pair[1])
        else:
            require(status == 0, 'old holder did not confirm its return')
        return pair

    def return_history(slot, after):
        # The first holder owns grant 1. Before its successor starts, the
        # only possible normal commands after the writes are recall/release.
        rows = []
        for term, index, payload in journal_commands(journal(slot), committed_only=True):
            if index <= after:
                continue
            require(len(payload) >= 80 and payload[:5] == b'TDLG\x01' and payload[5] in (5, 6)
                    and payload[8:40] == bytes.fromhex(POOL + FS)
                    and payload[48:80] == bytes.fromhex('aa' * 16) + struct.pack('<QQ', 1, 1),
                    f'voter {slot}: unexpected command or grant at {index}')
            rows.append((term, index, payload))
        return rows

    def check_unused_offer(target, waiting, log):
        leader, term = current_leader()
        match = re.search(r'queued writer ticket (\d+);', log.read_text())
        require(match, 'no ticket before activation')
        ticket = int(match[1])

        def history(slot):
            return [(t, i, p) for t, i, p in journal_commands(journal(slot), committed_only=True)
                    if i >= ticket]

        hold.allow_poll.set()
        slot, size = dropped.get(timeout=3)
        cutting.clear()  # The same protocol carries the later withdrawal.
        require(slot == leader and size > 68 and waiting.poll() is None and not target.is_mount(),
                'no protected offer held for the waiting writer')
        issued = history(leader)
        # Queue writer 2, release grant 1, activate the original ticket.
        require([p[5] for _, _, p in issued] == [9, 6, 4]
                and issued[0][1] == ticket and issued[2][2][48:] == struct.pack('<Q', ticket)
                and issued[1][2][48:80] == bytes.fromhex('aa' * 16) + struct.pack('<QQ', 1, 1),
                'the held reply did not follow release and activation of the queued ticket')
        if args.issue_cut == 'kill':
            waiting.kill()
            require(waiting.wait(timeout=10) == -signal.SIGKILL and not target.is_mount(),
                    'waiter did not die before receiving the grant')
            hold.resume.set()
            state = args.work / 'holder-2'
            require(not list(state.glob('*.returned')), 'unattached waiter saved a drain')
            withdrawn = lab.run('cluster', 'filesystem-recover-handoff', *holder_options(2), check=False)
            require(withdrawn.returncode == 2 and not withdrawn.stdout
                    and b'handoff issued grant 2; withdrawal not confirmed' in withdrawn.stderr,
                    f'activation race was not reported as the exact grant: {withdrawn.stderr!r}')
            recover = ['cluster', 'filesystem-recover-return', '--stopped-fuse', *holder_options(2)]
            result = lab.run(*recover, '--grant', '2')
            returned = re.fullmatch(rb'return confirmed: holder [a-f0-9]+ incarnation 1 grant 2 '
                                    rb'committed at index ([0-9]+) \(voter [123]\)\n', result.stdout)
            require(returned is not None, f'missing exact handoff receipt: {result.stdout!r}')
            release = int(returned[1])
            wait_for(lambda: all(boundary(s)['committed']['index'] >= release for s in SLOTS),
                     'queued recovery release did not settle')
            owner = bytes.fromhex('bb' * 16) + struct.pack('<QQ', 1, 2)
            for s in SLOTS:
                rows = history(s)
                require(rows[:-2] == issued and rows[-1][1] == release
                        and [p[5] for _, _, p in rows[-2:]] == [5, 6]
                        and all(p[48:80] == owner for _, _, p in rows[-2:]),
                        'queued recovery changed the history or returned another grant')
            print(f'killed waiter after ticket {ticket} activated; grant 2 returned at {release}', flush=True)
            return
        voters = SLOTS
        if args.waiter_election:
            kill(leader)
            voters = tuple(s for s in SLOTS if s != leader)
            if args.waiter_election == 'minority':
                kill(voters[1])
        interrupted = time.monotonic()
        if args.issue_cut == 'signal':
            waiting.terminate()
            hold.resume.set()
        status = waiting.wait(timeout=18)
        hold.resume.set()
        message = log.read_text()
        elapsed = time.monotonic() - interrupted
        if args.waiter_election:
            print(f'voter {leader} stopped in term {term}; cleanup after {elapsed:.3f}s: {message.strip()}', flush=True)
        if args.waiter_election == 'minority':
            require(status == 1 and not target.is_mount()
                    and 'operation interrupted; withdrawal or return unconfirmed: timed out' in message
                    and 'unused grant returned' not in message and 'withdrawal committed' not in message,
                    'minority claimed to have cleaned up the unused grant')
            stop()
            for s in voters:
                start('unused-cold', s)
            wait_for(lambda: ready(term, voters), 'cold pair did not elect a leader')
            require(all(history(s) == issued for s in voters), 'cold election changed the issued grant')
            check_blocked_writer(voters, recalled=False, grant=2)
            return
        cause = 'operation interrupted' if args.issue_cut == 'signal' else 'timed out'
        require(status == 1 and not target.is_mount()
                and f'{cause}; unused grant returned; no filesystem mounted' in message,
                f'waiting writer failed to return the unused grant: {status}: {message}')
        # Withdrawal reports the issued serial, not another queue entry.
        # Only recall and release of that serial may follow activation.
        wait_for(lambda: all(len(history(s)) >= 5 for s in voters), 'missing unused grant return')
        rows = history(voters[0])
        returned = rows[3][0]
        require(all(history(s) == rows for s in voters) and rows[:3] == issued
                and all(t == term for t, _, _ in issued)
                and (returned > term if args.waiter_election else returned == term)
                and rows[4][0] == returned and [p[5] for _, _, p in rows[3:]] == [5, 6]
                and all(p[:5] == b'TDLG\x01' and p[8:40] == bytes.fromhex(POOL + FS)
                        for t, _, p in rows), 'inconsistent activation or unused grant history')
        _, recall, _ = rows[3]
        _, release, payload = rows[4]
        owner = bytes.fromhex('bb' * 16) + struct.pack('<Q', 1)
        require(rows[0][2][48:] == owner + struct.pack('<Q', 1) + certificate('w2.der').read_bytes()
                and all(p[48:80] == owner + struct.pack('<Q', 2) for _, _, p in rows[3:])
                and payload[80:104] == struct.pack('<QQQ', returned, 1, recall)
                and payload[104:] == certificate('w2.der').read_bytes()
                and f'previously issued unused grant 2 returned at committed index {release}' in message,
                f'wrong holder, recall or release for the unused grant: {message}')
        print(f'{args.issue_cut}: ticket {ticket} activated at {issued[-1][1]}, grant 2 returned at {release}',
              flush=True)

    def check_return_reply(leader, term, pair, after):
        original = return_history(leader, after)
        recall = args.return_cut == 'recall'
        require([p[5] for _, _, p in original] == ([5] if recall else [5, 6])
                and all(t == term for t, _, _ in original), 'wrong return boundary on stopped leader')
        if args.stop_holder:
            # Both followers have already committed in a newer term. No
            # process survived to renew a recall or finish the old return.
            require(all(return_history(s, after) == original for s in pair),
                    'cold pair changed the old return history')
            if recall:
                print(f'cold pair retained recall {original[0][1]} without release', flush=True)
                return
        # Wait for the second member of the pair to publish the commit.
        complete = []
        def settled():
            a, b = (return_history(s, after) for s in pair)
            if a and a == b and a[-1][2][5] == 6:
                complete.extend(a)
                return True
            return False
        wait_for(settled, 'survivors did not agree on the release')
        require(complete[:len(original)] == original and
                [p[5] for _, _, p in complete] == ([5, 5, 6] if recall else [5, 6]),
                'lost or duplicated return commands')
        t, index, _ = complete[-2]
        released, slot, payload = complete[-1]
        # Configuration 1 never changes in this fixed three-voter trial.
        require((t > term) == recall and released == t and slot > index
                and payload[80:104] == struct.pack('<QQQ', t, 1, index)
                and payload[104:] == certificate('w1.der').read_bytes(),
                'release did not name the current recall and writer')
        print(f'lost {args.return_cut} reply: recall {index} term {t}, one release at {slot}', flush=True)
        if args.check_recovered_return:
            prefix = tuple(journal_commands(journal(leader), committed_only=True))
            recover_saved_return(slot, fail_stdout=True)
            for s in SLOTS:
                check_retry_commands(journal(s), prefix)
            recover_saved_return(slot)
            recover_saved_return(slot)
            for s in SLOTS:
                check_retry_commands(journal(s), prefix)

    def after_sync_eio(fd, leader, pair, directory=None):
        # Only the pending case has to recover the original receipt.
        # Neither case can append an edit or publish the same root again.
        count = 2 if directory is None else 1
        prefix = committed_edits(journal(leader), count)
        if pending_sync:
            fail_with(errno.EIO, lambda: os.pread(fd, 1, 0), 'failed sync lost the pending edit')
        if directory is not None:
            fail_with(errno.EIO, lambda: os.listdir(directory), 'failed sync exposed a retained listing')
        wait_for(lambda: all(applied(s, count, prefix[-1][0]) for s in pair),
                 'pair did not apply the committed edit history')
        roots = {s: root_slots(seeded[s][1][0]) for s in pair}
        require(all(committed_edits(journal(s), count) == prefix for s in pair),
                'pair lost the committed edit before the second sync')
        os.fsync(fd if directory is None else directory)
        for s in pair:
            require(journal_edits(journal(s), count, committed_only=False) == prefix
                    and root_slots(seeded[s][1][0]) == roots[s],
                    f'voter {s} changed the edits or root sectors during sync')
        print(f'second sync confirmed {count} committed edit(s) on the same descriptor without republication',
              flush=True)

    def after_write_eio(fd, leader):
        # Do not sync away evidence of a pending edit. Both a clear queue
        # and the original journal prefix are needed before a different write.
        prefix = committed_edits(journal(leader), 1)
        require(all(journal_edits(journal(s), 1, committed_only=False) == prefix for s in SLOTS),
                'failed overwrite left a journal entry')
        require(os.pread(fd, len(DATA) + 1, 0) == DATA, 'old descriptor lost its original bytes')
        patch = b'LIVE'
        require(os.pwrite(fd, patch, 0) == len(patch), 'short independent write after election')
        return patch + DATA[len(patch):]

    try:
        if args.prior_bootstrap_cli:
            before = [boundary(slot) for slot in SLOTS]
            for leader, follower in ((args.cli, args.prior_bootstrap_cli),
                                     (args.prior_bootstrap_cli, args.cli)):
                start(f'mixed-{leader.name}', 2, cli=follower)
                start(f'mixed-{leader.name}', 3, cli=leader)
                wait_for(lambda: all(reported(i, 'listening on') for i in (2, 3)),
                         'mixed bootstrap listeners failed')
                result = sp.run([leader, *command(1, bootstrap=True)], capture_output=True, timeout=16)
                require(result.returncode == 1 and b'listening on' not in result.stderr
                        and b'cluster voter:' in result.stderr, f'mixed startup: {result.stderr!r}')
                stop()
                require([boundary(slot) for slot in SLOTS] == before, 'mixed genesis changed a journal')
            print('mixed bootstrap refused in both directions, journals unchanged', flush=True)
        start('initial', 2)
        if args.small_follower and args.exhaust_reply_cut:
            # Even a reachable voting majority cannot establish the third
            # member's limit. The same pristine journals must work afterward.
            before = [boundary(slot) for slot in SLOTS]
            refusal(1, 'Connection refused', bootstrap=True)
            require([boundary(slot) for slot in SLOTS] == before, 'partial genesis changed a journal')
            print('bootstrap without a third member refused before changing the journals', flush=True)
        start('initial', 3)
        start('initial', 1, bootstrap=True)
        wait_for(lambda: ready(0), 'initial three-voter majority or durable commitment missing')
        term = max(boundary(i)['committed']['leader_id'] for i in SLOTS)
        old = next(i for i in SLOTS if reported(i, 'confirmed a fresh majority'))
        print(f'initial filesystem quorum durably committed term {term}', flush=True)
        stop()
        refusal(1, 'pristine enrolled slot 1', bootstrap=True)
        start('alone', old)
        wait_for(lambda: reported(old, 'listening on'), 'old leader did not cold-open')
        time.sleep(1)
        require(not reported(old, 'confirmed a fresh majority'), 'one voter reported majority')
        stop()
        # To test the other pair at the mounted cut, leave the original
        # election intact instead of electing a replacement before mount.
        if not args.lose_slot_one:
            peers = tuple(i for i in SLOTS if i != old)
            for i in peers:
                start('cold', i)
            wait_for(lambda: ready(term, peers), 'surviving pair did not elect a new leader')
            start('cold', old)
            wait_for(lambda: ready(term), 'all three journals did not catch up to the new term')
            print('all three original journals recovered; a new term reached majority', flush=True)
    finally:
        stop()
    for _, (member, checksum) in seeded.values():
        require(fingerprint(member) == checksum, 'control-plane start changed filesystem member')
    print('wrong/missing journal, wrong mode, and repeated bootstrap refused; members unchanged')

    if not (args.mounted or args.virtiofs or args.mount_refused or args.lost_grant or waiter):
        return

    cutting = Event()
    dropped = Queue()
    streams = ObservationStreams() if args.observe_stream else None
    hold = HeldReply(RETURN_REPLIES[args.return_cut]) if args.return_cut in RETURN_REPLIES else None
    if refill:
        hold = HeldReply(EDIT)
    if args.delay_edit_reply or args.delay_read_reply:
        hold = DelayedReply(EDIT if args.delay_edit_reply else OBSERVE)
    if args.stall_edit_followers:
        hold = EditGate()
    if args.cut_edit_connect:
        hold = EditConnectCut()
    if args.recover_lost_grant or args.stop_during_acquire:
        hold = DirectGrantReply(paused=args.stop_during_acquire is not None)
    elif args.lost_grant:
        hold = HeldReply(QueueReply.protocol)
        hold.resume.set()  # Drop every reply, but let the client retry immediately.
    if args.issue_cut or args.lost_ticket or args.kill_waiter:
        hold = QueueReply()
    if args.stop_during_edit:
        hold = PausedReply(EDIT, 2)
    if args.stop_during_setup:
        hold = PausedReply(OBSERVE, 5)
    if stop_observation:
        hold = PausedReply(OBSERVE, 5, armed_only=True)
    if confirm_stop:
        hold = PausedReply(EDIT, 5, armed_only=True, pause_result=Queue())
        hold.resume.set()  # Drop edit replies during rename; pause the retry's reply later.
    if args.stop_after_refusal_confirmation:
        hold = PausedReply(OBSERVE, 5, pause_result=Queue(), cut_protocol=EDIT)
        hold.resume.set()  # Drop the edit reply first; hold only the later observation reply.
    relay = (args.reply_cut or args.exhaust_reply_cut or args.virtiofs_lost_reply or args.virtiofs_retry
             or args.litex_card_lost_edit or streams is not None or hold is not None)
    port = 17670 if relay else 17660
    def fail_with(err, action, failure):
        try:
            action()
        except OSError as exc:
            require(exc.errno == err, f'{failure}: {exc}')
        else:
            raise RuntimeError(failure)

    def directory_cell_locks():
        inode = ram_slot.stat().st_ino
        return [r for line in Path('/proc/locks').read_text().splitlines()
                if (r := line.split())[1:4] == ['OFDLCK', 'ADVISORY', 'WRITE']
                and int(r[5].rsplit(':', 1)[-1]) == inode]

    def recover_truncating_open(mount):
        with ExitStack() as recovery:
            def open_root():
                fd = os.open(mount, os.O_RDONLY | os.O_DIRECTORY)
                recovery.callback(os.close, fd)
                return fd

            sync_fd = open_root()
            for _ in range(63):
                open_root()
            fail_with(errno.EMFILE, open_root, 'sync handles escaped the directory limit')
            fail_with(errno.EIO, lambda: os.listdir(sync_fd), 'sync handle exposed a capture')
            fail_with(errno.EIO, lambda: os.stat(mount / 'source'), 'open resolved the edit')
            # Restart from the committed journals. Neither opening a handle
            # nor restoring a majority can stand in for explicit sync.
            stop()
            start('sync-rejoin', 1)
            wait_for(lambda: reported(1, 'holder service on'), 'lone voter did not restart')
            fail_with(errno.EIO, lambda: os.fsync(sync_fd), 'minority confirmed recovery')
            for s in (2, 3):
                start('sync-rejoin', s)
            wait_for(lambda: ready(0), 'no majority for recovery sync')
            fail_with(errno.EIO, lambda: os.stat(mount / 'source'), 'rejoin resolved the edit')
            os.fsync(sync_fd)
            fail_with(errno.EIO, lambda: os.listdir(sync_fd), 'recovered handle gained a capture')

    def interrupted_call(step, seconds, sweeps, action):
        # The relay never interrupts the edit route. Each sweep can
        # open at most one new observation connection per voter.
        before = streams.count()
        start = time.monotonic()
        try:
            with streams.interrupt(SLOTS, seconds):
                action()
        finally:
            elapsed = time.monotonic() - start
            connections = streams.count() - before
            print(f'{step} with {seconds}s cutoff: {elapsed:.3f}s, {connections} new connections',
                  flush=True)
        require(streams.interrupted_all(), f'{step} missed an interrupted route')
        require(connections <= sweeps * len(SLOTS), f'{step} exceeded {sweeps} sweeps')
        return elapsed

    def delayed_read(fd):
        time.sleep(.15)  # Open a new connection for the delayed reply.
        original = current_leader()
        hold.leader = original[0]
        require(os.pread(fd, 321, 17) == DATA[17:338], 'delayed read returned the wrong range')
        slot, size = dropped.get(timeout=1)
        require(slot == original[0] and size > 321 and not hold.fresh.is_set(),
                'first read did not consume the delayed leader reply')
        started = time.monotonic()
        try:
            require(os.pread(fd, 127, 0) == DATA[:127], 'wrong bytes after idle close')
        finally:
            print(f'read after {size} delayed bytes: {time.monotonic() - started:.3f}s, '
                  f'fresh={hold.fresh.is_set()} reused={hold.reused.is_set()}', flush=True)
        require(current_leader() == original, 'leader changed between reads')
        require(hold.fresh.is_set() and not hold.reused.is_set(),
                'expected only a fresh observation connection after idle close')

    def fail_before_send(action, reason):
        hold.blocked.set()
        try:
            fail_with(errno.EIO, action, reason)
        finally:
            hold.blocked.clear()
        attempts = []
        while not dropped.empty():
            attempts.append(dropped.get_nowait())
        # An explicit sync can probe again during the election window.
        require(len(attempts) in (3, 6, 9, 12) and all(
            sorted(attempts[i:i+3]) == list(SLOTS) for i in range(0, len(attempts), 3)),
            f'expected complete sweeps of refused connections: {attempts}')
        return len(attempts)

    def unsent_growth(fd):
        prior = tuple(journal_commands(journal(current_leader()[0]), committed_only=True))
        # Mount readiness requires a quorum, not every follower's command prefix.
        wait_for(lambda: all(tuple(journal_commands(journal(s), committed_only=committed)) == prior
                             for s in SLOTS for committed in (True, False)),
                 'voters did not reach a common command baseline before the send cut')
        if unsent_resize:
            grow = lambda: os.ftruncate(fd, len(DATA) + 6)
        else:
            grow = lambda: os.pwrite(fd, b'UNSENT', len(DATA))
        attempts = fail_before_send(grow, 'growth succeeded without an edit connection')
        require(attempts == 3, 'mount retried the unsent growth')
        for s in SLOTS:
            check_retry_commands(journal(s), prior)
        os.fsync(fd)
        observed = os.pread(fd, len(DATA) + 7, 0)
        require(observed == DATA, 'sync published unsent growth')
        if unsent_resize:
            require(os.fstat(fd).st_size == len(DATA), 'sync changed the size after an unsent resize')
        for s in SLOTS:
            check_retry_commands(journal(s), prior)
        print('all three edit connections failed before send; fsync preserved the original file', flush=True)

    def stalled_overwrite(fd):
        leader, term = current_leader()
        followers = [running[s][0] for s in SLOTS if s != leader]
        with ThreadPoolExecutor(max_workers=1) as pool:
            write = pool.submit(os.pwrite, fd, DATA[:2], 0)
            try:
                require(dropped.get(timeout=5) == leader, 'first edit missed the leader')
                for proc in followers:
                    proc.send_signal(signal.SIGSTOP)
                for proc in followers:
                    wait_for(lambda: os.waitid(os.P_PID, proc.pid, os.WSTOPPED | os.WNOHANG),
                             'follower did not stop', seconds=1, interval=.001)
                hold.allow.set()
                # Two probe intervals take at most 300 ms on this roster.
                time.sleep(.4)
                require(not filesystem_decisions(journal(leader), committed_only=False),
                        'leader proposed an edit without a fresh majority')
                require(not write.done(), 'overwrite returned while both followers were stopped')
            finally:
                hold.allow.set()
                for proc in followers:
                    proc.send_signal(signal.SIGCONT)
            require(write.result(timeout=10) == 2, 'short overwrite after follower stall')
        require(dropped.empty() and current_leader() == (leader, term),
                'first overwrite changed routes or leaders')
        print(f'voter {leader} completed one overwrite after both followers resumed', flush=True)

    def overwrite_during_apply(fd, mutate):
        leader, term = current_leader()
        pair = tuple(s for s in SLOTS if s != leader)
        arms = [args.work / f'arm-{s}' for s in pair]
        try:
            for arm in arms:
                arm.touch()
            require(os.pwrite(fd, DATA[:2], 0) == 2, 'overwrite needed follower apply')
            wait_for(lambda: all((args.work / f'held-{s}').exists() for s in pair),
                     'both followers must stop inside member apply', interval=.005)
            edits = committed_edits(journal(leader), 1)
            index = edits[0][0]
            require(applied(leader, 1, index) and all(committed_edits(journal(s), 1) == edits for s in pair),
                    'missing leader apply or follower commit')
            started = time.monotonic()
            os.fsync(fd)
            elapsed = time.monotonic() - started
            require(current_leader() == (leader, term), 'election during follower publication')
            require(all(running[s][0].poll() is None and not applied(s, 1, index) for s in pair),
                    'follower exited or finished apply before sync')
            print(f'voter {leader} confirmed sync in {elapsed:.3f}s during follower apply', flush=True)
            started = time.monotonic()
            mutate()
            os.fsync(fd)
            elapsed = time.monotonic() - started
            both = committed_edits(journal(leader), 2)
            end = both[-1][0]
            require(both[:1] == edits and end == index + 1 and applied(leader, 2, end),
                    'leader did not publish the second overwrite in order')
            wait_for(lambda: all(boundary(s)['committed']['index'] >= end for s in pair),
                     'missing follower commit during publication', interval=.005)
            require(current_leader() == (leader, term) and all(
                running[s][0].poll() is None and not applied(s, 1, index)
                and committed_edits(journal(s), 2) == both for s in pair),
                'expected both commits in the same term with follower publication still held')
            print(f'voter {leader} overwrote and synced in {elapsed:.3f}s during follower apply', flush=True)

            # With MAX_BATCH = 16, reply 17 can still acknowledge a new
            # entry against 16 committed edits. Reply 18 must wait for
            # apply. Restore the original bytes so the last write matters.
            for _ in range(15):
                require(os.pwrite(fd, DATA[7:13], 7) == 6, 'early backpressure')
            last = index + 16
            wait_for(lambda: all(boundary(s)['committed']['index'] == last for s in SLOTS),
                     'followers did not record 17 commits', interval=.005)
            with ThreadPoolExecutor(max_workers=1) as pool:
                final = pool.submit(mutate)
                try:
                    wait_for(lambda: all(len(filesystem_decisions(journal(s), committed_only=False))
                                         >= 18 for s in pair),
                             'next write did not reach both follower journals', seconds=2, interval=.005)
                    time.sleep(.2)  # Exceed a replication RPC interval on every slot.
                    pending = journal_edits(journal(leader), 18, committed_only=False)
                    require(not final.done() and pending[:2] == both and current_leader() == (leader, term),
                            'expected the same leader with the last overwrite pending')
                    for s in SLOTS:
                        require(committed_edits(journal(s), 17) == pending[:-1]
                                and journal_edits(journal(s), 18, committed_only=False) == pending,
                                f'voter {s} did not hold the last write at the replication limit')
                finally:
                    for arm in arms:
                        arm.unlink(missing_ok=True)
                final.result(timeout=10)
        finally:
            for arm in arms:
                arm.unlink(missing_ok=True)
        os.fsync(fd)
        wait_for(lambda: all(applied(s, 18, last + 1) for s in SLOTS), 'voters did not finish apply')
        require(current_leader() == (leader, term) and all(
            committed_edits(journal(s), 18) == pending for s in SLOTS),
            'a new term or different write completed after releasing the followers')
        print('write 18 waited behind 17 commits and finished after follower publication', flush=True)
        return pending

    def holder_options(number):
        state = args.work / f'holder-{number}'
        state.mkdir(mode=0o700, exist_ok=True)
        return ['--pool-id', POOL,
                        '--dataset-id', FS, '--root', root, '--holder-id', ('aa', 'bb', 'cc')[number - 1] * 16,
                        '--holder-incarnation', '1', '--state-dir', state, '--ca', certificate('ca.der'),
                        '--holder-certificate', certificate(f'w{number}.der'), '--holder-key', certificate(f'w{number}.key'),
                        '--service-address', *[f'127.0.0.1:{port + slot}' for slot in SLOTS],
                        '--service-name', 's1', 's2', 's3', '--service-incarnation', '1', '1', '1',
                        '--service-certificate', *[certificate(f's{slot}.der') for slot in SLOTS]]

    def mount_cmd(number):
        parent = args.work
        if (args.move_pending_mount or args.symlink_on_stop or args.replacement_on_stop) and number == 1:
            parent = args.work / 'original-parent'
            parent.mkdir(exist_ok=True)
        target = parent / f'cluster-mount-{number}'
        if args.byte_mount_path and number == 2:
            target = parent / os.fsdecode(b'cluster-mount-2-\xff')
        target.mkdir(exist_ok=True)
        return target, ['cluster', 'filesystem-mount', target, *holder_options(number)]

    def mount_identity(target):
        encoded = os.fsencode(target)
        for char, escape in ((b'\\', br'\134'), (b' ', br'\040'), (b'\t', br'\011'), (b'\n', br'\012')):
            encoded = encoded.replace(char, escape)
        matches = [fields for line in Path('/proc/self/mountinfo').read_bytes().splitlines()
                   if (fields := line.split())[4] == encoded]
        if not matches:
            return None
        fields, = matches
        at = fields.index(b'-')
        return (fields[0], fields[2], *fields[at + 1:at + 3])

    def require_disconnected(target, identity, persona=None):
        require(identity is not None and identity[2].startswith(b'fuse')
                and mount_identity(target) == identity, 'stopped holder changed the original FUSE mount')
        if persona is None:
            fail_with(errno.ENOTCONN, lambda: os.stat(target / 'source'),
                      'stopped FUSE channel did not reject lookup with ENOTCONN')
        else:
            # Without allow_other, the fixture's root identity cannot probe
            # an unprivileged mount: Linux rejects it before checking the channel.
            sp.run([sys.executable, '-B', '-c', '''
import errno, os, sys
try:
    os.stat(sys.argv[1])
except OSError as error:
    assert error.errno == errno.ENOTCONN, error
else:
    raise RuntimeError('disconnected mount still serves lookups')
''', target / 'source'], check=True, timeout=5, **persona)

    def check_size_warning(log, expected=None):
        warnings = [line for line in log.read_text().splitlines()
                    if line.startswith('cluster filesystem-mount: ') and 'file size' in line]
        want = [f'cluster filesystem-mount: {expected}'] if expected else []
        require(warnings == want, f'expected size warnings {want}, got {warnings}')

    def start_mount(number, *additional, env=None, stderr=None):
        target, argv = mount_cmd(number)
        argv.extend(additional)
        log = args.work / f'holder-{number}.log'
        with log.open('wb') as out:
            proc = sp.Popen([args.cli, *argv], stdout=out, stderr=out if stderr is None else stderr, env=env)
        def ready_mount():
            require(proc.poll() is None, f'mount exited: {log.read_text()}')
            return target.is_mount()
        try:
            wait_for(ready_mount, f'cluster mount did not start: {log}', seconds=22)
        except BaseException:
            proc.kill()
            proc.wait()
            raise
        return target, proc, log

    def check_rename_report(log, stage, route):
        lines = [line for line in log.read_text().splitlines() if 'first rename EIO' in line]
        prefix = f'cluster filesystem-mount: first rename EIO during {stage} '
        require(len(lines) == 1 and re.fullmatch(re.escape(prefix) + r'\([A-Za-z]+\); ' + route, lines[0]),
                f'wrong first rename report: {lines!r}')
        print(lines[0], flush=True)

    def gate_environment(arm, held, resume):
        shim = args.work / 'fuse-open-gate.so'
        sp.run(['cc', '-shared', '-fPIC', '-O2', '-Wall', '-Wextra', '-Werror',
                Path(__file__).with_name('fuse_open_gate.c'), '-o', shim, '-ldl'], check=True)
        return dict(os.environ, LD_PRELOAD=str(shim), TIDEFS_TEST_FUSE_OPEN_ARM=str(arm),
                    TIDEFS_TEST_FUSE_OPEN_HELD=str(held), TIDEFS_TEST_FUSE_OPEN_RESUME=str(resume))

    mounted = []
    stack = ExitStack()
    directory = ExitStack()
    extra_directories = []
    try:
        blocker = None
        if args.directory_ram_pressure:
            blocker = stack.enter_context(ram_slot.open('rb'))
            fcntl.flock(blocker, fcntl.LOCK_EX | fcntl.LOCK_NB)
        if args.mixed_cell:
            mixed = MixedCell(args.cli, args.work)
            stack.callback(mixed.saved.close)
            mixed.seed()
        if relay:
            stack.enter_context(relays(SLOTS, helpers['offers_alpn'], cutting, dropped, streams, hold))
            if isinstance(hold, (HeldReply, PausedReply, QueueReply)):
                stack.callback(hold.resume.set)
            if args.issue_cut:
                stack.callback(hold.allow_poll.set)
        floor = max(boundary(i)['committed']['index'] for i in SLOTS)
        if args.reclaim_follower or args.small_follower or args.cold_takeover:
            for i in (1, 3):
                start('mounted', i)
            wait_for(lambda: ready(0, (1, 3)), 'large pair failed to elect leader')
            start('mounted', 2)
        else:
            for i in SLOTS:
                start('mounted', i)
        wait_for(lambda: ready(0) and all(boundary(i)['committed']['index'] >= floor for i in SLOTS), 'no voter majority for mounted workload')
        if args.unprivileged_holder is not None:
            # Only the three test holders' own inputs need to be accessible.
            # Voter private keys, state and members remain root-only.
            args.work.chmod(0o711)
            fingerprints = {i: fingerprint(seeded[i][1][0]) for i in SLOTS}
            leader, _ = current_leader()
            baseline = tuple(journal_commands(journal(leader), committed_only=True))
            first = 'helper refusal' if args.silent_mount_helper or args.lose_mount_channel else 'ordinary'
            stranded = None
            for number, action in enumerate((first, 'signal', 'successor'), 1):
                target, argv = mount_cmd(number)
                target = target.resolve(strict=True)
                mount_log = args.work / f'holder-{number}.log'
                state = args.work / f'holder-{number}'
                for path in (state, target):
                    os.chown(path, uid, gid)
                for index, value in enumerate(argv):
                    if not isinstance(value, Path) or value.parent != certs:
                        continue
                    copy = state / value.name
                    shutil.copyfile(value, copy)
                    os.chown(copy, uid, gid)
                    argv[index] = copy
                refuse_unmount = args.refuse_unmount_helper and action == 'signal'
                env = None
                if action == 'helper refusal':
                    bin_dir = args.work / 'refusing-helper'
                    bin_dir.mkdir(mode=0o755)
                    bin_dir.chmod(0o755)
                    shim = bin_dir / 'fusermount3'
                    shim.write_text('''#!/usr/bin/python3
import os, socket, sys
if sys.argv[1:] == ['-h']:
    sys.exit(0)
with socket.socket(fileno=int(os.environ['_FUSE_COMMFD'])) as stream:
    stream.getpeername()
    real_helper = os.environ.get('TIDEFS_TEST_REAL_MOUNT_HELPER')
    if real_helper:
        # Keep the holder socket open until the real helper has attached.
        # Consume the real descriptor on a different socket without forwarding it.
        import array, stat, subprocess
        tx, rx = socket.socketpair()
        with tx, rx:
            env = dict(os.environ, _FUSE_COMMFD=str(tx.fileno()))
            subprocess.run([real_helper, *sys.argv[1:]], env=env,
                           pass_fds=(tx.fileno(),), check=True, timeout=5)
            tx.close()
            rx.settimeout(2)
            rights = array.array('i')
            payload, messages, flags, _ = rx.recvmsg(1, socket.CMSG_SPACE(rights.itemsize),
                                                      socket.MSG_CMSG_CLOEXEC)
            for level, kind, data in messages:
                assert (level, kind) == (socket.SOL_SOCKET, socket.SCM_RIGHTS)
                rights.frombytes(data)
            try:
                assert len(payload) == len(rights) == 1 and not flags & socket.MSG_CTRUNC
                device = os.fstat(rights[0])
                assert stat.S_ISCHR(device.st_mode) and device.st_rdev == os.stat('/dev/fuse').st_rdev
            finally:
                for fd in rights:
                    os.close(fd)
sys.exit(42)
''')
                    shim.chmod(0o755)
                    env = dict(os.environ, PATH=f'{bin_dir.resolve()}:{os.environ["PATH"]}')
                    if args.lose_mount_channel:
                        env['TIDEFS_TEST_REAL_MOUNT_HELPER'] = str(helper.resolve(strict=True))
                elif refuse_unmount:
                    bin_dir = args.work / 'refusing-unmount'
                    bin_dir.mkdir()
                    bin_dir.chmod(0o755)
                    shim = bin_dir / 'fusermount3'
                    shim.write_text('''#!/usr/bin/python3
import os, sys
if '-u' in sys.argv[1:]:
    with open(os.environ['TIDEFS_TEST_UNMOUNT_ATTEMPT'], 'w'):
        pass
    sys.exit(43)
helper = os.environ['TIDEFS_TEST_REAL_MOUNT_HELPER']
os.execv(helper, [helper, *sys.argv[1:]])
''')
                    shim.chmod(0o755)
                    attempt = state / 'unmount-attempt'
                    env = dict(os.environ, PATH=f'{bin_dir.resolve()}:{os.environ["PATH"]}',
                               TIDEFS_TEST_REAL_MOUNT_HELPER=str(helper.resolve(strict=True)),
                               TIDEFS_TEST_UNMOUNT_ATTEMPT=str(attempt))
                with mount_log.open('wb') as out:
                    holder = sp.Popen([args.cli, *argv], stdout=out, stderr=out, env=env, **persona)
                mounted.append((target, holder, mount_log))

                def mount_ready():
                    require(holder.poll() is None, f'unprivileged mount exited: {mount_log.read_text()}')
                    return mount_identity(target) is not None

                if action == 'helper refusal':
                    require(holder.wait(timeout=15) == 1, f'helper failure did not exit 1: {mount_log.read_text()}')
                    identity = mount_identity(target)
                    if args.lose_mount_channel:
                        require(identity is not None and identity[2:] == (b'fuse', b'tidefs-cluster'),
                                f'helper did not leave the original FUSE mount attached: {identity!r}')
                        stranded = target, identity
                        require_disconnected(target, identity, persona)
                    else:
                        require(identity is None, 'silent helper unexpectedly attached a mount')
                else:
                    wait_for(mount_ready, 'unprivileged mount did not attach', seconds=8)
                    status = dict(line.split(':', 1) for line in Path(f'/proc/{holder.pid}/status').read_text().splitlines())
                    require(all(int(value) == uid for value in status['Uid'].split())
                            and all(int(status[name], 16) == 0 for name in ('CapPrm', 'CapEff', 'CapAmb')),
                            'holder did not drop its identity and capabilities')
                    options = sp.check_output(['findmnt', '-rnf', '-M', target, '-o', 'OPTIONS'], text=True)
                    require({'rw', 'noatime', 'nodev', 'nosuid', 'noexec'} <= set(options.strip().split(',')),
                            f'unprivileged mount lost required options: {options}')
                    read_sync = '''
import os, sys
with open(sys.argv[1] + '/source', 'rb') as file:
    assert file.read() == bytes.fromhex(sys.argv[2])
    os.fsync(file.fileno())
fd = os.open(sys.argv[1], os.O_RDONLY | os.O_DIRECTORY)
try:
    os.fsync(fd)
finally:
    os.close(fd)
'''
                    sp.run([sys.executable, '-B', '-c', read_sync, target, DATA.hex()],
                           check=True, timeout=10, **persona)
                    identity = mount_identity(target) if action == 'signal' else None
                    if action == 'signal':
                        holder.terminate()
                    else:
                        sp.run([helper, '-u', '--', target], check=True, timeout=5, **persona)
                    status = holder.wait(timeout=15)
                    remaining = mount_identity(target)
                    require(status == 0 and remaining == identity,
                            f'unprivileged mount exit {status}, expected remaining mount {identity!r}, '
                            f'got {remaining!r}: {mount_log.read_text()}')
                    if action == 'signal':
                        require_disconnected(target, identity, persona)
                        if args.lose_mount_channel:
                            sp.run(['umount', '-c', target], check=True, timeout=5)
                        else:
                            stranded = target, identity
                leader, _ = current_leader()
                rows = tuple(journal_commands(journal(leader), committed_only=True))
                require(rows[:-3] == baseline and [p[:6] for _, _, p in rows[-3:]] ==
                        [b'TDLG\x01\x08', b'TDLG\x01\x05', b'TDLG\x01\x06'],
                        'unprivileged mount changed the prior history or failed its return')
                expected = bytes.fromhex(('aa', 'bb', 'cc')[number - 1] * 16) + struct.pack('<QQ', 1, number)
                require(rows[-1][2][48:80] == expected, 'unprivileged mount returned the wrong grant')
                wait_for(lambda: all(boundary(i)['committed']['index'] >= rows[-1][1] for i in SLOTS),
                         'voters did not settle on the unprivileged return')
                for i in SLOTS:
                    check_retry_commands(journal(i), rows)
                    require(fingerprint(seeded[i][1][0]) == fingerprints[i], 'unprivileged mount changed a member')
                baseline = rows
                if action == 'helper refusal':
                    require(mount_log.read_text().strip() == 'cluster filesystem mount: '
                            'fusermount closed its socket without sending a device descriptor; '
                            'fusermount exit status: 42; '
                            f'writer grant {number} returned at committed index {rows[-1][1]}',
                            f'wrong silent helper diagnostic: {mount_log.read_text()}')
                    outcome = 'disconnected mount still attached' if stranded else 'no attachment'
                    print(f'silent helper exit 42: {outcome}, grant {number} returned at {rows[-1][1]}', flush=True)
                elif refuse_unmount:
                    require(not attempt.exists(), 'signal attempted to invoke the unmount helper')
                    print(f'no unmount helper invoked; original mount disconnected, '
                          f'grant {number} returned at {rows[-1][1]}', flush=True)
                else:
                    description = 'signal at a non-UTF-8 path' if args.byte_mount_path and number == 2 else action
                    print(f'unprivileged {description}: exact bytes, file and directory fsync, '
                          f'grant {number} returned at {rows[-1][1]}', flush=True)
            if stranded:
                target, identity = stranded
                require(mount_identity(target) == identity, 'successors changed the disconnected mount')
                sp.run(['umount', '-c', target], check=True, timeout=5)
                require(mount_identity(target) is None, 'fixture did not detach the disconnected mount')
                print('original mount stayed attached through successor handback; fixture detached it', flush=True)
            return
        if args.observation_phase:
            target, holder, log = first = start_mount(1)
            mounted.append(first)
            with (target / 'source').open('rb', buffering=0) as file:
                fd = file.fileno()
                require(file.read() == DATA, 'wrong original bytes before refusing sync')
                os.fsync(fd)
                leader, term = current_leader()
                rows = tuple(journal_commands(journal(leader), committed_only=True))
                wait_for(lambda: all(tuple(journal_commands(journal(i), committed_only=True)) == rows
                                     for i in SLOTS), 'journals did not settle before sync')
                before = {i: fingerprint(seeded[i][1][0]) for i in SLOTS}
                logs = [(path, path.stat().st_size) for _, path in running.values()]
                if args.observation_phase == 'quorum':
                    for i in SLOTS:
                        if i != leader:
                            kill(i)
                    fail_with(errno.EIO, lambda: os.fsync(fd), 'minority acknowledged sync')
                else:
                    sibling = siblings['sibling-00']
                    saved_votes = {i: boundary(i)['vote'] for i in SLOTS}

                    def put_byte(file, at, byte):
                        require(os.pwrite(file.fileno(), byte, at) == 1, 'short fixture fault write')
                        os.fsync(file.fileno())

                    with ExitStack() as restored:
                        for i in SLOTS:
                            member = seeded[i][1][0]
                            require(member.parent == args.work and not member.is_symlink() and member.is_file(),
                                    'fault injection requires an owned disposable member file')
                            image = member.read_bytes()
                            at = image.find(sibling)
                            require(LABEL_AREA <= at < len(image) - LABEL_AREA - len(sibling)
                                    and image.find(sibling, at + 1) == -1, 'sibling payload is not unique')
                            raw = restored.enter_context(member.open('r+b', buffering=0))
                            require(os.pread(raw.fileno(), 1, at) == sibling[:1], 'wrong fault byte')
                            restored.callback(put_byte, raw, at, sibling[:1])
                            put_byte(raw, at, bytes([sibling[0] ^ 1]))
                        fail_with(errno.EIO, lambda: os.fsync(fd), 'damaged view acknowledged sync')
                        require(current_leader() == (leader, term) and all(
                            boundary(i)['vote'] == saved_votes[i] for i in SLOTS),
                            'election overlapped the local view refusal')
                reports = [line for path, at in logs
                           for line in path.read_bytes()[at:].decode(errors='replace').splitlines()
                           if line.startswith('cluster filesystem observation: barrier failed at ')]
                require(all(fingerprint(seeded[i][1][0]) == before[i] for i in SLOTS),
                        'failed sync changed a member')
                for i in SLOTS:
                    check_retry_commands(journal(i), rows)
                if args.observation_phase == 'quorum':
                    stop()
                    for i in SLOTS:
                        start('observation-cold', i)
                    wait_for(lambda: ready(term), 'no majority after the observation cut')
                os.fsync(fd)
                require(os.pread(fd, len(DATA), 0) == DATA, 'sync recovery changed the file')
            sp.run(['umount', '-c', target], check=True, timeout=10)
            require(holder.wait(timeout=15) == 0, f'holder did not return: {log.read_text()}')
            wait_for(lambda: all(any(cmd.startswith(b'TDLG\x01\x06') for _, _, cmd in
                                     journal_commands(journal(i), committed_only=True)) for i in SLOTS),
                     'missing grant return after observation refusal')
            result = tuple(journal_commands(journal(SLOTS[0]), committed_only=True))
            grant = result[-1][2]
            require(result[:-2] == rows and [cmd[5] for _, _, cmd in result[-2:]] == [5, 6]
                    and grant[48:80] == bytes.fromhex('aa' * 16) + struct.pack('<QQ', 1, 1),
                    'unexpected command while returning after observation refusal')
            for i in SLOTS:
                check_retry_commands(journal(i), result)
            successor = start_mount(2)
            mounted.append(successor)
            require((successor[0] / 'source').read_bytes() == DATA, 'successor read different bytes')
            sp.run(['umount', '-c', successor[0]], check=True, timeout=10)
            require(successor[1].wait(timeout=15) == 0, 'successor did not return its grant')
            require('first sync EIO during FSYNC (quorum barrier:' in log.read_text(),
                    'holder did not report failure of the final sync check')
            want = args.observation_phase.replace('-', ' ')
            prefix = f'cluster filesystem observation: barrier failed at {want}; voter {leader} round '
            if 'TIDEFS_TRACE_FILESYSTEM_OBSERVATION' in os.environ:
                report = next((line for line in reports if re.fullmatch(
                    re.escape(prefix) + r'[1-9][0-9]* \([A-Za-z]+\)', line)), None)
                require(report is not None, f'missing voter observation phase {want}: {reports}')
                if want == 'quorum':
                    require(not any('failed at local view' in line for line in reports),
                            f'minority reached a member view: {reports}')
                print(report, flush=True)
            else:
                require(not reports, f'voter traced an observation without opt-in: {reports}')
                print('no voter observation trace without opt-in', flush=True)
            print('sync returned EIO, recovered on the same descriptor, and returned the grant without an edit',
                  flush=True)
            return
        if ((args.signal_stop and not args.reply_cut) or args.stop_during_edit
                or args.stop_during_setup or args.stop_before_init or stop_observation):
            if args.stop_during_setup or args.stop_before_init:
                before = {i: fingerprint(seeded[i][1][0]) for i in SLOTS}
                target, argv = mount_cmd(1)
                log = args.work / 'holder-1.log'
                marker = args.work / 'mount-syscall-result'
                resume = args.work / 'mount-syscall-resume'
                env = gate_environment(args.work / 'unused-arm', marker, resume)
                target = target.resolve(strict=True)
                if args.stop_before_init:
                    require(os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt'),
                            'stop before init needs a private mount namespace')
                    env['TIDEFS_TEST_FUSE_BEFORE_INIT'] = str(target)
                else:
                    env['TIDEFS_TEST_FUSE_REFUSE_TARGET'] = str(target)
                with log.open('wb') as out:
                    proc = sp.Popen([args.cli, *argv], env=env, stdout=out, stderr=out)
                mounted.append((target, proc, log))
            else:
                env = None
                if gate_opcode or canceled_receive:
                    arm, held, resume = (args.work / f'observation-{name}' for name in ('arm', 'held', 'resume'))
                    env = gate_environment(arm, held, resume)
                    if canceled_receive:
                        env['TIDEFS_TEST_FUSE_EMPTY_RECEIVE'] = '1'
                    elif gate_opcode != 'OPEN':  # The shim defaults to OPEN.
                        env[f'TIDEFS_TEST_FUSE_{gate_opcode}'] = '1'
                target, proc, log = first = start_mount(1, env=env)
                mounted.append(first)
                require((target / 'source').read_bytes() == DATA, 'first holder read different bytes')
            identity = None if args.stop_during_setup else mount_identity(target)
            expected = DATA
            edit = ()
            if args.stop_during_edit:
                patch = b'QUORUM'
                expected = DATA[:7] + patch + DATA[7 + len(patch):]
                fd = os.open(target / 'source', os.O_RDWR)
                try:
                    with ThreadPoolExecutor(max_workers=1) as pool:
                        writing = pool.submit(os.pwrite, fd, patch, 7)
                        try:
                            slot, size = dropped.get(timeout=2)
                            require(size > 68 and not writing.done(), 'no protected reply held for the dispatched write')
                            edit = committed_edits(journal(slot), 1)
                            require(edit[0][1].startswith(b'TFSWRIT1'), 'held reply did not follow an overwrite')
                            proc.terminate()
                            pending = next(line for line in Path(f'/proc/{proc.pid}/status').read_text().splitlines()
                                           if line.startswith('ShdPnd:'))
                            require(int(pending.split()[1], 16) & (1 << (signal.SIGTERM - 1))
                                    and proc.poll() is None and not writing.done(),
                                    'holder did not keep SIGTERM pending while the reply was held')
                        finally:
                            hold.resume.set()
                        require(writing.result(timeout=5) == len(patch), 'dispatched write did not finish during stop')
                    require(proc.wait(timeout=30) == 0, f'holder did not return after the write: {log.read_text()}')
                finally:
                    # The stop closes the channel while this fd is open.
                    try:
                        os.close(fd)
                    except OSError as exc:
                        if exc.errno != errno.ENOTCONN:
                            raise
            if stop_observation:
                operation = gate_opcode or ('listing' if args.stop_during_listing else 'read')
                before = {i: fingerprint(seeded[i][1][0]) for i in SLOTS}
                libc = ctypes.CDLL(None, use_errno=True)
                read = libc.getdents64 if args.stop_during_listing else libc.read
                read.argtypes = [ctypes.c_int, ctypes.c_void_p, ctypes.c_size_t]
                read.restype = ctypes.c_ssize_t

                def read_once(fd):
                    # Observe the kernel's errno without Python's automatic EINTR retry.
                    buf = ctypes.create_string_buffer(4096 if args.stop_during_listing else 16)
                    count = read(fd, buf, len(buf))
                    return count, ctypes.get_errno() if count < 0 else None

                def open_once():
                    open_file = libc.open
                    open_file.argtypes = [ctypes.c_char_p, ctypes.c_int]
                    open_file.restype = ctypes.c_int
                    path, flags = {
                        'LOOKUP': (target / 'missing-during-stop', os.O_PATH),
                        'OPEN': (target / 'source', os.O_WRONLY | os.O_TRUNC
                                 if preflight == 'truncate-open' else os.O_RDONLY),
                        'OPENDIR': (target, os.O_RDONLY | os.O_DIRECTORY),
                    }[gate_opcode]
                    fd = open_file(os.fsencode(path), flags)
                    if fd < 0:
                        return fd, ctypes.get_errno()
                    os.close(fd)
                    return fd, None

                def stat_once(fd):
                    statx = libc.statx
                    statx.argtypes = [ctypes.c_int, ctypes.c_char_p, ctypes.c_int, ctypes.c_uint, ctypes.c_void_p]
                    statx.restype = ctypes.c_int
                    result = (ctypes.c_uint64 * 32)()  # Linux struct statx is 256 bytes.
                    # AT_EMPTY_PATH | AT_STATX_FORCE_SYNC, STATX_BASIC_STATS.
                    status = statx(fd, b'', 0x3000, 0x7ff, result)
                    return status, ctypes.get_errno() if status < 0 else None

                def write_once(fd):
                    pwrite = libc.pwrite
                    pwrite.argtypes = [ctypes.c_int, ctypes.c_char_p, ctypes.c_size_t, ctypes.c_int64]
                    pwrite.restype = ctypes.c_ssize_t
                    patch = b'QUORUM'
                    count = pwrite(fd, patch, len(patch), 7)
                    return count, ctypes.get_errno() if count < 0 else None

                def resize_once(fd):
                    truncate = libc.ftruncate
                    truncate.argtypes = [ctypes.c_int, ctypes.c_int64]
                    truncate.restype = ctypes.c_int
                    status = truncate(fd, 0)
                    return status, ctypes.get_errno() if status < 0 else None

                def rename_once():
                    rename = libc.rename
                    rename.argtypes = [ctypes.c_char_p, ctypes.c_char_p]
                    rename.restype = ctypes.c_int
                    status = rename(os.fsencode(target / 'source'), os.fsencode(target / 'stop-destination'))
                    return status, ctypes.get_errno() if status < 0 else None

                def sync_once(fd):
                    sync = libc.syncfs if sync_stop == 'mount' else libc.fsync
                    sync.argtypes = [ctypes.c_int]
                    sync.restype = ctypes.c_int
                    status = sync(fd)
                    return status, ctypes.get_errno() if status < 0 else None

                fd = None
                if gate_opcode == 'GETATTR':
                    fd = os.open(target if metadata == 'root' else target / 'source', os.O_PATH)
                elif gate_opcode in ('WRITE', 'SETATTR'):
                    fd = os.open(target / 'source', os.O_RDWR)
                elif sync_stop or confirm_stop:
                    fd = (os.open(target, os.O_RDONLY | os.O_DIRECTORY) if gate_opcode == 'FSYNCDIR'
                          else os.open(target / 'source', os.O_RDONLY))
                elif not gate_opcode:
                    fd = (os.open(target, os.O_RDONLY | os.O_DIRECTORY) if args.stop_during_listing
                          else os.open(target / 'source', os.O_RDONLY))
                try:
                    if confirm_stop:
                        cutting.set()
                        try:
                            fail_with(errno.EIO, lambda: os.rename(target / 'source', target / 'destination'),
                                      'rename did not lose its reply')
                        finally:
                            cutting.clear()
                        edit = committed_edits(journal(current_leader()[0]), 1)
                        index, command = edit[0]
                        require(command.startswith(b'TFSRENA1'), 'pending edit was not the rename')
                        wait_for(lambda: all(applied(i, 1, index) for i in SLOTS), 'rename did not apply on all voters')
                        before = {i: fingerprint(seeded[i][1][0]) for i in SLOTS}
                        hold.resume.clear()
                    with ThreadPoolExecutor(max_workers=1) as pool:
                        if gate_opcode:
                            arm.touch()
                            if gate_opcode == 'GETATTR':
                                calling = pool.submit(stat_once, fd)
                            elif gate_opcode == 'WRITE':
                                calling = pool.submit(write_once, fd)
                            elif gate_opcode == 'SETATTR':
                                calling = pool.submit(resize_once, fd)
                            elif gate_opcode == 'RENAME':
                                calling = pool.submit(rename_once)
                            elif sync_stop or confirm_stop:
                                calling = pool.submit(sync_once, fd)
                            else:
                                calling = pool.submit(open_once)
                        else:
                            cutting.set()
                            calling = pool.submit(read_once, fd)
                        try:
                            if gate_opcode:
                                wait_for(lambda: held.exists() and held.stat().st_size != 0,
                                         f'kernel did not send {gate_opcode}', seconds=5)
                                if gate_opcode == 'GETATTR':
                                    require((int(held.read_text()) == 1) == (metadata == 'root'),
                                            'GETATTR targeted the wrong inode')
                                cutting.set()
                                resume.touch()
                            replies = hold.pause_result if confirm_stop else dropped
                            _, size = replies.get(timeout=5)
                            require(size > 0 and not calling.done() and proc.poll() is None, f'no mounted {operation} reply held')
                            proc.terminate()
                            if confirm_stop:
                                try:
                                    calling.result(timeout=0.25)
                                except TimeoutError:
                                    require(proc.poll() is None, 'holder stopped while confirmation was held')
                                else:
                                    raise RuntimeError('sync did not wait for pending rename confirmation')
                                cutting.clear()
                                hold.resume.set()
                            try:
                                result = calling.result(timeout=1.5)
                            except TimeoutError:
                                raise RuntimeError(f'mounted {operation} kept waiting after SIGTERM') from None
                            require(result == (-1, errno.EINTR), f'wrong mounted stop result: {result}')
                            require(proc.wait(timeout=2) == 0,
                                    f'SIGTERM did not stop the holder and return its grant: {log.read_text()}')
                        finally:
                            hold.resume.set()
                            cutting.clear()
                            if gate_opcode:
                                resume.touch(exist_ok=True)
                finally:
                    try:
                        if fd is not None:
                            os.close(fd)
                    except OSError as error:
                        if error.errno != errno.ENOTCONN:
                            raise
                if confirm_stop:
                    print('SIGTERM waited for the pending rename confirmation, then interrupted the sync barrier', flush=True)
                else:
                    print(f'SIGTERM interrupted the mounted {operation} before the reply was delivered', flush=True)
            elif canceled_receive:
                before = {i: fingerprint(seeded[i][1][0]) for i in SLOTS}
                # Exiting with an ordinary file fd can enqueue a forced
                # FUSE_FLUSH. An O_PATH fd has no FUSE file handle to flush.
                fd = os.open(target / 'source', os.O_PATH)
                statx = '''
import ctypes, sys
libc = ctypes.CDLL(None)
buf = (ctypes.c_uint64 * 32)()
sys.exit(libc.statx(int(sys.argv[1]), b'', 0x3000, 0x7ff, buf) != 0)
'''
                try:
                    # Check the calling path once and drain earlier requests.
                    call = [sys.executable, '-B', '-c', statx, str(fd)]
                    sp.run(call, pass_fds=(fd,), check=True, timeout=5)
                    arm.touch()
                    caller = sp.Popen(call, pass_fds=(fd,))
                    try:
                        wait_for(lambda: held.exists() and held.stat().st_size != 0,
                                 'holder did not see pending FUSE input', seconds=5)
                        require(caller.poll() is None, 'attribute caller did not wait for FUSE')
                        caller.kill()
                        require(caller.wait(timeout=2) == -signal.SIGKILL, 'attribute caller was not canceled')
                        resume.touch()
                        wait_for(lambda: 'FUSE device no longer readable' in log.read_text()
                                 or proc.poll() is not None, 'holder did not confirm an empty queue', seconds=2)
                        require(proc.poll() is None, f'FUSE queue did not become empty: {log.read_text()}')
                        proc.terminate()
                        try:
                            result = proc.wait(timeout=2)
                        except sp.TimeoutExpired:
                            raise RuntimeError('holder stayed in an empty FUSE receive after SIGTERM') from None
                        require(result == 0,
                                f'holder did not stop and return its grant: {log.read_text()}')
                    finally:
                        if caller.poll() is None:
                            resume.touch(exist_ok=True)
                            caller.kill()
                            caller.wait(timeout=10)
                finally:
                    os.close(fd)
                print('SIGTERM stopped the holder after the kernel canceled the queued request', flush=True)
            elif args.stop_before_init:
                try:
                    wait_for(lambda: marker.is_file() and marker.stat().st_size != 0,
                             'kernel attachment did not reach the pre-init gate', seconds=8)
                    identity = mount_identity(target)
                    require(identity is not None and identity[2].startswith(b'fuse')
                            and identity[3] == b'tidefs-cluster' and proc.poll() is None,
                            'pre-init gate did not hold the expected live mount')
                    proc.terminate()
                finally:
                    resume.touch(exist_ok=True)
                require(proc.wait(timeout=15) == 0,
                        f'holder did not stop and return before FUSE_INIT: {log.read_text()}')
                require('FUSE device and stop descriptor both readable before first receive' in log.read_text(),
                        'missing simultaneous FUSE and stop readiness')
                print('SIGTERM took priority over queued FUSE_INIT at the attached mount', flush=True)
            elif args.stop_during_setup:
                try:
                    _, size = dropped.get(timeout=5)
                    require(size > 0 and proc.poll() is None, 'no pre-mount observation reply held')
                    proc.terminate()
                    try:
                        result = proc.wait(timeout=1.5)
                    except sp.TimeoutExpired:
                        raise RuntimeError('holder did not return while the setup reply was held') from None
                finally:
                    hold.resume.set()
                require(result == 1 and not marker.exists() and target.is_dir() and not target.is_mount(),
                        f'SIGTERM did not refuse setup before attempting attachment: {log.read_text()}')
            else:
                before = {i: fingerprint(seeded[i][1][0]) for i in SLOTS}
                if not args.stop_during_edit:
                    proc.terminate()
                require(proc.wait(timeout=30) == 0,
                        f'SIGTERM did not stop the holder and return its grant: {log.read_text()}')
            if not args.stop_during_setup:
                require_disconnected(target, identity)
                sp.run(['umount', '-c', target], check=True, timeout=5)
            wait_for(lambda: all(any(cmd.startswith(b'TDLG\x01\x06') for _, _, cmd in
                                     journal_commands(journal(i), committed_only=True)) for i in SLOTS),
                     'missing grant return after SIGTERM')
            rows = tuple(journal_commands(journal(SLOTS[0]), committed_only=True))
            grants = [(index, cmd) for _, index, cmd in rows if cmd.startswith(b'TDLG\x01')]
            require(len(rows) == 3 + len(edit) and [cmd[5] for _, cmd in grants] == [8, 5, 6]
                    and grants[-1][1][48:80] == bytes.fromhex('aa' * 16) + struct.pack('<QQ', 1, 1)
                    and (not edit or grants[0][0] < edit[0][0] < grants[1][0]),
                    'SIGTERM did not release the original grant')
            if args.stop_during_setup:
                require(log.read_text().strip() == 'cluster filesystem mount: mount interrupted before attachment; '
                        f'writer grant 1 returned at committed index {grants[-1][0]}',
                        f'wrong canceled setup result: {log.read_text()}')
                print('SIGTERM returned before the setup reply was delivered, without attempting attachment', flush=True)
            for i in SLOTS:
                check_retry_commands(journal(i), rows)
                require(filesystem_decisions(journal(i), committed_only=True) == edit,
                        'SIGTERM changed the committed edit history')
            successor = start_mount(2)
            mounted.append(successor)
            if args.stop_during_listing or args.stop_during_opendir or preflight == 'rename':
                require(os.listdir(successor[0]) == ['source'], 'successor listed different names')
            name = 'destination' if confirm_stop else 'source'
            if confirm_stop:
                require(os.listdir(successor[0]) == [name], 'successor did not see the exact rename')
            require((successor[0] / name).read_bytes() == expected, 'successor read different bytes')
            sp.run(['umount', '-c', successor[0]], check=True, timeout=10)
            require(successor[1].wait(timeout=15) == 0, 'successor did not return')
            require(all(fingerprint(seeded[i][1][0]) == before[i] for i in SLOTS),
                    'SIGTERM or successor changed a member')
            if args.stop_during_edit:
                print(f'SIGTERM finished the dispatched write at index {edit[0][0]} before teardown', flush=True)
            print(f'SIGTERM returned grant 1 at index {rows[-1][1]}; successor read exact bytes', flush=True)
            return
        if args.symlink_on_stop or args.replacement_on_stop:
            require(os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt'),
                    'moved-mount stop test needs a private mount namespace')
            leader, _ = current_leader()
            baseline = tuple(journal_commands(journal(leader), committed_only=True))
            saved = {i: fingerprint(seeded[i][1][0]) for i in SLOTS}
            stderr = None
            if args.symlink_stop_full_stderr:
                reader, stderr = os.pipe()
                stack.callback(os.close, reader)
                stack.callback(os.close, stderr)
                capacity = fcntl.fcntl(stderr, fcntl.F_GETPIPE_SZ)
                require(os.write(stderr, bytes(capacity)) == capacity, 'short pipe fill')
            first = start_mount(1, stderr=stderr)
            mounted.append(first)
            target, holder, log = first
            old_identity = mount_identity(target)
            require(old_identity is not None and (target / 'source').read_bytes() == DATA,
                    'original mount did not serve the expected bytes')
            moved_parent = target.parent.with_name('moved-parent')
            moved = moved_parent / target.name
            other = args.work / 'unrelated-mount' if args.symlink_on_stop else target
            try:
                target.parent.rename(moved_parent)
                require(mount_identity(moved) == old_identity, 'rename changed the FUSE mount')
                target.parent.mkdir()
                other.mkdir()
                sp.run(['mount', '-t', 'tmpfs', 'stop-replacement', other], check=True, timeout=5)
                other_identity = mount_identity(other)
                require(other_identity is not None and other_identity[2:] == (b'tmpfs', b'stop-replacement'),
                        'fixture did not attach the unrelated mount')
                marker = other / 'marker'
                marker.write_bytes(b'unrelated bytes')
                if args.symlink_on_stop:
                    target.symlink_to(other, target_is_directory=True)
                holder.terminate()
                require(holder.wait(timeout=15) == 0, f'holder did not return after stop: {log.read_text()}')
                require_disconnected(moved, old_identity)
                require(mount_identity(other) == other_identity and marker.read_bytes() == b'unrelated bytes',
                        'stop detached or changed the unrelated mount')
                leader, _ = current_leader()
                rows = tuple(journal_commands(journal(leader), committed_only=True))
                token = bytes.fromhex('aa' * 16) + struct.pack('<QQ', 1, 1)
                require(rows[:-3] == baseline and [p[:6] for _, _, p in rows[-3:]] ==
                        [b'TDLG\x01\x08', b'TDLG\x01\x05', b'TDLG\x01\x06']
                        and rows[-1][2][48:80] == token, 'stop did not return the exact grant')
                wait_for(lambda: all(boundary(i)['committed']['index'] >= rows[-1][1] for i in SLOTS),
                         'voters did not settle on the return')
                for i in SLOTS:
                    check_retry_commands(journal(i), rows)
                if stderr is not None:
                    require(os.get_blocking(stderr), 'holder changed inherited stderr flags')
                    require(os.read(reader, capacity) == bytes(capacity), 'holder changed full stderr pipe')
                    print('full stderr pipe unchanged', flush=True)
                print(f'replacement preserved and original disconnected; grant 1 returned at {rows[-1][1]}',
                      flush=True)
                successor = start_mount(2)
                mounted.append(successor)
                require((successor[0] / 'source').read_bytes() == DATA, 'successor read different bytes')
                sp.run(['umount', '-c', successor[0]], check=True, timeout=5)
                require(successor[1].wait(timeout=15) == 0, 'successor did not return its grant')
                require(all(fingerprint(seeded[i][1][0]) == saved[i] for i in SLOTS), 'stop changed a member')
                require(mount_identity(moved) == old_identity and mount_identity(other) == other_identity,
                        'successor changed a stopped mount')
                sp.run(['umount', '-c', moved], check=True, timeout=5)
                require(mount_identity(moved) is None and mount_identity(other) == other_identity
                        and marker.read_bytes() == b'unrelated bytes', 'operator removed the wrong mount')
                print('successor read exact bytes; operator removed only the original mount', flush=True)
            finally:
                if target.is_symlink():
                    target.unlink()
                for path in (other, moved):
                    if mount_identity(path) is not None:
                        sp.run(['umount', '-c', '-l', path], check=True, timeout=5)
            return
        if args.mount_identity_preflight:
            require(os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt'),
                    'mount identity preflight needs a private mount namespace')
            launcher = args.work / 'refuse-mount-identity'
            sp.run(['cc', '-O2', '-Wall', '-Wextra', '-Werror',
                    Path(__file__).with_name('refuse_mount_identity.c'), '-o', launcher], check=True)
            before = tuple(journal_commands(journal(current_leader()[0]), committed_only=True))
            wait_for(lambda: all(tuple(journal_commands(journal(i), committed_only=b)) == before
                                 for i in SLOTS for b in (True, False)), 'journals did not settle')
            saved = {i: fingerprint(seeded[i][1][0]) for i in SLOTS}
            target, argv = mount_cmd(1)
            state = args.work / 'holder-1'
            for mode, extra in [('direct', []), ('queued', ['--handoff-timeout', '2'])]:
                result = sp.run([launcher, args.cli, *argv, *extra], capture_output=True, text=True, timeout=16)
                require(result.returncode == 1 and mount_identity(target) is None,
                        f'{mode} mount did not refuse incompatible identity: {result.stderr}')
                require(not any(state.iterdir()), f'{mode} preflight consumed holder state: {result.stderr}')
                for i in SLOTS:
                    check_retry_commands(journal(i), before)
                    require(fingerprint(seeded[i][1][0]) == saved[i], 'preflight changed a member')
                require('cannot verify mount target identity: Operation not supported' in result.stderr,
                        f'{mode} preflight reported the wrong error: {result.stderr}')
                print(f'{mode} mount refused unavailable identity without a writer request', flush=True)
            mounted.append(retry := start_mount(1))
            require((retry[0] / 'source').read_bytes() == DATA, 'compatible retry read different bytes')
            sp.run(['umount', '-c', retry[0]], check=True, timeout=10)
            require(retry[1].wait(timeout=15) == 0, 'compatible retry did not return')
            print('same holder incarnation mounted, read exact bytes, and returned its grant', flush=True)
            return
        if args.fuse_device_preflight:
            bogus_device = args.work / 'not-a-fuse-device'
            bogus_device.touch(exist_ok=False)
            saved = {i: fingerprint(seeded[i][1][0]) for i in SLOTS}

            def refuse(number, device_case, *extra):
                target, argv = mount_cmd(number)
                before = tuple(journal_commands(journal(current_leader()[0]), committed_only=True))
                wait_for(lambda: all(tuple(journal_commands(journal(i), committed_only=b)) == before
                                     for i in SLOTS for b in (True, False)), 'journals did not settle')
                # The child has a private copy of the mount table. The holder
                # and the parent namespace retain their original /dev/fuse.
                setup, expected = {
                    'missing': ('mount -t tmpfs -o mode=0755 tmpfs /dev; test ! -e /dev/fuse',
                                'cannot inspect /dev/fuse:'),
                    'regular': ('mount --bind "$1" /dev/fuse; test -f /dev/fuse',
                                '/dev/fuse is not a character device'),
                    'foreign': ('mount --bind /dev/null /dev/fuse; test -c /dev/fuse',
                                '/dev/fuse is device 1:3; expected FUSE device 10:229'),
                    'denied': ('mount -t tmpfs -o mode=0755 tmpfs /dev; mknod -m 000 /dev/fuse c 10 229',
                               'cannot open /dev/fuse read/write: Permission denied'),
                }[device_case]
                # Keep ownership of the fixture, but do not bypass the node's mode.
                launcher = (['setpriv', '--bounding-set=-dac_override,-dac_read_search', '--']
                            if device_case == 'denied' else [])
                r = sp.run(['unshare', '-m', '--propagation', 'private', 'sh', '-ec',
                            setup + '; shift; exec "$@"', 'fuse-preflight', bogus_device,
                            *launcher, args.cli, *argv, *extra], capture_output=True, timeout=16)
                message = r.stderr.decode(errors='replace').strip()
                print(f'preflight: {message}', flush=True)
                require(r.returncode == 1 and not target.is_mount(), 'invalid FUSE device mounted')
                for i in SLOTS:
                    check_retry_commands(journal(i), before)
                    require(fingerprint(seeded[i][1][0]) == saved[i], 'preflight changed a member')
                require(expected in message, 'missing local device error')
                require(not any((args.work / f'holder-{number}').iterdir()), 'preflight opened holder state')

            refuse(1, 'missing')
            first = start_mount(1)
            mounted.append(first)
            refuse(2, 'regular', '--handoff-timeout', '2')
            refuse(2, 'foreign', '--handoff-timeout', '2')
            refuse(2, 'denied', '--handoff-timeout', '2')
            require((first[0] / 'source').read_bytes() == DATA, 'preflight disturbed the existing writer')
            sp.run(['umount', first[0]], timeout=10, check=True)
            require(first[1].wait(timeout=15) == 0, 'original holder did not return')
            second = start_mount(2, '--handoff-timeout', '4')
            mounted.append(second)
            require((second[0] / 'source').read_bytes() == DATA, 'compatible successor read wrong bytes')
            sp.run(['umount', second[0]], timeout=10, check=True)
            require(second[1].wait(timeout=15) == 0, 'compatible successor did not return')
            print('cluster FUSE preflight refused four unusable devices without a writer request', flush=True)
            return
        if args.lost_grant:
            target, argv = mount_cmd(1)
            cutting.set()
            if args.stop_during_acquire:
                log = args.work / 'holder-1.log'
                marker = args.work / 'mount-syscall-result'
                env = gate_environment(args.work / 'unused-arm', marker, args.work / 'unused-resume')
                env['TIDEFS_TEST_FUSE_REFUSE_TARGET'] = str(target.resolve(strict=True))
                with log.open('wb') as out:
                    proc = sp.Popen([args.cli, *argv], env=env, stdout=out, stderr=out)
                mounted.append((target, proc, log))
                try:
                    slot, size = dropped.get(timeout=5)
                    require(size > 0 and proc.poll() is None, 'no protected acquisition reply held')
                    require(any(cmd.startswith(b'TDLG\x01\x08') and cmd[48:64] == bytes.fromhex('aa' * 16)
                                for _, _, cmd in journal_commands(journal(slot), committed_only=True)),
                            'no committed acquisition behind the held reply')
                    if args.stop_during_acquire in ('unconfirmed', 'kill'):
                        stop()
                    killed = args.stop_during_acquire == 'kill'
                    if killed:
                        proc.kill()
                    else:
                        proc.terminate()
                    try:
                        status = proc.wait(timeout=3)
                    except sp.TimeoutExpired:
                        raise RuntimeError('holder kept waiting for the acquisition after SIGTERM') from None
                    report = log.read_bytes()
                    require(not marker.exists() and target.is_dir(), 'mount attempted before receiving the grant')
                    if killed:
                        require(status == -signal.SIGKILL, f'holder did not die by SIGKILL: {status}')
                    else:
                        require(b'filesystem writer acquisition interrupted; ' in report,
                                f'wrong direct stop result: {report!r}')
                finally:
                    hold.resume.set()
                if args.stop_during_acquire in ('unconfirmed', 'kill'):
                    for i in SLOTS:
                        start('restore', i)
                    wait_for(lambda: ready(0), 'voters did not recover after the direct stop')
            else:
                failed = lab.run(*argv, check=False)
                status, report = failed.returncode, failed.stderr
                require(not dropped.empty(), 'no protected acquisition reply was lost')
            cutting.clear()
            killed = args.stop_during_acquire == 'kill'
            require(status == (-signal.SIGKILL if killed else 1) and not target.is_mount(),
                    'unconfirmed writer mounted or produced the wrong exit')
            print(f'direct writer: {report.decode(errors="replace").strip()}', flush=True)
            if args.recover_lost_grant or args.stop_during_acquire == 'return' or killed:
                if killed:
                    state = args.work / 'holder-1'
                    require(not list(state.glob('*.returned')), 'unattached process saved a drain')
                    recover = ['cluster', 'filesystem-recover-return', '--stopped-fuse', *holder_options(1)]
                    wrong = lab.run(*recover, '--grant', '2', check=False)
                    require(wrong.returncode != 0 and not wrong.stdout and not list(state.glob('*.returned')),
                            f'wrong serial advanced recovery: {wrong!r}')
                    result = lab.run(*recover, '--grant', '1', check=False)
                    match = re.fullmatch(rb'return confirmed: holder [a-f0-9]+ incarnation 1 grant 1 '
                                         rb'committed at index ([0-9]+) \(voter [123]\)\n', result.stdout)
                    require(result.returncode == 0 and match is not None,
                            f'could not recover grant without an acquisition reply: {result.stderr!r}')
                    index = int(match[1])
                    recovered = lab.run(*recover, '--grant', '1')
                    require(f'committed at index {index} '.encode() in recovered.stdout,
                            'return replay changed its receipt')
                else:
                    prefix = b'unused filesystem writer grant 1 returned at committed index '
                    require(prefix in report, 'the unused writer did not return its exact grant')
                    index = int(report.split(prefix, 1)[1].split(b';', 1)[0])
                wait_for(lambda: all(boundary(i)['committed']['index'] >= index for i in SLOTS),
                         'the voters did not settle on the unused release')
                for i in SLOTS:
                    _, (member, checksum) = seeded[i]
                    require(fingerprint(member) == checksum, 'unused grant changed a member')
                    committed = [(n, cmd) for _, n, cmd in journal_commands(journal(i), committed_only=True)
                                 if cmd.startswith(b'TDLG')]
                    require([cmd[5] for _, cmd in committed] == [8, 5, 6]
                            and all(cmd[48:64] == bytes.fromhex('aa' * 16) for _, cmd in committed)
                            and committed[-1][0] == index
                            and int.from_bytes(committed[-1][1][72:80], 'little') == 1,
                            f'voter {i} did not commit exactly the original acquire, recall and return')
                successor, proc, _ = start_mount(2)
                mounted.append((successor, proc, None))
                require((successor / 'source').read_bytes() == DATA, 'successor read different bytes')
                sp.run(['umount', '-c', successor], check=True, timeout=10)
                require(proc.wait(timeout=15) == 0, 'successor did not return its grant')
                print(f'exact unused grant released at index {index}; new writer mounted and returned', flush=True)
                return
            # The relay cannot tell a grant from a refusal. Ask a distinct
            # writer for an independently confirmed view of the reservation.
            check_blocked_writer(SLOTS, recalled=False)
            for _, (member, checksum) in seeded.values():
                require(fingerprint(member) == checksum, 'lost acquisition changed a member')
            require(b'filesystem writer grant unconfirmed; a reservation may remain' in report,
                    'the direct writer did not warn about a possible reservation')
            return
        if waiter:
            first = start_mount(1)
            mounted.append(first)
            before = {i: fingerprint(seeded[i][1][0]) for i in SLOTS}
            target, argv = mount_cmd(2)
            log = args.work / 'holder-2.log'
            if args.lost_ticket or args.kill_waiter:
                hold.leader, term = current_leader()
                cutting.set()
            timeout = args.waiter_pipe == 'timeout' or args.issue_cut == 'timeout' or args.lost_ticket
            withdraw = args.interrupt_waiter or args.waiter_pipe == 'timeout' or args.lost_ticket
            blocked = args.waiter_pipe in ('full', 'timeout')
            with ExitStack() as streams_out:
                out = streams_out.enter_context(log.open('wb'))
                err = streams_out.enter_context(open('/dev/full', 'wb')) if args.waiter_log_full else out
                if args.waiter_pipe:
                    # Keep both ends open and the writer blocking. No reads
                    # until the child exits, even when it must withdraw.
                    reader, err = os.pipe()
                    stack.callback(os.close, reader)
                    stack.callback(os.close, err)
                    capacity = fcntl.fcntl(err, fcntl.F_GETPIPE_SZ)
                    if blocked:
                        require(os.write(err, bytes(capacity)) == capacity, 'short pipe fill')
                seconds = '2' if timeout else '60'
                waiting = sp.Popen([args.cli, *argv, '--handoff-timeout', seconds], stdout=out, stderr=err)
            mounted.append((target, waiting, log))

            def committed(kind, voters=SLOTS):
                # Queue and Withdraw name the same enrolled writer and sequence.
                owner = bytes.fromhex('bb' * 16) + struct.pack('<QQ', 1, 1)
                return all(any(p[:6] == b'TDLG\x01' + bytes([kind]) and p[8:40] == bytes.fromhex(POOL + FS)
                               and p[48:80] == owner for _, _, p in journal_commands(journal(i), committed_only=True))
                           for i in voters)

            wait_for(lambda: committed(9), 'second holder did not queue')
            if args.kill_waiter:
                slot, size = dropped.get(timeout=4)
                require(slot == hold.leader and size > 68 and waiting.poll() is None
                        and 'queued writer ticket' not in log.read_text() and not target.is_mount(),
                        'committed ticket reached the waiter before the cut')
                recover = ['cluster', 'filesystem-recover-handoff', *holder_options(2)]
                live = lab.run(*recover, check=False)
                require(live.returncode == 1 and not live.stdout and b'needs exclusive custody' in live.stderr,
                        f'wrong live recovery refusal: {live.stderr!r}')
                waiting.kill()
                require(waiting.wait(timeout=10) == -signal.SIGKILL, 'waiter did not die by SIGKILL')
                cutting.clear()
                hold.resume.set()
                stop()
                minority = lab.run(*recover, check=False)
                require(minority.returncode == 2 and not minority.stdout
                        and b'withdrawal unconfirmed' in minority.stderr,
                        f'no-quorum recovery reported a decision: {minority.stderr!r}')
                for slot in SLOTS:
                    start('withdraw-cold', slot)
                wait_for(lambda: ready(term), 'all three voters did not recover after the ticket cut')

                wrong_seed = recover.copy()
                wrong_seed[wrong_seed.index('--root') + 1] = '01' * 32
                for command in (wrong_seed, ['cluster', 'filesystem-recover-handoff', *holder_options(1)]):
                    refused = lab.run(*command, check=False)
                    require(refused.returncode == 1 and not refused.stdout
                            and b'invalid Linux FUSE writer binding' in refused.stderr,
                            f'wrong binding advanced recovery: {refused.stderr!r}')
                require(not committed(10), 'a refused request changed the ticket')

                # The first command commits but cannot deliver its receipt.
                with open('/dev/full', 'wb') as sink:
                    failed = sp.run([args.cli, *recover], stdout=sink, stderr=sp.PIPE, timeout=15)
                require(failed.returncode == 1 and b'No space left on device' in failed.stderr,
                        f'receipt failure not reported: {failed.stderr!r}')
                wait_for(lambda: committed(10), 'withdrawal did not settle')
                retry = lab.run(*recover)
                require(re.fullmatch(rb'withdrawal confirmed: holder ' + b'bb' * 16
                                     + rb' incarnation 1 \(voter [123]\)\n', retry.stdout),
                        f'no confirmed withdrawal for the exact holder: {retry.stdout!r}')
                def queue_history(slot):
                    return [(t, i, p) for t, i, p in journal_commands(journal(slot), committed_only=True)
                            if p.startswith(b'TDLG')]
                rows = queue_history(SLOTS[0])
                require(all(queue_history(s) == rows for s in SLOTS)
                        and [p[5] for _, _, p in rows] == [8, 9, 10]
                        and rows[1][2][48:] == rows[2][2][48:] and rows[2][0] > term,
                        f'wrong committed withdrawal after term {term}: {[(t, i, p[5]) for t, i, p in rows]}')
                # A recalled mount may reject stat. Read the mount table
                # instead of sending a lookup through the fenced holder.
                require(mount_identity(first[0]) is not None and mount_identity(target) is None,
                        'withdrawal changed the mount table')
                require(not list((args.work / 'holder-2').glob('*.returned')),
                        'withdrawn holder left a grant checkpoint')
                sp.run(['umount', first[0]], timeout=10, check=True)
                require(first[1].wait(timeout=15) == 0, 'original holder did not return')
                third = start_mount(3, '--handoff-timeout', '4')
                mounted.append(third)
                require((third[0] / 'source').read_bytes() == DATA, 'replacement saw wrong bytes')
                sp.run(['umount', third[0]], timeout=10, check=True)
                require(third[1].wait(timeout=15) == 0, 'replacement did not return')
                require(all(fingerprint(seeded[s][1][0]) == before[s] for s in SLOTS),
                        'recovering the dead waiter changed a member')
                print(f'withheld ticket {rows[1][1]}; withdrew at {rows[-1][1]}; successor read exact bytes', flush=True)
                return
            if args.lost_ticket:
                # Never expose the ticket or close this connection early.
                # The handoff deadline must start a fresh withdrawal, not
                # another queue attempt. Both requests use the same ALPN.
                for kind in (9, 10):
                    slot, size = dropped.get(timeout=4)
                    require(slot == hold.leader and size > 68 and committed(kind, (slot,))
                            and waiting.poll() is None and not target.is_mount(),
                            f'no protected reply for committed command {kind}')
                    print(f'voter {slot}: withheld {size} bytes after command {kind}', flush=True)
                cutting.clear()
                hold.resume.set()
            elif not args.waiter_log_full and not args.waiter_pipe:
                wait_for(lambda: 'queued writer ticket' in log.read_text(), 'missing queue diagnostic')
            require(not target.is_mount(), 'waiting holder attached before grant return')
            if args.replace_waiter_mountpoint:
                original = target.with_name('original-waiter-mountpoint')
                identity = target.stat().st_ino
                target.rename(original)
                target.mkdir()
                replacement = target.stat().st_ino
                require(original.stat().st_ino == identity and replacement != identity,
                        'test did not replace the queued mount directory')
            if args.issue_cut:
                cutting.set()
                require(hold.poll.wait(timeout=3), 'no queued poll to activate')
            if withdraw:
                voters = SLOTS
                if args.waiter_election:
                    leader, term = current_leader()
                    kill(leader)
                    voters = tuple(s for s in SLOTS if s != leader)
                if args.interrupt_waiter:
                    waiting.terminate()
                status = waiting.wait(timeout=18)
                if args.waiter_election:
                    print(f'voter {leader} stopped in term {term}: {log.read_text().strip()}', flush=True)
                    require('withdrawal committed' in log.read_text(), 'pending ticket was not withdrawn')
                    wait_for(lambda: ready(term, voters), 'no newer majority for withdrawal')
                wait_for(lambda: committed(10, voters), 'second holder did not withdraw its ticket')
                if args.waiter_election or args.lost_ticket:
                    # No activation, replacement queue or second withdrawal before unmount.
                    def decisions(slot):
                        return [(t, i, p) for t, i, p in journal_commands(journal(slot), committed_only=True)
                                if p.startswith(b'TDLG')]

                    rows = decisions(voters[0])
                    require(all(decisions(s) == rows for s in voters[1:])
                            and [p[5] for _, _, p in rows] == [8, 9, 10]
                            and rows[1][0] == term and rows[1][2][48:] == rows[2][2][48:]
                            and (rows[2][0] == term if args.lost_ticket else rows[2][0] > term),
                            'expected exactly one withdrawal of the queued attempt')
                require(status == 1, 'withdrawn mount did not return its normal error status')
            sp.run(['umount', first[0]], timeout=10, check=True)
            require(first[1].wait(timeout=15) == 0, f'first holder handback failed: {first[2].read_text()}')
            if args.issue_cut:
                check_unused_offer(target, waiting, log)
                if args.waiter_election == 'minority':
                    require(all(fingerprint(seeded[i][1][0]) == before[i] for i in SLOTS),
                            'minority changed the filesystem')
                    print('cluster FUSE: cold pair retained the unused grant after minority refusal', flush=True)
                    return
            elif not withdraw:
                wait_for(lambda: waiting.poll() is not None or target.is_mount(), 'handoff did not finish')
                attached = target.is_mount()
                if attached:
                    require((target / 'source').read_bytes() == DATA, 'queued writer read wrong bytes')
                    sp.run(['umount', target], timeout=10, check=True)
                status = waiting.wait(timeout=15)
                print(f'queued writer status {status}', flush=True)
                if args.replace_waiter_mountpoint:
                    require(not attached, 'queued writer mounted on the replacement directory')
                    require(status == 1 and not original.is_mount() and target.stat().st_ino == replacement
                            and not any(target.iterdir()) and not any(original.iterdir()),
                            'replaced mountpoint was not left untouched')
                    match = re.search(r'mount directory changed before attachment; writer grant 2 '
                                      r'returned at committed index (\d+)', log.read_text())
                    require(match is not None, f'missing exact unused release: {log.read_text()}')
                    release = int(match[1])
                    wait_for(lambda: all(boundary(i)['committed']['index'] >= release for i in SLOTS),
                             'voters did not settle on the unused release')
                    owner = bytes.fromhex('bb' * 16) + struct.pack('<QQ', 1, 2)
                    history = tuple(journal_commands(journal(SLOTS[0]), committed_only=True))
                    ticket = next(i for _, i, p in history if p.startswith(b'TDLG\x01\x09'))
                    handoff = [(i, p) for _, i, p in history if i >= ticket]
                    require([p[:6] for _, p in handoff] == [b'TDLG\x01' + bytes([kind])
                                                           for kind in (9, 6, 4, 5, 6)]
                            and handoff[2][1][48:] == struct.pack('<Q', ticket)
                            and handoff[-1][0] == release and all(p[48:80] == owner for _, p in handoff[-2:]),
                            'wrong activation, recall or release for the unused grant')
                    for i in SLOTS:
                        check_retry_commands(journal(i), history)
                    print(f'replaced mount directory refused; unused grant 2 released at {release}', flush=True)
            if args.waiter_pipe:
                require(os.get_blocking(err), 'waiter changed the inherited stderr flags')
                os.set_blocking(reader, False)
                output = os.read(reader, capacity)
                if blocked:
                    require(output == bytes(capacity), 'waiter changed an undrained pipe')
                else:
                    log.write_bytes(output)
            if args.lost_ticket:
                message = log.read_text()
                require('queued writer ticket' not in message
                        and 'timed out; withdrawal committed; no filesystem mounted' in message,
                        f'waiter did not confirm withdrawal without its ticket: {message}')
            elif withdraw and not (blocked or args.waiter_log_full):
                require('queued writer ticket' in log.read_text()
                        and 'withdrawal committed; no filesystem mounted' in log.read_text(),
                        'second holder did not report queue and exact withdrawal')
            third = start_mount(3, '--handoff-timeout', '4')
            mounted.append(third)
            if not (withdraw or args.issue_cut or args.replace_waiter_mountpoint):
                require(attached and status == 0, 'queued writer failed to mount and hand back its grant')
            require((third[0] / 'source').read_bytes() == DATA, 'replacement saw wrong bytes')
            sp.run(['umount', third[0]], timeout=10, check=True)
            require(third[1].wait(timeout=15) == 0, f'third holder handback failed: {third[2].read_text()}')
            require(all(fingerprint(seeded[i][1][0]) == before[i] for i in SLOTS),
                    'writer handoff changed the filesystem')
            if args.issue_cut or args.replace_waiter_mountpoint:
                result = 'unused grant returned'
            else:
                result = 'ticket withdrew' if withdraw else 'queued writer mounted and returned its grant'
            print(f'cluster FUSE: {result}; distinct successor read exact bytes', flush=True)
            return
        if args.mount_election:
            bind_cover = args.mount_election == 'bind-cover'
            target_changed = bind_cover or args.mount_election in ('replaced', 'nonempty')
            if bind_cover:
                require(os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt'),
                        'bind cover test needs a private mount namespace')
            arm, held, resume = (args.work / f'setup-{stage}' for stage in ('arm', 'held', 'resume'))
            env = gate_environment(arm, held, resume)
            env['TIDEFS_TEST_FUSE_SETUP'] = '1'
            env['TIDEFS_TEST_FUSE_SETUP_SECOND'] = '1'
            target, argv = mount_cmd(1)
            log = args.work / 'holder-1.log'
            encoded = os.fsencode(target)
            for char, escape in ((b'\\', br'\134'), (b' ', br'\040'), (b'\t', br'\011'), (b'\n', br'\012')):
                encoded = encoded.replace(char, escape)

            cover = None

            def attached():
                return any(fields[4] == encoded and (cover is None or fields[0] != cover[0])
                           for line in Path('/proc/self/mountinfo').read_bytes().splitlines()
                           if (fields := line.split()))

            arm.touch()
            with log.open('wb') as out:
                client = sp.Popen([args.cli, *argv], stdout=out, stderr=out, env=env)
            mounted.append((target, client, log))
            try:
                wait_for(lambda: held.exists() and held.stat().st_size != 0,
                         'holder did not reach the setup gate', seconds=8, interval=.01)
                require(held.read_text().strip() == '0' and not attached(), 'wrong setup phase')
                if target_changed:
                    before = {s: fingerprint(seeded[s][1][0]) for s in SLOTS}
                    original = None
                    marker = target / 'keep'
                    contents = b'local file must stay visible'
                    if bind_cover:
                        initial = target.stat()
                        sp.run(['mount', '--bind', target, target], check=True, timeout=5)
                        cover = mount_identity(target)
                        covered = target.stat()
                        require(cover is not None and (covered.st_dev, covered.st_ino) ==
                                (initial.st_dev, initial.st_ino) and not any(target.iterdir()),
                                'bind cover did not preserve the original empty directory inode')
                        error = 'mount identity changed before attachment'
                    elif args.mount_election == 'replaced':
                        original = target.with_name('original-mount-directory')
                        target.rename(original)
                        target.mkdir()
                        error = 'mount directory changed before attachment'
                    else:
                        marker.write_bytes(contents)
                        error = 'need an empty mount directory'
                    target_inode = target.stat().st_ino
                    resume.touch()
                    wait_for(lambda: attached() or client.poll() is not None, 'mount setup did not finish')
                    require(not attached(), f'holder mounted on the {args.mount_election} directory')
                    require(client.wait(timeout=25) == 1, 'changed target did not refuse attachment')
                    match = re.search(re.escape(error) + r'; writer grant 1 '
                                      r'returned at committed index (\d+)', log.read_text())
                    require(match is not None, f'missing exact unused release: {log.read_text()}')
                    release = int(match[1])
                    wait_for(lambda: all(boundary(s)['committed']['index'] >= release for s in SLOTS),
                             'voters did not settle on the unused release')
                    require(all([p[5] for _, _, p in return_history(s, release - 2)] == [5, 6]
                                and return_history(s, release - 2)[-1][1] == release for s in SLOTS),
                            'wrong recall or release history for the unused grant')
                    require(target.stat().st_ino == target_inode, 'refused mount changed the target inode')
                    if bind_cover:
                        require(mount_identity(target) == cover and not any(target.iterdir()),
                                'refused mount changed the bind cover')
                        require(all(return_history(s, release - 2)[-1][2][48:80] ==
                                    bytes.fromhex('aa' * 16) + struct.pack('<QQ', 1, 1) for s in SLOTS),
                                'bind cover refusal returned a different grant')
                    elif original is not None:
                        require(not any(target.iterdir()) and not original.is_mount() and not any(original.iterdir()),
                                'refused mount changed the original or replacement directory')
                    else:
                        require(list(target.iterdir()) == [marker] and marker.read_bytes() == contents,
                                'refused mount changed the local directory contents')
                    print(f'{args.mount_election} target refused and unused grant returned at {release}', flush=True)
                else:
                    leader, term = current_leader()
                    with trace_election(leader, term) as (pair, _):
                        if args.mount_election == 'minority':
                            kill(pair[1])
                        started = time.monotonic()
                        resume.touch()
                        if args.mount_election == 'majority':
                            def mounted_or_failed():
                                require(client.poll() is None, f'mount returned after the cut: {log.read_text()}')
                                return attached()

                            wait_for(mounted_or_failed, 'FUSE did not attach on the surviving pair', seconds=8)
                            print(f'FUSE attached after {time.monotonic() - started:.3f}s', flush=True)
                            wait_for(lambda: ready(term, pair), 'attachment did not reach a newer majority')
                            require((target / 'source').read_bytes() == DATA, 'mount returned the wrong bytes')
                            sp.run(['umount', target], timeout=10, check=True)
                            require(client.wait(timeout=25) == 0, f'writer did not return after mount: {log.read_text()}')
                        else:
                            # Stay below quorum beyond the view check's budget,
                            # then restore it while the unused grant can be returned.
                            while time.monotonic() - started < 3.5:
                                require(not attached(), 'mount attached with a lone voter')
                                time.sleep(.025)
            finally:
                resume.touch(exist_ok=True)
            for slot in SLOTS:
                if slot not in running:
                    start('setup-rejoin', slot)
            wait_for(lambda: ready(0) and common_leader([boundary(s) for s in SLOTS]) is not None,
                     'voters did not recover after the setup cut')
            if args.mount_election == 'minority':
                require(client.wait(timeout=25) == 1 and not attached(), 'minority did not fail cleanly')
                message = log.read_text().strip()
                match = re.fullmatch(r'cluster filesystem mount: pre-mount quorum view check failed \([A-Za-z]+\); '
                                     r'first failed route: voter [123] \([A-Za-z]+\); '
                                     r'writer grant 1 returned at committed index (\d+)', message)
                require(match is not None, f'missing setup failure or exact unused release: {message}')
                release = int(match[1])
                wait_for(lambda: all(boundary(s)['committed']['index'] >= release for s in SLOTS),
                         'voters did not settle on the unused release')
                require(all((history := return_history(s, release - 2)) and
                            [p[5] for _, _, p in history] == [5, 6] and history[-1][1] == release
                            for s in SLOTS), 'wrong recall or release history for the unused grant')
                print(message, flush=True)
                print('minority mount refused and unused grant returned after quorum restored', flush=True)
            successor, owner, log = start_mount(2)
            mounted.append((successor, owner, log))
            require((successor / 'source').read_bytes() == DATA, 'successor read different bytes')
            sp.run(['umount', successor], timeout=10, check=True)
            require(owner.wait(timeout=25) == 0, f'successor could not return after setup: {log.read_text()}')
            require(all(not filesystem_decisions(journal(s), committed_only=False) for s in SLOTS),
                    'mount election changed the edit history')
            if target_changed:
                require(all(fingerprint(seeded[s][1][0]) == before[s] for s in SLOTS),
                        'mount setup or successor changed a member')
                if bind_cover:
                    require(mount_identity(target) == cover and not any(target.iterdir()),
                            'successor changed the original bind cover')
                    sp.run(['umount', '-c', target], check=True, timeout=5)
                    require(mount_identity(target) is None, 'fixture did not remove the bind cover')
                print('successor read exact bytes and returned its grant', flush=True)
            return
        if args.mount_refused:
            require(os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt'),
                    'mount refusal test needs a private mount namespace')
            target, argv = mount_cmd(1)
            before = {i: fingerprint(seeded[i][1][0]) for i in SLOTS}
            floor = max(boundary(i)['committed']['index'] for i in SLOTS)
            marker = args.work / 'mount-syscall-result'
            env = gate_environment(args.work / 'unused-arm', marker, args.work / 'unused-resume')
            env['TIDEFS_TEST_FUSE_REFUSE_TARGET'] = str(target.resolve(strict=True))
            failed = sp.run([args.cli, *argv], env=env, capture_output=True, timeout=40, check=False)
            require(failed.returncode == 1 and not target.is_mount(), 'failed FUSE setup served a mount')
            require(marker.exists() and marker.read_text().split() == ['-1', str(errno.ENOENT)],
                    f'did not observe kernel ENOENT: {failed.stderr!r}')
            message = failed.stderr.decode(errors='replace').strip()
            match = re.search(r'; writer grant 1 returned at committed index (\d+)$', message)
            require(match is not None, f'missing exact unused release: {message}')
            release = int(match[1])
            wait_for(lambda: all(boundary(i)['committed']['index'] >= release for i in SLOTS),
                     'voters did not settle on the unused release')
            for i in SLOTS:
                history = [(term, index, payload) for term, index, payload in
                           journal_commands(journal(i), committed_only=True) if index > floor]
                require([p[:6] for _, _, p in history] == [b'TDLG\x01\x08', b'TDLG\x01\x05', b'TDLG\x01\x06'],
                        f'voter {i}: expected one acquisition, recall and release')
                _, acquisition, attempt = history[0]
                require(attempt[8:40] == bytes.fromhex(POOL + FS)
                        and attempt[48:80] == bytes.fromhex('aa' * 16) + struct.pack('<QQ', 1, 1)
                        and attempt[80:] == certificate('w1.der').read_bytes(),
                        f'voter {i}: wrong acquisition')
                (term, recall, _), (release_term, index, payload) = return_history(i, acquisition)
                require(index == release and release_term == term
                        and payload[80:104] == struct.pack('<QQQ', term, 1, recall)
                        and payload[104:] == certificate('w1.der').read_bytes(),
                        f'voter {i}: wrong release')
            print(f'kernel mount refused with ENOENT; unused grant returned at {release}', flush=True)
            target, client, log = start_mount(2)
            mounted.append((target, client, log))
            require((target / 'source').read_bytes() == DATA, 'replacement saw wrong bytes')
            sp.run(['umount', target], timeout=10, check=True)
            require(client.wait(timeout=15) == 0, f'second holder handback failed: {log.read_text()}')
            require(all(fingerprint(seeded[i][1][0]) == before[i] for i in SLOTS),
                    'mount refusal changed member data')
            print('cluster FUSE: unused grant returned after kernel refused setup; successor read exact bytes',
                  flush=True)
            return
        if args.litex_card:
            uid, gid = (int(os.environ[name]) for name in ('SUDO_UID', 'SUDO_GID'))
            carrier = Path(__file__).resolve().parents[2] / 'gateware/frame/linux/check.sh'
            with tempfile.TemporaryDirectory(prefix='tidefs-card-holder.') as holder_dir:
                private = Path(holder_dir)
                owners = []
                cold_guest = (args.litex_card_lost_return or args.litex_card_resize or
                              (args.litex_card_file_guest_loss and not args.litex_card_lost_edit))
                for holder in ((1, 2) if args.litex_card_both or cold_guest else (1,)):
                    flags = holder_options(holder)
                    state = private / f'state{holder}'
                    state.mkdir(mode=0o700)
                    flags[flags.index('--state-dir') + 1] = state
                    for n, arg in enumerate(flags):
                        if not isinstance(arg, Path) or arg == state:
                            continue
                        copy = private / arg.name
                        if not copy.exists():
                            shutil.copyfile(arg, copy)
                        flags[n] = copy
                    owners.append(list(map(str, flags)))
                spec = private / 'selection.json'
                spec.write_text(json.dumps(dict(pool=POOL, dataset=FS, root=root,
                                                lost_edit=args.litex_card_lost_edit,
                                                file_guest_loss=args.litex_card_file_guest_loss,
                                                resize=args.litex_card_resize,
                                                successor_args=owners[1] if cold_guest else None,
                                                holder_args=owners if args.litex_card_both else owners[0])))
                for entry in private.iterdir():
                    os.chown(entry, uid, gid)
                os.chown(private, uid, gid)
                if args.litex_card_both:
                    block = Path(__file__).resolve().parents[1] / 'guest-block/cluster.py'
                    options = [f'--litex-card-{name.replace("_", "-")}'
                               for name in ('packet', 'failover', 'cut_write', 'guest_loss', 'preboot')
                               if getattr(args, f'litex_card_{name}')]
                    sp.run([sys.executable, '-B', block, '--litex-card', args.litex_card,
                            '--litex-card-file', spec, *options, args.cli, args.guest_kernel, args.work / 'dual-card'],
                           stdin=sp.DEVNULL, check=True)
                    if not args.litex_card_preboot:
                        print('cluster LiteX card: distinct successor holders read both datasets after cold handback',
                              flush=True)
                    return
                if args.litex_card_lost_edit:
                    cutting.set()  # The relay matches edits, not startup/observations.
                if args.litex_card_unused:
                    workload = ['python3', '-EsB', carrier.with_name('check_provision.py'),
                                '--quorum-unused', spec, args.litex_card]
                else:
                    workload = [carrier, '--quorum-file', spec, '--wide-ddr', '--profile', args.litex_card,
                                args.guest_kernel, args.guest_module or 'builtin']
                with (args.work / 'litex-card.log').open('xb') as log:
                    # Teardown on timeout includes the card, QEMU and owner sessions.
                    sp.run(['unshare', '--mount', '--propagation', 'private', '--pid', '--fork',
                            '--kill-child', '--mount-proc', '--',
                            'setpriv', f'--reuid={uid}', f'--regid={gid}', '--init-groups', '--no-new-privs',
                            *workload],
                           stdin=sp.DEVNULL, stdout=log, stderr=sp.STDOUT,
                           timeout=1800 if args.litex_card_file_guest_loss else 900, check=True)
            if args.litex_card_lost_edit:
                cutting.clear()
                with dropped.mutex:
                    require(any(n > 68 for _, n in dropped.queue), 'no protected edit reply was lost')
                wait_for(lambda: all(len(filesystem_decisions(journal(i), committed_only=True)) == 1 for i in SLOTS),
                         'expected exactly one committed edit on every voter')
                ((index, edit),) = committed_edits(journal(1), 1)
                require(edit.startswith(b'TFSWRIT1') and edit[184:] == bytes(8) + b'persisted by the LiteX card'
                        and all(committed_edits(journal(i), 1) == ((index, edit),) for i in SLOTS),
                        'voters did not agree on the exact committed overwrite')
                term = max(boundary(i)['committed']['leader_id'] for i in SLOTS)
                stop()
                for i in SLOTS:
                    start('card-lost-edit-cold', i)
                wait_for(lambda: ready(term), 'cold voters did not reach a new majority')
                require(all(committed_edits(journal(i), 1) == ((index, edit),) for i in SLOTS),
                        'cold restart changed the committed edit')
                before = {i: fingerprint(seeded[i][1][0]) for i in SLOTS}
                check_blocked_writer(SLOTS, recalled=False)
                require(all(fingerprint(seeded[i][1][0]) == before[i] for i in SLOTS),
                        'denied successor changed an enrolled member')
                print('cluster LiteX card: one committed edit, unresolved handback and cold successor refusal',
                      flush=True)
                return
            if args.litex_card_lost_return or args.litex_card_file_guest_loss:
                print('cluster LiteX card: a different holder read the exact voted file after cold boot', flush=True)
                return
            if args.litex_card_resize:
                edits = committed_edits(journal(SLOTS[0]), 5)
                expected = ((b'TFSSIZE1', 4031, b''), (b'TFSWRIT1', 4031, b'x'),
                            (b'TFSSIZE1', 64, b''), (b'TFSSIZE1', 0, b''), (b'TFSWRIT1', 4031, b'z'))
                require(tuple((p[:8], int.from_bytes(p[184:192], 'little'), p[192:]) for _, p in edits) == expected,
                        'unexpected resize or boundary write reached quorum')
                require(all(filesystem_decisions(journal(i), committed_only=False) == edits for i in SLOTS),
                        'voters disagree or logged a rejected edit')
                first, last = edits[0][0], edits[-1][0]
                for slot in SLOTS:
                    grants = [(index, payload[5], payload[48:64]) for _, index, payload in
                              journal_commands(journal(slot), committed_only=True)
                              if payload.startswith(b'TDLG\x01') and payload[8:40] == bytes.fromhex(POOL + FS)]
                    require([(op, holder) for _, op, holder in grants] ==
                            [(op, bytes.fromhex(holder * 16)) for holder in ('aa', 'bb') for op in (8, 5, 6)]
                            and grants[0][0] < first <= last < grants[1][0],
                            f'voter {slot}: edits did not stay on the original grant through remount')
                print('cluster LiteX card: all voters recorded five edits on the same grant before handback',
                      flush=True)
                return
            target, owner, log = start_mount(2)
            mounted.append((target, owner, log))
            patch = b'persisted by the LiteX card'
            name, expected = ('source', DATA) if args.litex_card_unused else ('renamed', patch + DATA[len(patch):])
            require(os.listdir(target) == [name] and (target / name).read_bytes() == expected,
                    'successor did not read the exact card update')
            sp.run(['umount', target], timeout=10, check=True)
            require(owner.wait(timeout=25) == 0, f'successor handback: {log.read_text()}')
            if args.litex_card_unused:
                require(all(not filesystem_decisions(journal(i), committed_only=False) for i in SLOTS),
                        'unused card grant published a filesystem edit')
                print('cluster LiteX card: unused grant returned; successor read the original file', flush=True)
            else:
                print('cluster LiteX card: Linux synced both devices; successor read the exact voted file', flush=True)
            return
        if args.virtiofs:
            from virtiofs import run as guest

            def cut():
                leader = next(i for i in SLOTS if reported(i, 'confirmed a fresh majority'))
                for i in SLOTS:
                    if i != leader:
                        proc, _ = running.pop(i)
                        proc.kill()
                        proc.wait(timeout=5)

            def restore():
                for i in SLOTS:
                    if i not in running:
                        start('virtiofs-restored', i)
                wait_for(lambda: ready(0), 'majority did not return after virtiofs cut')

            def successor(expected, *additional):
                mount, client, log = start_mount(2, *additional)
                mounted.append((mount, client, log))
                require(os.listdir(mount) == ['renamed'] and (mount / 'renamed').read_bytes() == expected,
                        'a second authenticated FUSE holder did not read the exact guest state')
                sp.run(['umount', mount], timeout=10, check=True)
                require(client.wait(timeout=15) == 0, f'second holder handback failed: {log.read_text()}')

            previous = 0
            members = {}

            def arm_lost_reply():
                nonlocal previous
                previous = max(boundary(i)['committed']['index'] for i in SLOTS)
                wait_for(lambda: all(boundary(i)['committed']['index'] == previous for i in SLOTS),
                         'before-cut applied indices did not settle')
                members.update({i: fingerprint(seeded[i][1][0]) for i in SLOTS})
                cutting.set()

            def lost_decision():
                wait_for(lambda: all(boundary(i)['committed']['index'] == previous + 1 for i in SLOTS),
                         'expected one edit and no return after the lost reply')
                wait_for(lambda: not dropped.empty(), 'no protected reply discarded')
                with dropped.mutex:
                    exchanges = list(dropped.queue)
                require(any(n > 68 for _, n in exchanges), f'no protected edit reply: {exchanges}')
                selected = {i: fingerprint(seeded[i][1][0]) for i in SLOTS}
                require(all(selected[i] != members[i] for i in SLOTS), 'edit missing on a member')
                cutting.clear()
                return selected, exchanges

            def verify_lost_reply():
                selected, exchanges = lost_decision()
                stop()
                restore()
                floor = max(boundary(i)['committed']['index'] for i in SLOTS)
                wait_for(lambda: all(boundary(i)['committed']['index'] == floor for i in SLOTS),
                         'cold voters did not settle')
                target, argv = mount_cmd(2)
                refused = lab.run(*argv, check=False)
                witness = (f'outstanding reservations at applied index {floor + 1}:'
                           f' holder={"aa" * 16} incarnation=1 grant=1 mode=write recall-requested=false;')
                require(refused.returncode == 1 and not target.is_mount()
                        and witness.encode() in refused.stderr,
                        f'cold successor did not name the blocked reservation: {refused.stderr!r}')
                wait_for(lambda: all(boundary(i)['committed']['index'] == floor + 1 for i in SLOTS),
                         'successor attempt committed something besides Busy')
                require(all(fingerprint(seeded[i][1][0]) == selected[i] for i in SLOTS),
                        'successor refusal changed a sealed member')
                print(witness, flush=True)
                print(f'cluster virtiofs: committed edit reply lost {exchanges}; VM stopped, successor fenced',
                      flush=True)

            retry_members = {}

            def begin_retry():
                selected, exchanges = lost_decision()
                retry_members.update(selected)
                print(f'cluster virtiofs: committed edit reply lost {exchanges}; retrying exact request', flush=True)

            def verify_retry():
                require(all(boundary(i)['committed']['index'] == previous + 1 and
                            fingerprint(seeded[i][1][0]) == retry_members[i] for i in SLOTS),
                        'guest fsync appended or republished the already committed edit')

            lost = (arm_lost_reply, verify_lost_reply) if args.virtiofs_lost_reply else None
            retry = (arm_lost_reply, begin_retry, verify_retry) if args.virtiofs_retry else None
            def recall(expected, stale_probe):
                mount, client, log = start_mount(2, '--handoff-timeout', '15')
                mounted.append((mount, client, log))
                require('queued writer ticket' in log.read_text(), 'successor never queued a recall')
                floor = max(boundary(i)['committed']['index'] for i in SLOTS)
                wait_for(lambda: all(boundary(i)['committed']['index'] == floor for i in SLOTS),
                         'successor grant did not settle')
                selected = {i: fingerprint(seeded[i][1][0]) for i in SLOTS}
                stale_probe()
                require(all(boundary(i)['committed']['index'] == floor and
                            fingerprint(seeded[i][1][0]) == selected[i] for i in SLOTS),
                        'old guest advanced the journal or changed any member')
                require(os.listdir(mount) == ['renamed'] and (mount / 'renamed').read_bytes() == expected,
                        'successor did not select the exact guest state')
                sp.run(['umount', mount], timeout=10, check=True)
                require(client.wait(timeout=15) == 0, f'second holder handback failed: {log.read_text()}')

            guest(args, ['cluster', 'filesystem-guest', *holder_options(1)], cut, restore, successor,
                  lost, recall if args.virtiofs_recall else None, retry)
            return
        env = None
        if request_cut:
            arm = args.work / 'open-arm'
            held = args.work / 'open-held'
            resume = args.work / 'open-resume'
            env = gate_environment(arm, held, resume)
            if args.opendir_election:
                env['TIDEFS_TEST_FUSE_OPENDIR'] = '1'
            elif args.rename_election:
                env['TIDEFS_TEST_FUSE_RENAME'] = '1'
            elif args.lookup_minority:
                env['TIDEFS_TEST_FUSE_LOOKUP'] = '1'
        if args.abort_full_stderr:
            require(os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt'),
                    'abort test needs a private mount namespace')
            control = Path('/sys/fs/fuse/connections')

            def mount_entries(path):
                return [r.split() for r in Path('/proc/self/mountinfo').read_text().splitlines()
                        if r.split()[4] == str(path)]

            require(any(r[r.index('-') + 1] == 'fusectl' for r in mount_entries(control)),
                    'fusectl must be mounted')
            prior_connections = set(control.iterdir())
            reader, writer = os.pipe()
            stack.callback(os.close, reader)
            stack.callback(os.close, writer)
            capacity = fcntl.fcntl(writer, fcntl.F_GETPIPE_SZ)
            require(os.write(writer, bytes(capacity)) == capacity, 'short pipe fill')
            mount, client, log = start_mount(1, env=env, stderr=writer)
        else:
            mount, client, log = start_mount(1, env=env)
        mounted.append((mount, client, log))
        if args.abort_full_stderr:
            with (mount / 'source').open('r+b', buffering=0) as opened:
                require(os.pwrite(opened.fileno(), b'END', len(DATA)) == 3, 'short extending write')
                os.fsync(opened.fileno())
            leader, term = current_leader()
            edits = committed_edits(journal(leader), 1)
            wait_for(lambda: all(applied(i, 1, edits[0][0]) for i in SLOTS), 'write did not settle')
            device = mount.stat().st_dev
            connection = control / str(os.minor(device))
            rows = mount_entries(mount)
            require(len(rows) == 1 and rows[0][2] == f'{os.major(device)}:{os.minor(device)}'
                    and rows[0][rows[0].index('-') + 1:][:2] == ['fuse', 'tidefs-cluster']
                    and set(control.iterdir()) - prior_connections == {connection},
                    'cannot identify the test connection')
            try:
                (connection / 'abort').write_text('1')
                require(client.wait(timeout=15) == 1, 'aborted mount did not exit with status 1')
                os.set_blocking(reader, False)
                require(os.read(reader, capacity) == bytes(capacity) and os.get_blocking(writer),
                        'holder changed the inherited stderr pipe')
            except sp.TimeoutExpired:
                wait = Path(f'/proc/{client.pid}/wchan').read_text().strip()
                raise RuntimeError(f'aborted holder timed out with stderr full (wait: {wait})') from None
            finally:
                if mount_entries(mount):
                    sp.run(['umount', '-c', '-l', mount], timeout=10, check=True)
            returned = tuple(journal_commands(journal(leader), committed_only=True))
            grant = [p for _, _, p in returned if p.startswith(b'TDLG\x01')]
            require([p[5] for p in grant] == [8, 5, 6]
                    and all(p[48:80] == bytes.fromhex('aa' * 16) + struct.pack('<QQ', 1, 1) for p in grant)
                    and journal_edits(journal(leader), 1, committed_only=False) == edits,
                    'aborted mount did not return the exact grant')
            wait_for(lambda: all(tuple(journal_commands(journal(i), committed_only=True)) == returned
                                 for i in SLOTS), 'release did not settle')
            for i in SLOTS:
                check_retry_commands(journal(i), returned)
            stop()
            for i in SLOTS:
                start('abort-stderr-cold', i)
            wait_for(lambda: ready(term), 'no fresh majority after abort')
            second = start_mount(2)
            mounted.append(second)
            require((second[0] / 'source').read_bytes() == DATA + b'END', 'cold successor read wrong bytes')
            sp.run(['umount', '-c', second[0]], timeout=10, check=True)
            require(second[1].wait(timeout=15) == 0, 'successor did not return')
            final = tuple(journal_commands(journal(current_leader()[0]), committed_only=True))
            require(final[:len(returned)] == returned
                    and [p[:6] for _, _, p in final[len(returned):]] == [b'TDLG\x01\x08', b'TDLG\x01\x05', b'TDLG\x01\x06'],
                    'successor changed the edit history')
            wait_for(lambda: all(tuple(journal_commands(journal(i), committed_only=True)) == final
                                 for i in SLOTS), 'successor release did not settle')
            for i in SLOTS:
                check_retry_commands(journal(i), final)
            print(f'FUSE abort returned the writer grant at index {returned[-1][1]} with stderr still full',
                  flush=True)
            return
        if args.statfs_refusal:
            def refuse_capacity(query):
                try:
                    result = query()
                except OSError as exc:
                    require(exc.errno == errno.EOPNOTSUPP, f'wrong capacity refusal: {exc}')
                else:
                    raise RuntimeError(f'unverified capacity reported: blocks={result.f_blocks}, '
                                       f'free={result.f_bfree}, available={result.f_bavail}')

            with (mount / 'source').open('rb', buffering=0) as opened:
                fd = opened.fileno()
                refuse_capacity(lambda: os.statvfs(mount))
                refuse_capacity(lambda: os.fstatvfs(fd))
                require(os.pread(fd, len(DATA) + 1, 0) == DATA, 'capacity refusal changed file readback')
                leader, term = current_leader()
                with trace_election(leader, term) as (pair, _):
                    kill(pair[1])
                    refuse_capacity(lambda: os.fstatvfs(fd))
                for slot in SLOTS:
                    if slot not in running:
                        start('statfs-rejoin', slot)
                wait_for(lambda: ready(term) and common_leader([boundary(s) for s in SLOTS]) is not None,
                         'no fresh majority after capacity refusal')
                refuse_capacity(lambda: os.fstatvfs(fd))
            sp.run(['umount', mount], timeout=10, check=True)
            require(client.wait(timeout=15) == 0, f'writer did not return after STATFS: {log.read_text()}')
            successor, owner, next_log = start_mount(2)
            mounted.append((successor, owner, next_log))
            require((successor / 'source').read_bytes() == DATA, 'capacity refusal changed cold readback')
            sp.run(['umount', successor], timeout=10, check=True)
            require(owner.wait(timeout=15) == 0, f'second writer did not return: {next_log.read_text()}')
            for slot in SLOTS:
                member, checksum = seeded[slot][1]
                require(fingerprint(member) == checksum
                        and not filesystem_decisions(journal(slot), committed_only=False),
                        'capacity query changed a member or submitted an edit')
            print('cluster FUSE capacity unsupported with and without quorum; exact readback and grant return passed',
                  flush=True)
            return

        def mirrored_generation(slot):
            slots = root_slots(seeded[slot][1][0])
            return max((root_generation(s) for s, copy in zip(slots[:2], slots[2:])
                        if s == copy), default=0)

        if request_cut:
            with ExitStack() as files:
                is_dir = args.opendir_election is not None
                is_rename = args.rename_election is not None
                is_lookup = args.lookup_minority
                opcode = 'LOOKUP' if is_lookup else 'RENAME' if is_rename else 'OPENDIR' if is_dir else 'OPEN'
                path = mount if is_dir else mount / 'source'
                flags = os.O_RDONLY | (os.O_DIRECTORY if is_dir else 0)
                before = path.stat()
                node = mount.stat().st_ino if is_rename or is_lookup else before.st_ino
                destination = mount / 'renamed'
                missing = mount / 'never-created'
                retained = None
                if is_lookup:
                    fail_with(errno.ENOENT, lambda: os.close(os.open(mount / 'absent-before-cut', os.O_PATH)),
                              'healthy quorum did not verify absence')
                if is_rename:
                    retained = os.open(path, os.O_RDONLY)
                    files.callback(os.close, retained)

                def perform():
                    if is_lookup:
                        # Resolve only the name; do not request an OPEN or a later GETATTR.
                        os.close(os.open(missing, os.O_PATH))
                        return None
                    if is_rename:
                        os.rename(path, destination)
                        return retained
                    return os.open(path, flags)

                def check_contents(fd):
                    if is_dir:
                        require(retained_names(fd) == ['source'], 'OPENDIR captured the wrong names')
                    else:
                        require(os.pread(fd, len(DATA) + 1, 0) == DATA, f'{opcode} returned the wrong bytes')
                    if is_rename:
                        moved = request_cut == 'majority'
                        current, absent = (destination, path) if moved else (path, destination)
                        require(current.stat().st_ino == before.st_ino, 'rename changed the retained inode')
                        fail_with(errno.ENOENT, absent.stat, 'rename left the wrong name bound')

                arm.touch()
                with ThreadPoolExecutor(max_workers=1) as pool:
                    operation = pool.submit(perform)
                    try:
                        wait_for(lambda: held.exists() and held.stat().st_size != 0,
                                 f'kernel {opcode} did not reach the gate', seconds=5, interval=.005)
                        require(int(held.read_text()) == node, 'gate captured the wrong inode')
                        leader, term = current_leader()
                        with trace_election(leader, term) as (pair, _):
                            if request_cut == 'minority':
                                kill(pair[1])
                            started = time.monotonic()
                            resume.touch()
                            if request_cut == 'minority':
                                fail_with(errno.EIO, operation.result, f'single voter confirmed {opcode}')
                                print(f'minority {opcode} refused after {time.monotonic() - started:.3f}s', flush=True)
                                if is_lookup:
                                    require('first lookup EIO' not in log.read_text(),
                                            'lookup diagnostic written while mounted')
                            else:
                                try:
                                    fd = operation.result()
                                except OSError as exc:
                                    print(f'first {opcode} failed after {time.monotonic() - started:.3f}s: {exc}', flush=True)
                                    raise
                                print(f'first {opcode} succeeded after {time.monotonic() - started:.3f}s', flush=True)
                                if not is_rename:
                                    files.callback(os.close, fd)
                                wait_for(lambda: ready(term, pair), 'surviving voters did not commit a new term')
                                check_contents(fd)
                    finally:
                        if held.exists():
                            resume.touch(exist_ok=True)
                for slot in SLOTS:
                    if slot not in running:
                        start('open-rejoin', slot)
                wait_for(lambda: ready(term if is_lookup else 0)
                         and common_leader([boundary(s) for s in SLOTS]) is not None,
                         f'voters did not recover after {opcode}')
                if request_cut == 'minority':
                    if is_lookup:
                        fail_with(errno.ENOENT, perform, 'recovered quorum did not verify absence')
                    fd = retained if is_rename else os.open(path, flags)
                    if not is_rename:
                        files.callback(os.close, fd)
                require(os.fstat(fd).st_ino == before.st_ino, f'{opcode} returned the wrong inode')
                check_contents(fd)
                os.fsync(fd)
                if args.check_rename_report:
                    require('first rename EIO' not in log.read_text(), 'rename diagnostic written while mounted')
            sp.run(['umount', mount], timeout=10, check=True)
            require(client.wait(timeout=15) == 0, f'writer did not return after {opcode}: {log.read_text()}')
            if args.check_rename_report:
                check_rename_report(log, 'name check; edit not submitted',
                                    rf'first failed route: voter {leader} \(ConnectionRefused\)')
            if is_lookup:
                lines = [line for line in log.read_text().splitlines() if 'first lookup EIO' in line]
                prefix = 'cluster filesystem-mount: first lookup EIO during LOOKUP '
                pattern = re.escape(prefix) + rf'\([A-Za-z]+\); first failed route: voter {leader} \(ConnectionRefused\)'
                require(len(lines) == 1 and re.fullmatch(pattern, lines[0]),
                        f'wrong lookup failure report: {lines!r}')
                for slot in SLOTS:
                    member, checksum = seeded[slot][1]
                    require(fingerprint(member) == checksum, 'LOOKUP changed a member')
                print(lines[0], flush=True)
            histories = [filesystem_decisions(journal(s), committed_only=False) for s in SLOTS]
            if is_rename and request_cut == 'majority':
                edits = committed_edits(journal(SLOTS[0]), 1)
                require(edits[0][1].startswith(b'TFSRENA1') and all(h == edits for h in histories),
                        'expected exactly one committed rename and no extra submissions')
            else:
                require(not any(histories), f'{opcode} changed the edit history')
            return

        if args.cold_takeover:
            member = seeded[2][1][0]
            # Construct two interruptions of the first committed record by
            # restoring only its predecessor roots. Replay itself advances
            # both seals. This consumes the reserve before testing the old
            # one-frame shortfall cases, without forging any offers.
            def restore_roots(selected):
                with member.open('r+b', buffering=0) as f:
                    for n, sector in enumerate(selected):
                        origin = 0 if n < 2 else member.stat().st_size - LABEL_AREA
                        offset = origin + (1 + n % 2) * BLOCK
                        require(os.pwrite(f.fileno(), sector, offset) == BLOCK, 'short test root write')
                    os.fsync(f.fileno())
                require(root_slots(member) == selected, 'wrong starting cursor for pending suffix')

            original = root_slots(member)
            base = mirrored_generation(2)
            source = mount / 'source'
            expected = DATA[:7] + b'first' + DATA[12:]
            with source.open('r+b', buffering=0) as opened:
                fd = opened.fileno()
                require(os.pwrite(fd, b'stage', 7) == 5, 'short staged write')
                os.fsync(fd)
                for attempt in range(2):
                    wait_for(lambda: mirrored_generation(2) == base + 2, 'missing replay preparation')
                    kill(2)
                    restore_roots(original)
                    start(f'prepare-{attempt}', 2)
                    wait_for(lambda: ready(0), 'staged prefix failed to reopen')
                require(mirrored_generation(2) == base + 2 and os.pread(fd, 5, 7) == b'stage',
                        'incorrect staged prefix')
                base = mirrored_generation(2)
                require(os.pwrite(fd, b'first', 7) == 5, 'short first write')
                os.fsync(fd)
                wait_for(lambda: mirrored_generation(2) == base + 1, 'first overwrite did not reach follower')
                kill(2)
                primary, backup = windows(member)
                limit = int.from_bytes(primary[40:48], 'little')
                require(primary == backup and primary[:8] == b'TIDEWIN1'
                        and member.stat().st_size - LABEL_AREA - limit == tail * BLOCK,
                        f'expected {tail} frames beyond the abandoned window')
                selected = root_slots(member)

                def write_seal(data):
                    with member.open('r+b', buffering=0) as f:
                        require(os.pwrite(f.fileno(), data, 3 * BLOCK) == BLOCK, 'short test seal write')
                        os.fsync(f.fileno())

                if args.cold_takeover in ('torn', 'rename'):
                    # Even at an exact cursor, one torn seal forces the old
                    # high-water mark. Takeover costs one of the six frames.
                    write_seal(bytes(BLOCK))
                before = fingerprint(member)
                if args.cold_takeover == 'rename':
                    source.rename(mount / 'renamed')
                    os.fsync(fd)
                else:
                    require(os.pwrite(fd, b'other', 7) == 5, 'short second write')
                    os.fsync(fd)
                    expected = DATA[:7] + b'other' + DATA[12:]
                if suffix:
                    source.rename(mount / 'renamed')
                    os.fsync(fd)
                    # No more than one frame of the enrollment limit
                    # remains. The refusal must commit but cost no frames.
                    tip = max(boundary(s)['committed']['index'] for s in (1, 3))
                    fail_with(errno.ENOSPC, lambda: os.pwrite(fd, b'extra', 7),
                              'accepted a write beyond the replay limit')
                    os.fsync(fd)
                    require(max(boundary(s)['committed']['index'] for s in (1, 3)) > tip,
                            'no committed entry for the refusal')
                index = max(boundary(s)['committed']['index'] for s in (1, 3))
                start('catchup', 2)
                wait_for(lambda: boundary(2)['committed']['index'] >= index, 'follower missed committed edit')
                if suffix:
                    wait_for(lambda: mirrored_generation(2) == base + 4, 'both edits did not reach follower')
                    kill(2)
                    require(windows(member) == [primary, backup], 'suffix escaped the first window')
                    # Construct the interrupted image offline: keep the exact
                    # journal, seals and staged dependencies but select only
                    # the original root pairs. This is not a power-cut test.
                    restore_roots(selected)
                    before = fingerprint(member)
                    if args.cold_takeover == 'suffix-short':
                        refusal(2, 'NoSpace', holders=True)
                        require(fingerprint(member) == before, 'short suffix published a partial replay')
                    else:
                        start('suffix', 2)
                        wait_for(lambda: ready(0), 'exact-fit suffix did not reopen')
                        require(mirrored_generation(2) == base + 4, 'incorrect exact-fit generation')
                        kill(2)
                        start('exact-fit', 2)
                        wait_for(lambda: ready(0), 'full member did not reopen after exact-fit suffix')
                        require((mount / 'renamed').read_bytes() == expected, 'wrong suffix contents')
                elif args.cold_takeover == 'torn':
                    kill(2)
                    refusal(2, 'NoSpace', holders=True)
                    require(fingerprint(member) == before, 'failed replay changed the member during takeover')
                    # Now both seals agree but a successful edit is in the
                    # local durable suffix. It may have issued frame writes.
                    write_seal(primary)
                    before = fingerprint(member)
                    refusal(2, 'NoSpace', holders=True)
                    require(fingerprint(member) == before, 'replay spent potentially submitted credit')
                else:
                    wait_for(lambda: mirrored_generation(2) == base + 3, 'catch-up edit was not mirrored')
                    kill(2)
                    if args.cold_takeover == 'overwrite':
                        require(windows(member) == [primary, backup], 'catch-up replaced the completed window')
                    start('caught-up', 2)
                    wait_for(lambda: ready(0), 'caught-up voter did not reopen')
                    if args.cold_takeover == 'rename':
                        require((mount / 'renamed').read_bytes() == expected, 'wrong rename result')
                    else:
                        cut_leader_keep_voter_two()
                        os.fsync(fd)
                        print('completed window survived catch-up, a second restart and leader loss', flush=True)
                require(os.pread(fd, len(expected) + 1, 0) == expected, 'incorrect held file after replay')
            sp.run(['umount', mount], timeout=10, check=True)
            require(client.wait(timeout=15) == 0, f'writer did not return after replay: {log.read_text()}')
            print(f'cold takeover {args.cold_takeover}: verified member, live read and handback', flush=True)
            return

        if args.reclaim_follower:
            base = mirrored_generation(2)

            def mirrored_small(minimum):
                reported(2, 'holder service on')
                return mirrored_generation(2) >= minimum

            with (mount / 'source').open('r+b', buffering=0) as opened:
                held = os.fstat(opened.fileno()).st_ino
                if args.reclaim_peak == 'short':
                    # No local takeover between these two edits on voter 2.
                    # Its first replay needs six frames. Only five remain
                    # while the original and new views are both retained.
                    kill(2)
                    fd = opened.fileno()
                    require(os.pwrite(fd, b'first', 0) == 5, 'first write refused')
                    os.fsync(fd)
                    images = [fingerprint(seeded[i][1][0]) for i in SLOTS]
                    fail_with(errno.ENOSPC, lambda: os.pwrite(fd, b'other', 0),
                              'second overwrite exceeded the offline voter peak')
                    require(images == [fingerprint(seeded[i][1][0]) for i in SLOTS],
                            'peak refusal changed a member')
                    (mount / 'source').rename(mount / 'renamed')
                    os.fsync(fd)
                    start('peak-catchup', 2)
                    wait_for(lambda: ready(0) and mirrored_small(base + 3), 'exact rename failed to replay')
                    cut_leader_keep_voter_two()
                    require(os.pread(fd, 6, 0) == b'first' and (mount / 'renamed').read_bytes() == b'first',
                            'short peak lost the first write or the rename')
                else:
                    expected = DATA
                    for i in range(1, 97):
                        if i == 11:
                            # Give the voter a committed suffix larger than its
                            # entire append arena before starting cold catch-up.
                            wait_for(lambda: mirrored_small(base + i), 'small member did not finish its first reuse')
                            kill(2)
                        if i == 81:
                            start('reclaim-catchup', 2)
                            wait_for(lambda: ready(0) and mirrored_small(base + i + 1),
                                     'small voter did not replay the committed suffix', seconds=22)
                            cut_leader_keep_voter_two(seconds=22)
                            require(os.pread(opened.fileno(), len(expected)+1, 0) == expected,
                                    'majority lost fsynced bytes after leader cut')
                            print('remaining pair recovered the fsynced bytes after the leader cut', flush=True)
                        patch = i.to_bytes(4, 'little') + b'QA'
                        require(os.pwrite(opened.fileno(), patch, 7) == len(patch), 'short sustained overwrite')
                        os.fsync(opened.fileno())
                        expected = bytes(7) + patch if args.reclaim_peak else DATA[:7] + patch + DATA[13:]
                    require(os.pread(opened.fileno(), len(expected)+1, 0) == expected, 'wrong final overwrite data')
                    require(os.fstat(opened.fileno()).st_ino == held, 'reclaimed overwrite changed the inode')
                    wait_for(lambda: mirrored_small(base + 98), 'small voter did not mirror the final edit')
            sp.run(['umount', mount], timeout=10, check=True)
            require(client.wait(timeout=15) == 0, f'writer did not return after degraded writes: {log.read_text()}')
            stop()
            for i in SLOTS:
                start('reclaim-final-cold', i)
            wait_for(lambda: ready(0), 'no fresh majority after reclaim and failover')
            replacement, owner, log = start_mount(2)
            mounted.append((replacement, owner, log))
            if args.reclaim_peak == 'short':
                require((replacement / 'renamed').read_bytes() == b'first', 'cold replacement lost rename')
            else:
                require((replacement / 'source').read_bytes() == expected, 'cold replacement lost reclaimed bytes')
            sp.run(['umount', replacement], timeout=10, check=True)
            require(owner.wait(timeout=15) == 0, f'cold replacement did not return: {log.read_text()}')
            if args.reclaim_peak == 'short':
                print('18 frames: refused a second overwrite, replayed write and rename through leader loss', flush=True)
            else:
                print('96 fsynced overwrites; voter 2 reused its slots, caught up and served through failover', flush=True)
            return

        if args.exhaust_overwrite:
            def refusal(prior, op, kind, offset, data=b''):
                # Same writer, grant, leaf and inode as the last success.
                # Neither a refusal nor its recovery advances the file root.
                return (kind + prior[8:72] + op.to_bytes(8, 'little') + prior[80:112]
                        + prior[144:176] * 2 + prior[176:184] + offset.to_bytes(8, 'little') + data)

            def stop_at_refusal_barrier(opened, index, decisions, images, expected):
                fd = opened.fileno()

                def sync_once():
                    libc = ctypes.CDLL(None, use_errno=True)
                    result = libc.fsync(fd)
                    return result, ctypes.get_errno()

                leader, _ = current_leader()
                baseline = tuple(journal_commands(journal(leader), committed_only=True))
                for slot in SLOTS:
                    check_retry_commands(journal(slot), baseline)
                with ThreadPoolExecutor(max_workers=1) as pool:
                    hold.resume.clear()
                    identity = mount_identity(mount)
                    synced = pool.submit(sync_once)
                    try:
                        slot, size = hold.pause_result.get(timeout=3)
                        require(slot == leader and size > 68 and not synced.done(),
                                'did not hold the final observation reply from the leader')
                        client.terminate()
                        require(synced.result(timeout=1.5) == (-1, errno.EINTR), 'fsync did not return EINTR')
                        require(client.wait(timeout=2) == 0,
                                f'holder did not stop and return its grant: {log.read_text()}')
                        require_disconnected(mount, identity)
                    finally:
                        hold.resume.set()
                # The sync used a live descriptor. Its close can reach the
                # disconnected FUSE device after the holder stops.
                try:
                    opened.close()
                except OSError as error:
                    if error.errno != errno.ENOTCONN:
                        raise
                check_size_warning(log)
                wait_for(lambda: all(committed_index(slot) == index + 2 for slot in SLOTS),
                         'voters did not record the exact return after refusal')
                history = return_history(leader, index)
                require([payload[5] for _, _, payload in history] == [5, 6], 'wrong original grant return')
                stop()
                for slot in SLOTS:
                    start('refusal-stop-cold', slot)
                wait_for(lambda: ready(0), 'no fresh majority after interrupted sync')
                for slot in SLOTS:
                    check_retry_commands(journal(slot), baseline + tuple(history))
                    require(filesystem_decisions(journal(slot), committed_only=True) == decisions,
                            'interrupted sync changed the exact refusal')
                successor = start_mount(2)
                mounted.append(successor)
                require((successor[0] / 'source').read_bytes() == expected, 'cold refusal lost acknowledged bytes')
                sp.run(['umount', '-c', successor[0]], check=True, timeout=10)
                require(successor[1].wait(timeout=15) == 0, 'cold successor did not return')
                require(all(fingerprint(seeded[i][1][0]) == images[i] for i in SLOTS), 'refusal changed member bytes')
                print(f'SIGTERM interrupted fsync after confirming refusal {index}; '
                      f'grant 1 returned at {history[-1][1]}; cold successor read exact bytes', flush=True)

            def resolve_write(fd, leader, pair, term):
                replicated = args.journal_cut == 'replicated'
                count = 36 if replicated else 39
                expected = sync_writes(fd, 0, count)
                index = capacity_index(leader, boundary(leader)['committed'], term)
                wait_for(lambda: all(applied(s, count, index) for s in SLOTS), 'prefix not mirrored')
                require(current_leader() == (leader, term), 'leader changed before journal cut')
                commands = tuple(journal_commands(journal(leader), committed_only=True))
                prefix = committed_edits(journal(leader), count)
                patch = (count + 1).to_bytes(4, 'little') + b'QA'
                if inject:
                    # Stop before the append boundary, or let both followers
                    # publish the append but never acknowledge it to Raft.
                    for slot in (pair if replicated else SLOTS):
                        (args.work / f'arm-{slot}').touch()
                else:
                    stop()  # No majority for the inode check; no pending edit.
                fail_with(errno.EIO, lambda: os.pwrite(fd, patch, 7), 'expected failed write')
                if inject:
                    for slot in (pair if replicated else (leader,)):
                        require(running[slot][0].wait(timeout=5) == 84, 'missed journal cut')
                    stop()

                # The unpublished candidate is evidence of the original request,
                # never a substitute for the authoritative image on recovery.
                if inject:
                    candidate = journal_edits(journal(leader), count + 1, committed_only=False,
                                               candidate=not replicated)
                    prior = prefix[-1][1]
                    entry, edit = candidate[-1]
                    require(candidate[:-1] == prefix and entry == index + 1
                            and edit.startswith(b'TFSWRIT1') and edit[:72] == prior[:72]
                            and int.from_bytes(edit[72:80], 'little') == count + 1
                            and edit[80:112] == prior[80:112] and edit[112:144] == prior[144:176]
                            and edit[176:192] == prior[176:192] and edit[192:] == patch,
                            'unexpected request identity or operands at cut')
                published = candidate if replicated else prefix
                for slot in SLOTS:
                    require(committed_edits(journal(slot), count) == prefix and applied(slot, count, index),
                            'cut changed the committed prefix')
                    require(journal_edits(journal(slot), len(published), committed_only=False) == published,
                            'unexpected published suffix')
                print(f'{args.journal_cut}: EIO after {count} synced edits, '
                      f'{int(replicated)} beyond the recorded commit on all voters', flush=True)

                for slot in pair:
                    start('resolve', slot)
                wait_for(lambda: ready(term, pair), 'no fresh majority without the old leader')
                wait_for(lambda: all(applied(s, len(published), published[-1][0]) for s in pair),
                         'new majority did not select the expected prefix')
                if inject:
                    fail_with(errno.EIO, lambda: os.pread(fd, 1, 7), 'read passed an unresolved edit')
                    fail_with(errno.EIO, lambda: os.pwrite(fd, b'OTHER!', 7), 'pending edit replaced')
                else:
                    require(os.pread(fd, len(DATA), 0) == expected, 'preflight left an edit pending')
                os.fsync(fd)
                if inject:
                    count += 1
                    expected = DATA[:7] + patch + DATA[13:]
                require(os.pread(fd, len(DATA) + 1, 0) == expected, 'sync chose the wrong outcome')
                # Wait for the pair to publish the decision, not a one-time
                # readiness message from a voter that may no longer lead.
                total = len(commands) + int(inject)
                wait_for(lambda: all(len(tuple(journal_commands(journal(s), committed_only=True))) >= total
                                     for s in pair), 'pair did not commit the recovered command prefix')
                recovered = tuple(journal_commands(journal(pair[0]), committed_only=True))
                require(len(recovered) == total and recovered[:len(commands)] == commands,
                        'sync changed the command prefix or added an extra command')
                resolved = committed_edits(journal(pair[0]), count)
                require(resolved[:len(published)] == published, 'retry replaced an existing edit')
                if inject:
                    require(resolved[-1][1] == edit, 'sync changed the pending request')
                index = resolved[-1][0]
                start('resolve', leader)

                # A returning voter can have the right file cursor before
                # learning the election result. A blank advances only Raft.
                def rejoined():
                    records = [boundary(s) for s in SLOTS]
                    commit = records[0]['committed']
                    return (common_leader(records) is not None and commit['leader_id'] > term
                            and all(r['committed'] == commit for r in records))

                wait_for(rejoined, 'no common leader and commit after journal recovery')
                wait_for(lambda: all(applied(s, count, index) for s in SLOTS),
                         'original voters did not converge after sync')
                for slot in SLOTS:
                    check_retry_commands(journal(slot), recovered)
                print(f'original descriptor synced through election; {count} exact edits', flush=True)
                return count, expected, index

            require(all(applied(slot, 0, 0) for slot in SLOTS), 'seed must have mirrored initial cursors')
            offline = args.small_follower and args.exhaust_reply_cut
            live = (1, 3) if offline or timed else SLOTS
            if args.small_follower:
                leader = next(i for i in (1, 3) if reported(i, 'confirmed a fresh majority'))
                term = boundary(leader)['committed']['leader_id']
                survivors = (2, 4 - leader)
                if offline:
                    kill(2)
                    stopped = boundary(2)
            path = mount / 'source'
            with ExitStack() as files:
                opened = files.enter_context(path.open('r+b', buffering=0))
                before = os.fstat(opened.fileno())
                require(opened.read() == DATA, 'wrong low-space seed')
                expected = DATA
                last_edit = 0
                if timed:
                    fd = opened.fileno()
                    # Synchronize at the same boundaries even in the control.
                    first = 0
                    for end in (8, writes - 24, writes):
                        expected = sync_writes(fd, first, end - first, measure=end == writes)
                        slots = tuple(running)
                        last_edit = boundary(leader)['committed']['index']
                        wait_for(lambda: all(applied(slot, end, last_edit) for slot in slots),
                                 'missing applied write before cut', interval=.005)
                        if writes - end == args.offline_writes:
                            kill(2)
                            stopped = boundary(2)
                        first = end
                elif args.journal_cut:
                    first_route = leader
                    first, expected, last_edit = resolve_write(opened.fileno(), leader, survivors, term)
                    leader, term = current_leader()
                    require(leader in survivors, 'returning voter displaced the recovery pair')
                    survivors = tuple(s for s in SLOTS if s != leader)
                    print(f'capacity resumes with voter {leader} in term {term}', flush=True)
                else:
                    first = 0

                def committed_index(slot):
                    commit = boundary(slot)['committed']
                    return capacity_index(slot, commit, term) if args.journal_cut else commit['index']

                for i in range(first, writes + 1):
                    if offline and i == writes:
                        leader, term = current_leader(live)
                        stop()
                        # Starting both together lets the previous leader
                        # resume its durable vote without a new election.
                        other = 4 - leader
                        start('capacity-election', other)
                        wait_for(lambda: boundary(other)['vote']['leader_id']['term'] > term,
                                 'surviving large voter did not start an election')
                        start('capacity-election', leader)
                        wait_for(lambda: ready(term, live), 'large pair could not recover without voter 2')
                        print(f'large pair reopened after {writes} edits with the small voter still offline', flush=True)
                    patch = (i + 1).to_bytes(4, 'little') + b'QA'
                    previous = max(map(committed_index, live))
                    wait_for(lambda: all(committed_index(slot) == previous for slot in live),
                             'not all voters reached the last acknowledged edit')
                    images = {slot: fingerprint(seeded[slot][1][0]) for slot in SLOTS}
                    if args.exhaust_reply_cut and i == writes:
                        prefix = committed_edits(journal(live[0]), writes)
                        prior = prefix[-1][1]
                        leader, term = current_leader(live)
                        if offline:
                            survivors = (2, 4 - leader)
                        # Either operation could change EOF. A failed open
                        # leaves no new descriptor to sync.
                        if args.truncate_open:
                            opened.close()
                        cutting.set()
                        if args.truncate_open:
                            fail_with(errno.EIO, lambda: os.close(os.open(path, os.O_WRONLY | os.O_TRUNC)),
                                      'a cut truncate refusal reached Linux')
                        else:
                            fail_with(errno.EIO, lambda: os.pwrite(opened.fileno(), patch, len(expected)),
                                      'a cut growth refusal reached Linux')
                        cutting.clear()
                        wait_for(lambda: all(boundary(slot)['committed'] == {'index': previous + 1, 'leader_id': term}
                                             for slot in live), 'cut refusal did not commit in the selected term')
                        require(any(s == leader and n > 68 for s, n in dropped.queue),
                                'no protected refusal reply discarded from leader')
                        if args.truncate_open:
                            lost = refusal(prior, writes + 1, b'NFSSIZE1', 0)
                            sync_fd = os.open(mount, os.O_RDONLY | os.O_DIRECTORY)
                            files.callback(os.close, sync_fd)
                        else:
                            lost = refusal(prior, writes + 1, b'NFSWRIT1', len(expected), patch)
                            sync_fd = opened.fileno()

                        def probe():
                            if args.truncate_open:
                                path.stat()
                            else:
                                os.pread(sync_fd, len(expected), 0)

                        decisions = prefix + ((previous + 1, lost),)
                        require(all(filesystem_decisions(journal(s), committed_only=True) == decisions for s in live),
                                'cut did not commit the exact size refusal')
                        fail_with(errno.EIO, probe, 'unknown refusal did not keep the holder pinned')
                        if args.stop_after_refusal_confirmation:
                            stop_at_refusal_barrier(opened, previous + 1, decisions, images, expected)
                            return
                        if not offline:
                            # Keep the old leader down through the next two decisions.
                            live = tuple(s for s in SLOTS if s != leader)
                            kill(leader)
                            kill(live[1])
                            fail_with(errno.EIO, lambda: os.fsync(sync_fd), 'one voter resolved a lost refusal')
                            start('refusal-pair', live[1])
                            wait_for(lambda: ready(term, live), 'pair did not replace the refusing leader')
                            fail_with(errno.EIO, probe, 'election alone released the pending request')
                            print(f'voters {live} replaced voter {leader} with the refusal still pending', flush=True)
                        previous = max(boundary(s)['committed']['index'] for s in live)
                        os.fsync(sync_fd)
                        if args.truncate_open:
                            fail_with(errno.EIO, lambda: os.listdir(sync_fd), 'sync handle exposed names')
                            opened = files.enter_context(path.open('r+b', buffering=0))
                            require(opened.read() == expected, 'refused truncating open lost bytes')
                            print('fresh directory fsync recovered the refused O_TRUNC without losing bytes', flush=True)
                        require(os.fstat(opened.fileno()).st_size == len(expected),
                                'a refused resize changed the file size')
                        require(all(boundary(s)['committed']['index'] == previous
                                    and filesystem_decisions(journal(s), committed_only=False) == decisions
                                    for s in live), 'resolving the lost refusal proposed another record')
                        print('lost reply stayed pending until fsync resolved the exact refusal', flush=True)
                    try:
                        written = os.pwrite(opened.fileno(), patch, 7)
                    except OSError as exc:
                        print(f'write {i + 1}: errno {exc.errno} ({exc.strerror})', flush=True)
                        require(i > 0 and exc.errno == errno.ENOSPC, 'full cluster failed without a definite ENOSPC')
                        require(i == writes, f'expected {writes} protected overwrites, got {i}')
                        break
                    require(written == len(patch), 'short write before space exhaustion')
                    os.fsync(opened.fileno())
                    expected = DATA[:7] + patch + DATA[13:]
                    require(i < writes, f'write {i + 1} exceeded the two-cut limit of {writes}')
                    # A durable commit index can be persisted before the
                    # follower applies the edit. Wait for its actual root.
                    last_edit = previous + 1
                    wait_for(lambda: all((not args.journal_cut or committed_index(slot) == last_edit)
                                         and applied(slot, i + 1, last_edit) for slot in live),
                             'edit was not mirrored on each member')
                else:
                    raise RuntimeError('did not exhaust append space')
                wait_for(lambda: all(committed_index(slot) == previous + 1 for slot in live),
                         'refused write was not one committed result')
                # The holder must verify the length, but an unchanged file
                # needs neither a refusal nor an append, even at capacity.
                os.ftruncate(opened.fileno(), len(expected))
                os.truncate(mount / 'source', len(expected))
                require(all(committed_index(s) == previous + 1 for s in live),
                        'same-length truncate consumed a log position')
                fail_with(errno.ENOSPC, lambda: os.ftruncate(opened.fileno(), len(expected) + 1),
                          'full truncate did not use a new operation after the refusal')
                wait_for(lambda: all(committed_index(slot) == previous + 2 for slot in live),
                         'refused truncate was not one committed result')
                if args.exhaust_reply_cut:
                    decisions += (
                        (previous + 1, refusal(prior, writes + 2, b'NFSWRIT1', 7, patch)),
                        (previous + 2, refusal(prior, writes + 3, b'NFSSIZE1', len(expected) + 1)),
                    )
                    require(all(filesystem_decisions(journal(s), committed_only=True) == decisions for s in live),
                            'later refusals lost or reused an operation')
                require(all(fingerprint(seeded[slot][1][0]) == images[slot] for slot in SLOTS),
                        'a refused edit wrote the member')
                if offline or timed:
                    missed = args.offline_writes if timed else writes
                    require(boundary(2) == stopped, 'offline journal changed')
                    if timed:
                        require(previous - stopped['committed']['index'] == missed, 'wrong offline suffix')
                    started = time.monotonic_ns()
                    start('capacity-catchup', 2)
                    wait_for(lambda: boundary(2)['committed']['index'] == previous + 2
                             and applied(2, writes, last_edit), 'offline voter failed to replay protected edits',
                             interval=.005)
                    catchup = (time.monotonic_ns() - started) / 1e6
                    if timed:
                        target = seeded[2][1][0]
                        tip = max(root_slots(target), key=root_generation)
                        frontier = allocator_frontier(target.read_bytes(), tip)
                        remaining = (target.stat().st_size - LABEL_AREA - frontier) // BLOCK
                        print(f'small voter missed {missed} writes; catch-up {catchup:.3f} ms; '
                              f'{remaining} append frames remain after {writes} writes', flush=True)
                        require(remaining == 66, 'clean restart consumed the two-cut reserve')
                    else:
                        print(f'small voter replayed {writes} edits and the refusals after missing the entire workload', flush=True)
                if args.small_follower:
                    require(all(applied(slot, writes, last_edit) for slot in SLOTS),
                            'not all voters reached the last successful overwrite')
                    require(all(boundary(s)['committed']['leader_id'] == term for s in SLOTS),
                            'leadership changed during the capacity run')
                    if offline:
                        print(f'reopening voters {survivors} without refusal leader {leader} from term {term}',
                              flush=True)
                    stop()
                    if args.journal_cut:
                        # Cause another EIO at preflight. It must not replace
                        # the first failure or start an edit after refusal.
                        fail_with(errno.EIO, lambda: os.pwrite(opened.fileno(), b'OTHER!', 7),
                                  'accepted write without voters')
                    for slot in survivors:
                        start('full-pair', slot)
                    wait_for(lambda: ready(term, survivors), 'small follower could not restore quorum')
                require(os.pread(opened.fileno(), len(expected) + 1, 0) == expected,
                        'capacity run stranded reads or changed bytes')
                require(os.fstat(opened.fileno()).st_ino == before.st_ino, 'inode changed under capacity pressure')
                os.fsync(opened.fileno())
            marker = 'cluster filesystem-mount: first write EIO during '
            require(marker not in log.read_text(), 'write diagnostic emitted before unmount')
            sp.run(['umount', mount], timeout=10, check=True)
            require(client.wait(timeout=15) == 0, f'full holder did not return: {log.read_text()}')
            check_size_warning(log)
            reports = [line for line in log.read_text().splitlines() if marker in line]
            if args.journal_cut:
                stage = 'edit; outcome pending at failure' if inject else 'inode check; edit not submitted'
                prefix = f'{marker}{stage}; first failed route: voter {first_route} '
                phase = r'during reply on (?:new|reused) stream ' if inject else ''
                require(len(reports) == 1 and re.fullmatch(re.escape(prefix) + phase + r'\([A-Za-z]+\)', reports[0]),
                        f'missing or incorrect first write failure summary: {reports}')
                print(reports[0], flush=True)
            elif args.truncate_open:
                require(not reports, 'a refused open was reported as a failed write')
            elif not args.exhaust_reply_cut:
                require(not reports, 'confirmed ENOSPC reported as an uncertain write')
            stop()
            for i in SLOTS:
                start('full-cold', i)
            wait_for(lambda: ready(0), 'no fresh majority after capacity run')
            if args.exhaust_reply_cut:
                wait_for(lambda: all(boundary(s)['committed']['index'] >= previous + 2 for s in SLOTS),
                         'cold voter did not catch up through the last refusal')
                require(all(filesystem_decisions(journal(s), committed_only=False) == decisions for s in SLOTS),
                        'cold journals disagreed on the original decisions')
            replacement, owner, log = start_mount(2)
            mounted.append((replacement, owner, log))
            require((replacement / 'source').read_bytes() == expected, 'full cluster lost acknowledged bytes')
            sp.run(['umount', replacement], timeout=10, check=True)
            require(owner.wait(timeout=15) == 0, f'full replacement did not return: {log.read_text()}')
            print('cluster serving and returning the grant after confirmed ENOSPC', flush=True)
            return
        if args.measure_overwrite:
            with (mount / 'source').open('r+b', buffering=0) as opened:
                before = os.fstat(opened.fileno())
                require(opened.read() == DATA, 'wrong benchmark seed')
                sync_writes(opened.fileno(), 0, 8)
                expected = sync_writes(opened.fileno(), 8, args.measure_overwrite,
                                       measure=True, traces=traces.values())
                require(os.pread(opened.fileno(), len(expected) + 1, 0) == expected,
                        'incorrect payload or guard after measured writes')
                require(os.fstat(opened.fileno()).st_ino == before.st_ino, 'write changed inode')
            floor = max(boundary(i)['committed']['index'] for i in SLOTS)
            wait_for(lambda: all(boundary(i)['committed']['index'] == floor for i in SLOTS),
                     'replicas did not commit the measured writes')
            sp.run(['umount', mount], timeout=10, check=True)
            require(client.wait(timeout=15) == 0, f'timed holder did not return: {log.read_text()}')
            stop()
            for i in SLOTS:
                start('measured-cold', i)
            wait_for(lambda: ready(0), 'no fresh majority after measured writes')
            replacement, owner, log = start_mount(2)
            mounted.append((replacement, owner, log))
            require((replacement / 'source').read_bytes() == expected, 'cold mounted guard or data changed')
            for name, contents in siblings.items():
                require((replacement / name).read_bytes() == contents, f'cold sibling {name} changed')
            sp.run(['umount', replacement], timeout=10, check=True)
            require(owner.wait(timeout=15) == 0, f'replacement did not return: {log.read_text()}')
            print('distinct holder verified cold bytes after all voters reopened', flush=True)
            return
        guards = ['alias', 'occupied'] if args.rename_preflight else []
        initial = sorted([*guards, 'source'])
        rename = not (args.overwrite or args.resize)
        renamed = sorted([*guards, 'destination']) if rename else initial
        captured = None
        if rename or (args.truncate_open and not reopen):
            require(os.listdir(mount) == initial, 'wrong initial directory')
            captured = os.open(mount, os.O_RDONLY | os.O_DIRECTORY)
            directory.callback(os.close, captured)
            require(os.listdir(captured) == initial, 'wrong initial open capture')
            if args.shared_directories:
                # Leave one handle free for fresh listings after the rename.
                for _ in range(63):
                    extra_directories.append(os.open(mount, os.O_RDONLY | os.O_DIRECTORY))
                def check_full():
                    os.close(os.open(mount, os.O_RDONLY | os.O_DIRECTORY))
                fail_with(errno.EMFILE, check_full, 'directory handle limit was not enforced')
                os.close(extra_directories.pop())
        if args.rename_preflight:
            guard = os.open(mount / 'occupied', os.O_RDONLY)
            directory.callback(os.close, guard)
            independent = os.fstat(guard).st_ino
            before = {i: (boundary(i), fingerprint(seeded[i][1][0])) for i in SLOTS}
            rename_noreplace, rename_exchange = 1, 2  # Linux renameat2 flags.
            fail_with(errno.EOPNOTSUPP,
                      lambda: flagged_rename(captured, b'source', b'destination', rename_noreplace),
                      'flagged no-replace fell back to plain rename')
            fail_with(errno.EOPNOTSUPP,
                      lambda: flagged_rename(captured, b'source', b'occupied', rename_exchange),
                      'flagged exchange swapped existing names')
            fail_with(errno.ENOENT, (mount / 'destination').stat, 'flagged rename installed the vacant name')
            # A component limit counts bytes, not Unicode characters.
            limit = b'x' * 253 + b'\xc3\xa9'
            missing = mount / os.fsdecode(limit)
            too_long = mount / os.fsdecode(limit + b'y')
            fail_with(errno.ENOENT, missing.stat, '255-byte lookup missed a verified absence')
            fail_with(errno.ENAMETOOLONG, too_long.stat, 'wrong error for a 256-byte lookup')
            fail_with(errno.ENAMETOOLONG, lambda: os.rename(too_long, mount / 'destination'),
                      'wrong error for a 256-byte rename source')
            fail_with(errno.ENAMETOOLONG, lambda: os.rename(mount / 'source', too_long),
                      'wrong error for a 256-byte rename target')
            os.rename(mount / 'source', mount / 'alias')
            fail_with(errno.EOPNOTSUPP, lambda: os.rename(mount / 'source', mount / 'occupied'),
                      'rename replaced a distinct openable inode')
            fail_with(errno.ENOENT, lambda: os.rename(mount / 'missing', mount / 'destination'),
                      'rename admitted a missing source')
            require((mount / 'alias').stat().st_ino == (mount / 'source').stat().st_ino
                    and (mount / 'occupied').read_bytes() == b'independent inode',
                    'rename preflight changed a guarded inode')
            for i in SLOTS:
                current = (boundary(i), fingerprint(seeded[i][1][0]))
                require(current[0]['committed']['index'] == before[i][0]['committed']['index']
                        and current[1] == before[i][1]
                        and not filesystem_decisions(journal(i), committed_only=False),
                        'no-op/refused rename changed a member or submitted an edit')
            print('cluster FUSE flagged renames refused without changing names or submitting edits', flush=True)
            print('cluster FUSE rename preflight preserved aliases and refused replacement and absent source', flush=True)

            def check_reuse(root, data):
                rows = [('source', independent, 1, b'independent inode'),
                        ('destination', ino, 2, data), ('alias', ino, 2, data)]
                for name, inode, links, contents in rows:
                    path = root / name
                    st = path.stat()
                    require((st.st_ino, st.st_nlink, st.st_size) == (inode, links, len(contents))
                            and path.read_bytes() == contents, f'{name} lost identity or bytes after name reuse')

        first_error = None
        expected = DATA[:7] + b'QUORUM' + DATA[13:] if args.overwrite else DATA
        dest = 'destination' if rename else 'source'
        if args.resize:
            expected = b'' if args.truncate_open else DATA + bytes(33)
        writable = not rename or args.rename_preflight
        mode = 'r+b' if writable else 'rb'
        with ExitStack() as files:
            opened = files.enter_context((mount / 'source').open(mode, buffering=0))
            ino = os.fstat(opened.fileno()).st_ino
            require(opened.read() == DATA, 'initial clustered read mismatch')
            if blocker:
                if args.directory_ram_pressure == 'bounded':
                    fail_with(errno.ENOMEM, lambda: os.listdir(mount), 'full node admitted directory capture')
                else:
                    require(os.listdir(mount) == initial, 'stock capture did not ignore the occupied slot')
                require(not directory_cell_locks(), 'directory attach took a cell in a full node')
            if args.mixed_cell:
                mixed_fd = mixed.compete(mount, args.mixed_cell, initial, directory)
                require(os.pread(opened.fileno(), len(DATA), 0) == DATA, 'cache contention changed file data')
            if args.delay_read_reply:
                delayed_read(opened.fileno())
            if args.measure_read:
                print(f'measuring source with {len(siblings)} sibling files', flush=True)
                fd = opened.fileno()
                measure_observation('reads', lambda: os.pread(fd, len(DATA), 0), DATA, traces.values())

                def lookup(path):
                    try:
                        info = os.stat(path)
                    except FileNotFoundError:
                        return None
                    return info.st_ino, info.st_size, info.st_nlink

                source, missing = mount / 'source', mount / 'missing'
                measure_observation('hits', lambda: lookup(source), (ino, len(DATA), 1), traces.values())
                measure_observation('misses', lambda: lookup(missing), None, traces.values())
                names = sorted([*siblings, 'source'])
                measure_observation('listings', lambda: os.listdir(mount), names, traces.values())
                measure_observation('syncs', lambda: os.fsync(fd), None, traces.values())
            if streams is not None:
                # More observations than fit into one connection must rotate
                # through fresh authentications without a handshake per read.
                starting = streams.count()
                for _ in range(64):
                    require(os.pread(opened.fileno(), len(DATA), 0) == DATA,
                            'sequential verified read changed bytes')
                now = streams.count()
                new_connections = now - starting
                require(2 <= new_connections <= 8,
                        f'expected bounded reuse and rotation across 64 observations: {starting} -> {now}')
                require(streams.disconnect() >= 1, 'no warm observation stream to disconnect')
                require(os.pread(opened.fileno(), len(DATA), 0) == DATA and streams.count() > now,
                        'a disconnected observation stream did not reconnect')
                now = streams.count()
                time.sleep(.15)
                require(os.pread(opened.fileno(), len(DATA), 0) == DATA and streams.count() > now,
                        'an idle stream failed to rotate')
                print(f'64 verified reads used {new_connections} new TLS connections; disconnect and idle expiry recovered', flush=True)

                # The relay counts protected bytes after a successful call,
                # independent of TCP chunk boundaries. A retry must not
                # splice the old prefix into the new observation.
                before = streams.truncate_after(256)
                require(os.pread(opened.fileno(), 321, 17) == DATA[17:338],
                        'short or stale read after a partial reply')
                require(streams.truncated.is_set() and streams.count() == before + 1,
                        'partial read reply did not trigger one fresh connection')
                before = streams.truncate_after(32)
                fail_with(errno.ENOENT, lambda: os.stat(mount / 'never-created'),
                          'fresh lookup found an absent name after a partial reply')
                require(streams.truncated.is_set() and streams.count() == before + 1,
                        'partial lookup reply did not trigger one fresh connection')
                before = streams.truncate_after(256, refuse=SLOTS)
                fail_with(errno.EIO, lambda: os.pread(opened.fileno(), 321, 17),
                          'read returned data or EOF without a complete reply')
                require(streams.truncated.is_set() and streams.interrupted_all()
                        and streams.count() == before + len(SLOTS), 'expected one failed reconnect per voter')
                require(os.pread(opened.fileno(), 321, 17) == DATA[17:338],
                        'retained descriptor failed to recover after the interrupted sweep')
                print('partial replies: range and lookup reconnected; failed sweep returned EIO and the next read recovered',
                      flush=True)

            if args.check_append_refusal:
                path = mount / 'source'
                fd = opened.fileno()
                before = tuple(journal_commands(journal(current_leader()[0]), committed_only=True))
                wait_for(lambda: all(tuple(journal_commands(journal(s), committed_only=committed)) == before
                                     for s in SLOTS for committed in (True, False)),
                         'voters did not reach a common command baseline before append refusal')
                checksums = {s: fingerprint(seeded[s][1][0]) for s in SLOTS}
                for flags in (os.O_APPEND, os.O_APPEND | os.O_TRUNC):
                    fail_with(errno.EOPNOTSUPP, lambda: os.close(os.open(path, os.O_RDWR | flags)),
                              'mount accepted an append open')
                flags = fcntl.fcntl(fd, fcntl.F_GETFL)
                fcntl.fcntl(fd, fcntl.F_SETFL, flags | os.O_APPEND)
                try:
                    require(fcntl.fcntl(fd, fcntl.F_GETFL) & os.O_APPEND, 'descriptor did not enter append mode')
                    fail_with(errno.EOPNOTSUPP, lambda: os.write(fd, b'APP'),
                              'live descriptor accepted an append write')
                finally:
                    fcntl.fcntl(fd, fcntl.F_SETFL, flags)
                os.fsync(fd)
                require(os.pread(fd, len(DATA) + 3, 0) == DATA, 'refused append changed the file')
                for s in SLOTS:
                    check_retry_commands(journal(s), before)
                    require(fingerprint(seeded[s][1][0]) == checksums[s], 'refused append changed a member')
                print('append open and append on a live descriptor refused without edits', flush=True)

            if args.overwrite or size_election:
                fail_with(errno.EFBIG, lambda: os.pwrite(opened.fileno(), b'x', 4032),
                          'out-of-range overwrite was admitted')
                # Identical bytes are a durable successful operation even
                # though the logical root is unchanged.
                if args.delay_edit_reply:
                    original = current_leader()
                    hold.leader = original[0]
                if args.cut_edit_connect:
                    unsent_growth(opened.fileno())
                if args.stall_edit_followers:
                    stalled_overwrite(opened.fileno())
                elif not args.hold_follower_apply:
                    require(os.pwrite(opened.fileno(), DATA[:2], 0) == 2, 'identical overwrite failed')
                if args.delay_edit_reply:
                    slot, size = dropped.get(timeout=1)
                    require(slot == original[0] and size > 68, 'missing delayed leader reply')
                    print(f'voter {slot} closed before delivery of {size} protected bytes', flush=True)
                elif not args.hold_follower_apply:
                    os.fsync(opened.fileno())
            elif unsent_resize:
                unsent_growth(opened.fileno())
                require('first resize EIO' not in log.read_text(), 'resize report written while mounted')
            elif args.resize and not args.truncate_open:
                fd = opened.fileno()
                path = mount / 'source'
                limit = 4032
                fail_with(errno.EFBIG, lambda: os.ftruncate(fd, limit + 1), 'oversized truncate was admitted')
                tail = b'GAP'
                offset = len(DATA) + 17 if args.reply_cut else limit - len(tail)
                full = DATA + bytes(offset - len(DATA)) + tail
                require(os.pwrite(fd, tail, offset) == len(tail), 'short extending pwrite')
                require(os.pread(fd, len(full) + 1, 0) == full, 'extending pwrite changed the prefix, gap or tail')
                if not args.reply_cut:
                    leader, _ = current_leader()
                    index, _ = committed_edits(journal(leader), 1)[0]
                    wait_for(lambda: all(applied(s, 1, index) for s in SLOTS),
                             'exact-limit write did not settle on all voters')
                    commands = tuple(journal_commands(journal(leader), committed_only=True))
                    checksums = {s: fingerprint(seeded[s][1][0]) for s in SLOTS}
                    fail_with(errno.EFBIG, lambda: os.pwrite(fd, b'NO', limit - 1),
                              'boundary-crossing write did not fail as a whole')
                    require(os.fstat(fd).st_size == limit and os.pread(fd, limit + 1, 0) == full,
                            'refused write changed the size or the in-range prefix')
                    for s in SLOTS:
                        check_retry_commands(journal(s), commands)
                        require(fingerprint(seeded[s][1][0]) == checksums[s], 'refused write changed a member')
                    print('cluster FUSE accepted the exact limit and refused a crossing write without edits',
                          flush=True)
                os.truncate(path, len(DATA))
                require(os.fstat(fd).st_size == len(DATA), 'path truncate did not resize retained inode')
                with path.open('wb', buffering=0) as truncated:
                    require(os.fstat(truncated.fileno()).st_ino == ino, 'O_TRUNC changed inode')
                    require(os.pread(fd, 1, 0) == b'', 'O_TRUNC did not clear the retained inode')
                    with path.open('wb', buffering=0) as empty:
                        require(os.fstat(empty.fileno()).st_ino == ino, 'second O_TRUNC changed inode')
                    # The gap write, shrink and first O_TRUNC changed the file.
                    require(max(len(filesystem_decisions(journal(s), committed_only=True)) for s in SLOTS) == 3,
                            'empty O_TRUNC submitted an edit')
                    if refill:
                        # Keep the new open description and the original FD.
                        # Distinguish the recovered bytes from the seed.
                        refill_fd = os.dup(truncated.fileno())
                        files.callback(os.close, refill_fd)
                        expected = b'after truncation:' + DATA
                    else:
                        require(truncated.write(DATA) == len(DATA), 'short write after O_TRUNC')
                if not refill:
                    require(os.pread(fd, len(DATA), 0) == DATA, 'open inode missed rewritten bytes')
                os.fsync(fd)
                base = max(boundary(i)['committed']['index'] for i in SLOTS)
                wait_for(lambda: all(boundary(i)['committed']['index'] == base for i in SLOTS),
                         'size preflight did not settle on all voters')
            def mutate():
                if args.overwrite:
                    require(os.pwrite(opened.fileno(), b'QUORUM', 7) == 6, 'short clustered overwrite')
                elif args.truncate_open:
                    os.close(os.open(mount / 'source', os.O_WRONLY | os.O_TRUNC))
                elif refill:
                    os.write(refill_fd, expected)
                elif args.resize:
                    os.ftruncate(opened.fileno(), len(expected))
                else:
                    os.rename(mount / 'source', mount / 'destination')

            if args.reply_cut:
                if reopen:
                    opened.close()  # No descriptor survives the failed open.
                if pending_sync:
                    before_cut = current_leader()
                prior = max((tuple(journal_commands(journal(s), committed_only=True))
                             for s in SLOTS), key=len)
                cutting.set()
                fail_with(errno.EIO, mutate, 'a dropped mutation reply reached FUSE')
                cutting.clear()
                if refill:
                    hold.resume.set()
                # The holder is still pending. Observe neither local bytes
                # nor a fresh mutation, even though its network is restored.
                if not reopen:
                    fail_with(errno.EIO, lambda: os.pread(opened.fileno(), len(DATA), 0),
                              'pending holder served an existing FD')
                if args.truncate_open:
                    fail_with(errno.EIO, lambda: os.listdir(mount), 'pending open returned names')
                    fail_with(errno.EIO, lambda: os.close(os.open(mount / 'source', os.O_RDONLY)),
                              'pending truncate admitted a new file handle')
                if args.overwrite:
                    fail_with(errno.EIO, lambda: os.ftruncate(opened.fileno(), len(DATA)),
                              'same-length truncate bypassed a pending overwrite')
                def other_mutation():
                    if reopen:
                        os.truncate(mount / 'source', 1)
                    elif args.overwrite:
                        os.pwrite(opened.fileno(), b'OTHER!', 7)
                    elif args.resize:
                        os.ftruncate(opened.fileno(), len(expected) + 1)
                    else:
                        os.rename(mount / 'source', mount / 'other')

                fail_with(errno.EIO, other_mutation, 'pending holder admitted different operands')
                wait_for(lambda: all(len(tuple(journal_commands(journal(s), committed_only=True)))
                                     > len(prior) for s in SLOTS), 'missing committed mutation')
                commands = tuple(journal_commands(journal(SLOTS[0]), committed_only=True))
                require(commands[:-1] == prior, 'expected exactly one new command after the reply cut')
                if rename:
                    count, tag = 1, b'TFSRENA1'
                elif args.overwrite or refill:
                    count, tag = (4 if refill else 2), b'TFSWRIT1'
                else:
                    count, tag = (1 if args.truncate_open else 5), b'TFSSIZE1'
                edits = committed_edits(journal(SLOTS[0]), count)
                index, payload = edits[-1]
                require(commands[-1][1:] == (index, payload) and payload.startswith(tag),
                        'last command was not the expected edit')
                for s in SLOTS:
                    check_retry_commands(journal(s), commands)
                wait_for(lambda: all(applied(s, count, index) for s in SLOTS),
                         'not all voters published the edit in both root copies')
                exchanges = []
                while True:
                    try:
                        exchanges.append(dropped.get_nowait())
                    except Empty:
                        break
                require(any(n > 68 for _, n in exchanges), f'no protected reply discarded: {exchanges}')
                require(all(fingerprint(seeded[i][1][0]) != seeded[i][1][1] for i in SLOTS),
                        'committed mutation was not published by all members')
                fingerprints = {i: fingerprint(seeded[i][1][0]) for i in SLOTS}
                check_size_warning(log)
                if args.crash_pending_mount:
                    recover = ['cluster', 'filesystem-recover-return', '--grant', '1',
                               '--stopped-fuse', *holder_options(1)]
                    def refusal(command, code, message):
                        result = lab.run(*command, check=False)
                        require(result.returncode == code and not result.stdout and message in result.stderr,
                                f'wrong recovery refusal: {result.returncode} {result.stderr!r}')
                    refusal(recover, 1, b'needs exclusive custody')
                    for s in SLOTS:
                        check_retry_commands(journal(s), commands)
                    old_mount = mount_identity(mount)
                    opened.close()
                    directory.close()
                    client.kill()
                    require(client.wait(timeout=10) == -signal.SIGKILL, 'holder did not die by SIGKILL')
                    require_disconnected(mount, old_mount)
                    original_state = args.work / 'holder-1'
                    require(not list(original_state.glob('*.returned')), 'killed writer left a drain checkpoint')
                    sp.run(['umount', mount], timeout=10, check=True)
                    stop()
                    refusal(recover, 2, b'recall unconfirmed')
                    require(not list(original_state.glob('*.returned')), 'no quorum still produced a checkpoint')
                    for s in SLOTS:
                        start('crashed-holder-cold', s)
                    wait_for(lambda: ready(0), 'no fresh majority after holder and voter loss')
                    # The existing drained-return path cannot mint a drain.
                    refusal([arg for arg in recover if arg != '--stopped-fuse'],
                            1, b'no valid checkpoint for grant 1')
                    wrong_grant = recover.copy()
                    wrong_grant[wrong_grant.index('--grant') + 1] = '2'
                    refusal(wrong_grant, 2, b'no exact committed Linux FUSE writer grant')
                    wrong_seed = recover.copy()
                    wrong_seed[wrong_seed.index('--root') + 1] = '01' * 32
                    refusal(wrong_seed, 1, b'invalid Linux FUSE writer binding')
                    arm, = original_state.glob('*.linux-fuse-writer')
                    raw = arm.read_bytes()
                    try:
                        arm.write_bytes(raw[:-1] + bytes([raw[-1] ^ 1]))
                        refusal(recover, 1, b'invalid Linux FUSE writer binding')
                    finally:
                        arm.write_bytes(raw)
                    for s in SLOTS:
                        check_retry_commands(journal(s), commands)
                    result = lab.run(*recover)
                    returned = re.fullmatch(rb'return confirmed: holder [a-f0-9]+ incarnation 1 grant 1 '
                                            rb'committed at index ([0-9]+) \(voter [123]\)\n', result.stdout)
                    require(returned is not None, f'missing exact recovery receipt: {result.stdout!r}')
                    release_index = int(returned[1])
                    def release_settled():
                        return all(boundary(s)['committed']['index'] >= release_index for s in SLOTS)
                    wait_for(release_settled, 'recovered release did not settle')
                    rows = tuple(journal_commands(journal(SLOTS[0]), committed_only=True))
                    old_owner = bytes.fromhex('aa' * 16) + struct.pack('<QQ', 1, 1)
                    require(rows[:-2] == commands and rows[-1][1] == release_index
                            and [p[:6] for _, _, p in rows[-2:]] == [b'TDLG\x01\x05', b'TDLG\x01\x06']
                            and all(p[48:80] == old_owner for _, _, p in rows[-2:]),
                            'crash recovery changed edit history or returned a different grant')
                    for s in SLOTS:
                        check_retry_commands(journal(s), rows)
                        require(fingerprint(seeded[s][1][0]) == fingerprints[s], 'recovery rewrote a member')
                    replay = lab.run(*recover)
                    require(f'committed at index {release_index} '.encode() in replay.stdout,
                            f'crash recovery did not replay the exact release: {replay.stdout!r}')
                    successor, holder2, log2 = start_mount(2)
                    mounted.append((successor, holder2, log2))
                    require((successor / dest).read_bytes() == expected, 'successor did not read the committed edit')
                    sp.run(['umount', successor], timeout=10, check=True)
                    require(holder2.wait(timeout=15) == 0, f'successor handback failed: {log2.read_text()}')
                    print(f'killed writer: original receipt absent; saved edit {index}; returned grant 1 at '
                          f'{release_index}; successor read exact bytes; unsafe recovery refused', flush=True)
                    return
                if args.reply_cut in ('stop', 'abandon'):
                    opened.close()
                    directory.close()
                    if args.move_pending_mount:
                        old_mount = mount_identity(mount)
                        require(old_mount is not None and old_mount[2].startswith(b'fuse'),
                                'missing original FUSE mount')
                        moved_parent = args.work / 'moved-parent'
                        moved = moved_parent / mount.name
                        mount.parent.rename(moved_parent)
                        require(mount_identity(moved) == old_mount and mount_identity(mount) is None,
                                'rename changed the FUSE mount identity')
                        stack.callback(lambda: mount_identity(moved) == old_mount and
                                       sp.run(['umount', '-c', '-l', moved], check=True, timeout=5))
                        mount.mkdir(parents=True)
                        sp.run(['mount', '-t', 'tmpfs', '-o', 'size=64k', 'moved-mount-replacement', mount],
                               check=True, timeout=5)
                        replacement = mount_identity(mount)
                        require(replacement is not None and replacement[2:] == (b'tmpfs', b'moved-mount-replacement'),
                                'wrong replacement identity')
                        marker = mount / 'marker'
                        marker.write_bytes(b'local replacement')
                    if args.reply_cut == 'abandon':
                        # Keep withholding edit receipts through stop confirmation.
                        cutting.set()
                    if args.signal_stop:
                        if not args.move_pending_mount:
                            old_mount = mount_identity(mount)
                        client.terminate()
                    else:
                        sp.run(['umount', mount], timeout=10, check=True)
                    status = client.wait(timeout=15)
                    cutting.clear()
                    if args.reply_cut == 'stop':
                        require(status == 0, f'stopped holder did not return: {log.read_text()}')
                        if args.signal_stop:
                            require_disconnected(mount, old_mount)
                            sp.run(['umount', mount], timeout=10, check=True)
                        require(not mount.is_mount(), 'stopped mount remained attached')
                        def returned():
                            rows = tuple(journal_commands(journal(SLOTS[0]), committed_only=True))
                            if len(rows) != len(commands) + 2 or not all(
                                tuple(journal_commands(journal(s), committed_only=True)) == rows for s in SLOTS
                            ):
                                return None
                            return rows
                        wait_for(returned, 'the exact grant return did not settle')
                        rows = returned()
                        require(rows is not None, 'the confirmed return changed')
                        require(rows[:-2] == commands and [r[2][:6] for r in rows[-2:]] ==
                                [b'TDLG\x01\x05', b'TDLG\x01\x06'], 'stop replay added an edit or missed return')
                        binding = bytes.fromhex('aa' * 16) + struct.pack('<QQ', 1, 1)
                        require(all(r[2][48:80] == binding for r in rows[-2:]), 'stop returned the wrong grant')
                        for s in SLOTS:
                            check_retry_commands(journal(s), rows)
                            require(fingerprint(seeded[s][1][0]) == fingerprints[s], 'stop replay rewrote a member')
                        stop()
                        for s in SLOTS:
                            start('confirmed-stop-cold', s)
                        wait_for(lambda: ready(0), 'no fresh majority after confirmed stop')
                        mount2, holder2, log2 = start_mount(2)
                        mounted.append((mount2, holder2, log2))
                        require((mount2 / dest).read_bytes() == expected, 'cold successor read wrong bytes')
                        for name, contents in siblings.items():
                            require((mount2 / name).read_bytes() == contents, f'handback changed {name}')
                        sp.run(['umount', mount2], timeout=10, check=True)
                        require(holder2.wait(timeout=15) == 0, f'cold successor did not return: {log2.read_text()}')
                        print(f'stopped holder confirmed edit {index} and returned grant 1 at {rows[-1][1]}; '
                              'cold successor read exact bytes', flush=True)
                        return
                    require(status == 1, 'unresolved mount did not stop with status 1')
                    slot, size = dropped.get(timeout=2)
                    require(slot in SLOTS and size > 68, 'stop did not reach a protected edit reply')
                    if args.move_pending_mount:
                        require_disconnected(moved, old_mount)
                        require(mount_identity(mount) == replacement and marker.read_bytes() == b'local replacement',
                                'pending stop detached or changed the replacement')
                        print('replacement preserved and original disconnected with an unresolved edit', flush=True)
                    elif args.signal_stop:
                        require_disconnected(mount, old_mount)
                    else:
                        require(not mount.is_mount(), 'unresolved mount remained attached')
                    edit = 'rename' if rename else 'resize' if args.resize else 'overwrite'
                    errors = [line for line in log.read_text().splitlines()
                              if line.startswith('cluster filesystem mount: ')]
                    expected_error = (f'cluster filesystem mount: operation would block: {edit} '
                                      'outcome unresolved; writer grant not returned')
                    require(errors == [expected_error], f'wrong unresolved mount error: {errors}')
                    check_size_warning(log, 'file size change unresolved at unmount; writer grant not returned'
                                       if args.resize else None)
                    for s in SLOTS:
                        check_retry_commands(journal(s), commands)
                    stop()
                    for i in SLOTS:
                        start('blocked-cold', i)
                    wait_for(lambda: ready(0) and all(
                        boundary(i)['committed']['index'] >= index for i in SLOTS),
                        'no fresh majority after holder loss')
                    check_blocked_writer(SLOTS, recalled=False)
                    if args.move_pending_mount:
                        cold = tuple(journal_commands(journal(SLOTS[0]), committed_only=True))
                        require(cold[:-1] == commands and cold[-1][2].startswith(b'TDLG\x01\x08')
                                and cold[-1][2][48:64] == bytes.fromhex('bb' * 16),
                                'cold successor recorded more than its refused acquisition')
                        for s in SLOTS:
                            check_retry_commands(journal(s), cold)
                    # Busy is a decided acquisition, not a return or a mutation.
                    require(all(fingerprint(seeded[i][1][0]) == fingerprints[i] for i in SLOTS),
                            'replacement attempt rewrote the sealed filesystem')
                    print(f'unresolved reply {exchanges}: holder stopped, successor still fenced', flush=True)
                    return
            if args.hold_follower_apply:
                edits = overwrite_during_apply(opened.fileno(), mutate)
            elif args.reply_cut and not pending_sync:
                if args.cut_edit_connect:
                    fd = opened.fileno()
                    attempts = fail_before_send(lambda: os.fsync(fd), 'sync confirmed an unknown write')
                    fail_with(errno.EIO, lambda: os.pread(fd, len(DATA), 0),
                              'failed connections erased an earlier pending write')
                    print(f'lost reply still pending after {attempts} refused connections', flush=True)
                if reopen:
                    via = 'fresh directory fsync'
                    recover_truncating_open(mount)
                    if blocker:
                        require(not directory_cell_locks(), 'sync-only handles took retention credit')
                        fcntl.flock(blocker, fcntl.LOCK_UN)
                        held = os.open(mount, os.O_RDONLY | os.O_DIRECTORY)
                        try:
                            require(os.listdir(held) == initial, 'fresh capture lost the verified directory')
                            credit = directory_cell_locks()
                            require(len(credit) == (2 if args.directory_ram_pressure == 'bounded' else 0),
                                    f'wrong live capture cell and dataset lock count: {credit}')
                        finally:
                            os.close(held)
                        wait_for(lambda: not directory_cell_locks(), 'last capture did not return its cell')
                        print(f'{args.directory_ram_pressure}: recovered through sync-only handles with full RAM; '
                              f'fresh capture held {len(credit)} cell and dataset locks', flush=True)
                    require(os.listdir(mount) == initial, 'normal open did not resume after recovery')
                    opened = files.enter_context((mount / 'source').open(mode, buffering=0))
                elif args.reply_cut == 'syncfs':
                    via = 'syncfs'
                    syncfs(opened.fileno())
                else:
                    via = 'directory fsync' if captured is not None else 'file fsync'
                    os.fsync(captured if captured is not None else opened.fileno())
                # Linux can return zero without forwarding syncfs. Check the
                # pending holder before any other operation can resolve it.
                require(os.pread(opened.fileno(), len(expected) + 1, 0) == expected,
                        f'{via} did not restore the pending descriptor')
                for s in SLOTS:
                    check_retry_commands(journal(s), commands)
                    require(applied(s, count, index), f'voter {s}: retry changed the apply cursor')
                    require(fingerprint(seeded[s][1][0]) == fingerprints[s],
                            f'voter {s}: retry rewrote the member')
                if args.resize:
                    os.fsync(opened.fileno())
                    fail_with(errno.EIO, lambda: os.ftruncate(opened.fileno(), len(expected)),
                              'same-length truncate bypassed the committed resize fence')
                    fail_with(errno.EIO, lambda: os.pwrite(opened.fileno(), b'X', 0),
                              'a second sync cleared the committed resize fence')
                    fail_with(errno.EIO,
                              lambda: os.pwritev(opened.fileno(), [b'APP'], 0, os.RWF_APPEND),
                              'append used the stale kernel EOF after resize recovery')
                    require(os.pread(opened.fileno(), len(expected) + 3, 0) == expected,
                            'refused post-recovery append changed file bytes')
                print(f'lost reply {exchanges}: {via} did not republish the committed edit', flush=True)
            elif cut_leader:
                leader, term = current_leader()
                if args.lose_slot_one:
                    require(leader == 1, f'wanted voter 1 as leader, got {leader}')
                if pending_sync:
                    require((leader, term) == before_cut and any(s == leader and n > 68 for s, n in exchanges),
                            'expected the committed reply from the leader being stopped')
                elif not args.write_election:
                    mutate()
                if args.return_cut:
                    os.fsync(opened.fileno())
                    opened.close()
                    edits = committed_edits(journal(leader), 2)
                    wait_for(lambda: all(applied(s, 2, edits[-1][0]) for s in SLOTS),
                             'not all voters applied the synced writes')
                    before = {s: fingerprint(seeded[s][1][0]) for s in SLOTS}
                    require(current_leader() == (leader, term), 'leader changed before unmount')
                    pair = cut_return(leader, term)
                    wait_for(lambda: ready(term, pair), 'pair did not commit a new term after unmount')
                    if hold:
                        check_return_reply(leader, term, pair, edits[-1][0])
                    recalled = args.stop_holder and args.return_cut == 'recall'
                    if args.return_cut == 'minority' or recalled:
                        check_blocked_writer(pair, recalled=recalled)
                    else:
                        replacement, owner, log2 = start_mount(2)
                        mounted.append((replacement, owner, log2))
                        require((replacement / 'source').read_bytes() == expected, 'handback lost synced data')
                        sp.run(['umount', replacement], timeout=10, check=True)
                        require(owner.wait(timeout=32) == 0, f'second return failed: {log2.read_text()}')
                    require(all(committed_edits(journal(s), 2) == edits and
                                fingerprint(seeded[s][1][0]) == before[s] for s in SLOTS),
                            'unmount or successor changed journal edits or member bytes')
                    print(f'{args.return_cut} return cut: custody and synced history verified', flush=True)
                    return
                # Time only the first call. Check recovery separately on EIO.
                step = 'ftruncate' if resize_election else 'write' if args.write_election else 'sync'
                if args.read_election:
                    step = 'pread'
                if args.stat_election:
                    step = 'fstat'
                if args.lookup_election:
                    step = f'lookup {args.lookup_election}'
                if args.directory_election:
                    step = 'retained listing'
                if pending_rename_sync:
                    require(captured is not None, 'expected a retained directory before losing the rename reply')
                    step = 'directory fsync'

                def check_lookup():
                    # O_PATH resolves the name without opening a FUSE file
                    # handle or issuing the later stat's GETATTR.
                    absent = args.lookup_election == 'absent'
                    try:
                        fd = os.open(mount / ('never-created' if absent else dest), os.O_PATH)
                    except FileNotFoundError:
                        if absent:
                            return
                        raise
                    try:
                        require(not absent, 'absent name resolved after leader loss')
                        found = os.fstat(fd)
                        require(found.st_ino == ino and found.st_size == len(expected),
                                'lookup returned the wrong inode or size after leader loss')
                    finally:
                        os.close(fd)

                def check_stat():
                    got = os.fstat(opened.fileno())
                    require(got.st_ino == ino and got.st_size == len(expected), 'fstat returned a stale inode or size')

                with trace_election(leader, term) as (pair, started):
                    try:
                        if args.write_election:
                            mutate()
                        elif args.read_election:
                            require(os.pread(opened.fileno(), 321, 3) == expected[3:324],
                                    'first read returned a short or stale range after leader loss')
                        elif args.lookup_election:
                            check_lookup()
                        elif args.directory_election:
                            require(retained_names(captured) == initial, 'first listing changed the open capture')
                        elif args.stat_election:
                            check_stat()
                        else:
                            os.fsync(captured if pending_rename_sync else opened.fileno())
                    except OSError as exc:
                        if exc.errno != errno.EIO:
                            raise
                        first_error = exc
                        print(f'first {step} failed with EIO; checking recovery separately', flush=True)
                    finally:
                        print(f'first {step} after losing voter {leader}: {time.monotonic() - started:.3f}s',
                              flush=True)
                    if first_error is not None:
                        if pending_rename_sync:
                            fail_with(errno.EIO, lambda: os.pread(opened.fileno(), 1, 0),
                                      'minority sync cleared the pending rename')
                        wait_after_eio(pair, term, started)
                        if args.write_election:
                            expected = after_write_eio(opened.fileno(), leader)
                        elif args.read_election:
                            require(os.pread(opened.fileno(), 321, 3) == expected[3:324],
                                    'retained descriptor failed to recover the acknowledged range')
                        elif args.lookup_election:
                            check_lookup()
                        elif args.directory_election:
                            require(retained_names(captured) == initial, 'retained listing did not recover')
                        elif args.stat_election:
                            check_stat()
                        else:
                            after_sync_eio(opened.fileno(), leader, pair, captured if pending_rename_sync else None)
                    else:
                        require(not args.sync_minority, 'one voter confirmed sync')
                        require(any(boundary(s)['committed']['leader_id'] > term for s in pair),
                                f'{step} succeeded before a new term committed')
                    if args.write_election:
                        os.fsync(opened.fileno())
                    floor = max(boundary(s)['committed']['index'] for s in pair)
                    wait_for(lambda: ready(term, pair) and all(
                        boundary(s)['committed']['index'] >= floor for s in pair),
                        'new pair did not commit the acknowledged edit')
                stopped = boundary(leader)['vote']
                require(stopped['committed'] and stopped['leader_id']['term'] == term
                        and stopped['leader_id']['voted_for'] == leader, 'leader changed during cut')
                count = 1 if args.directory_election or pending_rename_sync else 2
                edits = committed_edits(journal(pair[0]), count)
                previous = 1 if args.write_election else count
                require(committed_edits(journal(leader), previous) == edits[:previous]
                        and committed_edits(journal(pair[1]), count) == edits,
                        'election lost or duplicated the committed edit')
                if size_election and first_error is None:
                    require([data[:8] for _, data in edits] == [b'TFSWRIT1', b'TFSSIZE1'],
                            'expected the original overwrite and exactly one resize')
                    check_stat()
                if pending_sync:
                    # The restarted follower can publish a takeover root.
                    live = pair[:1] if args.sync_minority else pair
                    require(all(fingerprint(seeded[s][1][0]) == fingerprints[s] for s in live),
                            'recovering the lost reply rewrote a surviving member')
                    if pending_rename_sync:
                        for s in SLOTS:
                            check_retry_commands(journal(s), commands)
                    print('sync recovered the pending edit without republication', flush=True)
            elif args.observe_window:
                fd = opened.fileno()
                elapsed = interrupted_call('refused write', 4.75, 5, lambda: fail_with(
                    errno.EIO, lambda: os.pwrite(fd, b'NO', 0), 'write survived a prolonged outage'))
                require(4 <= elapsed < 4.75, 'failed write missed its last bounded sweep')
                require(os.pread(fd, len(DATA) + 1, 0) == DATA, 'failed preflight left a pending edit or new bytes')
                prefix = committed_edits(journal(SLOTS[0]), 1)
                require(all(journal_edits(journal(s), 1, committed_only=False) == prefix for s in SLOTS),
                        'failed preflight published an edit')
                elapsed = interrupted_call('overwrite', 3.78, 5, mutate)
                require(elapsed >= 4, 'write bypassed the late inode recheck')
                interrupted_call('sync', 2.2, 4, lambda: os.fsync(fd))
            elif streams is not None and args.overwrite:
                # Close one observation on each route while all three
                # voters stay up. Do not disturb the edit connections.
                with streams.interrupt(SLOTS):
                    mutate()
                require(streams.interrupted_all(), 'write did not cross all three interrupted routes')
                os.fsync(opened.fileno())
                print('overwrite recovered after one interrupted observation sweep', flush=True)
            else:
                if args.delay_edit_reply:
                    try:
                        mutate()
                    finally:
                        print(f'after idle close: fresh={hold.fresh.is_set()} reused={hold.reused.is_set()}',
                              flush=True)
                    require(current_leader() == original, 'leader changed between overwrites')
                    require(hold.fresh.is_set() and not hold.reused.is_set(),
                            'expected only a fresh edit connection after idle close')
                else:
                    mutate()
            if captured is not None:
                os.fsync(captured)
                require(os.listdir(mount) == renamed, 'unexpected fresh directory listing')
                require(os.listdir(captured) == initial, 'open directory changed its capture')
            if rename:
                require(not (mount / 'source').exists(), 'old clustered name still visible')
            require((mount / dest).stat().st_ino == ino, 'mutation changed inode identity')
            require((mount / dest).read_bytes() == expected, 'wrong bytes after mutation')
            require(os.pread(opened.fileno(), len(expected) + 1, 0) == expected, 'pre-existing FD lost bytes')
            os.fsync(opened.fileno())
            if args.rename_preflight:
                # Put a different file under the old path. Both descriptors
                # must still address their own inodes after every voter dies.
                require(independent != ino, 'guard did not have its own inode')
                retained = os.dup(opened.fileno())
                directory.callback(os.close, retained)
                os.rename(mount / 'occupied', mount / 'source')
                os.fsync(captured)
                renamed = ['alias', 'destination', 'source']
                check_reuse(mount, DATA)
                require(os.pwrite(retained, b'KEPT', 0) == 4, 'short write through renamed descriptor')
                os.fsync(retained)
                expected = b'KEPT' + DATA[4:]
                check_reuse(mount, expected)
            spare = next(i for i in running if reported(i, 'confirmed a fresh majority'))
            for i in tuple(running):
                if i != spare:
                    kill(i)
            if cut_leader or args.hold_follower_apply:
                started = time.monotonic()
                fail_with(errno.EIO, lambda: os.fsync(opened.fileno()), 'minority acknowledged file sync')
                print(f'minority sync refused in {time.monotonic() - started:.3f}s', flush=True)
                if args.check_sync_report:
                    require('first sync EIO' not in log.read_text(), 'sync diagnostic written while mounted')
            if args.stat_election:
                fail_with(errno.EIO, lambda: os.fstat(opened.fileno()), 'minority served retained file attributes')
            if args.mixed_cell:
                require_errno(errno.EIO, lambda: os.listdir(mixed_fd))
                require(mixed.locks() == mixed.cluster_locks, 'minority changed the live cache charge')
            try:
                os.pread(opened.fileno(), len(DATA), 0)
            except OSError as exc:
                require(exc.errno == errno.EIO, f'minority read returned {exc}')
            else:
                raise RuntimeError('minority served a retained FD')
            if streams is not None or args.lookup_election:
                fail_with(errno.EIO, lambda: os.stat(mount / dest), 'minority confirmed an existing name')
                fail_with(errno.EIO, lambda: os.stat(mount / 'never-created'), 'minority confirmed an absent name')
            if args.rename_preflight:
                fail_with(errno.EIO, missing.stat, 'minority confirmed a 255-byte absence')
            if args.reply_cut == 'syncfs':
                fail_with(errno.EIO, lambda: syncfs(opened.fileno()), 'minority acknowledged syncfs')
            if writable:
                fail_with(errno.EIO, lambda: os.pwrite(opened.fileno(), b'NO', 0), 'minority admitted a write')
                fail_with(errno.EIO, lambda: os.ftruncate(opened.fileno(), len(expected)),
                          'minority confirmed an unchanged length')
            if args.resize:
                fail_with(errno.EIO, lambda: os.ftruncate(opened.fileno(), 0), 'minority admitted truncate')
            if captured is not None:
                fail_with(errno.EIO, lambda: os.fsync(captured), 'minority acknowledged directory fsync')
                fail_with(errno.EIO, lambda: os.listdir(captured), 'minority served a retained directory')
                if args.directory_election:
                    fail_with(errno.EIO, lambda: retained_names(captured), 'minority served getdents')
                fail_with(errno.EIO, lambda: os.listdir(mount), 'minority served a new directory')
        # Preserve the mounted client across a full process restart; do not
        # acquire a fresh grant until an authenticated return has committed.
        floor = max(boundary(i)['committed']['index'] for i in SLOTS)
        stop()
        stderr = None
        if args.voter_stderr == 'full-pipe':
            # Keep the read end connected but do not drain it while voters run.
            reader, stderr = os.pipe()
            stack.callback(os.close, reader)
            stack.callback(os.close, stderr)
            capacity = fcntl.fcntl(stderr, fcntl.F_GETPIPE_SZ)
            require(os.write(stderr, bytes(capacity)) == capacity, 'short voter pipe fill')
        elif args.voter_stderr == 'dev-full':
            stderr = stack.enter_context(open('/dev/full', 'wb'))
        for i in SLOTS:
            start('mounted-cold', i, stderr=stderr)
        if args.voter_stderr:
            # Readiness must not depend on the very diagnostics we withhold.
            # A cold leader can resume its durable term. Check the real read.
            def readable_after_restart():
                for i in SLOTS:
                    status = running[i][0].poll()
                    require(status is None, f'voter {i} exited with status {status}')
                if any(boundary(i)['committed']['index'] < floor for i in SLOTS):
                    return False
                try:
                    data = (mount / dest).read_bytes()
                except OSError as exc:
                    if exc.errno == errno.EIO:
                        return False
                    raise
                require(data == expected, 'restart with stderr unavailable served wrong bytes')
                return True

            wait_for(readable_after_restart, 'mounted read never recovered with voter stderr unavailable')
        else:
            wait_for(lambda: ready(0) and all(boundary(i)['committed']['index'] >= floor for i in SLOTS),
                     'no majority after mounted cold restart')
        require((mount / dest).read_bytes() == expected, 'cold mounted content mismatch')
        if args.truncate_open or refill:
            require(all(committed_edits(journal(s), len(edits)) == edits for s in SLOTS),
                    'cold restart changed the truncating open history')
        if args.rename_preflight:
            check_reuse(mount, expected)
            require(os.pread(retained, len(DATA), 0) == expected, 'cold retained FD lost its write')
            os.ftruncate(retained, 11)
            os.fsync(retained)
            expected = expected[:11]
            check_reuse(mount, expected)
            require(os.pread(guard, len(DATA), 0) == b'independent inode', 'wrong retained guard bytes')
            wait_for(lambda: all(len(filesystem_decisions(journal(s), committed_only=True)) >= 4 for s in SLOTS),
                     'not all voters committed both renames, the write and the resize')
            edits = committed_edits(journal(SLOTS[0]), 4)
            require([payload[:8] for _, payload in edits] == [b'TFSRENA1', b'TFSRENA1', b'TFSWRIT1', b'TFSSIZE1']
                    and all(committed_edits(journal(s), 4) == edits for s in SLOTS),
                    'expected the same two renames, overwrite and resize on all voters')
        if (cut_leader or interruptions or args.check_append_refusal
                or (args.overwrite and streams is not None and not args.reply_cut)):
            if not cut_leader and not args.hold_follower_apply:
                edits = committed_edits(journal(SLOTS[0]), 1 if unsent_resize else 2)
            require(all(committed_edits(journal(s), len(edits)) == edits for s in SLOTS),
                    'original journals disagree after cold restart')
            if unsent_resize:
                require(edits[0][1].startswith(b'TFSSIZE1'), 'cold history is missing the successful resize')
        if captured is not None:
            os.fsync(captured)
            require(os.listdir(captured) == initial and os.listdir(mount) == renamed,
                    'directory capture and fresh listing did not resume after cold restart')
            if args.shared_directories:
                require(all(os.listdir(fd) == initial for fd in extra_directories),
                        'an equal capture changed across rename and cold voter restart')
                while extra_directories:
                    os.close(extra_directories.pop())
                require(os.listdir(captured) == initial and os.listdir(mount) == renamed,
                        'closing equal captures changed the last handle or fresh listing')
                print('cluster FUSE kept 64 directory handles bounded and preserved independent captures', flush=True)
            directory.close()
            print('cluster FUSE directory capture, minority refusal, and cold recovery passed', flush=True)
        if args.mixed_cell:
            require(os.listdir(mixed_fd) == initial and mixed.locks() == mixed.cluster_locks,
                    'the original capture or charge did not recover through cold restart')
            directory.close()
            wait_for(lambda: not mixed.locks(), 'last directory close did not release its cell')
        check_size_warning(log)
        if args.check_read_report:
            require('first read EIO' not in log.read_text(), 'read diagnostic written while mounted')
        if args.check_rename_report:
            require('first rename EIO' not in log.read_text(), 'rename diagnostic written while mounted')
        sp.run(['umount', mount], timeout=10, check=True)
        require(client.wait(timeout=15) == 0, f'authenticated handback failed: {log.read_text()}')
        if args.check_rename_report:
            check_rename_report(log, 'edit; a request is pending',
                                r'first failed route: voter [123] during reply on (?:new|reused) stream \([A-Za-z]+\)')
        if args.check_read_report:
            lines = [line for line in log.read_text().splitlines() if 'first read EIO' in line]
            prefix = 'cluster filesystem-mount: first read EIO during READ '
            detail = (r'\(pending edit: WouldBlock\)' if args.reply_cut else
                      r'\(range observation: UnexpectedEof\); first failed route: voter [123] \(UnexpectedEof\)')
            require(len(lines) == 1 and re.fullmatch(re.escape(prefix) + detail, lines[0]),
                    f'missing or incorrect first read report: {lines!r}')
            print(lines[0], flush=True)
        if args.check_sync_report:
            lines = [line for line in log.read_text().splitlines() if 'first sync EIO' in line]
            phase = 'pending edit confirmation' if pending_sync else 'quorum barrier'
            opcode = 'FSYNCDIR' if pending_rename_sync else 'FSYNC'
            require(len(lines) == 1 and f'first sync EIO during {opcode} ({phase}: ' in lines[0]
                    and f'; first failed route: voter {leader} (' in lines[0],
                    f'missing or replaced first sync report: {lines!r}')
            print(lines[0], flush=True)
        require('outcome unresolved' not in log.read_text(), 'clean handback reported a pending edit')
        if args.cut_edit_connect:
            operation = 'first resize EIO during SETATTR' if unsent_resize else 'first write EIO'
            failures = [line for line in log.read_text().splitlines() if operation in line]
            require(len(failures) == 1 and 'edit; no pending request at failure' in failures[0]
                    and 'during connect' in failures[0], f'wrong unsent edit diagnostic: {failures}')
            if unsent_resize:
                print(failures[0], flush=True)
        if refill:
            failures = [line for line in log.read_text().splitlines() if 'first write EIO' in line]
            slot = next(s for s, n in exchanges if n > 68)
            stream = hold.edit_streams[slot]
            require(failures == ['cluster filesystem-mount: first write EIO during edit; '
                                 f'outcome pending at failure; first failed route: voter {slot} '
                                 f'during reply on {stream} stream (TimedOut)'],
                    f'expected timeout on the held voter {slot} reply ({stream} stream): {failures}')
            print(failures[0], flush=True)
        check_size_warning(log, 'kernel file size may be stale; writes were blocked until remount'
                           if args.resize and args.reply_cut else None)
        mount2, client2, log2 = start_mount(2)
        mounted.append((mount2, client2, log2))
        require((mount2 / dest).read_bytes() == expected, 'returned grant did not hand off selected namespace')
        if args.truncate_open or refill:
            st = (mount2 / dest).stat()
            require(st.st_ino == ino and st.st_size == len(expected), 'replacement lost the truncated inode')
        for name, contents in siblings.items():
            require((mount2 / name).read_bytes() == contents, f'handback changed {name}')
        if args.rename_preflight:
            check_reuse(mount2, expected)
            print('cluster FUSE retained write and cold resize followed the inode after name reuse', flush=True)
        sp.run(['umount', mount2], timeout=10, check=True)
        require(client2.wait(timeout=15) == 0, f'replacement handback failed: {log2.read_text()}')
        if args.check_rename_report:
            require('first rename EIO' not in log2.read_text(), 'healthy successor emitted a rename error')
        if args.check_read_report:
            require('first read EIO' not in log2.read_text(), 'healthy successor emitted a read error')
        if args.check_sync_report:
            require('first sync EIO' not in log2.read_text(), 'healthy successor emitted a sync error')
        check_size_warning(log2)
        if args.voter_stderr:
            stop()
            if args.voter_stderr == 'full-pipe':
                require(os.get_blocking(stderr), 'voters changed inherited stderr flags')
                os.set_blocking(reader, False)
                require(os.read(reader, capacity + 1) == bytes(capacity), 'voters changed the full pipe')
            print(f'voter stderr {args.voter_stderr}: cold quorum, mounted readback and handback passed',
                  flush=True)
        if args.observe_window or (args.write_election and args.overwrite and first_error is not None):
            require('first write EIO during inode check; edit not submitted' in log.read_text(),
                    'holder did not confirm preflight failure')
        if first_error is not None and not args.sync_minority:
            print(f'cold readback and committed handback recovered; first {step} still failed', flush=True)
            raise first_error
        operation = 'resize' if args.resize else 'overwrite' if args.overwrite else 'rename'
        handle = 'fresh sync handle' if reopen else 'retained FD'
        print(f'cluster FUSE {operation}, {handle}, minority EIO, cold readback and committed handback passed', flush=True)
    finally:
        while extra_directories:
            os.close(extra_directories.pop())
        directory.close()
        for mount, client, _ in reversed(mounted):
            # A stat on a live mount can itself fail during an election.
            # Detach the known test mount without another observation and
            # let the holder report its first EIO before killing it.
            report = (args.exhaust_overwrite or args.measure_overwrite or cut_leader
                      or args.observe_stream or interruptions or request_cut or args.mount_election)
            if ((report and client.poll() is None)
                    or mount_identity(mount) is not None):
                sp.run(['umount', '-c', '-l', mount], timeout=5, check=False)
            if report and client.poll() is None:
                try:
                    client.wait(timeout=15)
                except sp.TimeoutExpired:
                    pass
            if client.poll() is None:
                client.kill()
                client.wait(timeout=5)
        stop()
        stack.close()
    for i in SLOTS:
        member, common = lab.member(i)
        require(fingerprint(member) != seeded[i][1][1], 'committed mutation missing on member')
        lab.run('cluster', 'filesystem-enroll', f'{POOL}/{FS}', *common, '--root', root,
                '--slot', str(i), '--state-dir', journal(i))


if __name__ == '__main__':
    main()
