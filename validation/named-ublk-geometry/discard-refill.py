import errno, fcntl, hashlib, mmap, os, re, secrets, struct, subprocess as sp, sys, time
from pathlib import Path
# Run through the Linux block device; no object-store test hooks.
w, cli = map(Path, sys.argv[1:3])
mounted = sys.argv[3] == 'mounted'
restart = len(sys.argv) == 5 and sys.argv[4] == '--restart-after-discard'
cap = 256 << 20
unit = 256 << 10
ceiling = cap - (2 << 20)
pool = 'discard' + secrets.token_hex(4)
blkdiscard = 0x1277

def run(*args, **kw): return sp.run(args, check=True, timeout=30, **kw)
img=w/'member'; img.touch(exist_ok=False); os.truncate(img,cap)
loop=run('losetup','--show','--find',img,text=True,capture_output=True).stdout.strip()
owner=client=None
m=w/'mnt'; m.mkdir()
def payload(tag, off, count): return hashlib.shake_256(f'{tag}:{off}'.encode()).digest(count)
def start(label, readonly=False):
    global owner, client
    logfile=w/(label+'.log'); attachlog=w/(label+'-attach.log')
    flags=['--read-only'] if readonly else []
    with logfile.open('xb') as f:
        owner=sp.Popen([cli,'pool','import',pool,'--foreground','--mountpoint',m,'--devices',loop,*flags] if mounted else [cli,'block','attach',pool+'/vol','--devices',loop,*flags], stdout=f,stderr=sp.STDOUT,stdin=sp.DEVNULL)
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
            run(cli,'volume','detach',pool+'/vol'); run(cli,'pool','export',pool)
        else: owner.terminate()
    status = owner.wait(15)
    if not crash:
        assert status == 0, status
    if client is not None:
        if client.poll() is None: client.terminate()
        client.wait(15); client=None
    if mounted and sp.run(['findmnt','-rn','-M',m],stdout=sp.DEVNULL).returncode==0: run('umount','-l',m)
    owner=None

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
    run('udevadm','settle')
    run(cli,'pool','create',pool,'--no-mount','--zero','--devices',loop)
    run(cli,'volume','create',pool+'/vol','--size',str(cap),'--devices',loop)
    dev = start('live')
    seq = diskseq(dev)
    with mmap.mmap(-1,unit) as buf:
        fd=os.open(dev,os.O_RDWR|os.O_DIRECT)
        try:
            buf[:]=payload('guard',0,unit); assert os.pwrite(fd,buf,0)==unit; os.fsync(fd)
            first=fill(fd,buf,'first',ceiling); print('first',first, flush=True)
            cleared = unit
            for off in range(unit,first,unit):
                try:
                    fcntl.ioctl(fd,blkdiscard,struct.pack('=QQ',off,unit))
                except OSError as error:
                    print('discard refused',off,unit,error.errno,flush=True)
                    if error.errno != errno.ENOSPC: raise
                    break
                os.fsync(fd)
                cleared = off + unit
            print('discarded',cleared-unit,flush=True)
            assert diskseq(dev) == seq
            if restart and cleared == first:
                os.close(fd)
                fd = -1
                stop(crash=True)
                recovered = start('restart')
                assert_recovered(dev, seq, recovered, 'restart')
                dev, seq = recovered, diskseq(recovered)
                fd = os.open(dev, os.O_RDWR | os.O_DIRECT)
                print('restarted before idle', flush=True)
            time.sleep(10)  # Existing idle services must do the reclamation.
            assert os.preadv(fd, [buf], 0) == unit and buf[:] == payload('guard', 0, unit)
            for off in range(unit, cleared, unit):
                assert os.preadv(fd, [buf], off) == unit and buf[:] == bytes(unit), off
            second=fill(fd,buf,'second',ceiling) if cleared==first else unit
            print('second',second,flush=True)
        finally:
            if fd >= 0:
                os.close(fd)
        stop(crash=True)
        cold = start('cold', readonly=mounted)
        assert_recovered(dev, seq, cold, 'cold')
        fd=os.open(cold,os.O_RDONLY|os.O_DIRECT)
        try:
            for off in range(0,cap,unit):
                assert os.preadv(fd,[buf],off)==unit,off
                want=payload('guard',0,unit) if off==0 else payload('second',off,unit) if off<second else payload('first',off,unit) if cleared<=off<first else b'\0'*unit
                assert buf[:]==want,off
        finally: os.close(fd)
    stop()
    assert not (Path('/sys/class/block') / cold.name).exists()
    print('cold exact', first, second, flush=True)
    # Do not let an early space-admission regression pass trivially.
    assert first >= 240 << 20, first
    assert cleared == first and second >= first, (cleared, first, second)
    print('NAMED-UBLK-DISCARD-REFILL-PASS')
finally:
    stop(crash=True)
    run('losetup','-d',loop)
    assert not run('losetup', '-j', img, capture_output=True).stdout
    img.unlink()
