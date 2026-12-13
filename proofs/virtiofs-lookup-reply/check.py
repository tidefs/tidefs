#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check read-only virtiofs models and compare their output with the Rust implementation and C guest probe."""
from pathlib import Path
import re
import subprocess as sp
import tempfile

here = Path(__file__).resolve().parent
src = here.parents[1] / 'crates/tidefs-guest-ring/src'
with tempfile.TemporaryDirectory() as work:
    w = Path(work)
    for unit in (here.parent / 'virtiofs-lookup-credits/Credits.v', here / 'Lookup.v', here.parent / 'virtiofs-resume/Cursors.v',
                 here.parent / 'virtiofs-pinned-memory/Memory.v', here.parent / 'virtiofs-service-turn/Service.v',
                 here.parent / 'virtiofs-kick-worker/Wake.v', here.parent / 'virtiofs-init-admission/Init.v',
                 here.parent / 'virtiofs-root-getattr/RootAttr.v', here.parent / 'virtiofs-file-getattr/FileAttr.v',
                 here.parent / 'virtiofs-open-release/Handles.v', here.parent / 'local-namespace/FileWindow.v', here.parent / 'virtiofs-handle-read/Read.v',
                 here.parent / 'virtiofs-scattered-read/ScatterRead.v', here.parent / 'virtiofs-vhost-memory/Binding.v',
                 here.parent / 'virtiofs-control-frames/Frames.v', here.parent / 'virtiofs-control-activation/Activation.v',
                 here.parent / 'virtiofs-queue-stop/Stop.v', here.parent / 'virtiofs-preboot-call/Preboot.v',
                 here.parent / 'virtiofs-queue-errors/QueueErrors.v',
                 here.parent / 'virtiofs-live-call/LiveCall.v',here.parent / 'virtiofs-guest-open-flags/GuestFlags.v',here.parent / 'virtiofs-readonly-flush/Flush.v',here.parent / 'virtiofs-guest-destroy/Destroy.v',here.parent / 'virtiofs-terminal-calls/TerminalCalls.v', here.parent / 'virtiofs-mount-probe/MountProbe.v', here.parent / 'virtiofs-worker-handoff/Handoff.v', here.parent / 'virtiofs-setup-deadline/Deadline.v', here.parent / 'local-namespace/DenseSeek.v', here.parent / 'virtiofs-dense-seek/Seek.v', here.parent / 'virtiofs-readonly-fsync/FileSync.v', here.parent / 'virtiofs-syncfs/SyncFs.v', here.parent / 'virtiofs-handle-getattr/HandleAttr.v', here.parent / 'virtiofs-listxattr/ListXattr.v', here.parent / 'virtiofs-getxattr/GetXattr.v', here.parent / 'virtiofs-statfs/GuestStatfs.v', here.parent / 'mount-admission/DirectoryPage.v', here.parent / 'virtiofs-root-readdir/RootDir.v', here.parent / 'virtiofs-root-fsyncdir/DirSync.v', here.parent / 'virtiofs-mounted-access/AccessProbe.v', here.parent / 'virtiofs-mounted-readonly/ReadOnlyProbe.v', here.parent / 'virtiofs-unlink/Unlink.v',
                 here.parent / 'local-namespace/Rename.v', here.parent / 'virtiofs-grants/FileGrants.v', here.parent / 'virtiofs-rename/GuestRename.v',
                 here.parent / 'virtiofs-write/FileWrite.v', here.parent / 'local-namespace/DenseResize.v', here.parent / 'virtiofs-resize/FileResize.v', here.parent / 'virtiofs-link/GuestLink.v', here.parent / 'virtiofs-create/GuestCreate.v'):
        (w / unit.name).write_bytes(unit.read_bytes())
        sp.run(['rocq','compile','-q','-Q','.','TideGuest','-output-directory','.',unit.name], cwd=w, check=True)
    audit = sp.check_output(['rocq','check','-silent','-Q','.','TideGuest','-o','TideGuest.GuestCreate','TideGuest.FileGrants','TideGuest.GuestLink','TideGuest.FileResize','TideGuest.FileWrite','TideGuest.GuestRename','TideGuest.Unlink','TideGuest.Lookup','TideGuest.Cursors','TideGuest.Memory','TideGuest.Service','TideGuest.Wake','TideGuest.Init','TideGuest.RootAttr','TideGuest.FileAttr','TideGuest.Handles','TideGuest.Read','TideGuest.ScatterRead','TideGuest.Binding','TideGuest.Frames','TideGuest.Activation','TideGuest.Stop','TideGuest.Preboot','TideGuest.QueueErrors','TideGuest.LiveCall','TideGuest.GuestFlags','TideGuest.Flush','TideGuest.Destroy','TideGuest.TerminalCalls','TideGuest.MountProbe','TideGuest.Handoff','TideGuest.Deadline','TideGuest.Seek','TideGuest.FileSync','TideGuest.SyncFs','TideGuest.HandleAttr','TideGuest.ListXattr','TideGuest.GetXattr','TideGuest.GuestStatfs','TideGuest.RootDir','TideGuest.DirSync','TideGuest.AccessProbe','TideGuest.ReadOnlyProbe'], cwd=w, text=True, stderr=sp.STDOUT)
    if audit.count(': <none>') != 4 or '* Axioms: <none>' not in audit:
        raise ValueError(audit)
    for key, artifact in [('prepare', 'lookup-prepare.inc'), ('positive', 'lookup-positive.inc'),
                          ('negative', 'lookup-negative.inc'), ('resume', 'file-queue-resume.inc'),
                          ('overlap', 'extent-overlap.inc'), ('turn', 'file-service-turn.inc'),
                          ('wake', 'file-wake.inc'), *[(key, key + '.inc') for key in
                          ('init-kind','init-minor','init-pages', 'init-accept', 'init-propose', 'init-decline',
                           'attr-gate','attr-positive','dir-cost','dir-flags','dir-open','statfs-gate','statfs-body','statfs-query','statfs-tail','getxattr-key','getxattr-absent','listxattr-gate','listxattr-answer','file-stat-gate','handle-stat-gate','file-stat-attr',
                           'file-stat-entry','file-stat-out','open-gate','open-next','open-positive',
                           'seek-gate','seek-region','read-gate','read-data','read-empty','scatter-admit','scatter-take','vhost-offset','vhost-table-bytes','vhost-unlogged',
                           'control-deadline','control-site','control-shape','control-header','control-ready','live-feature-offer','activation-queue','activation-ready','stop-visits','stop-action','terminal-release','terminal-call','preboot-park','preboot-install','preboot-reject','preboot-error-install','queue-error-notify','live-call-own','live-call-peer','guest-open-flags','create-gate','create-credit','grant-contains','link-credit','resize-file-gate','write-file-gate','rename-mode','rename-gate','unlink-gate','edit-sync-gate','flush-status','fsync-status','syncfs-status','sync-held','destroy-header','destroy-tail')],
                          *[(key, 'bin/virtiofs-worker/' + key + '.inc') for key in
                            ('worker-channel', 'worker-packet', 'worker-rights', 'worker-peer', 'worker-identity', 'worker-ram')],
                          ('probe-missing', here.parents[1] / 'validation/guest-virtiofs/probe-missing.inc'),
                          *[(key, here.parents[1] / 'validation/guest-virtiofs' / (key + '.inc')) for key in
                            ('probe-access-result','probe-owner-access','probe-other-access','probe-ro-attempts','probe-ro-refused')],
                          ('probe-trace', src.parent / 'tests/support/probe-trace.inc'),
                          ('probe-accept', src.parent / 'tests/support/probe-accept.inc'),
                          *[(key, src.parent / 'tests/support' / (key + '.inc')) for key in ('probe-member','probe-verdict','probe-lock')],
                          ('destroy-reply','lookup-negative.inc'), ('release-header','lookup-negative.inc'), ('attr-negative','lookup-negative.inc')]:
        text = (w / (key + '.out')).read_text()
        m = re.fullmatch(r'\s*= "((?:[^"\n]|"")+)"\s*: string\s*', text)
        if not m or (src / artifact).read_text() != m[1].replace('""', '"') + '\n':
            raise ValueError('Implementation differs from checked model: ' + key)
print('Checked credit decision and positive/error publication order and lengths; checked saved queue cursors, fixed pin, table separation and hiprio-first schedule, kick/stop decision, INIT admission, terminal DESTROY, GETATTR, OPEN/FLUSH/FSYNC/RELEASE handles, typed directory sync, guest-ABI flags, bounded scatter READ, dense LSEEK and vhost-user table translation, control framing, negotiation, two-queue activation, preboot notifiers, live call replacement, queue-local error notification, per-queue stop and bounded terminal notifier disposal. Checked the control deadline decisions and timeout labels, worker handoff gates, mounted probe trace, access and mutation-refusal cases and result predicates, ENOENT predicate, bounded member comparison, writer lock observations and pass decision.')
