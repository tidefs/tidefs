# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Run the guest cleanup function against a simulated mount namespace. No mounts or deletions."""
from pathlib import Path
import os
import subprocess
import tempfile

repo = Path(__file__).resolve().parents[2]
nix = (repo/'nix/vm/fuse-xfstests-validation.nix').read_text()
init = nix.split("<< 'INITSCRIPT'\n", 1)[1].split('\nINITSCRIPT\n', 1)[0].replace("''${", '${')
subprocess.run(['sh','-n'], input=init, text=True, check=True)
cleanup = init[init.index('    cleanup_xfstests_test() {'):init.index('    dump_xfstests_test_state() {')]
# Substitute only input paths and mutating commands; run the original parser and decisions.
cleanup = (cleanup.replace('/proc/self/mountinfo', '"$table"').replace('"/proc/$pid"', '"$work/proc/$pid"')
           .replace('"/tmp/tidefs-mount-', '"$work/tidefs-mount-').replace('row_store="/store/', 'row_store="$work/store/'))
stubs = '''
rm() { printf 'rm %s\\n' "$*" >> "$actions"; }
rmdir() { printf 'rmdir %s\\n' "$*" >> "$actions"; }
timeout() {
    [ "$#" = 5 ] && [ "$4" = umount ] || exit 99
    printf 'umount %s\\n' "$5" >> "$actions"
    case $fault in busy) return 1;; stale) return 0;; esac
    awk -v t="$5" '$5 != t' "$table" > "$table.next" && mv "$table.next" "$table"
}
sleep() { :; }; kill() { exit 99; }
cleanup_xfstests_test
'''
with tempfile.TemporaryDirectory() as tmp:
    w=Path(tmp); mnt=w/'pool'; scratch=mnt/'scratch'; test=mnt/'test'; result=w/'result'
    mnt.mkdir(); scratch.mkdir(); test.mkdir(); result.mkdir(); (w/'proc/9').mkdir(parents=True)
    sources=['tidefs-xfstests-'+role+'-generic_003' for role in ('scratch','test')]
    for source in sources: (w/'store'/('tidefs-store-'+source)).mkdir(parents=True)
    # Force a known local PID receipt name; the actual mountpoint is deliberately tempdir-relative.
    tag=''.join(c for c in str(scratch) if c.isascii() and (c.isalnum() or c in '._-'))[:48]
    receipt=w/f'tidefs-mount-{tag}.pid'; table=w/'mountinfo'; actions=w/'actions'
    env=dict(os.environ,MNT=str(mnt),SCRATCH_MNT=str(scratch),TEST_DIR=str(test),SCRATCH_DEV=sources[0],TEST_DEV=sources[1],STORE_DEV='/dev/vda',RESULT_BASE=str(result),work=tmp,table=str(table),actions=str(actions))
    root=f'9 1 0:7 / {mnt} rw - fuse tidefs-xfstests-root rw\n'
    disk='8 1 8:0 / /store rw - ext4 /dev/vda rw\n'
    def mount(p,source,ident=10): return f'{ident} 9 0:10 / {p} rw - fuse {source} rw\n'
    s=mount(scratch,sources[0]); t=mount(test,sources[1],11)
    valid=root+disk
    for label,records,fault,pid,expected in [
        ('both already absent',valid,'','',True), ('both unmounted normally',valid+s+t,'','',True),
        ('busy',valid+s,'busy','',False), ('unmount returned 0 but mount remained',valid+s,'stale','',False),
        ('foreign source',valid+mount(scratch,'other'),'','',False), ('nested mount',valid+mount(test/'child','other'),'','',False),
        ('stacked mount',valid+s+mount(scratch,sources[0],11),'','',False), ('row source elsewhere',valid+mount(mnt/'elsewhere',sources[0]),'','',False),
        ('parent absent',disk,'','',False), ('wrong store disk',valid.replace('/dev/vda','/dev/vdb'),'','',False),
        ('overmounted store',valid+mount('/store/tidefs-store-'+sources[0],'other'),'','',False),
        ('mounted result subtree',valid+mount(result/'nested','other'),'','',False),
        ('malformed mountinfo',valid+'truncated\n','','',False), ('live recorded owner',valid,'','9',False),
        ('invalid PID receipt',valid,'','not-a-pid',False), ('exited owner',valid,'','123',True),
    ]:
        table.write_text(records); actions.write_text(''); receipt.unlink(missing_ok=True)
        if pid: receipt.write_text(pid+'\n')
        outcome=subprocess.run(['sh','-s'],input=cleanup+stubs,env=dict(env,fault=fault),text=True,capture_output=True)
        log=actions.read_text().splitlines(); removals=[x for x in log if x.startswith(('rm ','rmdir '))]
        assert (outcome.returncode==0)==expected, (label,outcome.returncode,outcome.stderr)
        if expected:
            assert removals[-1]=='rm -rf '+str(result) and sum(x.endswith('/device0.tidefs') for x in removals)==2,(label,log)
        else: assert not removals,(label,log)
        if label in ('busy','unmount returned 0 but mount remained'): assert log==['umount '+str(scratch)],log
