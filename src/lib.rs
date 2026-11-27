#![cfg_attr(target_os = "uefi", no_std)]

#[cfg(not(target_os = "uefi"))]
pub mod boot;
#[cfg(not(target_os = "uefi"))]
pub(crate) mod boot_log;
#[cfg(not(target_os = "uefi"))]
pub mod cmd;
#[cfg(not(target_os = "uefi"))]
pub mod efi;
#[cfg(not(target_os = "uefi"))]
pub mod fscrypt;
#[cfg(not(target_os = "uefi"))]
pub mod login;
#[cfg(not(target_os = "uefi"))]
pub mod mount;
#[cfg(not(target_os = "uefi"))]
pub mod nixos_boot;
#[cfg(not(target_os = "uefi"))]
pub mod state;
#[cfg(not(target_os = "uefi"))]
pub mod tpm2;
#[cfg(not(target_os = "uefi"))]
pub mod verify;
#[cfg(not(target_os = "uefi"))]
pub mod verity;

/// Print boot diagnostics to stderr and mirror them into `boot_log` (no-op
/// unless PID 1 boot logging is enabled). Never pass authentication input.
#[cfg(not(target_os = "uefi"))]
#[macro_export]
macro_rules! boot_eprintln {
    ($($arg:tt)*) => {{
        std::eprintln!($($arg)*);
        $crate::boot_log::record(format_args!($($arg)*));
    }};
}
