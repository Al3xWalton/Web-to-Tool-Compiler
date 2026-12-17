//! The fake app the example tool `demo` talks to, so `demo` can be run for
//! real from a terminal:
//!
//! ```text
//! cargo run --example fake-app            # http://127.0.0.1:8765
//! cargo run --example fake-app -- 9000    # another port
//! ```
//!
//! Sign in with any name on `/login`. It listens on 127.0.0.1 only and has no
//! real account behind it.

#[path = "../tests/support/fake_app.rs"]
mod fake_app;

fn main() -> std::process::ExitCode {
    let port = match std::env::args().nth(1) {
        None => 8765,
        Some(arg) => match arg.parse::<u16>() {
            Ok(port) => port,
            Err(_) => {
                eprintln!("fake-app: the port must be a number, e.g. `fake-app 8765`");
                return std::process::ExitCode::FAILURE;
            }
        },
    };
    let app = match fake_app::FakeApp::start(port) {
        Ok(app) => app,
        Err(e) => {
            eprintln!("fake-app: could not listen on 127.0.0.1:{port}: {e}");
            return std::process::ExitCode::FAILURE;
        }
    };
    println!("fake app on {} (Ctrl-C to stop)", app.url());
    loop {
        std::thread::sleep(std::time::Duration::from_secs(3600));
    }
}
