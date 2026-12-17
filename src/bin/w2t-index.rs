//! `w2t-index <URL> --out <DIR>`: opens a visible Chrome on an app. The user
//! only signs in; the indexer then follows the app's links by itself, records
//! the requests the pages make, and writes `index.json` and `index.md` (URL
//! patterns and JSON layouts, never values).

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use clap::Parser;
use w2t_kit::cli;
use w2t_kit::error::Error;
use w2t_kit::index::crawl::{DEFAULT_MAX_PAGES, MAX_PAGES_CAP};
use w2t_kit::index::{self, Options};

/// What the user is told once Chrome is open (the flow already said so).
const GUIDE: &str = "Sign in, then leave the window alone: w2t-index explores \
the app by itself and says when it has finished. Opening a page counts as viewing it: \
the app may mark items read or log the visit. \
While Chrome is open, other programs on this computer can reach it; close it when done.";

/// What the user is told with `--no-crawl`.
const GUIDE_MANUAL: &str = "Sign in, then visit the pages the tool should read; \
open an item or two of each kind. Close the Chrome window when you're done. \
While Chrome is open, other programs on this computer can reach it; close it when done.";

/// Index an app's API: sign in, and w2t-index follows the app's links and
/// records what its pages request.
#[derive(Debug, Parser)]
#[command(name = "w2t-index", version)]
struct Args {
    /// The app's address, where Chrome opens.
    url: String,
    /// The folder to write index.json and index.md into.
    #[arg(long)]
    out: PathBuf,
    /// Not needed any more, and ignored: JSON is recorded from every origin
    /// the app's pages call (repeatable, kept so old commands still run).
    #[arg(long = "origin", hide_default_value = true)]
    origins: Vec<String>,
    /// A path prefix of a sign-in page (repeatable; default /login). Paths with
    /// a segment such as login, sso, saml, oauth, auth or x_auth count anyway.
    #[arg(long = "sign-in-path")]
    sign_in_paths: Vec<String>,
    /// Stop on its own after this many minutes.
    #[arg(long, default_value_t = 30, value_parser = clap::value_parser!(u64).range(1..=240))]
    minutes: u64,
    /// Give up if no signed-in page is seen within this many minutes (default
    /// 10, at most --minutes).
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..=240))]
    sign_in_minutes: Option<u64>,
    /// After exploring, keep the window open so you can click what sits behind
    /// buttons; close the window to finish.
    #[arg(long, conflicts_with = "no_crawl")]
    keep_open: bool,
    /// Don't explore: you browse the app yourself and close the window.
    #[arg(long)]
    no_crawl: bool,
    /// The most pages to explore.
    #[arg(long, default_value_t = DEFAULT_MAX_PAGES as u64, value_parser = clap::value_parser!(u64).range(1..=MAX_PAGES_CAP as u64))]
    max_pages: u64,
}

impl Args {
    /// `--sign-in-minutes` may not be longer than the whole run.
    fn check(&self) -> Result<(), String> {
        match self.sign_in_minutes {
            Some(n) if n > self.minutes => Err(format!(
                "--sign-in-minutes ({n}) can't be more than --minutes ({})",
                self.minutes
            )),
            _ => Ok(()),
        }
    }

    fn options(self) -> Options {
        let mut options = Options::new(self.url, self.out);
        // `--origin` is accepted and ignored: the API's origin is found from
        // what the pages call.
        let _ = self.origins;
        if !self.sign_in_paths.is_empty() {
            options.sign_in_paths = self.sign_in_paths;
        }
        options.timeout = Duration::from_secs(self.minutes * 60);
        options.sign_in_wait =
            Duration::from_secs(self.sign_in_minutes.unwrap_or(10).min(self.minutes) * 60);
        options.crawl = !self.no_crawl;
        options.keep_open = self.keep_open;
        options.max_pages = usize::try_from(self.max_pages).unwrap_or(MAX_PAGES_CAP);
        options
    }
}

fn main() -> ExitCode {
    let args = Args::parse();
    if let Err(message) = args.check() {
        eprintln!("error: {message}");
        return ExitCode::from(2);
    }
    let out = args.out.clone();
    let guide = if args.no_crawl { GUIDE_MANUAL } else { GUIDE };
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
            cli::progress(guide);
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
            if let Some(crawl) = &summary.crawl {
                println!(
                    "Explored {} pages ({} kinds); stopped because {}.",
                    crawl.pages_visited,
                    crawl.kinds,
                    crawl.stopped_because.words()
                );
            }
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
        assert_eq!(o.sign_in_wait, Duration::from_secs(10 * 60));
        assert!(!o.headless);
        assert!(o.crawl);
        assert!(!o.keep_open);
        assert_eq!(o.max_pages, 150);
    }

    #[test]
    fn crawl_flags() {
        let o = parse(&["http://a.example/", "--out", "ev", "--keep-open"])
            .unwrap()
            .options();
        assert!(o.crawl && o.keep_open);
        let o = parse(&["http://a.example/", "--out", "ev", "--no-crawl"])
            .unwrap()
            .options();
        assert!(!o.crawl && !o.keep_open);
        let o = parse(&["http://a.example/", "--out", "ev", "--max-pages", "500"])
            .unwrap()
            .options();
        assert_eq!(o.max_pages, 500);
        // Keeping the window open after exploring makes no sense without it.
        assert!(
            parse(&[
                "http://a.example/",
                "--out",
                "ev",
                "--keep-open",
                "--no-crawl"
            ])
            .is_err()
        );
    }

    #[test]
    fn max_pages_is_bounded() {
        let at = |n: &str| parse(&["http://a.example/", "--out", "ev", "--max-pages", n]);
        assert!(at("0").is_err());
        assert!(at("1").is_ok());
        assert!(at("500").is_ok());
        assert!(at("501").is_err());
        assert!(at("x").is_err());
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
        assert!(o.origins.is_empty(), "--origin is accepted and ignored");
        assert_eq!(o.sign_in_paths, vec!["/signin", "/sso"]);
        assert_eq!(o.timeout, Duration::from_secs(300));
        assert_eq!(
            o.sign_in_wait,
            Duration::from_secs(300),
            "capped by the run"
        );
    }

    #[test]
    fn sign_in_minutes_is_bounded_by_the_run() {
        let ok = parse(&[
            "http://a.example/",
            "--out",
            "ev",
            "--sign-in-minutes",
            "20",
        ])
        .unwrap();
        assert!(ok.check().is_ok());
        assert_eq!(ok.options().sign_in_wait, Duration::from_secs(1200));
        let long = parse(&[
            "http://a.example/",
            "--out",
            "ev",
            "--minutes",
            "5",
            "--sign-in-minutes",
            "6",
        ])
        .unwrap();
        assert!(long.check().is_err());
        assert!(parse(&["http://a.example/", "--out", "ev", "--sign-in-minutes", "0"]).is_err());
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
    fn the_start_message_says_only_sign_in_and_warns_that_chrome_is_reachable() {
        for guide in [GUIDE, GUIDE_MANUAL] {
            assert!(guide.contains("other programs on this computer can reach it"));
        }
        assert!(GUIDE.contains("Sign in, then leave the window alone"));
        assert!(GUIDE.contains("says when it has finished"));
        assert!(GUIDE.contains("Opening a page counts as viewing it"));
    }
}
