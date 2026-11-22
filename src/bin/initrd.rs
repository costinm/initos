//! Fixed boot entrypoint. Kernel init arguments are not CLI subcommands.
fn main() {
    if let Err(error) = initos::boot::cmd_boot() {
        eprintln!("initos-initrd: {error}");
        std::process::exit(1);
    }
}
