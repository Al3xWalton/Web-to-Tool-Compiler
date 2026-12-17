//! What `auth login` asks the kit's sign-in to do for __App__.

use w2t_kit::error::{Error, Result};
use w2t_kit::signin::{Capture, SignIn, SignedIn};

use crate::TOOL;
use crate::client::origin_of;

/// The sign-in for the app at `app_url` (it may have a path): open the
/// sign-in page; the user is in once a signed-in page shows its marker; keep
/// every cookie Chrome would send to the app's origin. Storage belongs to an
/// origin, so a token app's `StorageMatch` uses `origin`, not the URL.
///
/// # Errors
/// [`Error::Input`] if `app_url` is not an https URL with a host.
pub fn sign_in(app_url: &str) -> Result<SignIn> {
    let base = app_url.trim_end_matches('/');
    let origin = origin_of(base)?;
    let host = reqwest::Url::parse(&origin)
        .ok()
        .and_then(|u| u.host_str().map(str::to_owned))
        .ok_or_else(|| {
            Error::Input("The app's URL must look like https://app.example.com".into())
        })?;
    let host = host.as_str();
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
        //     let access = StorageMatch::session(&origin, &["-accesstoken-"]);
        //     let refresh = StorageMatch::session(&origin, &["-refreshtoken-"]);
        //     SignedIn::new().storage_match(access.clone())
        //     ...
        //     Capture { storage_matches: vec![access, refresh], ..Capture::default() }
        //
        // (`StorageMatch::local` for localStorage; `origin` is what owns
        // the storage; the account entry, if any: `.excluding(..)`, build.md. Replace `.page_past_sign_in(..)` and `cookie_urls`
        // with these, and use the same matches in `session_from_capture`.)
        Capture {
            // FILL: the URLs whose cookies to keep: every cookie Chrome would
            // send to them is copied, so list the app's base URL, plus its API
            // origin if that differs, and nothing else. Add any local/session
            // storage keys the app's API needs (`StorageKey::local(..)`).
            cookie_urls: vec![origin],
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

    #[test]
    fn an_app_url_with_a_path_signs_in_on_its_origin() {
        let spec = sign_in("http://127.0.0.1:8765/Section/").expect("a good URL");
        assert_eq!(spec.capture.cookie_urls, ["http://127.0.0.1:8765"]);
        assert!(matches!(
            spec.signed_in.checks(),
            [Check::PageReached { host, .. }] if host == "127.0.0.1"
        ));
    }
}
