#!/usr/bin/env python3
"""Offline distro setup, host hook, account policy, and NixOS reapply tests (no QEMU, no Nix builds)."""
import json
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


class AccountIdsTest(unittest.TestCase):
    def test_fresh_account_ids_and_collision_preflight(self):
        debian = REPO / "sidecar/bin/setup-deb"
        with tempfile.TemporaryDirectory(prefix="account-ids.", dir=TMP_ROOT) as directory:
            work = Path(directory)
            mock = work / "bin"
            mock.mkdir()
            database = work / "db.json"
            trace = work / "trace"
            tool = mock / "tool"
            tool.write_text("""#!/usr/bin/env python3
import json, os, pathlib, sys
dbpath = pathlib.Path(os.environ["ACCOUNT_DB"])
db = json.loads(dbpath.read_text())
command = pathlib.Path(sys.argv[0]).name
args = sys.argv[1:]
if command == "getent":
    kind, key = args
    for name, record in db[kind].items():
        if key == name or key == record.split(":")[2]:
            print(record)
            sys.exit(0)
    sys.exit(2)
with open(os.environ["TRACE"], "a") as log:
    log.write(command + " " + " ".join(args) + "\\n")
if command == "groupadd":
    name = args[-1]
    db["group"][name] = name + ":x:" + args[1] + ":"
elif command == "useradd":
    name = args[-1]
    uid = args[args.index("-u") + 1]
    group = args[args.index("-g") + 1]
    gid = db["group"][group].split(":")[2]
    db["passwd"][name] = name + ":x:" + uid + ":" + gid + "::/home/" + name + ":/bin/bash"
else:
    sys.exit("unexpected mutation: " + command)
dbpath.write_text(json.dumps(db))
""")
            tool.chmod(0o755)
            for name in ("getent", "groupadd", "useradd", "usermod", "chown", "chmod"):
                (mock / name).symlink_to(tool)
            sudoers = work / "sudoers"
            sudoers.touch()
            script = work / "setup-deb"
            script.write_text(debian.read_text().replace("/etc/sudoers", str(sudoers)))
            env = dict(os.environ, PATH=f"{mock}:{os.environ['PATH']}",
                       ACCOUNT_DB=str(database), TRACE=str(trace))

            def run(db, ok):
                database.write_text(json.dumps(db))
                trace.write_text("")
                result = subprocess.run(["sh", str(script), "add_base_users"],
                                        env=env, capture_output=True, text=True)
                self.assertEqual(result.returncode == 0, ok, result.stderr)
                return json.loads(database.read_text()), trace.read_text()

            fresh = {"passwd": {}, "group": {}}
            generated, operations = run(fresh, True)
            for name, number in (("system", 1000), ("build", 1005), ("restic", 2000)):
                self.assertEqual(generated["passwd"][name].split(":")[2:4], [str(number)] * 2)
                self.assertEqual(generated["group"][name].split(":")[2], str(number))
            self.assertEqual(generated["group"]["users"].split(":")[2], "100")
            self.assertNotIn("usermod", operations)
            self.assertNotIn("chown", operations)
            _, operations = run(generated, True)
            self.assertEqual(operations, "")
            self.assertEqual(sudoers.read_text().count("system ALL=NOPASSWD: ALL"), 1)
            for kind, name, record in (
                ("passwd", "other", "other:x:1000:1000::/:/bin/sh"),
                ("passwd", "build", "build:x:109999:109999::/:/bin/sh"),
                ("passwd", "system", "system:x:1000:100::/:/bin/sh"),
                ("group", "other", "other:x:1005:"),
                ("group", "users", "users:x:999:"),
            ):
                db = {"passwd": {}, "group": {}}
                db[kind][name] = record
                _, operations = run(db, False)
                self.assertEqual(operations, "", operations)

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
            self.assertEqual((REPO / "sidecar/bin/initos-host-setup").resolve(), hook_path)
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


