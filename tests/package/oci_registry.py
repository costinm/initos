#!/usr/bin/env python3
"""Package tests for OCI registry staging (real regctl + mesh-init initos-registry service)."""
import argparse
import hashlib
import http.server
import io
import json
import os
from pathlib import Path
import shutil
import signal
import socket
import subprocess
import sys
import tarfile
import tempfile
import threading
import time
import urllib.request

ROOT = Path(__file__).resolve().parents[2]
TMP_ROOT = ROOT / "target/tmp"
TMP_ROOT.mkdir(parents=True, exist_ok=True)


def _find_tools_dir() -> Path:
    if os.environ.get("INITOS_TEST_TOOLS"):
        p = Path(os.environ["INITOS_TEST_TOOLS"])
        if (p / "regctl").is_file():
            return p
    signer_bin = ROOT / "target/nix/signer/bin"
    if (signer_bin / "regctl").is_file():
        return signer_bin
    if shutil.which("regctl"):
        return Path(shutil.which("regctl")).parent
    regctl_pkg = subprocess.check_output(
        ["nix", "build", f"path:{ROOT}#ociRegctl", "--no-link", "--print-out-paths"],
        text=True,
    ).strip()
    return Path(regctl_pkg) / "bin"


def _find_busybox(tools: Path) -> str:
    for env_key in ("BUSYBOX", "USE_BUSYBOX", "INITOS_TEST_BUSYBOX"):
        val = os.environ.get(env_key)
        if val and os.access(val, os.X_OK):
            return val
    for cand in (tools / "busybox", ROOT / "target/nix/signer/bin/busybox", shutil.which("busybox")):
        if cand and os.access(cand, os.X_OK):
            return str(cand)
    raise SystemExit("busybox not found")


def _find_registry_service_pkg() -> Path:
    if os.environ.get("INITOS_REGISTRY_SERVICE"):
        return Path(os.environ["INITOS_REGISTRY_SERVICE"]).resolve()
    out = subprocess.check_output(
        ["nix", "build", f"path:{ROOT}#initos-registry-service", "--no-link", "--print-out-paths"],
        text=True,
    ).strip()
    return Path(out).resolve()


