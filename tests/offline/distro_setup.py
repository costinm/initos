#!/usr/bin/env python3
"""Offline core host hook, account policy, and thin NixOS launcher tests (no QEMU, no Nix builds)."""
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import unittest

REPO = Path(__file__).resolve().parents[2]
TMP_ROOT = REPO / "target/tmp"
TMP_ROOT.mkdir(parents=True, exist_ok=True)


class HostAccountPolicyTest(unittest.TestCase):
    def test_host_script_refuses_account_creation(self):
        with tempfile.TemporaryDirectory(prefix="host-account-policy.", dir=TMP_ROOT) as directory:
            work = Path(directory)
            mock = work / "bin"
            mock.mkdir()
            trace = work / "trace"
            tool = mock / "tool"
            tool.write_text("""#!/usr/bin/env python3
import os, pathlib, sys
with open(os.environ["TRACE"], "a") as log:
    log.write(pathlib.Path(sys.argv[0]).name + " " + " ".join(sys.argv[1:]) + "\\n")
""")
            tool.chmod(0o755)
            for name in ("getent", "groupadd", "useradd", "usermod", "chown", "chmod"):
                (mock / name).symlink_to(tool)
            env = dict(os.environ, PATH=f"{mock}:{os.environ['PATH']}", TRACE=str(trace))
            host = REPO / "sidecar/bin/setup-initos-host"
            for command in ("adduser", "add_main_user"):
                trace.write_text("")
                result = subprocess.run(["sh", str(host), command],
                                        env=env, capture_output=True, text=True)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("image-build policy", result.stderr)
                self.assertEqual(trace.read_text(), "")


class HostSetupTest(unittest.TestCase):
    def test_boot_hook_relocated_paths(self):
        with tempfile.TemporaryDirectory(prefix="host-setup.", dir=TMP_ROOT) as directory:
            root = Path(directory)
            hook_path = REPO / "sidecar/bin/initos-boot-hook"
            self.assertTrue(hook_path.is_file())
            source = hook_path.read_text()
            source = re.sub(
                r"(?<![\w/.-])/(?:mnt|lib|run|z)(?=/|[\s\";])",
                lambda match: str(root) + match.group(), source,
            )
            bin_dir = root / "bin"
            bin_dir.mkdir()
            source = re.sub(r"^export PATH=.*$", f"export PATH={bin_dir}:/usr/bin:/bin",
                            source, flags=re.MULTILINE)
            script = root / "host-setup"
            script.write_text(source)
            trace = root / "trace"

            def mock(name, body):
                path = bin_dir / name
                path.write_text("#!/bin/sh\n" + body + "\n")
                path.chmod(0o755)
                return path

            mock("uname", "echo fixture-version")
            mock("mount", 'echo "unexpected bind $*" >> "$TRACE"; exit 1')
            mock("findmnt", "echo /dev/loop-fixture")
            mock("losetup", 'echo "$SLOT/modules.erofs"')
            initos = mock("initos", 'echo "verify $*" >> "$TRACE"; exit "${VERIFY_STATUS:-0}"')
            env = dict(os.environ, PATH=f"{bin_dir}:{os.environ['PATH']}",
                       INITOS=str(initos), TRACE=str(trace), SLOT=str(root / "slot"))

            def run(status=0, **settings):
                trace.unlink(missing_ok=True)
                result = subprocess.run(["bash", str(script)], env=env | settings,
                                        capture_output=True, text=True)
                self.assertEqual(result.returncode, status, result.stderr + result.stdout)
                return trace.read_text().splitlines() if trace.exists() else []

            self.assertEqual(run(), [])
            for path in ("mnt/modules/fixture-version", "mnt/firmware", "lib/modules",
                         "lib/firmware", "run", "slot", "z/c/home/system/etc", "z/c/initos"):
                (root / path).mkdir(parents=True, exist_ok=True)
            persistent_gpu = root / "z/c/initos/opengl-driver"
            persistent_gpu.symlink_to(root / "missing-driver")
            gpu = root / "run/opengl-driver"
            self.assertEqual(run(), [])
            self.assertFalse(gpu.exists())
            self.assertFalse(gpu.is_symlink())
            driver_target = root / "nix/store/driver"
            driver_target.mkdir(parents=True)
            persistent_gpu.unlink()
            persistent_gpu.symlink_to(driver_target)
            self.assertEqual(run(), [])
            self.assertEqual(gpu.readlink(), root / "z/c/initos/opengl-driver")
            gpu.unlink()
            gpu.symlink_to("/operator/existing")
            self.assertEqual(run(), [])
            self.assertEqual(gpu.readlink(), Path("/operator/existing"))
            gpu.unlink()
            hook = root / "z/c/home/system/etc/rc.local"
            hook.write_text('echo hook >> "$TRACE"\nexit 9\n')
            lines = run()
            self.assertEqual(lines, ["hook"])
            self.assertEqual(gpu.readlink(), root / "z/c/initos/opengl-driver")
            gpu.unlink(missing_ok=True)
            (root / "slot/nvidia-compute.erofs").touch()
            # When /z/c/initos/opengl-driver is provisioned, link_opengl_driver
            # links it and mount_gpu must not downgrade it to nvidia-compute.erofs.
            lines = run()
            self.assertEqual(gpu.readlink(), root / "z/c/initos/opengl-driver")
            self.assertEqual(lines, ["hook"])
            gpu.unlink(missing_ok=True)
            gpu.symlink_to("/operator/previous")
            lines = run(1, VERIFY_STATUS="1")
            self.assertTrue(any(line.startswith("verify mount_slot ") for line in lines), lines)
            self.assertEqual(gpu.readlink(), Path("/operator/previous"))
            self.assertEqual(lines[-1], "hook")
            lines = run()
            self.assertFalse(gpu.is_symlink())
            self.assertTrue(any(line.startswith("verify mount_slot ") for line in lines), lines)
            self.assertEqual(lines[-1], "hook")
            self.assertNotIn("initos-init", source)


