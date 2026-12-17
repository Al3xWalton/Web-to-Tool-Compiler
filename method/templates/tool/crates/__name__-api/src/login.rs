//! What `auth login` asks the kit's sign-in to do for __App__.

use w2t_kit::error::{Error, Result};
use w2t_kit::signin::{Capture, SignIn, SignedIn};

use crate::TOOL;

/// The host of `base` without a port, e.g. `127.0.0.1`.
fn host_of(base: &str) -> Result<&str> {
    let authority = base
        .split_once("://")
        .map(|(_, rest)| rest.split('/').next().unwrap_or_default())
        .unwrap_or_default();
    let host = authority.split(':').next().unwrap_or_default();
    if host.is_empty() {
        return Err(Error::Input(
            "The app's URL must look like https://app.example.com".into(),
        ));
    }
    Ok(host)
}

/// The sign-in for the app at `base`: open the sign-in page; the user is in
/// once a signed-in page shows its marker; keep every cookie Chrome would
/// send to the app.
///
/// # Errors
/// [`Error::Input`] if `base` has no host.
pub fn sign_in(base: &str) -> Result<SignIn> {
    let base = base.trim_end_matches('/');
    let host = host_of(base)?;
    Ok(SignIn::new(
        TOOL,
        // FILL: the page that starts the sign-in.
        format!("{base}/login"),
        SignedIn::new()
            // FILL: the paths that mean "still signing in" (the page must be
            // past all of them), and a CSS selector that exists only once
            // signed in (method/investigate.md, "The signed-in selector").
            .page_past_sign_in(host, &["/login"], "FILL-css-selector"),
        // TOKEN APP (the index says a header's value comes from storage
        // `...-accesstoken-...`) signs in by storage, with no selector:
        //
        //     let access = StorageMatch::session(base, &["-accesstoken-"]);
        //     let refresh = StorageMatch::session(base, &["-refreshtoken-"]);
        //     SignedIn::new().storage_match(access.clone())
        //     ...
        //     Capture { storage_matches: vec![access, refresh], ..Capture::default() }
        //
        // (`StorageMatch::local` for localStorage; `base` is the origin that
        // owns the storage. Replace `.page_past_sign_in(..)` and `cookie_urls`
        // with these, and use the same matches in `session_from_capture`.)
        Capture {
            // FILL: the URLs whose cookies to keep: every cookie Chrome would
            // send to them is copied, so list the app's base URL, plus its API
            // origin if that differs, and nothing else. Add any local/session
            // storage keys the app's API needs (`StorageKey::local(..)`).
            cookie_urls: vec![base.to_owned()],
            ..Capture::default()
        },
    ))
}

#[cfg(test)]
mod tests {
    use w2t_kit::signin::Check;

    use super::*;

    #[test]
    fn the_spec_names_the_page_and_capture() {
        let spec = sign_in("http://127.0.0.1:8765/").expect("a good URL");
        assert_eq!(spec.tool, TOOL);
        assert_eq!(spec.start_url, "http://127.0.0.1:8765/login");
        assert!(matches!(
            spec.signed_in.checks(),
            [Check::PageReached { host, .. }] if host == "127.0.0.1"
        ));
        assert_eq!(spec.capture.cookie_urls, ["http://127.0.0.1:8765"]);
        assert!(sign_in("not a url").is_err());
    }
}
