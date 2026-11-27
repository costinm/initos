//! Safe entrypoint checks: invalid login arguments must fail before opening
//! /dev/console, with neither administrative nor boot dispatch.
use std::process::Command;

#[test]
fn login_rejects_non_login_commands_before_console_access() {
    for args in [
        vec!["boot"],
        vec!["decrypt"],
        vec!["--user"],
        vec!["--user", "--root"],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_initos-login"))
            .args(args)
            .output()
            .unwrap();
        assert!(!output.status.success());
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(stderr.starts_with("initos-login: console-login:"), "{stderr}");
        assert!(!stderr.contains("boot start"), "{stderr}");
        assert!(!stderr.contains("Unlock password"), "{stderr}");
    }
}
