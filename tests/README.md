# InitOS Test Suite

Run everything through the single tiered driver [`tests/run.sh`](file:///ws/initos/tests/run.sh):

```sh
./tests/run.sh --list       # list every suite and sub-case
./tests/run.sh              # default: unit + offline + package (NO QEMU)
./tests/run.sh offline      # pure offline checks (CI pre-kernel gate)
./tests/run.sh qemu-kernel  # fast direct-kernel VM checks (8 boots, NOT E2E)
./tests/run.sh qemu-e2e     # full UEFI Secure Boot + TPM + GPT + OCI E2E (7 boots)
./tests/run.sh all          # every tier including QEMU
```

## Tier Boundaries

| Directory / Entry | Runs QEMU? | Full E2E? | What It Owns |
| :--- | :--- | :--- | :--- |
| `src/**/*.rs`, `tests/*.rs` (`unit`) | No | No | Rust crates, UEFI compilation, `cli_age`, `verify_test`, `binary_split`, `tpm2_tests` (`--ignored` needs swtpm/root) |
| `tests/offline/` (`offline`) | **No** | No | Pure host/mocked checks (`bash -n`, CLI validation, mocks) with no Nix builds, namespaces, or QEMU |
| `tests/package/` (`package`) | **No** | No | Real Nix packages (`initos-signer`, `host-tools`, `bwrap`, `ssh-mesh`), `bwrap`/`unshare` sandboxes, NixOS module eval |
| `tests/qemu/kernel.py` (`qemu-kernel`) | **Yes** | **No** | Fast direct-kernel targeted checks (8 boots: no OVMF, no TPM, no full installer GPT partition sequence) |
| `tests/qemu/e2e.sh` (`qemu-e2e`) | **Yes** | **Yes** | Full UEFI Secure Boot (`OVMF.fd`) + `swtpm` TPM2 + GPT ESP `101`/`102` + OCI upgrade + SSH & locked-state recovery (7 boots; 5 with `ROOT_MENU_TEST=0`) |

## Suite Ownership Index

### `tests/offline/` (NO QEMU, NO Nix builds, NO root/namespaces)
- `installer.sh` — `sidecar/bin/initos-installer` CLI, BusyBox applet safety, `install-config`, raw GPT disk creation, mock STATE state machine (`cli`, `busybox`, `config`, `raw`, `state`)
- `host_updater.sh` — `sidecar/bin/setup-initos-host` slot guards/paths, trial reboot guards, `rsync`/signature gates, OCI layer tar hardening & quarantine, scheduled/two-stage updates
- `oci_packaging.sh` — `sidecar/bin/initos-oci` offline CAS `slot.links`, `pack` prerequisites, retired GC check, signing key guards, `serve` args
- `signing_and_images.sh` — `scripts/build.sh` staging (`initrd`, `composefs`, `nix-composefs`), C vs Rust `cfsctl` compatibility, `sign.sh` module cache/sigs, firmware Zstd/CAS, `initos encrypt` compat
- `distro_setup.py` — `setup-deb` IDs (`AccountIdsTest`), `initos-boot-hook` (`HostSetupTest`), `setup-nixos` + `setup-deb` + thin launcher (`OfflineDistroSetupTest`), identity reapply (`NixosReapplyTest`)
- `nixos_push.sh` — `setup-nixos` local `/etc` allowlist, daemon push, batching & validity probes
- `mesh_and_console.sh` — `init-console.toml` / `init-host-hook.toml` policy, `systemd-analyze` verification of `mesh-init.service`, sidecar default staging
- `qemu_harness.sh` — Host-side unit tests for `tests/qemu/e2e.sh` log smoke & fixture selection and `tests/qemu/lib/build-fixture.sh` STATE staging (**does not boot QEMU**)

### `tests/package/` (NO QEMU; real Nix outputs / sandboxes / Nix eval)
- `signer_artifacts.sh` — Static `/init` split (`binary_package`), signer vs packer key boundary (`signing_boundary`), signer EROFS vs `initos-host-tools` (`update_package`), `initos-bwrap` staging (`workload_tools`), pinned `ssh-mesh` defaults (`mesh_slot_default`)
- `sign_sandbox.sh` — Real hermetic `bwrap` execution of `sign.sh sign_init` and `sign.sh sign-boot`
- `oci_flow.sh` — Real loopback `crane` + `regctl` + `umoci` + `mkcomposefs` + `fsverity` + `initos-oci` release/delta/publish/prepare flow
- `oci_registry.py` — Real `regctl` two-stage OCI copy (`two_stage_oci`) and real `mesh-init` `initos-registry.service` lifecycle (`registry_service`)
- `mesh_runtime.sh` — Real `unshare` + PTY console tests for packaged `mesh-init` in standalone & `/mnt/initos` nested roots (`layered_package`) and `bwrap` BusyBox `cp -a` behavior (`init_install_copy`)
- `nixos_eval.sh` — Real Nix evaluation of `examples/etc/nixos/configuration.nix` via `tests/package/nix/{account_ids,nixos_base}.nix` + `systemd-analyze`, and `setup-nixos` install-root (`account_ids`, `mesh_unit`, `install_root`)

### `tests/qemu/` (Everything that boots QEMU)
- `e2e.sh` — Full UEFI + TPM + GPT E2E suite (7 boots):
  - Boot 1: `firstboot` + TPM provisioning + OCI `upgrade 102` + `activate`
  - Boot 2: activated slot `102` (`BootNext=0102`) + `mesh-init` SSH & UID 1000 console (`lib/rescue_auth.py`)
  - Boot 3–4 (optional, `ROOT_MENU_TEST=1`): root menu `ROOT101` timeout + interactive `ROOTA` selection (`#!/mnt/initos/opt/busybox/bin/sh`)
  - Boot 5: locked STATE (no TPM) + 3 wrong passwords -> verified local rescue (`lib/local_recovery.py`)
  - Boot 6: unattended password budget expiry -> verified local rescue (`lib/local_recovery.py`)
  - Boot 7: `untrusted_rescue` with unsigned sidecar failing closed
- `kernel.py` — Fast direct-kernel targeted VM suite (8 boots, **not E2E**):
  `login-policy`, `firmware-zstd`, `dev-unlock-and-binary-split`, `secure-refuse-fallback`, `unknown-efi-refuse-fallback`, `distro-erofs-handoff`, `distro-no-init`, `missing-sidecar`
- `lib/` — `build-fixture.sh`, `rescue_auth.py`, `local_recovery.py`

### Shared Helpers & Fixtures
- `tests/lib/harness.sh` — Sub-case runner, `INITOS_ROOT`, per-case `WORK` temp dir under `target/tmp`
- `tests/lib/busybox.sh` — Static BusyBox resolver
- `tests/fixtures/efi/` — Mock efivarfs fixtures used by `src/efi.rs` unit tests
