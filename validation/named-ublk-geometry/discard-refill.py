import errno, fcntl, hashlib, json, mmap, os, re, secrets, struct, subprocess as sp, sys, time
from pathlib import Path
# Run through the Linux block device; no object-store test hooks.
w, cli = map(Path, sys.argv[1:3])
mounted = sys.argv[3] == 'mounted'
restart = '--restart-after-discard' in sys.argv[4:]
file_grant = '--with-file-grant' in sys.argv[4:]
retained = '--with-retained-snapshot' in sys.argv[4:]
rounds = 3 if '--three-rounds' in sys.argv[4:] else 1
mirror = '--mirror' in sys.argv[4:]
erasure = '--erasure' in sys.argv[4:]
grant_bytes = (4 << 20) if file_grant else 0
coherency = [arg.split('=', 1)[1] for arg in sys.argv[4:] if arg.startswith('--coherency=')]
coherency_flags = ['--coherency', *coherency] if coherency else []
cap = 256 << 20
unit = 256 << 10
ceiling = cap - (2 << 20)
pool = 'discard' + secrets.token_hex(4)
snapshot = pool + '/vol@before-discard'
blkdiscard = 0x1277

def run(*args, **kw): return sp.run(args, check=True, timeout=30, **kw)
images = [w / 'member']
if mirror or erasure:
    images.append(w / 'member-2')
if erasure:
    images.append(w / 'member-3')
member_capacity = cap // 2 if erasure else cap
loops = []
redundancy = (['--redundancy', 'erasure=2+1'] if erasure else
              ['--redundancy', 'replicated=2'] if mirror else [])
owner=client=None
m=w/'mnt'; m.mkdir()
grant = m / 'file-grant'

def payload(tag, off, count): return hashlib.shake_256(f'{tag}:{off}'.encode()).digest(count)
def start(label, readonly=False):
    global owner, client
    logfile=w/(label+'.log'); attachlog=w/(label+'-attach.log')
    flags=['--read-only'] if readonly else []
    with logfile.open('xb') as f:
        owner=sp.Popen([cli,'pool','import',pool,'--foreground','--mountpoint',m,*coherency_flags,'--devices',*loops,*flags] if mounted else [cli,'block','attach',pool+'/vol','--devices',*loops,*flags], stdout=f,stderr=sp.STDOUT,stdin=sp.DEVNULL)
    if mounted:
        end=time.monotonic()+15
        while time.monotonic()<end:
            if m.is_mount(): break
            assert owner.poll() is None, logfile.read_text()
            time.sleep(.025)
        else: raise RuntimeError('mount timeout')
        with attachlog.open('xb') as f:
            client=sp.Popen([cli,'block','attach',pool+'/vol'], stdout=f,stderr=sp.STDOUT,stdin=sp.DEVNULL)
    end=time.monotonic()+15
    while time.monotonic()<end:
        assert owner.poll() is None, logfile.read_text()
        found=re.search(r'^tidefs ublk carrier: serving (/dev/ublkb\d+)$',logfile.read_text(),re.M)
        if found and Path(found[1]).is_block_device(): return Path(found[1])
        time.sleep(.025)
    raise RuntimeError(logfile.read_text())
def stop(crash=False):
    global owner,client
    if owner is None: return
    if owner.poll() is None:
        if crash: owner.kill()
        elif mounted:
            run(cli,'volume','detach',pool+'/vol')
            run('udevadm','settle','--timeout=10')
            run(cli,'pool','export',pool)
        else: owner.terminate()
    status = owner.wait(15)
    if not crash:
        assert status == 0, status
    if client is not None:
        if client.poll() is None: client.terminate()
        client.wait(15); client=None
    if mounted and sp.run(['findmnt','-rn','-M',m],stdout=sp.DEVNULL).returncode==0: run('umount','-l',m)
    owner=None

def member_digests():
    digests = []
    for img in images:
        with img.open('rb') as member:
            digests.append(hashlib.file_digest(member, 'sha256').hexdigest())
    return digests


def diskseq(dev):
    return (Path('/sys/class/block') / dev.name / 'diskseq').read_text()


def assert_recovered(previous, seq, recovered, label):
    if mounted:
        assert diskseq(recovered) != seq
    else:
        assert recovered == previous and diskseq(recovered) == seq
        assert 'END_USER_RECOVERY ok' in (w / (label + '.log')).read_text()


def fill(fd, buf, tag, ceiling):
    offset=unit; i=0
    while offset < ceiling:
        try:
            buf[:] = payload(tag,offset,unit)
            count=os.pwrite(fd,buf,offset)
        except OSError as e:
            if e.errno != errno.ENOSPC: raise
            break
        assert count==unit,(offset,count)
        offset+=unit; i+=1
        if i%4==0: os.fsync(fd)
    os.fsync(fd)
    return offset

