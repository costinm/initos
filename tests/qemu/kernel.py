#!/usr/bin/env python3
"""Direct-kernel targeted QEMU VM tests (NOT full E2E: no OVMF/UEFI/TPM/GPT).

Tests targeted kernel/initrd behaviors across 8 fast direct-kernel boots:
  1. login-policy               - fscrypt v2 unlock/reject + PID1 console login (5 scenarios in 1 boot)
  2. firmware-zstd              - kernel firmware_class Zstd compressed/symlink loading
  3. dev-unlock-and-binary-split - static /init ignoring CLI verb + dev SecureBoot=0 fallback after 3 bad passwords
  4. secure-refuse-fallback     - SecureBoot=1 refuses dev emergency shell
  5. unknown-efi-refuse-fallback - missing SecureBoot EFI var refuses dev emergency shell
  6. distro-erofs-handoff       - signed sidecar + distro EROFS bind mounts + /mnt/initos BusyBox & CLI tools
  7. distro-no-init             - distro EROFS without init fails closed in verified mode
  8. missing-sidecar            - absent initos.erofs fails closed without synthesizing /opt/initos tools
"""
import argparse
import gzip
import os
from pathlib import Path
import select
import shutil
import subprocess
import sys
import tempfile
import time

REPO = Path(__file__).resolve().parents[2]
TMP_ROOT = REPO / "target/tmp"


def resolve_signer() -> Path:
    for cand in (os.environ.get("SIGNER"), str(REPO / "target/nix/signer"), str(REPO / "result-signer")):
        if cand and Path(cand).is_dir():
            return Path(cand).resolve()
    raise FileNotFoundError("Missing SIGNER; build with: nix build path:.#initos-signer -o target/nix/signer")


def resolve_kernel_dir() -> Path:
    for env_key in ("KERNEL_IMAGE", "KERNEL_DIR"):
        val = os.environ.get(env_key)
        if val and (Path(val) / "bzImage").is_file():
            return Path(val).resolve()
    for cand in (
        REPO / "target/nix/kernel/opt/kernel-image",
        REPO / "result-kernel/opt/kernel-image",
        REPO / "result-kernel",
    ):
        if (cand / "bzImage").is_file():
            return cand.resolve()
    raise FileNotFoundError("Missing kernel image; build ./linux#kernel-host -o target/nix/kernel")


def resolve_busybox(signer: Path) -> Path:
    candidates = [
        os.environ.get("BUSYBOX"),
        os.environ.get("USE_BUSYBOX"),
        os.environ.get("INITOS_TEST_BUSYBOX"),
        os.environ.get("BUNDBB"),
        os.environ.get("INITOS_INPUTS") and str(Path(os.environ["INITOS_INPUTS"]) / "busybox"),
        str(Path(os.environ.get("DEV_ROOT", str(Path.home() / "opt"))) / "ssh-mesh-dev/nix/initos-inputs/busybox"),
        str(signer / "bin/busybox"),
        "/opt/busybox/bin/busybox",
        shutil.which("busybox"),
    ]
    for cand in candidates:
        if cand and os.access(cand, os.X_OK):
            return Path(cand).resolve()
    raise FileNotFoundError("Could not find static busybox")


def resolve_bin(name: str, env_key: str, signer: Path) -> Path:
    if os.environ.get(env_key):
        return Path(os.environ[env_key]).resolve()
    for profile in ("debug", "release"):
        cand = REPO / f"target/x86_64-unknown-linux-musl/{profile}/{name}"
        if cand.is_file():
            return cand.resolve()
    cand = signer / "bin" / name
    if cand.is_file():
        return cand.resolve()
    raise FileNotFoundError(f"Missing {name} binary")


def build_cpio_gz(root: Path, entries: list[str] | None = None) -> bytes:
    if entries is None:
        files = ["."] + sorted(str(p.relative_to(root)) for p in root.rglob("*"))
    else:
        files = entries
    archive = subprocess.run(
        ["cpio", "--quiet", "-o", "-H", "newc"],
        cwd=root,
        input=("\n".join(files) + "\n").encode(),
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        check=True,
    ).stdout
    return gzip.compress(archive, mtime=0)