def run_two_stage_oci():
    tools = _find_tools_dir()
    busybox = _find_busybox(tools)
    routes = {}
    requests = []

    def digest(data):
        return "sha256:" + hashlib.sha256(data).hexdigest()

    def archive(files):
        out = io.BytesIO()
        with tarfile.open(fileobj=out, mode="w:gz") as tar:
            for name, content in files.items():
                item = tarfile.TarInfo(name)
                item.mode = 0o700 if content is None else 0o600
                if content is None:
                    item.type = tarfile.DIRTYPE
                else:
                    item.size = len(content)
                tar.addfile(item, None if content is None else io.BytesIO(content))
        return out.getvalue()

    children = []
    object_files = {
        "objects/": None,
        "objects/aa/": None,
        "objects/aa/" + "b" * 62: b"copy without verity provisioning",
    }
    for role in ("images", "objects", "firmware"):
        repo = "fixture-firmware" if role == "firmware" else "fixture"
        blob = archive({
            "images/": None,
            "images/slot.composefs": b"unauthenticated slot fixture",
            "images/firmware-light.composefs": b"unauthenticated firmware fixture",
        } if role == "images" else object_files)
        routes[f"/v2/{repo}/blobs/{digest(blob)}"] = ("application/octet-stream", blob)
        manifest = json.dumps({
            "schemaVersion": 2,
            "mediaType": "application/vnd.oci.image.manifest.v1+json",
            "config": {"mediaType": "application/vnd.oci.image.config.v1+json",
                       "digest": digest(b"{}"), "size": 2},
            "layers": [{"mediaType": "application/vnd.oci.image.layer.v1.tar+gzip",
                        "digest": digest(blob), "size": len(blob)}],
        }).encode()
        routes[f"/v2/{repo}/manifests/{digest(manifest)}"] = (
            "application/vnd.oci.image.manifest.v1+json", manifest)
        children.append({
            "mediaType": "application/vnd.oci.image.manifest.v1+json",
            "digest": digest(manifest), "size": len(manifest),
            "annotations": {"info.webinf.initos.role": role},
        })
    index = json.dumps({"schemaVersion": 2,
                        "mediaType": "application/vnd.oci.image.index.v1+json",
                        "manifests": children}).encode()
    routes["/v2/fixture/manifests/two-stage"] = ("application/vnd.oci.image.index.v1+json", index)
    routes["/v2/"] = ("application/json", b"{}")

    class Registry(http.server.BaseHTTPRequestHandler):
        def do_GET(self):
            requests.append(self.path)
            value = routes.get(self.path)
            if value is None:
                self.send_error(404)
                return
            media, data = value
            self.send_response(200)
            self.send_header("Content-Type", media)
            self.send_header("Content-Length", str(len(data)))
            self.send_header("Docker-Content-Digest", digest(data))
            self.end_headers()
            self.wfile.write(data)

        def log_message(self, *_):
            pass

    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Registry)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    with tempfile.TemporaryDirectory(prefix="two-stage-oci.", dir=TMP_ROOT) as tmp:
        work = Path(tmp)
        try:
            state = work / "state"
            state.mkdir()
            (state / "next").symlink_to("102")
            env = dict(os.environ, UPDATE_DIR=str(state), OCI_INSECURE="1",
                       PATH=f"{tools}:{os.environ['PATH']}",
                       SCRIPT=str(ROOT / "sidecar/bin/setup-initos-host"),
                       REF=f"127.0.0.1:{server.server_port}/fixture:two-stage")
            staging_command = """
set --
. "$SCRIPT"
efibootmgr() { exit 91; }
mount_image() { exit 92; }
host_info() { exit 93; }
cas_verity() { exit 94; }
_initos_bin() { exit 95; }
upgrade "$REF"
"""
            if os.environ.get("INITOS_TEST_PODMAN") == "1":
                rootfs = work / "test-rootfs"
                busybin = rootfs / "opt/busybox/bin"
                busybin.mkdir(parents=True)
                shutil.copy2(busybox, busybin / "busybox")
                applets = subprocess.check_output([str(busybin / "busybox"), "--list"], text=True)
                for applet in applets.splitlines():
                    if applet != "busybox":
                        (busybin / applet).symlink_to("busybox")
                toolbin = rootfs / "opt/initos/bin"
                toolbin.mkdir(parents=True)
                shutil.copy2(tools / "regctl", toolbin / "regctl")
                shutil.copy2(ROOT / "sidecar/bin/setup-initos-host", toolbin / "setup-initos-host")
                (rootfs / "z/initos").mkdir(parents=True)
                (rootfs / "bin").mkdir()
                (rootfs / "bin/sh").symlink_to("/opt/busybox/bin/sh")
                command = [
                    "podman", "run", "--rm", "--rootfs",
                    "--network=host", "--cap-drop=ALL", "--security-opt=no-new-privileges",
                    "--read-only", "-v", f"{state}:/z/initos",
                    "-e", "UPDATE_DIR=/z/initos", "-e", "OCI_INSECURE=1",
                    "-e", "PATH=/opt/initos/bin:/opt/busybox/bin",
                    "-e", "SCRIPT=/opt/initos/bin/setup-initos-host",
                    "-e", f"REF={env['REF']}", str(rootfs),
                    "/opt/busybox/bin/sh", "-c", staging_command,
                ]
            else:
                command = [busybox, "sh", "-c", staging_command]
            run = subprocess.run(command, env=env, check=False)
            assert run.returncode == 0, run.returncode
            assert (state / "pending/slot").read_text() == "102\n"
            assert (state / "pending/images/slot.composefs").read_bytes() == b"unauthenticated slot fixture"
            assert not (state / "opt").exists()
            assert not (state / "102").exists()
            assert (state / "pending/composefs/objects/aa" / ("b" * 62)).read_bytes() == b"copy without verity provisioning"
            assert (state / "pending/composefs/.oci-copied-layers").is_file()
            assert not (state / "boot-cfs/objects").exists()
            assert not (state / "boot-cfs/.oci-layers").exists()
            assert requests.count("/v2/fixture/manifests/two-stage") == 1, requests
            assert any("/blobs/" in path for path in requests)
        finally:
            server.shutdown()
            server.server_close()
    print("PASS: oci_registry/two_stage_oci")


