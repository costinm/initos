#!/usr/bin/env python3
"""Actual local recovery console proof; no mesh listener or persistent home."""
import socket
import sys
import time

if len(sys.argv) != 5:
    sys.exit("usage: local_recovery.py <console-sock> <logfile> <timeout> <mode>")

address, logfile, timeout, mode = sys.argv[1:5]
deadline = time.monotonic() + float(timeout)
stream = socket.socket(socket.AF_UNIX)
while True:
    try:
        stream.connect(address)
        break
    except (FileNotFoundError, ConnectionRefusedError):
        if time.monotonic() >= deadline:
            raise TimeoutError("QEMU console never opened")
        time.sleep(0.1)
stream.settimeout(0.5)
received = bytearray()
cursor = 0
log = open(logfile, "wb", buffering=0)


def until(needle):
    global cursor
    while needle not in received[cursor:]:
        if time.monotonic() >= deadline:
            raise TimeoutError(f"console did not produce {needle!r}")
        try:
            data = stream.recv(65536)
        except socket.timeout:
            continue
        if not data:
            raise RuntimeError("console closed before recovery proof")
        log.write(data)
        received.extend(data)
    cursor = received.index(needle, cursor) + len(needle)


if mode != "explicit":
    until(b"Enter host unlock password: ")
    start = time.monotonic()
    if mode != "timeouts":
        for attempt in range(3):
            stream.sendall(b"wrong-fixture-password\n")
            if attempt < 2:
                until(b"Enter host unlock password: ")
    if mode == "untrusted":
        until(b"refusing dev initrd fallback")
        assert b"Authenticated rescue console" not in received
        assert b"init=/opt/initos/bin/initos-login" not in received
        print("UNTRUSTED-SIDECAR-FAIL-CLOSED-PASS", flush=True)
        log.close()
        stream.close()
        sys.exit(0)
    until(b"verified local recovery; console requires recovery password")
    if mode == "timeouts":
        elapsed = time.monotonic() - start
        assert 25 <= elapsed <= 45, elapsed
        print("PASSWORD-BUDGET-EXPIRED-PASS", flush=True)
until(b"Unlock password: ")
stream.sendall(b"\x04")
until(b"console closed or empty password")
until(b"Unlock password: ")
assert b"Authenticated rescue console" not in received
print("CONSOLE-EOF-NO-SHELL-PASS", flush=True)
stream.sendall(b"wrong-fixture-password\n")
until(b"Authentication failed")
until(b"Unlock password: ")
stream.sendall(b"echo UNAUTHENTICATED-SHELL-EXECUTED\n")
until(b"Authentication failed")
assert b"\r\nUNAUTHENTICATED-SHELL-EXECUTED\r\n" not in received
until(b"Unlock password: ")
stream.sendall(b"initos-qemu-recovery-fixture\n")
until(b"Authenticated rescue console")
assert b"initos-qemu-recovery-fixture" not in received
stream.sendall(
    b"test \"$(cat /proc/1/comm)\" = initos-login "
    b"&& test ! -e /run/mesh/mesh-init/mesh.sock "
    b"&& test ! -e /home/system "
    b"&& printf '%s%s\\n' LOCAL-RECOVERY-NO-MESH- PASS\n"
)
until(b"\r\nLOCAL-RECOVERY-NO-MESH-PASS\r\n")
print("LOCAL-RECOVERY-NO-MESH-PASS", flush=True)
if mode != "explicit":
    # Boot failed STATE unlock and isolated /home on tmpfs before starting
    # initos-login; authenticating with the recovery password then validates
    # against /z/c's fscrypt v2 policy via FS_IOC_ADD_ENCRYPTION_KEY, unlocking /z/c.
    assert b"initos: STATE unlock failed:" in received
    stream.sendall(
        b"test -d /z/c/home && grep -q ' /home tmpfs ' /proc/mounts "
        b"&& printf '%s%s\\n' LOCKED-RESCUE- PASS\n"
    )
    until(b"\r\nLOCKED-RESCUE-PASS\r\n")
    print("SECURE-LOCKED-STATE-RESCUE-PASS", flush=True)
stream.sendall(
    b"test -n \"$(ls -A /lib/modules/$(uname -r) 2>/dev/null)\" "
    b"&& test -n \"$(ls -A /lib/firmware 2>/dev/null)\" "
    b"&& command -v modprobe >/dev/null && printf '%s%s\\n' RESCUE-DRIVERS- PASS\n"
)
until(b"\r\nRESCUE-DRIVERS-PASS\r\n")
print("RESCUE-DRIVERS-PASS", flush=True)
# Shell exit must not kill PID 1 or bypass the next authentication.
stream.sendall(b"exit\n")
until(b"Unlock password: ")
stream.sendall(b"initos-qemu-recovery-fixture\n")
until(b"Authenticated rescue console")
stream.sendall(b"sync; poweroff -f\n")
while time.monotonic() < deadline:
    try:
        data = stream.recv(65536)
    except socket.timeout:
        continue
    if not data:
        break
    log.write(data)
log.close()
stream.close()
