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
                         "lib/firmware", "run", "slot", "z/c/home/root/etc", "z/c/initos"):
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
            hook = root / "z/c/home/root/etc/rc.local"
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

            # A default-path install exposes the driver immediately, but
            # leaves a runtime path provided by the host alone.
            runtime = work / "run/opengl-driver"
            runtime.parent.mkdir()
            script = work / "live-installer"
            script.write_text(host.read_text()
                              .replace("/z/c/initos", str(initos_dir))
                              .replace("/run/opengl-driver", str(runtime)))
            command = ["sh", str(script), "install_opengl_driver", str(intel)]
            result = subprocess.run(command, env=env, capture_output=True, text=True)
            self.assertEqual(result.returncode, 0, result.stderr + result.stdout)
            self.assertEqual(runtime.readlink(), link)
            runtime.unlink()
            runtime.mkdir()
            result = subprocess.run(command, env=env, capture_output=True, text=True)
            self.assertEqual(result.returncode, 0, result.stderr + result.stdout)
            self.assertFalse(runtime.is_symlink())
            self.assertTrue(runtime.is_dir())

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
            prefixes = ("/mnt/initos", "/nix/var", "/run", "/usr/lib/systemd", "/etc/initos", "/home/admin/etc")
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
                ({"INITOS_MESH": "1"}, ["mesh /home/admin"]),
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