class OfflineDistroSetupTest(unittest.TestCase):
    def test_post_install_and_thin_launcher(self):
        nixos = REPO / "sidecar/bin/setup-nixos"
        debian = REPO / "sidecar/bin/setup-deb"
        launcher = REPO / "sidecar/bin/initos-init-nixos"

        with tempfile.TemporaryDirectory(prefix="offline-distro.", dir=TMP_ROOT) as tmp:
            work = Path(tmp)
            root = work / "root"
            root.mkdir()
            mock = work / "bin"
            mock.mkdir()
            chroot = mock / "chroot"
            chroot.write_text('#!/bin/sh\nprintf "%s\\n" "$@" > "$TRACE"\n')
            chroot.chmod(0o755)
            trace = work / "trace"
            env = dict(os.environ, PATH=f"{mock}:{os.environ['PATH']}", TRACE=str(trace))
            system = "/nix/store/test-nixos-system"

            def prepare():
                subprocess.run(["bash", str(nixos), "post-install", str(root), system],
                               env=env, check=True)
                self.assertEqual(trace.read_text().splitlines(), [str(root), system + "/activate"])

            prepare()
            init = root / "sbin/init"
            manager = root / "usr/lib/systemd/systemd"
            self.assertEqual(init.read_bytes(), launcher.read_bytes())
            self.assertTrue(os.access(init, os.X_OK))
            self.assertEqual(os.readlink(manager), system + "/systemd/lib/systemd/systemd")
            init.write_text("# operator init\n")
            manager.unlink()
            manager.symlink_to("/operator/dangling-systemd")
            prepare()
            self.assertEqual(init.read_text(), "# operator init\n")
            self.assertEqual(os.readlink(manager), "/operator/dangling-systemd")
            init.unlink()
            init.symlink_to("/operator/dangling-init")
            prepare()
            self.assertEqual(os.readlink(init), "/operator/dangling-init")

            unit = "systemd-boot-update.service"
            mask = root / "etc/systemd/system" / unit

            def deb_prepare():
                subprocess.run(["sh", str(debian), "post_install", str(root)],
                               env=env, check=True, stderr=subprocess.DEVNULL)

            deb_prepare()
            self.assertFalse(mask.is_symlink())
            mesh = mask.with_name("mesh-init.service")
            wants = mask.parent / "sysinit.target.wants/mesh-init.service"
            self.assertEqual(os.readlink(mesh), "/mnt/initos/opt/initos/lib/systemd/system/mesh-init.service")
            self.assertEqual(os.readlink(wants), "../mesh-init.service")
            vendor = root / "usr/lib/systemd/system" / unit
            vendor.parent.mkdir()
            vendor.touch()
            deb_prepare()
            self.assertEqual(os.readlink(mask), "/dev/null")
            mask.unlink()
            mask.symlink_to("/operator/dangling-unit")
            deb_prepare()
            self.assertEqual(os.readlink(mask), "/operator/dangling-unit")
            mesh.unlink()
            wants.unlink()
            mesh.symlink_to("/dev/null")
            deb_prepare()
            self.assertEqual(os.readlink(mesh), "/dev/null")
            self.assertFalse(wants.is_symlink())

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
                trace.unlink()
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


