# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Kill an isolated QEMU VM; reboot only its two new ext4 disks and the same initrd."""
import argparse
import re
import subprocess
import tempfile
import time
from pathlib import Path


def auxiliary_nvme(kernel, initrd, out, accel):
    member, tier = (out / f"auxiliary-nvme.{role}" for role in ("member", "tier"))
    for disk in (member, tier):
        with disk.open("xb") as f:
            f.truncate(64 * 1024 * 1024)
        subprocess.run(["mkfs.ext4", "-q", "-b", "4096", disk], check=True)
    root = None
    for phase in ("live", "cold"):
        cmd = ["qemu-system-x86_64", "-machine", "q35", "-accel", accel,
               "-nodefaults", "-no-reboot", "-display", "none", "-serial", "stdio",
               "-monitor", "none", "-nic", "none", "-m", "1536", "-smp", "2",
               "-kernel", kernel, "-initrd", initrd, "-append",
               "console=ttyS0 panic=-1 quiet rdinit=/init point=auxiliary-nvme"
               + (f" digest={root}" if root else ""),
               "-drive", f"file={member},format=raw,if=virtio,cache=none"]
        if phase == "live":
            cmd += ["-drive", f"file={tier},format=raw,if=none,id=tier,cache=none",
                    "-device", "nvme,drive=tier,serial=tidefs-aux-rehearsal"]
        log = out / f"auxiliary-nvme.{phase}.log"
        with log.open("xb") as f:
            proc = subprocess.run(cmd, stdin=subprocess.DEVNULL, stdout=f,
                                  stderr=subprocess.STDOUT, timeout=120)
        lines = log.read_text(errors="replace").splitlines()
        if proc.returncode or "TEST-OK" not in lines:
            raise RuntimeError(f"{phase}: " + "\n".join(lines[-40:]))
        if phase == "live":
            match = next((re.fullmatch(r"AUX-NVME-MEMBER ([0-9a-f]{64})", x)
                          for x in lines if x.startswith("AUX-NVME-MEMBER ")), None)
            if not match or not {"AUX-NVME-PACK-VERIFIED", "AUX-NVME-REMOVED-EIO"} <= set(lines):
                raise RuntimeError("no verified pack, device failure and surviving member root")
            root = match[1]
        elif f"AUX-NVME-COLD {root}" not in lines:
            raise RuntimeError("cold boot did not recover the exact member root")
        for line in lines:
            if line.startswith(("AUX-NVME-", "auxiliary pack reads=")):
                print(line, flush=True)