print('16 host cleanup controls passed; no real mounts, unmounts, signals or pool deletions')

# A cleanup error must reach the row runner, not just its child shell. Exercise
# pre-test, successful-test and skipped-test exits plus the common teardown.
loop = init[init.index('    # Run each test individually'):init.index('\nelif [ "$MOUNTED" -eq 1 ] && [ ! -x /bin/xfstests-check ]; then')]
loop = loop.replace('__XFSTESTS_TESTS__', 'generic/003 generic/004')
end = init[init.index('if [ "$ROW_CLEANUP_FAILED" -ne 0 ]; then\n    blocked "unmount"'):init.index('# ── Validation Summary')]
shim = '''
ROW_CLEANUP_FAILED=0; MOUNTED=1; MOUNT_OWNER_PID=17
fail() { echo "FAIL $*"; }; blocked() { echo "BLOCK $*"; }; pass() { echo "PASS $*"; }
skip() { :; }; classify_notrun() { echo skip; }; xfstests_timeout_for() { echo 120; }
check_row_witness() { :; }; awk() { :; }
run_cleanup_xfstests_test_bounded() {
    if [ "$fault" = notrun ]; then case "$1" in post-*) return 1;; esac; fi
    case "$1" in "$fault"-*) return 1;; *) return 0;; esac
}
run_xfstests_check_bounded() {
    echo "checked $1"; : > "$3"
    if [ "$fault" = notrun ]; then echo skip > "$2/$1.notrun"; : > "$2/check.log"; fi
}
timeout() { echo unexpected-teardown; return 1; }; kill() { echo unexpected-signal; return 1; }
rm() { echo unexpected-removal; return 1; }; sleep() { :; }
'''
for phase in ('pre','notrun','post'):
    with tempfile.TemporaryDirectory() as work:
        w=Path(work); (w/'results').mkdir(); (w/'pool').mkdir()
        env=dict(os.environ,MNT=str(w/'pool'),RESULTS=str(w/'results'),fault=phase)
        out=subprocess.run(['sh','-s'],input=shim+loop+'\n'+end,env=env,text=True,capture_output=True,check=True)
        assert 'FAIL xfstests_generic/003' in out.stdout and 'BLOCK mount_owner_stop' in out.stdout and 'BLOCK unmount' in out.stdout,out
        assert 'generic/004' not in out.stdout and 'PASS ' not in out.stdout and 'unexpected-' not in out.stdout,out
        assert ('checked generic/003' in out.stdout)==(phase!='pre'),out
print('pre-test, skipped-test and post-test cleanup failures stop the queue and preserve the parent mount')
with tempfile.TemporaryDirectory() as work:
    w=Path(work); (w/'results').mkdir(); (w/'pool').mkdir()
    env=dict(os.environ,MNT=str(w/'pool'),RESULTS=str(w/'results'),fault='none')
    out=subprocess.run(['sh','-s'],input=shim+loop,env=env,text=True,capture_output=True,check=True)
    assert 'PASS xfstests_generic/003' in out.stdout and 'PASS xfstests_generic/004' in out.stdout,out
    assert '2 attempted, 2 verified' in out.stdout and 'PASS xfstests_summary' in out.stdout,out
print('clean control: both simulated rows reached the normal pass path')
