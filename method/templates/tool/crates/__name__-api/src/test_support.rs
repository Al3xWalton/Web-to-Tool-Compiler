//! Test helpers shared by the api crate's tests: an app on localhost that
//! answers raw HTTP, and the replies it sends.

use std::sync::{Arc, Mutex};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// The requests an app has seen, each as its text up to the blank line.
pub type Seen = Arc<Mutex<Vec<String>>>;

/// A raw HTTP reply: `status`, extra header lines, and `body`.
pub fn reply(status: &str, headers: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\ncontent-length: {}\r\nconnection: close\r\n{headers}\r\n{body}",
        body.len()
    )
}

/// A reply with a JSON body.
pub fn json(status: &str, extra: &str, body: &str) -> String {
    reply(
        status,
        &format!("content-type: application/json\r\n{extra}"),
        body,
    )
}

/// An app on localhost. `answer(n, base, request)` gives the raw reply to
/// the `n`th request (from 0); `base` is the app's own URL. It reads each
/// request whole (headers and body), not with one `read`, which can
/// return half a request.
pub async fn app<F>(answer: F) -> std::io::Result<(String, Seen)>
where
    F: Fn(usize, &str, &str) -> String + Send + Sync + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}", listener.local_addr()?);
    let seen = Seen::default();
    let (base, log) = (url.clone(), Arc::clone(&seen));
    let answer = Arc::new(answer);
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let (base, log, answer) = (base.clone(), Arc::clone(&log), Arc::clone(&answer));
            tokio::spawn(async move {
                let mut data = Vec::new();
                let mut buf = [0u8; 2048];
                while !data.windows(4).any(|w| w == b"\r\n\r\n") {
                    match socket.read(&mut buf).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => data.extend_from_slice(&buf[..n]),
                    }
                }
                // A POST's body follows the blank line: read all of it too.
                let head = data
                    .windows(4)
                    .position(|w| w == b"\r\n\r\n")
                    .map_or(0, |p| p + 4);
                let want = String::from_utf8_lossy(&data[..head])
                    .to_ascii_lowercase()
                    .lines()
                    .find_map(|l| {
                        l.strip_prefix("content-length:")?
                            .trim()
                            .parse::<usize>()
                            .ok()
                    })
                    .unwrap_or(0);
                while data.len() < head + want {
                    match socket.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => data.extend_from_slice(&buf[..n]),
                    }
                }
                let request = String::from_utf8_lossy(&data).into_owned();
                let n = match log.lock() {
                    Ok(mut seen) => {
                        seen.push(request.clone());
                        seen.len() - 1
                    }
                    Err(_) => return,
                };
                let _ = socket
                    .write_all(answer(n, &base, &request).as_bytes())
                    .await;
            });
        }
    });
    Ok((url, seen))
}