def run(kernel, initrd, scratch, accel, replayable, replayable_primary_order, replayable_native, native_budget, native_replay_write, native_replay_prefix, native_replay_read, native_replay_flush, replayable_media, replayable_redo, replayable_redo_flush, replayable_redo_fold, replayable_prefix, replayable_intent_read, replayable_full_tail, reuse, nvme, bank_full_tail, coalesce):
    out = Path(tempfile.mkdtemp(prefix="pack-power-", dir=scratch)).resolve()
    print(f"Private disk images and console logs: {out}", flush=True)
    if nvme:
        auxiliary_nvme(kernel, initrd, out, accel)
        return
    points = (
        "replayable-before", "replayable-partial", "replayable", "replayable-store-error",
        "replayable-checkpoint", "replayable-wide-checkpoint", "replayable-checkpoint-error",
    ) if replayable else (
        "prepared", "renamed", "published", "group-prepared", "group-renamed", "group-published",
    )
    if reuse:
        points = ("reused", "group-reused")
    if coalesce:
        points = ("coalesce-renamed", "coalesce-published", "coalesce-retired")
    if bank_full_tail:
        points = ("bank-job-fenced", "bank-full-tail-tip", "bank-full-tail-prior", "bank-full-tail")
    if replayable_media:
        points = tuple(f"replayable-media-{side}" for side in (
            "primary", "backup", "both", "permanent", "vacant"))
    if replayable_redo:
        points = tuple(f"replayable-redo-{side}" for side in (
            "primary-loss", "sealed-loss", "header-primary", "header-backup", "header-both", "header-other",
            "expired", "prior", "arena", "backup", "both"))
    if replayable_redo_flush:
        points = tuple(f"replayable-redo-flush-{side}" for side in (
            "pending-prior", "pending-healthy", "tip", "prior", "expired", "healthy"))
    if replayable_redo_fold:
        points = tuple(f"replayable-redo-fold-{side}" for side in (
            "append-prior", "append-tip", "append-healthy",
            "wide-prior", "full-prior", "wide-healthy", "full-healthy"))
    if replayable_prefix:
        points = ("replayable-prefix",)
    if replayable_intent_read:
        points = tuple(f"replayable-intent-read-{side}" for side in ("primary", "backup", "healthy"))
    if replayable_primary_order:
        points = ("replayable-primary-order",)
    if replayable_full_tail:
        points = ("replayable-full-tail-repair", "replayable-full-tail")
    if replayable_native:
        points = ("replayable-native",)
    if native_budget:
        points = ("native-budget",)
    if native_replay_write:
        points = ("native-replay-intent", "native-replay-rotate")
    if native_replay_prefix:
        points = ("native-replay-prefix",)
    if native_replay_read:
        points = tuple(f"native-replay-read-{side}" for side in ("primary", "backup", "healthy"))
    if native_replay_flush:
        points = tuple(f"native-replay-flush-{side}" for side in ("primary", "backup", "healthy"))
    for point in points:
        disks = [out / f"{point}.{role}" for role in ("member", "tier")]
        for disk in disks:
            with disk.open("xb") as f:
                f.truncate(64 * 1024 * 1024)
            subprocess.run(["mkfs.ext4", "-q", "-b", "4096", "-O", "verity", disk], check=True)
        digest = None
        witness = None
        for phase in ("cut", "cold"):
            log = out / f"{point}.{phase}.log"
            cmd = ["qemu-system-x86_64", "-nodefaults", "-no-reboot", "-display", "none",
                   "-serial", "stdio", "-monitor", "none", "-nic", "none", "-m", "1536", "-smp", "2",
                   "-accel", accel, "-kernel", kernel, "-initrd", initrd, "-append",
                   f"console=ttyS0 panic=-1 quiet rdinit=/init point={point}" + (f" digest={digest}" if digest else "")
                   + (f" reuse={witness}" if witness else "")]
            for disk in disks:
                cmd += ["-drive", f"file={disk},format=raw,if=virtio,cache=none"]
            with log.open("xb") as f:
                proc = subprocess.Popen(cmd, stdin=subprocess.DEVNULL, stdout=f, stderr=subprocess.STDOUT)
            try:
                if phase == "cut":
                    end = time.monotonic() + 120
                    while time.monotonic() < end and proc.poll() is None:
                        text = log.read_text(errors="replace")
                        match = re.search(rf"(?m)^POWER-CUT {point} ([a-f0-9]{{64}})$", text)
                        if match:
                            if reuse:
                                evidence = re.search(
                                    rf"(?m)^REUSED {point} ([0-9]+:[0-9]+:[a-f0-9]{{64}}:[a-f0-9]{{64}}:[0-9]+)$",
                                    text,
                                )
                                if not evidence:
                                    raise RuntimeError("no exact source reuse before the cut")
                                witness = evidence[1]
                                print(evidence[0], flush=True)
                            if point == "native-budget":
                                if "\nNATIVE-BUDGET-REFUSED-UNCHANGED\n" not in text:
                                    raise RuntimeError("no unchanged member after failed reservation")
                                print("NATIVE-BUDGET-REFUSED-UNCHANGED", flush=True)
                            if point == "replayable-store-error":
                                if text.count("\nINJECTED-PRIMARY-INTENT-EIO\n") != 1 or "\nLIVE-INTENT-FENCED\n" not in text:
                                    raise RuntimeError("primary store error or live writer fence not observed")
                                print("LIVE-INTENT-FENCED", flush=True)
                            if point == "replayable-checkpoint-error":
                                if text.count("\nINJECTED-PRIMARY-REDO-EIO\n") != 1 or "\nLIVE-CHECKPOINT-FENCED\n" not in text:
                                    raise RuntimeError("primary redo error or live writer fence not observed")
                                print("LIVE-CHECKPOINT-FENCED", flush=True)
                            if replayable_prefix:
                                if "\nLIVE-INTENT-PREFIX-FENCED\n" not in text:
                                    raise RuntimeError("no unchanged member after intent prefix damage")
                                print("LIVE-INTENT-PREFIX-FENCED", flush=True)
                            if native_replay_prefix:
                                if "\nLIVE-NATIVE-INTENT-PREFIX-FENCED\n" not in text:
                                    raise RuntimeError("no unchanged native member after intent prefix damage")
                                print("LIVE-NATIVE-INTENT-PREFIX-FENCED", flush=True)
                            if point == "bank-job-fenced" and text.count("\nINJECTED-PACK-PRIMARY-EIO\n") != 1:
                                raise RuntimeError("no exact pack primary write failure")
                            digest = match[1]; proc.kill()
                            if proc.wait(10) != -9:
                                raise RuntimeError("VM was not killed")
                            break
                        time.sleep(.025)
                    else:
                        raise RuntimeError(log.read_text(errors="replace")[-2200:])
                else:
                    rc = proc.wait(120); lines = log.read_text(errors="replace").splitlines()
                    marker = next((s for s in lines if s.startswith(f"COLD-CHECKED {point} ")), None)
                    if rc or not marker or "TEST-OK" not in lines:
                        raise RuntimeError("\n".join(lines[-30:]))
                    if replayable_redo:
                        injected = [line for line in lines if line.startswith("INJECTED-REDO-READ-EIO ")]
                        if point.endswith("-loss"):
                            count = 0
                        else:
                            count = 2 if point.endswith(("-both", "-expired", "-prior")) else 1
                        attempts = count
                        if point.endswith(("header-primary", "header-backup")):
                            attempts = 3
                        if point.endswith("-expired"):
                            attempts = 4  # One read-only and one writable attachment.
                        if len(set(injected)) != count or len(injected) != attempts:
                            raise RuntimeError(f"{point}: expected {attempts} faults at {count} locations, got {injected}")
                    if replayable_native:
                        if f"NATIVE-REFUSED-PENDING {digest}" not in lines:
                            raise RuntimeError("no native refusal for the exact pending base")
                        recovered = next((line for line in lines if re.fullmatch(r"NATIVE-READ-RECOVERED [a-f0-9]{64}", line)), None)
                        if not recovered:
                            raise RuntimeError("no native read after userspace recovery")
                        print(f"NATIVE-REFUSED-PENDING {digest}\n{recovered}", flush=True)
                    print(f"{marker} root={digest}", flush=True)
            finally:
                if proc.poll() is None:
                    proc.kill(); proc.wait()


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    for name in ("kernel", "initrd", "scratch"):
        p.add_argument(name, type=Path)
    p.add_argument("--accel", choices=["kvm", "tcg"], default="kvm")
    profiles = p.add_mutually_exclusive_group()
    profiles.add_argument("--nvme", action="store_true", help="remove an emulated auxiliary NVMe controller, then cold-reopen without it")
    profiles.add_argument("--reuse", action="store_true", help="cut after a write allocates a root frame in a former pack source slot")
    profiles.add_argument("--coalesce", action="store_true", help="cut around coalesce selection and after one old pack retires")
    profiles.add_argument("--bank-full-tail", action="store_true", help="cut a full pack-bank tail before either root descriptor is written")
    profiles.add_argument("--replayable-media", action="store_true", help="cut after acknowledged intent, then inject cold intent read errors")
    profiles.add_argument("--replayable-redo", action="store_true", help="cut after a sealed checkpoint, then inject cold redo payload read errors")
    profiles.add_argument("--replayable-redo-flush", action="store_true", help="verify the held redo backup on final ublk flush, then cut and reboot")
    profiles.add_argument("--replayable-redo-fold", action="store_true", help="verify held redo before appending or folding intents, then cut and reboot")
    profiles.add_argument("--replayable-prefix", action="store_true", help="lose a live intent mirror before another write, then cut and cold-recover")
    profiles.add_argument("--replayable-intent-read", action="store_true", help="read through a healthy or damaged intent prefix before a guest cut")
    profiles.add_argument("--replayable-primary-order", action="store_true", help="persist only an unacknowledged checkpoint primary, then cold-recover the acknowledged prefix")
    profiles.add_argument("--replayable-full-tail", action="store_true", help="cut a full replayable append tail before its checkpoint seal, then recover and reuse a free slot")
    profiles.add_argument("--replayable-native", action="store_true", help="native refusal, ublk replay, then exact native read on the same member")
    profiles.add_argument("--replayable", action="store_true", help="cut before and during intent publication, after acknowledgment, and during checkpoint")
    profiles.add_argument("--native-budget", action="store_true", help="verify exact native indexed reservation, then cut and cold-reopen")
    profiles.add_argument("--native-replay-write", action="store_true", help="cut after native intent and one full native rotation, then verify exact cold ublk recovery")
    profiles.add_argument("--native-replay-prefix", action="store_true", help="lose a live native intent mirror, then cut and cold-recover through ublk")
    profiles.add_argument("--native-replay-read", action="store_true", help="check native reads with a healthy or damaged intent prefix, then cut and cold-recover")
    profiles.add_argument("--native-replay-flush", action="store_true", help="check native flush with a healthy or damaged intent prefix, then cut and cold-recover")
    run(**vars(p.parse_args()))