try:
    for img in images:
        img.touch(exist_ok=False)
        os.truncate(img, member_capacity)
        loops.append(run('losetup', '--show', '--find', img, text=True, capture_output=True).stdout.strip())
    run('udevadm','settle','--timeout=10')
    run(cli,'pool','create',pool,'--no-mount','--zero',*redundancy,'--devices',*loops)
    run(cli,'volume','create',pool+'/vol','--size',str(cap),'--devices',*loops)
    dev = start('live')
    seq = diskseq(dev)
    if file_grant:
        with grant.open('xb') as f:
            os.posix_fallocate(f.fileno(), 0, grant_bytes)
            os.fsync(f.fileno())
        dirfd = os.open(m, os.O_RDONLY | os.O_DIRECTORY)
        try: os.fsync(dirfd)
        finally: os.close(dirfd)
        grant_blocks = grant.stat().st_blocks
        assert grant_blocks * 512 >= grant_bytes, grant.stat()
        print('durable file grant', grant_bytes, grant_blocks, flush=True)
    with mmap.mmap(-1,unit) as buf:
        fd=os.open(dev,os.O_RDWR|os.O_DIRECT)
        try:
            buf[:]=payload('guard',0,unit); assert os.pwrite(fd,buf,0)==unit; os.fsync(fd)
            if retained:
                # Give the snapshot a mapped range that the live fill will
                # overwrite. A snapshot of holes would miss the space hold.
                buf[:] = payload('snapshot', unit, unit)
                assert os.pwrite(fd,buf,unit) == unit
                os.fsync(fd)
                os.close(fd)
                fd = -1
                stop()
                run(cli,'snapshot','create',snapshot,'--devices',*loops)
                dev = start('live-retained')
                seq = diskseq(dev)
                fd = os.open(dev,os.O_RDWR|os.O_DIRECT)
            first=fill(fd,buf,'first',ceiling); print('first',first, flush=True)
            previous_end, previous_tag = first, 'first'
            outcomes = []
            for round_number in range(1, rounds + 1):
                if rounds > 1:
                    print('discard round', round_number, previous_end, flush=True)
                cleared = unit
                for off in range(unit, previous_end, unit):
                    try:
                        fcntl.ioctl(fd, blkdiscard, struct.pack('=QQ', off, unit))
                    except OSError as error:
                        print('discard refused', off, unit, error.errno, flush=True)
                        if error.errno != errno.ENOSPC: raise
                        break
                    try:
                        os.fsync(fd)
                    except OSError as error:
                        print('discard flush refused', off, unit, error.errno, flush=True)
                        if error.errno != errno.ENOSPC: raise
                        break
                    cleared = off + unit
                print('discarded', cleared - unit, flush=True)
                assert diskseq(dev) == seq
                if restart and cleared == previous_end:
                    os.close(fd)
                    fd = -1
                    stop(crash=True)
                    recovered = start(f'restart-{round_number}')
                    assert_recovered(dev, seq, recovered, f'restart-{round_number}')
                    dev, seq = recovered, diskseq(recovered)
                    fd = os.open(dev, os.O_RDWR | os.O_DIRECT)
                    if file_grant:
                        assert grant.stat().st_blocks == grant_blocks
                        assert grant.read_bytes() == bytes(grant_bytes)
                    print('restarted before idle', flush=True)
                time.sleep(10)  # Existing idle services must do the reclamation.
                assert os.preadv(fd, [buf], 0) == unit and buf[:] == payload('guard', 0, unit)
                for off in range(unit, cleared, unit):
                    assert os.preadv(fd, [buf], off) == unit and buf[:] == bytes(unit), off
                refill_tag = 'second' if round_number == 1 else f'refill-{round_number}'
                second = fill(fd, buf, refill_tag, ceiling) if cleared == previous_end else unit
                print('second', second, flush=True)
                outcomes.append((cleared, previous_end, second))
                # Preserve the last expected image for cold checking after
                # a short round instead of making the next round easier.
                if cleared != previous_end or second < first or round_number == rounds:
                    break
                previous_end, previous_tag = second, refill_tag
            if file_grant:
                with grant.open('r+b') as f:
                    assert f.write(payload('grant',0,grant_bytes)) == grant_bytes
                    f.flush()
                    os.fsync(f.fileno())
                print('file grant converted and synced', flush=True)
        finally:
            if fd >= 0:
                os.close(fd)
        stop(crash=True)
        before_readonly = member_digests() if file_grant else None
        cold = start('cold', readonly=mounted)
        assert_recovered(dev, seq, cold, 'cold')
        fd=os.open(cold,os.O_RDONLY|os.O_DIRECT)
        try:
            for off in range(0,cap,unit):
                assert os.preadv(fd,[buf],off)==unit,off
                want=payload('guard',0,unit) if off==0 else payload(refill_tag,off,unit) if off<second else payload(previous_tag,off,unit) if cleared<=off<previous_end else b'\0'*unit
                assert buf[:]==want,off
        finally: os.close(fd)
        if file_grant:
            assert grant.read_bytes() == payload('grant',0,grant_bytes)
        if retained:
            report = json.loads(run(cli,'snapshot','scrub',snapshot,'--json',text=True,capture_output=True).stdout)
            assert report['pass'] and report['payloads'] > 0, report
            print('retained snapshot scrub passed', report['payloads'], flush=True)
    stop()
    if file_grant:
        assert member_digests() == before_readonly, 'read-only reopen changed a raw member'
    assert not (Path('/sys/class/block') / cold.name).exists()
    print('cold exact', first, second, flush=True)
    # Do not let an early space-admission regression pass trivially.
    # The current grant withholds its framed payload backing and one
    # conversion workspace, not just its four logical MiB.
    # For 2+1, retain the first-fill offset measured on three 128 MiB
    # members. The two-member gate below keeps its independent floor.
    floor = 240_910_336 if erasure else (232 if file_grant else 240) << 20
    assert first >= floor, (first, floor)
    assert len(outcomes) == rounds and all(cleared == before and after >= first
        for cleared, before, after in outcomes), (first, outcomes)
    print('NAMED-UBLK-DISCARD-REFILL-PASS')
finally:
    try:
        stop(crash=True)
    finally:
        for loop, img in zip(loops, images):
            run('losetup', '-d', loop)
            deadline = time.monotonic() + 10
            while run('losetup', '-j', img, capture_output=True).stdout:
                assert time.monotonic() < deadline, f'loop still attached: {img}'
                time.sleep(.025)
            img.unlink()
