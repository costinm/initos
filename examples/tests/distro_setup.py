#!/usr/bin/env python3
"""Offline example distro setup (setup-deb, setup-nixos) tests."""
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import unittest

EXAMPLES_ROOT = Path(__file__).resolve().parents[1]
_env_root = os.environ.get("INITOS_ROOT", "")
INITOS_ROOT = (
    Path(_env_root) if _env_root
    else (EXAMPLES_ROOT.parent if (EXAMPLES_ROOT.parent / "sidecar/bin/initos-init-nixos").is_file() else None)
)
if INITOS_ROOT and (INITOS_ROOT / "target").is_dir():
    TMP_ROOT = INITOS_ROOT / "target/tmp"
else:
    TMP_ROOT = Path(os.environ.get("TMPDIR") or tempfile.gettempdir()) / "initos-examples-tmp"
TMP_ROOT.mkdir(parents=True, exist_ok=True)


class SetupDebAccountIdsTest(unittest.TestCase):
    def test_fresh_account_ids_and_collision_preflight(self):
        debian = EXAMPLES_ROOT / "bin/setup-deb"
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
            for name, number in (("system", 1000), ("build", 1005), ("shell", 2000),
                                 ("admin", 2900), ("restic", 2901)):
                self.assertEqual(generated["passwd"][name].split(":")[2:4], [str(number)] * 2)
                self.assertEqual(generated["group"][name].split(":")[2], str(number))
            self.assertEqual(generated["group"]["users"].split(":")[2], "100")
            self.assertNotIn("usermod", operations)
            self.assertNotIn("chown", operations)
            _, operations = run(generated, True)
            self.assertEqual(operations, "")
            self.assertEqual(sudoers.read_text(), "")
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


