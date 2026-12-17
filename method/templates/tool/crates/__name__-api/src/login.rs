//! What `auth login` asks the kit's sign-in to do for __App__.

use w2t_kit::error::{Error, Result};
use w2t_kit::signin::{Capture, SignIn, SignedIn};

use crate::{COOKIE_NAME, TOOL};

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
/// once a signed-in page shows its marker and the session cookie exists;
/// keep the cookies Chrome would send to the app.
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
            // signed in. A cookie name or a storage key can stand in for it.
            .page_past_sign_in(host, &["/login"], "FILL-css-selector")
            .cookies_present(base, &[COOKIE_NAME]),
        Capture {
            // FILL: the URLs whose cookies to keep, and any local/session
            // storage keys the app's API needs (`StorageKey::local(..)`).
            cookie_urls: vec![base.to_owned()],
            storage: vec![],
        },
    ))
}

#[cfg(test)]
mod tests {
    use w2t_kit::signin::Check;

    use super::*;

    #[test]
    fn the_spec_names_the_page_cookie_and_capture() {
        let spec = sign_in("http://127.0.0.1:8765/").expect("a good URL");
        assert_eq!(spec.tool, TOOL);
        assert_eq!(spec.start_url, "http://127.0.0.1:8765/login");
        assert!(spec.signed_in.checks().contains(&Check::CookiesPresent {
            url: "http://127.0.0.1:8765".into(),
            names: vec![COOKIE_NAME.into()],
        }));
        assert_eq!(spec.capture.cookie_urls, ["http://127.0.0.1:8765"]);
        assert!(sign_in("not a url").is_err());
    }
}
