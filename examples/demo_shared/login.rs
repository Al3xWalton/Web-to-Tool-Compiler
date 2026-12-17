//! What `auth login` asks the kit's sign-in to do for the demo app.

use w2t_kit::error::{Error, Result};
use w2t_kit::signin::{Capture, SignIn, SignedIn};

use super::api::{COOKIE_NAME, TOOL};

/// The host of `base` without a port, e.g. `127.0.0.1`.
fn host_of(base: &str) -> Result<&str> {
    let authority = base
        .split_once("://")
        .map(|(_, rest)| rest.split('/').next().unwrap_or_default())
        .unwrap_or_default();
    let host = authority.split(':').next().unwrap_or_default();
    if host.is_empty() {
        return Err(Error::Input(
            "DEMO_URL must look like http://127.0.0.1:8765".into(),
        ));
    }
    Ok(host)
}

/// The sign-in for the app at `base`: open `/login`; the user is in once
/// `/notes` shows `#notes` and the cookie `demo_sid` exists; keep the cookies
/// Chrome would send to the app.
///
/// # Errors
/// [`Error::Input`] if `base` has no host.
pub fn sign_in(base: &str) -> Result<SignIn> {
    let base = base.trim_end_matches('/');
    let host = host_of(base)?;
    Ok(SignIn::new(
        TOOL,
        format!("{base}/login"),
        SignedIn::new()
            .page_past_sign_in(host, &["/login"], "#notes")
            .cookies_present(base, &[COOKIE_NAME]),
        Capture {
            cookie_urls: vec![base.to_owned()],
            storage: vec![],
        },
    ))
}