class OpenglDriverInstallTest(unittest.TestCase):
    def test_install_opengl_driver_validation_and_switch(self):
        host = REPO / "sidecar/bin/setup-initos-host"
        with tempfile.TemporaryDirectory(prefix="opengl-driver-install.", dir=TMP_ROOT) as directory:
            work = Path(directory)
            initos_dir = work / "z/c/initos"
            nv_ver_file = work / "nvidia-kernel-version"
            nv_ver_file.write_text("595.112.07\n")
            env = dict(os.environ, INITOS_NVIDIA_MODULE_VERSION_FILE=str(nv_ver_file))

            def run_install(driver_path):
                return subprocess.run(
                    ["sh", str(host), "install_opengl_driver", str(driver_path), str(initos_dir)],
                    env=env,
                    capture_output=True,
                    text=True,
                )

            # 1. Valid default (Intel/Mesa) driver tree.
            intel = work / "intel-driver"
            for rel in (
                "lib/dri/iris_dri.so",
                "lib/dri/iHD_drv_video.so",
                "lib/libEGL_mesa.so.0",
                "lib/libvulkan_intel.so",
                "lib/libze_intel_gpu.so.1",
                "share/vulkan/icd.d/intel_icd.x86_64.json",
                "share/glvnd/egl_vendor.d/50_mesa.json",
                "etc/OpenCL/vendors/intel-neo.icd",
            ):
                p = intel / rel
                p.parent.mkdir(parents=True, exist_ok=True)
                p.write_text("{}\n")

            res = run_install(intel)
            self.assertEqual(res.returncode, 0, res.stderr + res.stdout)
            link = initos_dir / "opengl-driver"
            self.assertEqual(link.readlink(), intel.resolve())

            # 2. Compute-only nvidia-compute tree must be rejected without changing link.
            compute_only = work / "nvidia-compute"
            for rel in ("bin/nvidia-smi", "lib/libcuda.so.1"):
                p = compute_only / rel
                p.parent.mkdir(parents=True, exist_ok=True)
                p.write_text("stub\n")
            res = run_install(compute_only)
            self.assertNotEqual(res.returncode, 0)
            self.assertIn("share/vulkan/icd.d", res.stderr)
            self.assertEqual(link.readlink(), intel.resolve())

            # 3. Full NVIDIA driver tree matching kernel version succeeds.
            nvidia = work / "nvidia-driver"
            for rel in (
                "bin/nvidia-smi",
                "bin/nvidia-cuda-mps-control",
                "bin/nvidia-cuda-mps-server",
                "lib/libcuda.so.1",
                "lib/libGLX_nvidia.so.0",
                "lib/libEGL_nvidia.so.0",
                "share/vulkan/icd.d/nvidia_icd.json",
                "share/glvnd/egl_vendor.d/10_nvidia.json",
                "etc/OpenCL/vendors/nvidia.icd",
            ):
                p = nvidia / rel
                p.parent.mkdir(parents=True, exist_ok=True)
                p.write_text("stub\n")
            (nvidia / "nvidia-version").write_text("595.112.07\n")

            res = run_install(nvidia)
            self.assertEqual(res.returncode, 0, res.stderr + res.stdout)
            self.assertEqual(link.readlink(), nvidia.resolve())

            # 4. Mismatched NVIDIA kernel/userspace version must fail closed.
            (nvidia / "nvidia-version").write_text("595.84\n")
            res = run_install(nvidia)
            self.assertNotEqual(res.returncode, 0)
            self.assertIn("version mismatch", res.stderr)
            self.assertEqual(link.readlink(), nvidia.resolve())

            # 5. Missing EGL vendor metadata must fail closed.
            no_egl = work / "no-egl"
            for rel in (
                "lib/libGLX_nvidia.so.0",
                "share/vulkan/icd.d/nvidia_icd.json",
                "etc/OpenCL/vendors/nvidia.icd",
            ):
                p = no_egl / rel
                p.parent.mkdir(parents=True, exist_ok=True)
                p.write_text("stub\n")
            res = run_install(no_egl)
            self.assertNotEqual(res.returncode, 0)
            self.assertIn("egl_vendor.d", res.stderr)
            self.assertEqual(link.readlink(), nvidia.resolve())


