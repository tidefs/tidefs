# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Exercise the guest helper's mount arguments and gates without mounting or signalling."""
from pathlib import Path
import os
import subprocess
import tempfile


def check_option_forwarding(helper):
    # Run the argument parser and the real launch command. Bypass storage and
    # mount setup; a shell function records the argv instead of starting TideFS.
    parser = helper[:helper.index('\n[ -z "$mnt" ]')]
    launch = helper[helper.index('\nTIDEFS_FUSE_SLOW_REQUEST_DIAGNOSTICS='):helper.index('\nmount_pid=$!')]
    script = parser + '''
pool_name=fixture-pool; device="$PWD/fixture member"; mount_log=/dev/null
AUTH=fixture-auth
setsid() {
    printf '%s\\n' "$@" > "$argv"
    printf '%s\\n' "$TIDEFS_ROOT_AUTHENTICATION_KEY_HEX" \
        "$TIDEFS_FUSE_SLOW_REQUEST_DIAGNOSTICS" "$TIDEFS_FUSE_SLOW_REQUEST_MS" \
        "$TIDEFS_FUSE_SLOW_REQUEST_REPORT_MS" > "$launch_env"
}
''' + launch + '\nwait "$!"\n'
    groups = [('atime', 'strictatime', 'relatime', 'noatime'), ('diratime', 'nodiratime'),
              ('async', 'sync'), ('nodev', 'dev'), ('noallow_other', 'allow_other')]
    # Each record describes effective policies, not the spelling or order of
    # the emitted options. The adapter parses each family left to right.
    cases = [
        ([], ('relatime', None, None, 'dev', 'allow_other'), False),
        (['-o', 'nodiratime'], ('relatime', 'nodiratime', None, 'dev', 'allow_other'), False),
        (['-o', 'strictatime'], ('strictatime', None, None, 'dev', 'allow_other'), False),
        (['-o', 'ro,strictatime'], ('strictatime', None, None, 'dev', 'allow_other'), True),
        (['-onoatime'], ('noatime', None, None, 'dev', 'allow_other'), False),
        (['-o', 'sync,nodiratime,noallow_other,nodev,relatime'],
         ('relatime', 'nodiratime', 'sync', 'nodev', 'noallow_other'), False),
        (['-onodiratime', '-o', 'ro,strictatime'], ('strictatime', 'nodiratime', None, 'dev', 'allow_other'), True),
        (['-o', 'ro,sync,nodiratime,noatime,nodev,noallow_other', '-orw,diratime,async,dev,allow_other,atime'],
         ('atime', 'diratime', 'async', 'dev', 'allow_other'), False),
        (['-o', 'n*,s*'], ('relatime', None, None, 'dev', 'allow_other'), False),
    ]
    with tempfile.TemporaryDirectory() as work:
        root = Path(work).resolve(); argv = root/'argv'; launch_env = root/'launch-env'
        env = dict(os.environ, argv=str(argv), launch_env=str(launch_env),
                   TIDEFS_FUSE_SLOW_REQUEST_DIAGNOSTICS='0',
                   TIDEFS_FUSE_SLOW_REQUEST_MS='4321', TIDEFS_FUSE_SLOW_REQUEST_REPORT_MS='8765')
        for token in ('nodev', 'strictatime'):
            (root/token).touch()  # Unsupported tokens must not expand as globs.
        for args, policies, ro in cases:
            for prefix in (['scratch', '/mnt/scratch'], ['/mnt/scratch']):
                argv.unlink(missing_ok=True)
                launch_env.unlink(missing_ok=True)
                subprocess.run(['sh', '-s', '--', *prefix, *args], input=script, cwd=work,
                               env=env, text=True, check=True)
                cmd = argv.read_text().splitlines()
                assert cmd[:4] == ['/bin/tidefsctl', 'pool', 'import', 'fixture-pool'], cmd
                for flag in ('--foreground', '--exit-on-unmount', '--writeback-cache'):
                    assert cmd.count(flag) == 1, cmd
                assert '--no-mount' not in cmd, cmd
                source = 'scratch' if len(prefix) == 2 else 'tidefs-xfstests-root'
                for flag, value in (('--mountpoint', '/mnt/scratch'), ('--devices', str(root/'fixture member')),
                                    ('--fs-name', source), ('--coherency', 'writeback'),
                                    ('--content-capacity-bytes', '2147483648')):
                    assert cmd.count(flag) == 1 and cmd[cmd.index(flag) + 1] == value, cmd
                assert launch_env.read_text().splitlines() == ['fixture-auth', '0', '4321', '8765']
                assert cmd.count('--options') == 1, cmd
                options = cmd[cmd.index('--options') + 1].split(',')
                actual = tuple(next((o for o in reversed(options) if o in group), None) for group in groups)
                assert (actual, cmd.count('--read-only')) == (policies, int(ro)), (args, cmd)
    print('FUSE scratch mount helper: foreground import binds both invocation forms, lifecycle flags and mount options')