class NixInitosTest(unittest.TestCase):
    def _setup_mock_env(self, work):
        mock_bin = work / "bin"
        mock_bin.mkdir(parents=True, exist_ok=True)
        store_dir = work / "store"
        store_dir.mkdir(parents=True, exist_ok=True)
        builder_cas = work / "builder-cas"
        remote_cas = work / "remote-cas"
        mount_base = work / "mnt/profiles"
        opt_dir = work / "opt"
        trace = work / "trace.log"
        registered_file = work / "registered_paths"
        registered_file.write_text("")
        mounted_state = work / "mounted_dirs"
        mounted_state.write_text("")

        tools = {
            "id": "echo 0\n",
            "ssh": """\
shift_host=
for a in "$@"; do
  case "$a" in
    -o) shift 2 ;;
    *) shift_host="$a"; break ;;
  esac
done
# Extract optional `-o arg` pairs properly.
cmd_args=()
while [ "$#" -gt 0 ]; do
  case "$1" in
    -o) shift 2 ;;
    *)
      if [ -z "${host:-}" ]; then host="$1"; shift; else cmd_args+=("$1"); shift; fi ;;
  esac
done
printf 'ssh %s\\n' "$host" >> "$MOCK_TRACE"
exec /bin/sh -c "${cmd_args[*]}"
""",
            "nix": """\
printf 'nix %s\\n' "$*" >> "$MOCK_TRACE"
case "$1" in
  path-info)
    if [ "$2" = "-r" ]; then
      cat "${MOCK_CLOSURE_FILE}"
      exit 0
    fi
    if [ "$2" = "--store" ] && [ "$3" = "local" ]; then
      p="$4"
      if grep -Fxq "$p" "$MOCK_REGISTERED_FILE"; then
        echo "$p"
        exit 0
      fi
      exit 1
    fi
    ;;
  build)
    if [ "$2" = "--store" ] && [ "$3" = "local" ] && [ "$4" = "--offline" ] && [ "$5" = "-o" ]; then
      link="$6"
      target="$7"
      mkdir -p "$(dirname "$link")"
      ln -sfn "$target" "$link"
      exit 0
    fi
    ;;
  copy)
    exit 0
    ;;
esac
echo "unexpected nix call: $*" >&2
exit 1
""",
            "nix-store": """\
printf 'nix-store %s\\n' "$*" >> "$MOCK_TRACE"
if [ "$1" = "--store" ]; then
  shift 2
fi
if [ "$1" = "--load-db" ]; then
  data=$(cat)
  printf '%s\\n' "$data" > "$MOCK_LAST_LOAD_DB"
  printf '%s\\n' "$data" | grep -E "^${MOCK_STORE_DIR}/" >> "$MOCK_REGISTERED_FILE" || true
  exit 0
fi
exit 1
""",
            "nix-cfs": """\
printf 'CFS_CAS=%s nix-cfs %s\\n' "${CFS_CAS:-}" "$*" >> "$MOCK_TRACE"
sub="$1"; shift
cas="${CFS_CAS:-}"
image=
subpath=
store=
while [ "$#" -gt 0 ]; do
  case "$1" in
    --cas|--print-db|--require-verity) echo "unexpected flag: $1" >&2; exit 2 ;;
    --image) image="$2"; shift 2 ;;
    --subpath) subpath="$2"; shift 2 ;;
    --store) store="$2"; shift 2 ;;
    --paths) paths="$2"; shift 2 ;;
    --no-copy|--no-sign|--no-import|--force) shift ;;
    *)
      if [ "$sub" = "checkout" ] && [ -z "$image" ]; then
        image="$1"
      else
        dest="$1"
      fi
      shift
      ;;
  esac
done
if [ "$sub" = "build" ]; then
  mkdir -p "$cas/objects" "$(dirname "$cas/images/refs/$image")"
  rel_up=$(printf '%s' "$image" | awk -F/ '{s=".."; for(i=1;i<NF;i++) s=s"/.."; print s}')
  digest=$(cat "$MOCK_NEXT_DIGEST_FILE")
  printf 'fake-erofs-%s\\n' "$digest" > "$cas/images/$digest"
  ln -sfn "$rel_up/$digest" "$cas/images/refs/$image"
  exit 0
elif [ "$sub" = "checkout" ]; then
  [ -e "$cas/images/refs/$image" ] || exit 1
  reg_out=
  while IFS= read -r p; do
    [ -n "$p" ] || continue
    grep -Fxq "$p" "$MOCK_REGISTERED_FILE" && continue
    mkdir -p "$p/bin"
    printf '#!/bin/sh\\necho ok\\n' > "$p/bin/tool"
    chmod 0755 "$p/bin/tool"
    printf '%s\\n' "$p" >> "$MOCK_REGISTERED_FILE"
    reg_out="${reg_out}$(printf '%s\\n%064d\\n128\\n\\n0\\n' "$p" 1)"
  done < "$MOCK_CLOSURE_FILE"
  printf '%s' "$reg_out" > "$MOCK_LAST_LOAD_DB"
  exit 0
fi
exit 1
""",
            "cfs": """\
printf 'CFS_CAS=%s cfs %s\\n' "${CFS_CAS:-}" "$*" >> "$MOCK_TRACE"
sub="$1"; shift
cas="${CFS_CAS:-}"
image=
remote_cmd=
remote=
keys=
while [ "$#" -gt 0 ]; do
  case "$1" in
    --cas|--stdio|--verify-db|--unsigned|--replace-sigs) echo "unexpected flag: $1" >&2; exit 2 ;;
    --image) echo "unexpected flag: $1" >&2; exit 2 ;;
    --remote-cmd) remote_cmd="$2"; shift 2 ;;
    --remote) remote="$2"; shift 2 ;;
    --keys) keys="$2"; shift 2 ;;
    --unverified) shift ;;
    *)
      if [ "$sub" = "sign" ] && [ -z "$image" ]; then
        image="$1"
      elif [ "$sub" = "push" ] && [ -z "$image" ]; then
        image="$1"
      elif [ "$sub" = "mount" ] && [ -z "$image" ]; then
        image="$1"
      else
        target="$1"
      fi
      shift
      ;;
  esac
done
case "$sub" in
  sign)
    [ -n "$keys" ] && [ -e "$keys/rsa.key" ] && [ -e "$keys/rsa.crt" ] || { echo "missing staged rsa.key/rsa.crt" >&2; exit 2; }
    ref="$cas/images/refs/$image"
    [ -e "$ref" ] || exit 1
    touch "${ref}.0123456789abcdef.sig"
    exit 0
    ;;
  push)
    if [ "${MOCK_SKIP_PUSH_COPY:-0}" = 1 ]; then
      exit 0
    fi
    case "$remote_cmd" in
      *"CFS_CAS="*)
        rcas=$(printf '%s' "$remote_cmd" | sed -n 's/.*CFS_CAS=\\([^ ]*\\).*/\\1/p')
        mkdir -p "$rcas/objects" "$(dirname "$rcas/images/refs/$image")"
        src_ref="$cas/images/refs/$image"
        src_real=$(readlink -f "$src_ref")
        digest=$(basename "$src_real")
        rel_up=$(printf '%s' "$image" | awk -F/ '{s=".."; for(i=1;i<NF;i++) s=s"/.."; print s}')
        cp "$src_real" "$rcas/images/$digest"
        ln -sfn "$rel_up/$digest" "$rcas/images/refs/$image"
        for sc in "${src_ref}".*.sig; do
          [ -f "$sc" ] || continue
          cp "$sc" "$rcas/images/refs/$image${sc#"$src_ref"}"
        done
        ;;
    esac
    exit 0
    ;;
  mount)
    mkdir -p "$target"
    while IFS= read -r entry; do
      [ -n "$entry" ] || continue
      mkdir -p "$target/$(basename "$entry")/bin"
      printf '#!/bin/sh\\necho %s\\n' "$(basename "$entry")" > "$target/$(basename "$entry")/bin/app"
      chmod 0755 "$target/$(basename "$entry")/bin/app"
    done < "$MOCK_CLOSURE_FILE"
    grep -Fxq "$target" "$MOCK_MOUNTED_FILE" || printf '%s\\n' "$target" >> "$MOCK_MOUNTED_FILE"
    exit 0
    ;;
  umount)
    grep -Fxv "$target" "$MOCK_MOUNTED_FILE" > "${MOCK_MOUNTED_FILE}.tmp" || true
    mv "${MOCK_MOUNTED_FILE}.tmp" "$MOCK_MOUNTED_FILE"
    rm -rf -- "${target:?}"/*
    exit 0
    ;;
esac
exit 1
""",
            "initos": """\
printf 'initos %s\\n' "$*" >> "$MOCK_TRACE"
exit 0
""",
            "mountpoint": """\
[ "$1" = "-q" ] && target="$2" || target="$1"
grep -Fxq "$target" "$MOCK_MOUNTED_FILE"
""",
            "mount": """\
printf 'mount %s\\n' "$*" >> "$MOCK_TRACE"
if [ "$1" = "--bind" ]; then
  src="$2"; dst="$3"
  mkdir -p "$dst"
  cp -a "$src/." "$dst/"
  grep -Fxq "$dst" "$MOCK_MOUNTED_FILE" || printf '%s\\n' "$dst" >> "$MOCK_MOUNTED_FILE"
  exit 0
fi
exit 1
""",
            "umount": """\
printf 'umount %s\\n' "$*" >> "$MOCK_TRACE"
target="$1"
grep -Fxv "$target" "$MOCK_MOUNTED_FILE" > "${MOCK_MOUNTED_FILE}.tmp" || true
mv "${MOCK_MOUNTED_FILE}.tmp" "$MOCK_MOUNTED_FILE"
rm -rf -- "${target:?}"/*
exit 0
""",
            "setup-initos-host": """\
printf 'setup-initos-host %s\\n' "$*" >> "$MOCK_TRACE"
exit 0
""",
        }
        for name, body in tools.items():
            p = mock_bin / name
            p.write_text("#!/usr/bin/env bash\nset -eu\n" + body)
            p.chmod(0o755)

        closure_file = work / "closure.txt"
        next_digest = work / "next_digest.txt"
        last_load_db = work / "last_load_db.txt"
        env = dict(
            os.environ,
            PATH=f"{mock_bin}:{os.environ['PATH']}",
            MOCK_TRACE=str(trace),
            MOCK_STORE_DIR=str(store_dir),
            MOCK_REGISTERED_FILE=str(registered_file),
            MOCK_CLOSURE_FILE=str(closure_file),
            MOCK_NEXT_DIGEST_FILE=str(next_digest),
            MOCK_LAST_LOAD_DB=str(last_load_db),
            MOCK_MOUNTED_FILE=str(mounted_state),
            NIX_INITOS_CAS=str(builder_cas),
            NIX_INITOS_REMOTE_CAS=str(remote_cas),
            NIX_INITOS_MOUNT_BASE=str(mount_base),
            NIX_INITOS_OPT_DIR=str(opt_dir),
            NIX_INITOS_STORE=str(store_dir),
            NIX_INITOS_REMOTE_BIN=str(REPO / "sidecar/bin/nix-initos"),
        )
        return work, env, trace, store_dir, builder_cas, remote_cas, mount_base, opt_dir, closure_file, next_digest, registered_file, last_load_db

    def test_default_composefs_nix_checkout_and_rollback_transports(self):
        script = REPO / "sidecar/bin/nix-initos"
        with tempfile.TemporaryDirectory(prefix="nix-initos-nix.", dir=TMP_ROOT) as td:
            work = Path(td)
            (
                _,
                env,
                trace,
                store_dir,
                _,
                remote_cas,
                _,
                opt_dir,
                closure_file,
                next_digest,
                registered_file,
                last_load_db,
            ) = self._setup_mock_env(work)

            dep = store_dir / ("a" * 32 + "-dep")
            app = store_dir / ("b" * 32 + "-app")
            dep.mkdir()
            app.mkdir()
            (work / "target/profile").mkdir(parents=True)
            (work / "target/profile/demo").symlink_to(app)
            # Mark dep already present on target; only app should be checked out.
            registered_file.write_text(f"{dep}\n")
            closure_file.write_text(f"{dep}\n{app}\n")
            next_digest.write_text("1" * 64)

            subprocess.run(["sh", str(script), "push", "host6", "demo"], cwd=work, env=env, check=True)
            lines = trace.read_text().splitlines()
            build_lines = [l for l in lines if " nix-cfs build " in l]
            self.assertEqual(len(build_lines), 1, lines)
            self.assertIn("--no-copy --no-sign", build_lines[0])
            push_lines = [l for l in lines if " cfs push " in l]
            self.assertEqual(len(push_lines), 1, lines)
            self.assertIn("cfs serve --allow-push", push_lines[0])
            self.assertNotIn("--stdio", push_lines[0])
            checkout_lines = [l for l in lines if " nix-cfs checkout " in l]
            self.assertEqual(len(checkout_lines), 1, checkout_lines)
            self.assertEqual(
                checkout_lines[0],
                f"CFS_CAS={remote_cas} nix-cfs checkout --store {store_dir} profiles/demo.cfs",
            )
            self.assertFalse(any(l.startswith("nix-store ") for l in lines), lines)
            self.assertIn(f"{app}", last_load_db.read_text())
            self.assertEqual((opt_dir / "demo").readlink(), app)
            self.assertTrue((remote_cas / "images/refs/profiles/demo.cfs").is_symlink())

            # Without NIX_INITOS_REMOTE_CAS override, push defaults remote CAS to /nix/var/cfs.
            trace.write_text("")
            no_rcas_env = {k: v for k, v in env.items() if k != "NIX_INITOS_REMOTE_CAS"}
            no_rcas_env["MOCK_SKIP_PUSH_COPY"] = "1"
            # Point ssh mock out so install-cfs doesn't require real /nix/var/cfs; inspect push line only.
            default_ssh = work / "bin/ssh"
            orig_ssh = default_ssh.read_text()
            default_ssh.write_text("#!/usr/bin/env bash\nprintf 'ssh-default-cas %s\\n' \"$*\" >> \"$MOCK_TRACE\"\nexit 0\n")
            subprocess.run(["sh", str(script), "push", "host6", "demo"], cwd=work, env=no_rcas_env, check=True)
            default_ssh.write_text(orig_ssh)
            d_lines = trace.read_text().splitlines()
            self.assertTrue(
                any(" cfs push " in l and "CFS_CAS=/nix/var/cfs" in l for l in d_lines),
                d_lines,
            )

            # Test rollback transports: ssh-ng (setup-initos-host fallback) and ssh (explicit remote bin)
            no_remote_bin_env = {k: v for k, v in env.items() if k != "NIX_INITOS_REMOTE_BIN"}
            (work / "empty-home").mkdir(exist_ok=True)
            no_remote_bin_env["HOME"] = str(work / "empty-home")
            for transport, use_remote_bin in (("ssh-ng", False), ("ssh", True)):
                trace.write_text("")
                registered_file.write_text(f"{dep}\n{app}\n")
                t_env = (env if use_remote_bin else no_remote_bin_env) | {
                    "NIX_INITOS_TRANSPORT": transport
                }
                subprocess.run(
                    ["sh", str(script), "push", "host6", "demo"],
                    cwd=work,
                    env=t_env,
                    check=True,
                )
                t_lines = trace.read_text().splitlines()
                self.assertIn(f"nix copy --to {transport}://host6?remote-store=local {app}", t_lines)
                if use_remote_bin:
                    self.assertIn(f"nix build --store local --offline -o {opt_dir}/demo {app}", t_lines)
                else:
                    self.assertIn(f"setup-initos-host install demo {app}", t_lines)
                self.assertFalse(any(" cfs " in l or "cfs-sync" in l or "composefs-sync" in l for l in t_lines), t_lines)

            # Invalid transport and install modes exit 2.
            for key, bad in (("NIX_INITOS_TRANSPORT", "bogus"), ("NIX_INITOS_INSTALL", "bogus")):
                res = subprocess.run(
                    ["sh", str(script), "push", "host6", "demo"],
                    cwd=work,
                    env=env | {key: bad},
                    capture_output=True,
                    text=True,
                )
                self.assertEqual(res.returncode, 2)

    def test_mount_mode_upgrade_signing_insecure_and_bind(self):
        script = REPO / "sidecar/bin/nix-initos"
        with tempfile.TemporaryDirectory(prefix="nix-initos-mnt.", dir=TMP_ROOT) as td:
            work = Path(td)
            (
                _,
                env,
                trace,
                store_dir,
                _,
                remote_cas,
                mount_base,
                opt_dir,
                closure_file,
                next_digest,
                _,
                _,
            ) = self._setup_mock_env(work)

            sign_dir = work / "sign"
            sign_dir.mkdir()
            subprocess.run(
                [
                    "openssl",
                    "req",
                    "-new",
                    "-x509",
                    "-newkey",
                    "rsa:2048",
                    "-nodes",
                    "-days",
                    "1",
                    "-subj",
                    "/CN=test-db/",
                    "-keyout",
                    str(sign_dir / "db.key"),
                    "-out",
                    str(sign_dir / "db.crt"),
                ],
                check=True,
                capture_output=True,
            )

            pkg1 = store_dir / ("c" * 32 + "-pkg-v1")
            pkg2 = store_dir / ("d" * 32 + "-pkg-v2")
            pkg1.mkdir()
            pkg2.mkdir()
            (work / "target/profile").mkdir(parents=True)
            (work / "target/profile/app").symlink_to(pkg1)
            closure_file.write_text(f"{pkg1}\n")
            d1 = "a" * 64
            next_digest.write_text(d1)

            mount_env = env | {
                "NIX_INITOS_INSTALL": "mount",
                "NIX_INITOS_SIGN_DIR": str(sign_dir),
            }
            subprocess.run(["sh", str(script), "push", "host6", "app"], cwd=work, env=mount_env, check=True)
            lines = trace.read_text().splitlines()
            self.assertTrue(any(" cfs sign " in l for l in lines), lines)
            sync_line = [l for l in lines if " cfs push " in l][0]
            self.assertNotIn("--require-verity", sync_line)
            self.assertNotIn("--unverified", sync_line)
            self.assertNotIn("--verify-db", sync_line)
            self.assertTrue(any(l.startswith("initos verify ") for l in lines), lines)
            mnt_line = [l for l in lines if " cfs mount " in l][0]
            self.assertIn(f"CFS_CAS={remote_cas} cfs mount profiles/app.cfs", mnt_line)
            v1_dir = mount_base / f"app-{d1[:12]}"
            self.assertEqual((opt_dir / "app").readlink(), v1_dir / pkg1.name)
            sigs = list((remote_cas / "images/refs/profiles").glob("app.cfs.*.sig"))
            self.assertEqual(len(sigs), 1)

            # Upgrade to v2 with NIX_INITOS_INSECURE=1 + existing directory bind target.
            trace.write_text("")
            (opt_dir / "bindapp").mkdir(parents=True)
            (work / "target/profile/bindapp").symlink_to(pkg2)
            closure_file.write_text(f"{pkg2}\n")
            d2 = "b" * 64
            next_digest.write_text(d2)
            subprocess.run(
                ["sh", str(script), "push", "host6", "bindapp"],
                cwd=work,
                env=env | {"NIX_INITOS_INSTALL": "mount", "NIX_INITOS_INSECURE": "1"},
                check=True,
            )
            b_lines = trace.read_text().splitlines()
            b_sync = [l for l in b_lines if " cfs push " in l][0]
            self.assertIn("--unverified", b_sync)
            self.assertNotIn("--verify-db", b_sync)
            b_mnt = [l for l in b_lines if " cfs mount " in l][0]
            self.assertIn(f"CFS_CAS={remote_cas} cfs mount --unverified profiles/bindapp.cfs", b_mnt)
            self.assertTrue(any(l.startswith("mount --bind ") for l in b_lines), b_lines)

            # Upgrade `app` from v1 to v2: unmounts and removes idle v1 dir.
            trace.write_text("")
            (work / "target/profile/app").unlink()
            (work / "target/profile/app").symlink_to(pkg2)
            closure_file.write_text(f"{pkg2}\n")
            next_digest.write_text(d2)
            subprocess.run(["sh", str(script), "push", "host6", "app"], cwd=work, env=mount_env, check=True)
            u_lines = trace.read_text().splitlines()
            self.assertTrue(any(l.endswith(f"cfs umount {v1_dir}") for l in u_lines), u_lines)
            self.assertFalse(v1_dir.exists())
            v2_dir = mount_base / f"app-{d2[:12]}"
            self.assertEqual((opt_dir / "app").readlink(), v2_dir / pkg2.name)


if __name__ == "__main__":
    if "--list" in sys.argv[1:]:
        print("distro_setup: HostAccountPolicyTest HostSetupTest OpenglDriverInstallTest ThinLauncherTest NixInitosTest")
    else:
        unittest.main()