class ThinLauncherTest(unittest.TestCase):
    def test_thin_launcher(self):
        launcher = REPO / "sidecar/bin/initos-init-nixos"

        with tempfile.TemporaryDirectory(prefix="thin-launcher.", dir=TMP_ROOT) as tmp:
            work = Path(tmp)
            trace = work / "trace"
            env = dict(os.environ, TRACE=str(trace))

            guest = work / "guest"
            for directory in ("run", "nix/var/nix/profiles/system", "usr/lib/systemd",
                              "mnt/initos/opt/initos/bin", "mnt/initos/opt/busybox/bin",
                              "mnt/initos/opt/ssh-mesh/bin"):
                (guest / directory).mkdir(parents=True)
            prefixes = ("/mnt/initos", "/nix/var", "/run", "/usr/lib/systemd", "/etc/initos", "/home/system/etc")
            boot = re.sub(
                "|".join(re.escape(p) for p in prefixes),
                lambda match: str(guest) + match.group(),
                launcher.read_text(),
            )
            script = work / "launcher"
            script.write_text(boot)
            (guest / "mnt/initos/opt/busybox/bin/sh").symlink_to(shutil.which("sh"))
            for path, body in (
                ("usr/lib/systemd/systemd", 'echo "systemd $*" >> "$TRACE"'),
                ("mnt/initos/opt/initos/bin/initos-login", 'echo login >> "$TRACE"\nexit 1'),
                ("mnt/initos/opt/ssh-mesh/bin/mesh-init", 'echo "mesh $HOME" >> "$TRACE"'),
            ):
                program = guest / path
                program.write_text("#!/bin/sh\n" + body + "\n")
                program.chmod(0o755)
            for settings, expected in (
                ({}, ["systemd --system"]),
                ({"INITOS_NIXOS_DEBUG": "1"}, ["login", "systemd --system"]),
                ({"INITOS_MESH": "1"}, ["mesh /home/system"]),
            ):
                trace.unlink(missing_ok=True)
                subprocess.run(["sh", str(script)],
                               env=env | {"INITOS_MESH": "0", "INITOS_NIXOS_DEBUG": "0"} | settings,
                               check=True)
                self.assertEqual(trace.read_text().splitlines(), expected)
            self.assertEqual(os.readlink(guest / "run/current-system"), str(guest) + "/nix/var/nix/profiles/system")
            dropin = guest / "run/systemd/system.conf.d/10-initos-defaults.conf"
            self.assertIn("DefaultTimeoutStartSec=5s", dropin.read_text())

            policy = guest / "etc/initos/nixos-profile"
            policy.parent.mkdir(parents=True)
            policy.write_text("/nix/var/nix/profiles/initos/arbitrary-root\n")
            helper = guest / "mnt/initos/opt/initos/bin/initos"
            helper.write_text('#!/bin/sh\necho "helper $*" >> "$TRACE"\nexit 1\n')
            helper.chmod(0o755)
            trace.unlink()
            result = subprocess.run(["sh", str(script)],
                                    env=env | {"INITOS_MESH": "0", "INITOS_NIXOS_DEBUG": "0"})
            self.assertEqual(result.returncode, 1)
            self.assertEqual(trace.read_text().splitlines(), ["helper nixos-boot"])

        text = launcher.read_text()
        self.assertNotIn("/activate", text)
        self.assertNotIn("trap ", text)
        self.assertIn("exec /usr/lib/systemd/systemd --system", text)
        self.assertIn("/mnt/initos/opt/initos/bin/initos-login", text)
        self.assertIn("exec /mnt/initos/opt/ssh-mesh/bin/mesh-init", text)
        self.assertIn("# export SYSTEMD_SULOGIN_FORCE=1", text)
        self.assertIn("DefaultTimeoutStartSec=5s", text)
        self.assertIn("DefaultDeviceTimeoutSec=5s", text)


if __name__ == "__main__":
    if "--list" in sys.argv[1:]:
        print("distro_setup: HostAccountPolicyTest HostSetupTest OpenglDriverInstallTest ThinLauncherTest")
    else:
        unittest.main()