def check_mount_wrapper(wrapper, helper):
    # Reach the helper through the same /bin/mount wrapper as xfstests. Stop
    # before creating the pool: only inspect what the helper will request.
    parser = helper[:helper.index('\n[ -z "$mnt" ]')]
    with tempfile.TemporaryDirectory() as tmp:
        w = Path(tmp); preview = w/'preview'; real = w/'real'
        preview.write_text(parser + '\nprintf "%s\\n" "$dev" "$mnt" "$mount_read_only" "$mount_opts"\n')
        real.write_text('#!/bin/sh\nprintf "%s\\n" real "$@"\n')
        for path in (preview, real): path.chmod(0o700)
        script = wrapper.replace('/bin/tidefs-preview', '"$preview"').replace('/bin/mount.real', '"$real"')
        def run(*args):
            return subprocess.run(['sh','-s','--',*args], input=script, cwd=w,
                                  env=dict(os.environ,preview=str(preview),real=str(real)),
                                  capture_output=True,text=True,check=True).stdout.splitlines()
        for args, mode in [(['-r'],'--read-only'), (['--read-only'],'--read-only'),
                           (['-oro','-w'],''), (['-r','--read-write'],''),
                           (['--options','ro'],'--read-only'), (['--options=ro','--rw'],''),
                           (['-w','-o','ro,strictatime'],'--read-only')]:
            dev, mnt, ro, _ = run('-t','fuse',*args,'scratch','/mnt/scratch')
            assert (dev,mnt,ro) == ('scratch','/mnt/scratch',mode), (args,ro)
        # A wrapper must not re-split an option value or expand it in the guest cwd.
        (w/'ro').touch()
        assert run('-t','fuse','scratch','/mnt/scratch','-o','r?')[2] == ''
        assert run('-r','-t','ext4','disk','/mnt/other') == ['real','-r','-t','ext4','disk','/mnt/other']