def qemu_base_cmd(kernel: Path, initrd: Path, append: str) -> list[str]:
    cmd = [
        "qemu-system-x86_64", "-m", "1024", "-smp", "2", "-nodefaults", "-no-reboot",
        "-display", "none", "-monitor", "none",
        "-chardev", "stdio,mux=on,id=console",
        "-serial", "chardev:console",
        "-device", "virtio-serial-pci",
        "-device", "virtconsole,chardev=console",
        "-kernel", str(kernel),
        "-initrd", str(initrd),
        "-append", append,
    ]
    if os.access("/dev/kvm", os.R_OK | os.W_OK):
        cmd += ["-enable-kvm", "-cpu", "host"]
    return cmd


class QemuSession:
    def __init__(self, name: str, cmd: list[str], timeout_s: float = 90.0):
        self.name = name
        self.timeout_s = timeout_s
        self.deadline = time.monotonic() + timeout_s
        self.data = bytearray()
        self.cursor = 0
        self.proc = subprocess.Popen(
            cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT
        )

    def _read_more(self, poll_s: float = 0.5) -> bool:
        if select.select([self.proc.stdout], [], [], poll_s)[0]:
            chunk = os.read(self.proc.stdout.fileno(), 65536)
            if not chunk:
                return False
            self.data.extend(chunk)
        elif self.proc.poll() is not None:
            # Drain any trailing buffered bytes after exit.
            while True:
                chunk = os.read(self.proc.stdout.fileno(), 65536)
                if not chunk:
                    break
                self.data.extend(chunk)
            return False
        return True

    def until(self, needle: bytes) -> None:
        while needle not in self.data[self.cursor:]:
            if time.monotonic() >= self.deadline:
                raise TimeoutError(
                    f"{self.name}: timed out waiting for {needle!r}\n"
                    + self.text[-4000:]
                )
            if not self._read_more():
                if needle in self.data[self.cursor:]:
                    break
                raise RuntimeError(
                    f"{self.name}: QEMU exited rc={self.proc.wait()} before {needle!r}\n"
                    + self.text[-4000:]
                )
        self.cursor = self.data.index(needle, self.cursor) + len(needle)

    def send(self, payload: bytes) -> None:
        assert self.proc.stdin is not None
        self.proc.stdin.write(payload)
        self.proc.stdin.flush()

    def wait_exit(self, expected_rc: int = 0) -> None:
        while time.monotonic() < self.deadline:
            rc = self.proc.poll()
            if rc is not None:
                self._read_more(0.05)
                if rc != expected_rc:
                    raise AssertionError(
                        f"{self.name}: exit rc={rc} expected={expected_rc}\n{self.text[-4000:]}"
                    )
                return
            self._read_more(0.2)
        raise TimeoutError(f"{self.name}: timed out waiting for QEMU exit\n{self.text[-4000:]}")

    @property
    def text(self) -> str:
        return self.data.decode(errors="replace")

    def close(self) -> None:
        if self.proc.poll() is None:
            self.proc.kill()
        self.proc.wait()


class Context:
    def __init__(self, work: Path):
        self.work = work
        self.signer = resolve_signer()
        self.kernel_dir = resolve_kernel_dir()
        self.kernel = self.kernel_dir / "bzImage"
        self.busybox = resolve_busybox(self.signer)
        self.initos_bin = resolve_bin("initos", "INITOS_BIN", self.signer)
        self.login_bin = resolve_bin("initos-login", "INITOS_LOGIN_BIN", self.signer)
        self.state_disk = work / "login-policy-state.ext4"

    def efi_cpio_gz(self, secure_boot: int, with_db: bool = False) -> bytes:
        efi_stage = self.work / f"efi-{secure_boot}-{int(with_db)}"
        (efi_stage / "qemu-efi").mkdir(parents=True, exist_ok=True)
        (efi_stage / "qemu-efi/SecureBoot-8be4df61-93ca-11d2-aa0d-00e098032b8c").write_bytes(
            b"\x06\x00\x00\x00" + bytes([secure_boot])
        )
        entries = ["qemu-efi", "qemu-efi/SecureBoot-8be4df61-93ca-11d2-aa0d-00e098032b8c"]
        if with_db:
            db_var = "db-d719b2cb-3d3a-4596-a3bc-dad00e67656f"
            (efi_stage / "qemu-efi" / db_var).write_bytes(
                b"\x07\x00\x00\x00" + (REPO / "prebuilt/testdata/uefi-keys/db.esl").read_bytes()
            )
            entries.append(f"qemu-efi/{db_var}")
        return build_cpio_gz(efi_stage, entries)


