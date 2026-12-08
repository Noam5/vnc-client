use clap::Parser;
use vnc_client::{app, cli::Args, shortcuts};

fn main() {
    // The shortcut block is desktop-wide: clear anything a crashed run left.
    shortcuts::release_all();
    shortcuts::install_crash_guards();
    #[cfg(debug_assertions)]
    if let Some(path) = std::env::var_os("VNC_CLIENT_TEST_RELEASE_LOG") {
        shortcuts::test_log_line(path, "guards-installed");
    }

    #[cfg(debug_assertions)]
    {
        if std::env::var_os("VNC_CLIENT_TEST_PANIC").is_some() {
            panic!("test panic");
        }
        if std::env::var_os("VNC_CLIENT_TEST_SLEEP").is_some() {
            std::thread::sleep(std::time::Duration::from_secs(30));
        }
    }

    let code = app::main(Args::parse());
    // And on the way out, because a session may have taken it.
    shortcuts::release_all();
    std::process::exit(code);
}
