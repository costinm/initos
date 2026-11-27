#!/usr/bin/env python3
"""Interactive proof against the actual QEMU console and forwarded SSH port."""
import socket
import subprocess
import sys
import time

if len(sys.argv) != 6:
    sys.exit("usage: rescue_auth.py <console-sock> <logfile> <ssh-key> <ssh-port> <timeout>")

address, logfile, key, port, timeout = sys.argv[1:6]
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
log = open(logfile, "wb", buffering=0)
cursor = 0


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
            raise RuntimeError("console closed before authentication proof")
        log.write(data)
        received.extend(data)
    cursor = received.index(needle, cursor) + len(needle)


until(b"Unlock password: ")
# Canonical console EOF must exit the login child without authentication;
# mesh-init may restart it, but must never substitute an unauthenticated shell.
stream.sendall(b"\x04")
until(b"console closed or empty password")
until(b"Unlock password: ")
assert b"Authenticated rescue console" not in received
assert b"Authenticated console" not in received
print("CONSOLE-EOF-NO-SHELL-PASS", flush=True)
# SSH must work while the console is still waiting for authentication.
ssh = [
    "ssh", "-F", "/dev/null", "-p", port, "-i", key,
    "-o", "IdentitiesOnly=yes", "-o", "BatchMode=yes",
    "-o", "StrictHostKeyChecking=no", "-o", "UserKnownHostsFile=/dev/null",
    "-o", "ConnectTimeout=3", "root@127.0.0.1",
    "test \"$(cat /proc/1/comm)\" = mesh-init && "
    "test ! -e /z/c/roots/ROOTA && "
    "test \"$(cat /z/c/firstboot-proof)\" = retained-encrypted-state && "
    "printf '%s\\n' SSH-RESCUE-AUTH-PASS",
]
ssh_ok = False
while True:
    # Keep stdin open while the remote command runs. This exercises a live
    # session, rather than allowing inherited background-job EOF to race it.
    process = subprocess.Popen(ssh, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    try:
        process.wait(timeout=10)
    except subprocess.TimeoutExpired:
        process.kill()
        process.communicate()
        raise
    stdout, stderr = process.communicate()
    result = subprocess.CompletedProcess(ssh, process.returncode, stdout, stderr)
    if result.returncode == 0:
        ssh_ok = b"SSH-RESCUE-AUTH-PASS" in result.stdout
        print(f"SSH result rc=0 stdout={result.stdout!r} stderr={result.stderr!r}", flush=True)
        break
    if time.monotonic() >= deadline:
        raise RuntimeError(f"actual SSH login failed: {result.stderr.decode()}")
    time.sleep(0.5)

# A wrong password must be rejected; the following shell command must not run.
stream.sendall(b"wrong-fixture-password\n")
until(b"Authentication failed")
stream.sendall(b"echo UNAUTHENTICATED-SHELL-EXECUTED\n")
until(b"Authentication failed")
assert b"\r\nUNAUTHENTICATED-SHELL-EXECUTED\r\n" not in received
until(b"Unlock password: ")
stream.sendall(b"initos-qemu-recovery-fixture\n")
# Do not count command echo as execution: the command contains no contiguous
# copy of its expected output.
until(b"Authenticated console (system uid=1000)")
stream.sendall(
    b"test \"$(id -u)\" = 1000 && test \"$(id -g)\" = 1000 "
    b"&& printf '%s%s\\n' CONSOLE-AUTH- PASS\n"
)
until(b"\r\nCONSOLE-AUTH-PASS\r\n")
assert b"initos-qemu-recovery-fixture" not in received, "password echoed"
print("CONSOLE-WRONG-REJECTED-RIGHT-ACCEPTED-PASS", flush=True)
# Shut down through the authenticated console, not a possibly failing SSH exec.
# Normal console runs as unprivileged UID 1000, so signal the guest root watcher
# via /tmp/qemu-poweroff instead of invoking poweroff directly.
stream.sendall(
    b"id; cat /proc/1/comm; "
    b"tail -n 60 /home/system/logs/* /home/ssh-mesh/logs/* /home/lmesh/log/* 2>/dev/null; "
    b"touch /tmp/qemu-poweroff\n"
)
while time.monotonic() < deadline:
    try:
        data = stream.recv(65536)
    except socket.timeout:
        continue
    if not data:
        break
    log.write(data)
    received.extend(data)
log.close()
stream.close()
if not ssh_ok:
    raise RuntimeError("SSH returned success without executing the proof command; see console service diagnostics")
