//! The end of a sign-in in the browser: it comes back to an address on this
//! device. Also the proof (PKCE) that both ends belong together.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::time::Duration;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use rand::Rng;
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;

use crate::{Error, Result};

/// Fit for addresses.
pub fn random_text(bytes: usize) -> String {
    let mut buf = vec![0u8; bytes];
    rand::rng().fill(&mut buf[..]);
    URL_SAFE_NO_PAD.encode(buf)
}

pub struct Challenge {
    pub verifier: String,
    pub challenge: String,
}

impl Challenge {
    pub fn new() -> Self {
        let verifier = random_text(32);
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        Self {
            verifier,
            challenge,
        }
    }
}

fn signed_in_page(of: &str) -> String {
    // The link opens the app, see its manifest.
    let back = match cfg!(target_os = "android") {
        true => "<a href=\"spotiplayer://open\">Return to spotiplayer</a>",
        false => "You can close this tab and return to spotiplayer.",
    };
    format!(
        "<html><head><meta name=\"viewport\" content=\"width=device-width\"></head>\
         <body><h1>Signed in to {of}.</h1><p>{back}</p></body></html>"
    )
}

/// Waits for the browser to come back from a sign-in.
pub struct Redirect<'a> {
    listener: TcpListener,
    /// Who asks the user to sign in.
    of: &'a str,
    path: &'a str,
    state: &'a str,
}

impl<'a> Redirect<'a> {
    pub fn listen(of: &'a str, port: u16, path: &'a str, state: &'a str) -> Result<Self> {
        let listener = TcpListener::bind(("127.0.0.1", port)).map_err(|e| {
            Error::SignIn(format!(
                "cannot wait for the sign-in on port {port} ({e}); \
                 is another sign-in still running?"
            ))
        })?;
        Ok(Self {
            listener,
            of,
            path,
            state,
        })
    }

    /// Serves the address until the browser delivers the code.
    pub fn code(&self, cancel: &CancellationToken) -> Result<String> {
        let of = self.of;
        self.listener.set_nonblocking(true)?;
        loop {
            if cancel.is_cancelled() {
                return Err(Error::Cancelled);
            }
            let mut stream = match self.listener.accept() {
                Ok((stream, _)) => stream,
                Err(e) if e.kind() == ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(100));
                    continue;
                }
                Err(e) => return Err(e.into()),
            };
            // Browsers open spare connections without sending anything; one bad
            // connection must not end the sign-in.
            let Ok(target) = read_request_target(&mut stream) else {
                continue;
            };
            let (path, query) = target.split_once('?').unwrap_or((&target, ""));
            if path != self.path {
                write_http_response(&mut stream, "404 Not Found", "Not found");
                continue;
            }

            let params = parse_query(query);
            if params.get("state").map(String::as_str) != Some(self.state) {
                log::warn!("state mismatch; ignoring this redirect");
                write_http_response(&mut stream, "400 Bad Request", "state mismatch");
                continue;
            }
            if let Some(error) = params.get("error") {
                write_http_response(&mut stream, "400 Bad Request", "The sign-in was refused");
                let why = params.get("error_description").unwrap_or(error);
                return Err(Error::SignIn(format!("{of} refused the sign-in: {why}")));
            }
            if let Some(code) = params.get("code") {
                write_http_response(&mut stream, "200 OK", &signed_in_page(of));
                return Ok(code.clone());
            }
            write_http_response(&mut stream, "400 Bad Request", "No authorization code");
        }
    }
}

/// Reads a GET request including its headers and returns the target.
fn read_request_target(stream: &mut TcpStream) -> std::io::Result<String> {
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    let mut reader = BufReader::new(stream.take(64 * 1024));
    let mut first = String::new();
    reader.read_line(&mut first)?;
    let mut line = String::new();
    while reader.read_line(&mut line)? > 0 && !line.trim_end().is_empty() {
        line.clear();
    }
    let mut words = first.split_whitespace();
    match (words.next(), words.next()) {
        (Some("GET"), Some(target)) => Ok(target.to_string()),
        _ => Err(ErrorKind::InvalidData.into()),
    }
}

fn parse_query(query: &str) -> HashMap<String, String> {
    let decode = |s: &str| match urlencoding::decode(s) {
        Ok(decoded) => decoded.into_owned(),
        Err(_) => s.to_string(),
    };
    query
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .map(|(k, v)| (decode(k), decode(v)))
        .collect()
}

fn write_http_response(stream: &mut TcpStream, status: &str, html: &str) {
    let _ = write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{html}",
        html.len()
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(port: u16, target: &str) -> String {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        write!(stream, "GET {target} HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        response
    }

    #[test]
    fn accepts_only_the_matching_redirect() {
        let waiting = Redirect::listen("Test", 0, "/login", "good").unwrap();
        let port = waiting.listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || waiting.code(&CancellationToken::new()));
        assert!(request(port, "/favicon.ico").contains("404"));
        assert!(request(port, "/login?code=evil&state=bad").contains("400"));
        assert!(request(port, "/login?code=a%2Fb&state=good").contains("200 OK"));
        assert_eq!(server.join().unwrap().unwrap(), "a/b");
    }

    #[test]
    fn waiting_can_be_cancelled() {
        let waiting = Redirect::listen("Test", 0, "/login", "s").unwrap();
        let cancel = CancellationToken::new();
        cancel.cancel();
        assert!(matches!(waiting.code(&cancel), Err(Error::Cancelled)));
    }
}