def case_login_policy(ctx: Context) -> None:
    root = ctx.work / "login-policy-root"
    for name in ("dev", "proc", "sys", "run", "z", "etc", "qemu-efi", "opt/initos/bin", "opt/busybox/bin"):
        (root / name).mkdir(parents=True, exist_ok=True)
    shutil.copy2(ctx.busybox, root / "opt/busybox/bin/busybox")
    for applet in ("sh", "mount", "umount", "mkdir", "cat", "cp", "sleep", "sync", "poweroff"):
        link = root / "opt/busybox/bin" / applet
        if not link.exists():
            link.symlink_to("busybox")
    shutil.copy2(ctx.initos_bin, root / "opt/initos/bin/initos")
    shutil.copy2(ctx.login_bin, root / "opt/initos/bin/initos-login")
    (root / "etc/initos-test-password").write_text("initos-qemu-recovery-fixture\n")
    (root / "qemu-efi/SecureBoot-8be4df61-93ca-11d2-aa0d-00e098032b8c").write_bytes(b"\x06\0\0\0\0")

    disk = ctx.state_disk
    subprocess.run(["truncate", "-s", "128M", str(disk)], check=True)
    subprocess.run(["mkfs.ext4", "-q", "-F", "-O", "encrypt,verity", "-L", "STATE", str(disk)], check=True)

    (root / "init").write_text("""#!/opt/busybox/bin/sh
export PATH=/opt/busybox/bin:/opt/initos/bin
set -eu
mount -t proc proc /proc
mount -t sysfs sysfs /sys
mount -t devtmpfs devtmpfs /dev
mount -t tmpfs tmpfs /run
i=0
while [ ! -b /dev/nvme0n1 ] && [ "$i" -lt 50 ]; do
    i=$((i + 1))
    sleep 0.1
done
mount -t ext4 /dev/nvme0n1 /z
export INITOS_EFI_PATH=/qemu-efi INITOS_TEST_MODE=1 INITOS_TEST_PROVISION=1

# 1. Canonical provisioning + matching-unlocked
initos init-c /z
echo canary > /z/c/canary
cp /z/initos/c.age /z/good.age
sync
echo "STAGE:matching-unlocked"
/opt/initos/bin/initos-login

# 2. Fake envelope while kernel still caches good key
echo "STAGE:fake-unlocked"
mkdir -p /z/fake
initos init-c /z/fake
cp /z/fake/initos/c.age /z/initos/c.age
/opt/initos/bin/initos-login || true

# 3. Cold keyring after umount/remount with fake envelope
echo "STAGE:fake-locked"
sync
umount /z
mount -t ext4 /dev/nvme0n1 /z
[ ! -e /z/c/canary ]
/opt/initos/bin/initos-login || true

# 4. Absent fscrypt policy on tmpfs with decryptable envelope
echo "STAGE:absent-policy"
cp /z/good.age /run/good.age
umount /z
mount -t tmpfs tmpfs /z
mkdir -p /z/c /z/initos
cp /run/good.age /z/initos/c.age
/opt/initos/bin/initos-login || true

# 5. Cold keyring with matching envelope + PID1 login proof
echo "STAGE:matching-locked"
umount /z
mount -t ext4 /dev/nvme0n1 /z
[ ! -e /z/c/canary ]
cp /z/good.age /z/initos/c.age
sync
exec /opt/initos/bin/initos-login
""")
    (root / "init").chmod(0o755)
    image = ctx.work / "login-policy.initrd"
    image.write_bytes(build_cpio_gz(root))

    cmd = qemu_base_cmd(ctx.kernel, image, "rdinit=/init console=ttyS0 console=hvc0 panic=-1") + [
        "-drive", f"file={disk},format=raw,if=none,id=state",
        "-device", "nvme,drive=state,serial=initos-state",
    ]
    sess = QemuSession("login-policy", cmd, timeout_s=90.0)
    try:
        # 1. matching-unlocked
        sess.until(b"STAGE:matching-unlocked")
        sess.until(b"Unlock password: ")
        sess.send(b"initos-qemu-recovery-fixture\n")
        sess.until(b"Authenticated rescue console")
        sess.send(b"test -e /z/c/canary && printf '%s%s\\n' UNLOCKED- PASS\n")
        sess.until(b"\r\nUNLOCKED-PASS\r\n")
        sess.send(b"exit\n")

        # 2. fake-unlocked, 3. fake-locked, 4. absent-policy
        for stage in (b"STAGE:fake-unlocked", b"STAGE:fake-locked", b"STAGE:absent-policy"):
            sess.until(stage)
            sess.until(b"Unlock password: ")
            sess.send(b"initos-qemu-recovery-fixture\n")
            sess.until(b"Authentication failed")
            sess.until(b"Unlock password: ")
            assert b"UNLOCKED-UNEXPECT" not in sess.data
            sess.send(b"\x04")
            sess.until(b"console closed or empty password")

        # 5. matching-locked + PID1 loop
        sess.until(b"STAGE:matching-locked")
        sess.until(b"Unlock password: ")
        sess.send(b"initos-qemu-recovery-fixture\n")
        sess.until(b"Authenticated rescue console")
        sess.send(
            b"test -e /z/c/canary && test \"$(cat /proc/1/comm)\" = initos-login "
            b"&& printf '%s%s\\n' PID1- PASS\n"
        )
        sess.until(b"\r\nPID1-PASS\r\n")
        sess.send(b"exit\n")
        sess.until(b"Unlock password: ")
        sess.send(b"\x04")
        sess.until(b"console closed or empty password")
        sess.until(b"Unlock password: ")
        sess.send(b"initos-qemu-recovery-fixture\n")
        sess.until(b"Authenticated rescue console")
        sess.send(b"sync; poweroff -f\n")
        sess.wait_exit(0)
        assert "Kernel panic" not in sess.text
    finally:
        sess.close()
    print("PASS: kernel/login-policy (5 scenarios in 1 boot)")