def main():
    repo = Path(__file__).resolve().parents[2]
    nix = (repo / 'nix/vm/fuse-xfstests-validation.nix').read_text()
    helper = nix.split("<< 'MOUNTHELPER'\n", 1)[1].split('\nMOUNTHELPER\n', 1)[0].replace("''${", '${')
    subprocess.run(['sh', '-n'], input=helper, text=True, check=True)
    check_option_forwarding(helper)
    wrapper = nix.split("<< 'MOUNTWRAP'\n", 1)[1].split("\nMOUNTWRAP\n", 1)[0].replace("''${", "${")
    check_mount_wrapper(wrapper, helper)
    # Keep argument parsing, the preflight, and the readiness loop. Replace
    # only pool creation and daemon startup with a mount-table transition.
    start = helper.index('\nAUTH='); end = helper.index('\nreport_mount_failure()', start)
    helper = helper[:start] + '''
printf 'started\\n' > "$started"
cp "$after" "$table" || exit 1
mount_pid=$$; mount_log=$work/owner.log; helper_log=$work/helper.log
printf '%s\\n' "$owner_message" > "$mount_log"
kill() {
    if [ "$1" = -0 ]; then
        [ "$alive" = yes ]
    else
        printf '%s\\n' "$@" > "$stop_requested"
    fi
}
sleep() { :; }
''' + helper[end:]
    helper = helper.replace('/proc/self/mountinfo', '"$table"')
    with tempfile.TemporaryDirectory() as tmp:
        w = Path(tmp); mnt = w / 'scratch'; table = w / 'mountinfo'
        after = w / 'after'; started = w / 'started'
        parent = '1 0 0:1 / / rw - tmpfs rootfs rw\n'
        correct = f'42 1 0:7 / {mnt} rw,relatime shared:1 - fuse scratch rw\n'
        other = correct.replace('fuse scratch', 'fuse test')
        stacked = correct + other.replace('42 1', '43 42')
        stop_requested = w / 'stop-requested'

        def check(label, before, mounted, alive, launch, success, opts,
                  message='Mounted TideFS', reason=None, stop=False):
            started.unlink(missing_ok=True); table.write_text(before); after.write_text(mounted)
            stop_requested.unlink(missing_ok=True)
            env = dict(os.environ, work=str(w), after=str(after), table=str(table),
                       started=str(started), alive=alive, owner_message=message,
                       stop_requested=str(stop_requested))
            out = subprocess.run(['sh', '-s', '--', 'scratch', str(mnt), '-o', opts],
                                 input=helper, env=env, capture_output=True, text=True, timeout=5)
            assert (out.returncode == 0, started.exists()) == (success, launch), (label, out.stderr)
            if reason:
                assert f'tidefs-preview: {reason}' in out.stderr, (label, out.stderr)
            assert stop_requested.exists() == stop, (label, out.stderr)

        for label, before, mounted, alive, launch, success in (
            ('fresh', parent, parent + correct, 'yes', True, True),
            ('old scratch still mounted', parent + correct, '', 'yes', False, False),
            ('other source already mounted', parent + other, '', 'yes', False, False),
            ('empty preflight table', '', '', 'yes', False, False),
            ('missing mount after readiness', parent, parent, 'yes', True, False),
            ('wrong source', parent, parent + other, 'yes', True, False),
            ('wrong type', parent, parent + correct.replace(' fuse ', ' ext4 '), 'yes', True, False),
            ('bind of subtree', parent, parent + correct.replace('0:7 / ', '0:7 /sub '), 'yes', True, False),
            ('stacked mounts', parent, parent + stacked, 'yes', True, False),
            ('owner gone', parent, parent + correct, 'no', True, False),
        ):
            check(label, before, mounted, alive, launch, success, 'relatime')

        check('owner refusal', parent, parent, 'yes', True, False, 'relatime',
              message='FUSE VFS mount failed', reason='mount owner refused mount')
        check('exit before readiness', parent, parent, 'no', True, False, 'relatime',
              message='', reason='mount owner exited before mount')
        check('timeout before readiness', parent, parent + correct, 'yes', True, False, 'relatime',
              message='', reason='mount timed out', stop=True)

        for opts, per_mount, superblock, success in (
            ('ro,strictatime', 'rw', 'rw', False),
            ('ro,strictatime', 'ro', 'rw', True),
            ('ro,strictatime', 'rw', 'ro', True),
            ('ro,strictatime', 'ro,noatime', 'ro', True),  # atime is the row's check
            ('rw,relatime', 'ro', 'rw', False),
            ('rw,relatime', 'rw', 'ro', False),
            ('rw,relatime', 'rw,nosuid', 'rw,user_id=0', True),
            ('ro,rw', 'rw', 'rw', True),
            ('rw,ro', 'rw', 'rw', False),
            ('ro', 'ro,rw', 'ro', False),
            ('ro', 'ro', 'user_id=0', False),
            ('rw', 'rw', 'errors=remount-ro', False),
        ):
            after_mount = f'42 1 0:7 / {mnt} {per_mount} shared:1 - fuse scratch {superblock}\n'
            check((opts, per_mount, superblock), parent, parent + after_mount, 'yes', True, success, opts)
    print('FUSE scratch mount helper: readiness requires the expected source, owner and effective write mode')


if __name__ == '__main__':
    main()