def run_registry_service():
    package = _find_registry_service_pkg()
    with tempfile.TemporaryDirectory(prefix="registry-service.", dir=TMP_ROOT) as tmp:
        work = Path(tmp)
        config = work / "config"
        config.mkdir()
        shutil.copy(package / "share/mesh-init/initos-registry.toml", config)
        defaults = work / "defaults"
        defaults.mkdir()
        with socket.socket() as listener:
            listener.bind(("127.0.0.1", 0))
            port = listener.getsockname()[1]
        control = work / "mesh.sock"
        env = dict(os.environ, HOME=tmp, MESH_INIT_DIR=str(config),
                   MESH_INIT_DEFAULTS_DIR=str(defaults), MESH_INIT_SOCK=str(control),
                   MESH_LOG_DIR=str(work / "logs"),
                   INITOS_REGISTRY_ADDRESS=f"127.0.0.1:{port}")

        def rpc(method):
            return subprocess.run(
                [str(package / "bin/mesh"), str(control), "mesh-init", method,
                 "name=initos-registry"], env=env, text=True, capture_output=True,
                timeout=15, check=True).stdout

        def registry_up():
            try:
                with urllib.request.urlopen(f"http://127.0.0.1:{port}/v2/", timeout=.2) as response:
                    return response.status == 200
            except OSError:
                return False

        def wait_for(predicate):
            for _ in range(100):
                if predicate():
                    return
                if supervisor.poll() is not None:
                    raise AssertionError("mesh-init exited unexpectedly")
                time.sleep(.05)
            raise AssertionError("timed out waiting for service state")

        with (work / "supervisor.log").open("w+") as log:
            supervisor = subprocess.Popen([str(package / "bin/mesh-init")],
                                          env=env, stdout=log, stderr=log)
            try:
                wait_for(control.exists)
                rpc("status")
                assert not registry_up(), "registry auto-started without a request"
                rpc("start")
                wait_for(registry_up)

                def find_pid(value):
                    if isinstance(value, dict):
                        if isinstance(value.get("pid"), int) and value["pid"] > 0:
                            return value["pid"]
                        for child in value.values():
                            pid = find_pid(child)
                            if pid is not None:
                                return pid
                    if isinstance(value, list):
                        for child in value:
                            pid = find_pid(child)
                            if pid is not None:
                                return pid
                    return None

                pid = find_pid(json.loads(rpc("status")))
                assert pid is not None, "running registry has no reported PID"
                children = set()
                for task in Path(f"/proc/{supervisor.pid}/task").glob("*/children"):
                    children.update(task.read_text().split())
                assert str(pid) in children, "PID is not our child"
                os.kill(pid, signal.SIGTERM)
                wait_for(lambda: not registry_up())
                wait_for(registry_up)
                rpc("stop")
                wait_for(lambda: not registry_up())
            except BaseException:
                log.flush()
                print((work / "supervisor.log").read_text(), file=sys.stderr)
                raise
            finally:
                supervisor.terminate()
                try:
                    supervisor.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    supervisor.kill()
                    supervisor.wait()
    print("PASS: oci_registry/registry_service")


CASES = {
    "two_stage_oci": run_two_stage_oci,
    "registry_service": run_registry_service,
}


def main():
    parser = argparse.ArgumentParser(description="Package tests for OCI registry staging & service")
    parser.add_argument("--list", action="store_true")
    parser.add_argument("cases", nargs="*", choices=list(CASES), default=list(CASES))
    args = parser.parse_args()
    if args.list:
        print("oci_registry:", " ".join(CASES))
        return
    for name in args.cases:
        CASES[name]()


if __name__ == "__main__":
    main()
