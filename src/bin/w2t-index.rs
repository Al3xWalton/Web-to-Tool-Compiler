//! `w2t-index <URL> --out <DIR>`: opens a visible Chrome on an app, records
//! the requests the app's own pages make while the user browses, and writes
//! `index.json` and `index.md` (URL patterns and JSON layouts, never values).

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use clap::Parser;
use w2t_kit::cli;
use w2t_kit::error::Error;
use w2t_kit::index::{self, Options};

/// What the user is told once Chrome is open.
const GUIDE: &str = "Chrome is open. Sign in, then visit the pages the tool should read; \
open an item or two of each kind. Close the Chrome window when you're done. \
While Chrome is open, other programs on this computer can reach it; close it when done.";

/// Record what an app's pages request, to index its API.
#[derive(Debug, Parser)]
#[command(name = "w2t-index", version)]
struct Args {
    /// The app's address, where Chrome opens.
    url: String,
    /// The folder to write index.json and index.md into.
    #[arg(long)]
    out: PathBuf,
    /// Another origin that belongs to the app (repeatable).
    #[arg(long = "origin")]
    origins: Vec<String>,
    /// A path prefix of a sign-in page (repeatable; default /login).
    #[arg(long = "sign-in-path")]
    sign_in_paths: Vec<String>,
    /// Stop on its own after this many minutes.
    #[arg(long, default_value_t = 30, value_parser = clap::value_parser!(u64).range(1..=240))]
    minutes: u64,
}

impl Args {
    fn options(self) -> Options {
        let mut options = Options::new(self.url, self.out);
        options.origins = self.origins;
        if !self.sign_in_paths.is_empty() {
            options.sign_in_paths = self.sign_in_paths;
        }
        options.timeout = Duration::from_secs(self.minutes * 60);
        options
    }
}

fn main() -> ExitCode {
    let args = Args::parse();
    let out = args.out.clone();
    let options = args.options();
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(e) => {
            let error = Error::Index {
                reason: format!("The async runtime could not start ({e})"),
                next: "Run w2t-index again.".to_owned(),
            };
            return fail(&error);
        }
    };
    let result = runtime.block_on(index::run(&options, |line| {
        cli::progress(line);
        if line == "Chrome is open." {
            cli::progress(GUIDE);
        }
    }));
    match result {
        Ok(summary) => {
            println!(
                "Wrote {dir}/index.json and index.md: {} endpoints from {} pages.",
                summary.endpoints,
                summary.pages,
                dir = out.display()
            );
            ExitCode::SUCCESS
        }
        Err(error) => fail(&error),
    }
}

fn fail(error: &Error) -> ExitCode {
    ExitCode::from(cli::report_failure(
        &mut std::io::stdout(),
        &mut std::io::stderr(),
        false,
        "w2t-index",
        error,
    ))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)] // tests may panic; the crate denies it elsewhere
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Args, clap::Error> {
        Args::try_parse_from(std::iter::once("w2t-index").chain(args.iter().copied()))
    }

    #[test]
    fn defaults() {
        let o = parse(&["http://127.0.0.1:1/", "--out", "ev"])
            .unwrap()
            .options();
        assert_eq!(o.start_url, "http://127.0.0.1:1/");
        assert_eq!(o.out_dir, PathBuf::from("ev"));
        assert!(o.origins.is_empty());
        assert_eq!(o.sign_in_paths, vec!["/login"]);
        assert_eq!(o.timeout, Duration::from_secs(30 * 60));
        assert!(!o.headless);
    }

    #[test]
    fn repeated_flags_and_minutes() {
        let o = parse(&[
            "http://a.example/",
            "--out",
            "ev",
            "--origin",
            "http://b.example",
            "--origin",
            "http://c.example",
            "--sign-in-path",
            "/signin",
            "--sign-in-path",
            "/sso",
            "--minutes",
            "5",
        ])
        .unwrap()
        .options();
        assert_eq!(o.origins, vec!["http://b.example", "http://c.example"]);
        assert_eq!(o.sign_in_paths, vec!["/signin", "/sso"]);
        assert_eq!(o.timeout, Duration::from_secs(300));
    }

    #[test]
    fn out_and_url_are_required_and_minutes_is_bounded() {
        assert!(parse(&["http://a.example/"]).is_err());
        assert!(parse(&["--out", "ev"]).is_err());
        assert!(parse(&["http://a.example/", "--out", "ev", "--minutes", "0"]).is_err());
        assert!(parse(&["http://a.example/", "--out", "ev", "--minutes", "x"]).is_err());
        assert!(parse(&["http://a.example/", "--out", "ev", "--minutes", "240"]).is_ok());
        assert!(parse(&["http://a.example/", "--out", "ev", "--minutes", "241"]).is_err());
    }

    #[test]
    fn the_start_message_warns_that_chrome_is_reachable() {
        assert!(GUIDE.contains("other programs on this computer can reach it"));
    }
}