def case_firmware_zstd(ctx: Context) -> None:
    root = ctx.work / "fw-zstd-root"
    for name in ("bin", "dev", "proc", "sys", "lib/firmware/device"):
        (root / name).mkdir(parents=True, exist_ok=True)
    shutil.copy2(ctx.busybox, root / "bin/busybox")
    (root / "bin/sh").symlink_to("busybox")
    modules_ko = list((ctx.kernel_dir).glob("modules-*/kernel/lib/test_firmware.ko"))
    if not modules_ko:
        raise FileNotFoundError(f"Missing test_firmware.ko under {ctx.kernel_dir}")
    shutil.copy2(modules_ko[0], root / "test_firmware.ko")
    payload = bytes(range(256)) * 16
    (root / "expected").write_bytes(payload)
    (root / "lib/firmware/device/real.bin").write_bytes(payload)
    (root / "lib/firmware/alias.bin").symlink_to("device/real.bin")
    (root / "lib/firmware/chain.bin").symlink_to("alias.bin")
    (root / "lib/firmware/diralias").symlink_to("device", target_is_directory=True)
    subprocess.run(
        ["python3", str(REPO / "linux/compress-firmware.py"), str(root / "lib/firmware")],
        check=True,
    )
    (root / "init").write_text("""#!/bin/sh
/bin/busybox --install -s /bin
export PATH=/bin
mount -t proc proc /proc
mount -t sysfs sysfs /sys
mount -t devtmpfs devtmpfs /dev
fail() { echo FIRMWARE-ZSTD-FAIL; poweroff -f; }
insmod /test_firmware.ko || fail
for name in device/real.bin alias.bin chain.bin diralias/real.bin; do
    test ! -e "/lib/firmware/$name" || fail
    test -e "/lib/firmware/$name.zst" || fail
    printf '%s' "$name" > /sys/devices/virtual/misc/test_firmware/trigger_request || fail
    cmp /expected /dev/test_firmware || fail
    echo "FIRMWARE-ZSTD-LOAD-OK $name"
done
echo FIRMWARE-ZSTD-PASS
poweroff -f
""")
    (root / "init").chmod(0o755)
    image = ctx.work / "fw-zstd.initrd"
    image.write_bytes(build_cpio_gz(root))
    sess = QemuSession(
        "firmware-zstd",
        qemu_base_cmd(ctx.kernel, image, "console=hvc0 rdinit=/init panic=-1"),
        timeout_s=60.0,
    )
    try:
        sess.until(b"FIRMWARE-ZSTD-PASS")
        sess.wait_exit(0)
        assert "FIRMWARE-ZSTD-FAIL" not in sess.text
    finally:
        sess.close()
    print("PASS: kernel/firmware-zstd")


