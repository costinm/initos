//! Post-mount authenticated console; no boot or administration dispatch.
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Err(error) = initos::state::console_login_args(&args) {
        eprintln!("initos-login: {error}");
        std::process::exit(1);
    }
}