class NixosReapplyTest(unittest.TestCase):
    def test_identity_only_reapply(self):
        with tempfile.TemporaryDirectory(prefix="nixos-reapply.", dir=TMP_ROOT) as directory:
            work = Path(directory)
            paths = (
                "/z/c/roots",
                "/z/c/initos/etc",
                "/nix/var/nix/profiles/initos",
                "/nix/store",
                "/proc/1/root",
                " /etc/initos/nixos-profile",
            )
            script = re.sub(
                "|".join(re.escape(p) for p in paths),
                lambda match: (
                    f" {work}{match.group()[1:]}" if match.group().startswith(" ") else str(work) + match.group()
                ),
                (REPO / "sidecar/bin/setup-nixos").read_text(),
            )
            command = work / "setup-nixos"
            command.write_text(script)
            root = work / "z/c/roots/ROOT102"
            source = work / "z/c/initos/etc"
            system = work / "nix/store/fixture-system"
            profile = work / "nix/var/nix/profiles/initos/root102"
            for path in (root / "etc/initos", root / "etc/ssh", root / "sbin",
                         source / "ssh", system / "sw/bin", profile.parent,
                         work / "proc/1/root", work / "bin"):
                path.mkdir(parents=True)
            pointer = root / "etc/initos/nixos-profile"
            pointer.write_text(str(profile) + "\n")
            (root / "etc/NIXOS").touch()
            for path in (root / "sbin/init", system / "activate", system / "sw/bin/sh"):
                path.write_text("#!/bin/sh\nexit 99\n")
                path.chmod(0o755)
            profile.symlink_to(system)
            (source / "hostname").write_text("fixture-name\n")
            for name in ("ssh_host_ed25519_key", "ssh_host_ed25519_key.pub",
                         "ssh_host_rsa_key", "ssh_host_rsa_key.pub"):
                (source / "ssh" / name).write_text("fixture-only-" + name + "\n")
            (root / "etc/hostname").symlink_to("/nix/store/absent-hostname")
            (root / "etc/ssh/sshd_config").symlink_to("/etc/static/ssh/sshd_config")

            def mock(name, body):
                path = work / "bin" / name
                path.write_text("#!/bin/sh\n" + body + "\n")
                path.chmod(0o755)

            mock("id", "echo 0")
            mock("install", 'test "$1 $2 $3 $4 $5" = "-T -o 0 -g 0" || exit 98\n'
                 'shift 5\nexec /usr/bin/install -T "$@"')
            mock("findmnt", 'test "${MOUNT_FAIL:-0}" = 0 || exit 1\nprintf "%s\\n" "${MOUNT_TARGET:-/}"')
            for name in ("nix-env", "nix-store", "unshare", "chroot", "mount"):
                mock(name, f'echo forbidden-{name} >&2; exit 97')
            env = dict(os.environ, PATH=f"{work}/bin:{os.environ['PATH']}")

            def run(ok, **settings):
                result = subprocess.run(["bash", str(command), "install-root", str(root), str(system)],
                                        env=env | settings, text=True, capture_output=True)
                self.assertEqual(result.returncode == 0, ok, result.stdout + result.stderr)
                self.assertNotIn("forbidden-", result.stderr)
                return result

            result = run(True)
            self.assertIn("REAPPLIED", result.stdout)
            self.assertNotIn("STAGED", result.stdout)
            self.assertNotIn("fixture-only-", result.stdout)
            self.assertEqual((root / "etc/hostname").read_text(), "fixture-name\n")
            for name in ("ssh_host_ed25519_key", "ssh_host_ed25519_key.pub",
                         "ssh_host_rsa_key", "ssh_host_rsa_key.pub"):
                path = root / "etc/ssh" / name
                self.assertEqual(path.read_bytes(), (source / "ssh" / name).read_bytes())
                self.assertEqual(path.stat().st_mode & 0o777, 0o644 if name.endswith(".pub") else 0o600)
            self.assertTrue((root / "etc/ssh/sshd_config").is_symlink())
            run(True)
            before = (root / "etc/hostname").read_bytes()
            (source / "hostname").write_text("must-not-copy\n")
            run(False, MOUNT_TARGET=str(root))
            run(False, MOUNT_TARGET=str(root / "etc"))
            run(False, MOUNT_FAIL="1")
            pointer.write_text(str(profile) + "-unknown\n")
            run(False)
            pointer.write_text(str(profile) + "\n")
            profile.unlink()
            profile.symlink_to(system / "sw")
            run(False)
            profile.unlink()
            profile.symlink_to(system)
            active = work / "etc/initos/nixos-profile"
            active.parent.mkdir(parents=True)
            active.write_text(str(profile) + "\n")
            run(False)
            active.unlink()
            pid1 = work / "proc/1/root"
            pid1.rmdir()
            pid1.symlink_to(root)
            run(False)
            pid1.unlink()
            pid1.mkdir()
            pointer.unlink()
            pointer.symlink_to(source / "hostname")
            run(False)
            self.assertEqual((root / "etc/hostname").read_bytes(), before)
            self.assertEqual(profile.resolve(), system)


if __name__ == "__main__":
    unittest.main()