def case_dev_unlock_and_binary_split(ctx: Context) -> None:
    if not ctx.state_disk.is_file():
        case_login_policy(ctx)
    image = ctx.work / "dev-unlock-split.initrd"
    # Dev initrd: the BusyBox emergency shell only exists in initrd-dev.img.
    image.write_bytes((ctx.signer / "img/initrd-dev.img").read_bytes() + ctx.efi_cpio_gz(0))
    cmd = qemu_base_cmd(
        ctx.kernel, image,
        "rdinit=/init console=ttyS0,115200 console=hvc0 loglevel=6 panic=-1 INITOS_EFI_PATH=/qemu-efi -- decrypt",
    ) + [
        "-drive", f"file={ctx.state_disk},format=raw,if=none,id=state,snapshot=on",
        "-device", "nvme,drive=state,serial=initos-state",
    ]
    sess = QemuSession("dev-unlock-and-binary-split", cmd, timeout_s=90.0)
    try:
        sess.until(b"initos: boot start pid=1")
        sess.until(b"SecureBoot=0 verified_boot=false")
        for _ in range(3):
            sess.until(b"Enter host unlock password: ")
            sess.send(b"wrong-fixture-password\n")
        sess.until(b"executing insecure emergency shell: /opt/busybox/bin/sh")
        assert b"Authenticated rescue console" not in sess.data
        sess.send(
            b"[ -f /init ] && [ ! -L /init ] && "
            b"[ ! -e /opt/initos/bin/initos-initrd ] && "
            b"[ ! -e /opt/initos/bin/initos-init ] && "
            b"[ ! -e /opt/initos/bin/initos-login ] && "
            b"printf '\\nDEV-UNLOCK-SPLIT-%s\\n' PASS; poweroff -f\n"
        )
        sess.until(b"DEV-UNLOCK-SPLIT-PASS")
        sess.wait_exit(0)
        assert "Kernel panic" not in sess.text
    finally:
        sess.close()
    print("PASS: kernel/dev-unlock-and-binary-split")


def _run_refuse_fallback(ctx: Context, name: str, secure_boot: int | None) -> None:
    image = ctx.work / f"{name}.initrd"
    raw = (ctx.signer / "img/initrd.img").read_bytes()
    if secure_boot is not None:
        raw += ctx.efi_cpio_gz(secure_boot)
    image.write_bytes(raw)
    sess = QemuSession(
        name,
        qemu_base_cmd(
            ctx.kernel, image,
            "console=ttyS0 console=hvc0 rdinit=/init panic=-1 INITOS_EFI_PATH=/qemu-efi -- decrypt",
        ),
        timeout_s=60.0,
    )
    try:
        sess.until(b"initos: boot start pid=1")
        sess.until(b"refusing dev initrd fallback")
        assert "executing insecure emergency shell" not in sess.text
        assert "Kernel panic" not in sess.text
    finally:
        sess.close()
    print(f"PASS: kernel/{name}")


def case_secure_refuse_fallback(ctx: Context) -> None:
    _run_refuse_fallback(ctx, "secure-refuse-fallback", 1)


def case_unknown_efi_refuse_fallback(ctx: Context) -> None:
    _run_refuse_fallback(ctx, "unknown-efi-refuse-fallback", None)


