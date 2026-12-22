//! HTTPS GET through WinHTTP, the HTTP stack built into Windows.
//!
//! Using the system's own stack means no TLS library in the build, the
//! user's certificate store and proxy settings apply as they do for any other
//! Windows program, and redirects are followed for us, which GitHub needs:
//! a release asset URL answers with a redirect to its storage host.
//!
//! Only https is accepted. The updater runs whatever it downloads, so a plain
//! http URL is refused rather than fetched.

use std::ffi::c_void;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Networking::WinHttp::{
    WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_ADDREQ_FLAG_ADD, WINHTTP_FLAG_SECURE,
    WINHTTP_QUERY_CONTENT_LENGTH, WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE,
    WinHttpAddRequestHeaders, WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest,
    WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest,
    WinHttpSetTimeouts,
};

use super::reg::wide;

#[derive(Debug, PartialEq, Eq)]
pub struct Url<'a> {
    pub host: &'a str,
    pub port: u16,
    pub path: &'a str,
}

pub fn parse(url: &str) -> Result<Url<'_>, String> {
    let rest = url
        .strip_prefix("https://")
        .ok_or_else(|| format!("not an https address: {url}"))?;
    let (authority, path) = match rest.find(['/', '?']) {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) => (h, p.parse().map_err(|_| format!("bad port in {url}"))?),
        None => (authority, 443),
    };
    if host.is_empty() || host.contains('@') {
        return Err(format!("bad host in {url}"));
    }
    Ok(Url { host, port, path })
}

struct Handle(*mut c_void);

impl Handle {
    fn new(h: *mut c_void, what: &str) -> Result<Self, String> {
        if h.is_null() {
            Err(format!("{what} failed (error {})", last_error()))
        } else {
            Ok(Self(h))
        }
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            WinHttpCloseHandle(self.0);
        }
    }
}

fn last_error() -> u32 {
    unsafe { windows_sys::Win32::Foundation::GetLastError() }
}

fn check(ok: i32, what: &str) -> Result<(), String> {
    if ok != 0 {
        Ok(())
    } else {
        let code = last_error();
        Err(match code {
            12007 => "no internet connection (the server name could not be resolved)".into(),
            12002 => "the connection timed out".into(),
            12029 | 12030 => "could not connect to the server".into(),
            _ => format!("{what} failed (error {code})"),
        })
    }
}

fn query_number(request: &Handle, what: u32) -> Option<u32> {
    let mut value = 0u32;
    let mut len = 4u32;
    let ok = unsafe {
        WinHttpQueryHeaders(
            request.0,
            what | WINHTTP_QUERY_FLAG_NUMBER,
            null(),
            (&mut value as *mut u32).cast(),
            &mut len,
            null_mut(),
        )
    };
    (ok != 0).then_some(value)
}

/// Receives each chunk of a body and the total length, when known.
pub type Sink<'a> = dyn FnMut(&[u8], Option<u64>) -> Result<(), String> + 'a;

/// Fetches url and hands each chunk of the body to `sink` along with the
/// total length when the server gave one. `sink` returning an error stops
/// the transfer with that error.
pub fn get(url: &str, accept: &str, sink: &mut Sink<'_>) -> Result<(), String> {
    let url = parse(url)?;
    let agent = wide(&format!("Bloom/{}", env!("CARGO_PKG_VERSION")));
    let session = Handle::new(
        unsafe {
            WinHttpOpen(
                agent.as_ptr(),
                WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                null(),
                null(),
                0,
            )
        },
        "starting WinHTTP",
    )?;
    unsafe {
        WinHttpSetTimeouts(session.0, 15_000, 15_000, 30_000, 30_000);
    }
    let connection = Handle::new(
        unsafe { WinHttpConnect(session.0, wide(url.host).as_ptr(), url.port, 0) },
        "connecting",
    )?;
    let request = Handle::new(
        unsafe {
            WinHttpOpenRequest(
                connection.0,
                wide("GET").as_ptr(),
                wide(url.path).as_ptr(),
                null(),
                null(),
                null(),
                WINHTTP_FLAG_SECURE,
            )
        },
        "opening the request",
    )?;
    let headers = wide(&format!("Accept: {accept}\r\n"));
    check(
        unsafe {
            WinHttpAddRequestHeaders(
                request.0,
                headers.as_ptr(),
                u32::MAX,
                WINHTTP_ADDREQ_FLAG_ADD,
            )
        },
        "adding headers",
    )?;
    check(
        unsafe { WinHttpSendRequest(request.0, null(), 0, null(), 0, 0, 0) },
        "sending the request",
    )?;
    check(
        unsafe { WinHttpReceiveResponse(request.0, null_mut()) },
        "receiving the response",
    )?;
    match query_number(&request, WINHTTP_QUERY_STATUS_CODE) {
        Some(200) => {}
        Some(403 | 429) => return Err("GitHub is rate limiting requests; try again later".into()),
        Some(code) => return Err(format!("the server answered {code}")),
        None => return Err("the server sent no status".into()),
    }
    let total = query_number(&request, WINHTTP_QUERY_CONTENT_LENGTH).map(u64::from);
    let mut buf = vec![0u8; 1 << 16];
    loop {
        let mut read = 0u32;
        check(
            unsafe {
                WinHttpReadData(
                    request.0,
                    buf.as_mut_ptr().cast(),
                    buf.len() as u32,
                    &mut read,
                )
            },
            "reading the response",
        )?;
        if read == 0 {
            return Ok(());
        }
        sink(&buf[..read as usize], total)?;
    }
}

pub fn get_text(url: &str, accept: &str) -> Result<String, String> {
    let mut body = Vec::new();
    get(url, accept, &mut |chunk, _| {
        body.extend_from_slice(chunk);
        if body.len() > 16 << 20 {
            Err("the reply was too large".into())
        } else {
            Ok(())
        }
    })?;
    String::from_utf8(body).map_err(|_| "the reply was not text".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_https_url_splits_into_host_port_and_path() {
        assert_eq!(
            parse("https://api.github.com/repos/a/b/releases?per_page=20").unwrap(),
            Url {
                host: "api.github.com",
                port: 443,
                path: "/repos/a/b/releases?per_page=20"
            }
        );
        assert_eq!(
            parse("https://localhost:8443").unwrap(),
            Url {
                host: "localhost",
                port: 8443,
                path: "/"
            }
        );
        assert_eq!(parse("https://h?q=1").unwrap().path, "?q=1");
    }

    #[test]
    fn plain_http_and_odd_hosts_are_refused() {
        assert!(parse("http://github.com/x").is_err());
        assert!(parse("https:///x").is_err());
        assert!(parse("https://user@evil.example/x").is_err());
        assert!(parse("https://h:notaport/x").is_err());
    }
}