class ExampleDistroSetupTest(unittest.TestCase):
    def test_setup_nixos_post_install(self):
        nixos = EXAMPLES_ROOT / "bin/setup-nixos"

        with tempfile.TemporaryDirectory(prefix="offline-nixos.", dir=TMP_ROOT) as tmp:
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
            if INITOS_ROOT and (INITOS_ROOT / "sidecar/bin/initos-init-nixos").is_file():
                launcher = INITOS_ROOT / "sidecar/bin/initos-init-nixos"
            else:
                launcher = work / "initos-init-nixos"
                launcher.write_text("#!/bin/sh\nexit 0\n")
                launcher.chmod(0o755)
                env["INITOS_INIT_NIXOS"] = str(launcher)
            system = "/nix/store/test-nixos-system"

            def prepare(target=root, extra_env=None):
                run_env = env if extra_env is None else (env | extra_env)
                subprocess.run(["bash", str(nixos), "post-install", str(target), system],
                               env=run_env, check=True)
                self.assertEqual(trace.read_text().splitlines(), [str(target), system + "/activate"])

            prepare()
            init = root / "sbin/init"
            manager = root / "usr/lib/systemd/systemd"
            self.assertEqual(init.read_bytes(), launcher.read_bytes())
            self.assertTrue(os.access(init, os.X_OK))
            self.assertEqual(os.readlink(manager), system + "/systemd/lib/systemd/systemd")
            nix_mesh = root / "etc/systemd/system/mesh-init.service"
            nix_wants = root / "etc/systemd/system/sysinit.target.wants/mesh-init.service"
            self.assertEqual(os.readlink(nix_mesh), "/mnt/initos/opt/initos/lib/systemd/system/mesh-init.service")
            self.assertEqual(os.readlink(nix_wants), "../mesh-init.service")
            init.write_text("# operator init\n")
            manager.unlink()
            manager.symlink_to("/operator/dangling-systemd")
            nix_mesh.unlink()
            nix_wants.unlink()
            nix_mesh.symlink_to("/dev/null")
            prepare()
            self.assertEqual(init.read_text(), "# operator init\n")
            self.assertEqual(os.readlink(manager), "/operator/dangling-systemd")
            self.assertEqual(os.readlink(nix_mesh), "/dev/null")
            self.assertFalse(nix_wants.is_symlink())
            init.unlink()
            init.symlink_to("/operator/dangling-init")
            prepare()
            self.assertEqual(os.readlink(init), "/operator/dangling-init")

            optout_nix = work / "optout-nixos"
            optout_nix.mkdir()
            prepare(optout_nix, {"INITOS_ENABLE_MESH": "0"})
            self.assertFalse((optout_nix / "etc/systemd/system/mesh-init.service").is_symlink())

            symlinked_nix = work / "symlinked-nixos"
            store_units = work / "store-units"
            store_units.mkdir()
            (symlinked_nix / "etc/systemd").mkdir(parents=True)
            (symlinked_nix / "etc/systemd/system").symlink_to(store_units)
            prepare(symlinked_nix)
            self.assertEqual(list(store_units.iterdir()), [])

    def test_setup_deb_post_install(self):
        debian = EXAMPLES_ROOT / "bin/setup-deb"

        with tempfile.TemporaryDirectory(prefix="offline-deb.", dir=TMP_ROOT) as tmp:
            work = Path(tmp)
            env = dict(os.environ)
            deb_root = work / "deb-root"
            deb_root.mkdir()
            unit = "systemd-boot-update.service"
            mask = deb_root / "etc/systemd/system" / unit

            def deb_prepare(target=deb_root, extra_env=None):
                run_env = env if extra_env is None else (env | extra_env)
                subprocess.run(["sh", str(debian), "post_install", str(target)],
                               env=run_env, check=True, stderr=subprocess.DEVNULL)

            deb_optout = work / "deb-optout"
            deb_optout.mkdir()
            optout_logind = deb_optout / "usr/lib/systemd/system/systemd-logind.service"
            optout_logind.parent.mkdir(parents=True)
            optout_logind.touch()
            deb_prepare(deb_optout, {"INITOS_ENABLE_MESH": "0"})
            self.assertFalse((deb_optout / "etc/systemd/system/mesh-init.service").is_symlink())
            self.assertFalse((deb_optout / "var/lib/systemd/linger/system").exists())

            deb_prepare()
            self.assertFalse(mask.is_symlink())
            linger = deb_root / "var/lib/systemd/linger/system"
            self.assertFalse(linger.exists())
            mesh = mask.with_name("mesh-init.service")
            wants = mask.parent / "sysinit.target.wants/mesh-init.service"
            self.assertEqual(os.readlink(mesh), "/mnt/initos/opt/initos/lib/systemd/system/mesh-init.service")
            self.assertEqual(os.readlink(wants), "../mesh-init.service")
            vendor = deb_root / "usr/lib/systemd/system" / unit
            vendor.parent.mkdir(parents=True)
            vendor.touch()
            (vendor.parent / "systemd-logind.service").touch()
            deb_prepare()
            self.assertEqual(os.readlink(mask), "/dev/null")
            self.assertTrue(linger.is_file())
            self.assertEqual(linger.stat().st_mode & 0o777, 0o644)
            linger.write_text("existing marker\n")
            mask.unlink()
            mask.symlink_to("/operator/dangling-unit")
            deb_prepare()
            self.assertEqual(os.readlink(mask), "/operator/dangling-unit")
            self.assertEqual(linger.read_text(), "existing marker\n")
            mesh.unlink()
            wants.unlink()
            mesh.symlink_to("/dev/null")
            deb_prepare()
            self.assertEqual(os.readlink(mesh), "/dev/null")
            self.assertFalse(wants.is_symlink())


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
                (EXAMPLES_ROOT / "bin/setup-nixos").read_text(),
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
    if "--list" in sys.argv[1:]:
        print("distro_setup: SetupDebAccountIdsTest ExampleDistroSetupTest NixosReapplyTest")
    else:
        try:
            unittest.main()
        finally:
            if not (INITOS_ROOT and (INITOS_ROOT / "target").is_dir()):
                try:
                    TMP_ROOT.rmdir()
                except OSError:
                    pass