def _prepare_minimal_initrd_fixture(ctx: Context) -> Path:
    work = ctx.work / "minimal-fixture"
    if (work / "state/initos/rescue.erofs").is_file():
        return work
    (work / "state/initos").mkdir(parents=True, exist_ok=True)
    for d in ("opt/busybox", "opt/dmesh", "opt/initos", "opt/ssh-mesh",
              "usr/lib", "usr/bin", "usr/sbin", "mnt", "dev", "proc",
              "sys", "z", "run", "tmp", "nix", "home", "root"):
        (work / "fixture" / d).mkdir(parents=True, exist_ok=True)
    for src_link, dst_link in (("usr/bin", "bin"), ("usr/sbin", "sbin"), ("usr/lib", "lib")):
        p = work / "fixture" / dst_link
        if not p.exists():
            p.symlink_to(src_link)

    keys = REPO / "prebuilt/testdata/uefi-keys"
    env = dict(os.environ, SECRETS=str(keys), SIGNING_KEYS_REQUIRED="1")
    shutil.copy2(ctx.signer / "img/initos.erofs", work / "state/initos/initos.erofs")
    subprocess.run(
        ["bash", str(REPO / "sidecar/bin/sign.sh"), "image",
         str(work / "state/initos"), "initos.erofs"],
        env=env, check=True,
    )

    init_script = work / "fixture/usr/sbin/init"
    init_script.write_text("""#!/mnt/initos/opt/busybox/bin/sh
set -eu
export PATH=/mnt/initos/opt/ssh-mesh/bin:/mnt/initos/opt/initos/bin:/mnt/initos/opt/busybox/bin:/opt/ssh-mesh/bin:/opt/initos/bin:/opt/busybox/bin:/bin:/sbin
[ ! -e /z/initos/next ] && [ ! -L /z/initos/next ]
[ ! -e /run/initos/next ] && [ ! -L /run/initos/next ]
[ "$(readlink /mnt/initos/opt/busybox/bin/sh)" = busybox ]
[ "$(readlink /opt/busybox/bin/sh)" = busybox ]
for tool in initos bash bwrap; do
    [ -x "/opt/initos/bin/$tool" ]
done
for tool in busybox sh cfs nix-cfs cfs-oci regctl crane umoci fsverity; do
    [ ! -e "/opt/initos/bin/$tool" ]
done
for tool in cfs nix-cfs cfs-oci mesh-init ssh-mesh mesh; do
    [ -x "/opt/ssh-mesh/bin/$tool" ]
done
initos --help >/dev/null
cfs --help >/dev/null
nix-cfs --help >/dev/null
cfs-oci --help >/dev/null
echo 'DISTRO-EROFS-HANDOFF-PASS next=absent'
sync
poweroff -f
""")
    init_script.chmod(0o755)
    subprocess.run(
        ["mkfs.erofs", "--all-root", "-T0", "-zlz4",
         str(work / "state/initos/distro.erofs"), str(work / "fixture")],
        check=True,
    )
    subprocess.run(
        ["bash", str(REPO / "sidecar/bin/sign.sh"), "image",
         str(work / "state/initos"), "distro.erofs"],
        env=env, check=True,
    )

    init_script.unlink()
    subprocess.run(
        ["mkfs.erofs", "--all-root", "-T0", "-zlz4",
         str(work / "state/initos/rescue.erofs"), str(work / "fixture")],
        check=True,
    )
    subprocess.run(
        ["bash", str(REPO / "sidecar/bin/sign.sh"), "image",
         str(work / "state/initos"), "rescue.erofs"],
        env=env, check=True,
    )

    (work / "initrd-sb0.img").write_bytes((ctx.signer / "img/initrd.img").read_bytes() + ctx.efi_cpio_gz(0))
    (work / "initrd-sb1.img").write_bytes((ctx.signer / "img/initrd.img").read_bytes() + ctx.efi_cpio_gz(1, with_db=True))
    return work


def _pack_state_ext4(state_dir: Path, img_path: Path) -> None:
    subprocess.run(["truncate", "-s", "512M", str(img_path)], check=True)
    subprocess.run(
        ["mkfs.ext4", "-q", "-F", "-b", "4096", "-O", "verity,encrypt",
         "-L", "STATE", "-d", str(state_dir), str(img_path)],
        check=True,
    )


def case_distro_erofs_handoff(ctx: Context) -> None:
    work = _prepare_minimal_initrd_fixture(ctx)
    disk = work / "distro.ext4"
    _pack_state_ext4(work / "state", disk)
    cmd = qemu_base_cmd(
        ctx.kernel, work / "initrd-sb0.img",
        "rdinit=/init console=ttyS0,115200 console=hvc0 loglevel=6 panic=-1 INITOS_STATELESS=1 INITOS_IMG=/initos/distro.erofs INITOS_EFI_PATH=/qemu-efi",
    ) + [
        "-drive", f"file={disk},format=raw,if=none,id=state",
        "-device", "nvme,drive=state,serial=initos-state",
    ]
    sess = QemuSession("distro-erofs-handoff", cmd, timeout_s=60.0)
    try:
        sess.until(b"initos: boot start pid=1")
        sess.until(b"DISTRO-EROFS-HANDOFF-PASS next=absent")
        sess.wait_exit(0)
        assert "initos: boot failed:" not in sess.text
        assert "InitOS EFI starting" not in sess.text
        assert "Kernel panic" not in sess.text
    finally:
        sess.close()
    print("PASS: kernel/distro-erofs-handoff")


