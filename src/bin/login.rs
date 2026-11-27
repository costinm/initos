//! Post-mount authenticated console; no boot or administration dispatch.
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if std::process::id() == 1 {
        // Keep PID 1 alive across EOF, authentication errors and shell exit.
        // Children re-enter the same authenticator, never a bare shell.
        recovery_pid1(&args);
    }
    if let Err(error) = initos::login::console_login_args(&args) {
        eprintln!("initos-login: {error}");
        std::process::exit(1);
    }
}

fn recovery_pid1(args: &[String]) -> ! {
    use std::os::fd::AsRawFd;
    use std::os::unix::process::CommandExt;
    loop {
        if !args.is_empty() {
            eprintln!("initos-login: recovery PID 1 accepts no arguments");
        } else {
            let mut login = std::process::Command::new("/opt/initos/bin/initos-login");
            unsafe {
                login.pre_exec(|| {
                    if libc::setsid() < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    let console = std::fs::OpenOptions::new()
                        .read(true).write(true).open("/dev/console")?;
                    if libc::ioctl(console.as_raw_fd(), libc::TIOCSCTTY, 0) < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
            match login.spawn() {
                Ok(child) => loop {
                    let mut status = 0;
                    // PID 1 also owns/reaps orphaned grandchildren.
                    let pid = unsafe { libc::waitpid(-1, &mut status, 0) };
                    if pid == child.id() as libc::pid_t {
                        break;
                    }
                    if pid < 0 && std::io::Error::last_os_error().kind()
                        != std::io::ErrorKind::Interrupted
                    {
                        break;
                    }
                },
                Err(error) => eprintln!("initos-login: cannot start recovery login: {error}"),
            }
        }
        std::thread::sleep(std::time::Duration::from_secs(2));
    }
}