def case_distro_no_init(ctx: Context) -> None:
    work = _prepare_minimal_initrd_fixture(ctx)
    disk = work / "rescue.ext4"
    _pack_state_ext4(work / "state", disk)
    cmd = qemu_base_cmd(
        ctx.kernel, work / "initrd-sb1.img",
        "rdinit=/init console=ttyS0,115200 console=hvc0 loglevel=6 panic=-1 INITOS_STATELESS=1 INITOS_IMG=/initos/rescue.erofs INITOS_EFI_PATH=/qemu-efi",
    ) + [
        "-drive", f"file={disk},format=raw,if=none,id=state",
        "-device", "nvme,drive=state,serial=initos-state",
    ]
    sess = QemuSession("distro-no-init", cmd, timeout_s=60.0)
    try:
        sess.until(b"initos: mounted boot sidecar")
        sess.until(b"no executable distro init; select explicit verified mesh recovery")
        sess.until(b"refusing dev initrd fallback")
        assert "executing insecure emergency shell" not in sess.text
        assert "Kernel panic" not in sess.text
    finally:
        sess.close()
    print("PASS: kernel/distro-no-init")


def case_missing_sidecar(ctx: Context) -> None:
    work = _prepare_minimal_initrd_fixture(ctx)
    no_sidecar_state = work / "state-missing-sidecar"
    if no_sidecar_state.exists():
        shutil.rmtree(no_sidecar_state)
    shutil.copytree(work / "state", no_sidecar_state)
    for p in (no_sidecar_state / "initos").glob("initos.erofs*"):
        p.unlink()
    disk = work / "missing-sidecar.ext4"
    _pack_state_ext4(no_sidecar_state, disk)
    cmd = qemu_base_cmd(
        ctx.kernel, work / "initrd-sb1.img",
        "rdinit=/init console=ttyS0,115200 console=hvc0 loglevel=6 panic=-1 INITOS_STATELESS=1 INITOS_IMG=/initos/rescue.erofs INITOS_EFI_PATH=/qemu-efi",
    ) + [
        "-drive", f"file={disk},format=raw,if=none,id=state",
        "-device", "nvme,drive=state,serial=initos-state",
    ]
    sess = QemuSession("missing-sidecar", cmd, timeout_s=60.0)
    try:
        sess.until(b"boot sidecar initos.erofs not found")
        sess.until(b"no executable distro init")
        sess.until(b"refusing dev initrd fallback")
        assert "bound /opt/initos from the boot sidecar" not in sess.text
        assert "Kernel panic" not in sess.text
    finally:
        sess.close()
    print("PASS: kernel/missing-sidecar")


CASES = {
    "login-policy": case_login_policy,
    "firmware-zstd": case_firmware_zstd,
    "dev-unlock-and-binary-split": case_dev_unlock_and_binary_split,
    "secure-refuse-fallback": case_secure_refuse_fallback,
    "unknown-efi-refuse-fallback": case_unknown_efi_refuse_fallback,
    "distro-erofs-handoff": case_distro_erofs_handoff,
    "distro-no-init": case_distro_no_init,
    "missing-sidecar": case_missing_sidecar,
}


def main():
    parser = argparse.ArgumentParser(description="Direct-kernel targeted QEMU VM test suite (NOT full E2E)")
    parser.add_argument("--list", action="store_true")
    parser.add_argument("cases", nargs="*")
    args = parser.parse_args()
    if args.list:
        print("qemu-kernel:", " ".join(CASES))
        return
    selected = args.cases or list(CASES)
    for name in selected:
        if name not in CASES:
            parser.error(f"unknown case {name!r}; choose from: {', '.join(CASES)}")
    TMP_ROOT.mkdir(parents=True, exist_ok=True)
    # Put signer/bin last so host GNU timeout/coreutils remain primary, while
    # signer-only tools (fsverity, sbsign, mkfs.erofs, mformat, etc.) are found.
    signer = resolve_signer()
    os.environ["PATH"] = f"{os.environ['PATH']}:{signer / 'bin'}"
    with tempfile.TemporaryDirectory(prefix="qemu-kernel-", dir=TMP_ROOT) as tmp:
        ctx = Context(Path(tmp))
        for name in selected:
            CASES[name](ctx)


if __name__ == "__main__":
    main()
