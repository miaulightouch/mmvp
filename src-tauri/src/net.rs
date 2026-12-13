//! HTTP: one shared agent and a GET that retries (docs/spec/voices.md, N1).
use anyhow::{bail, Result};
use std::io::Read;
use std::sync::OnceLock;
use std::time::Duration;

/// How many downloads run at once.
pub const PARALLEL: usize = 16;

/// Attempts of one [`get`].
const ATTEMPTS: u32 = 3;
/// A body longer than this is cut here and returned as it is.
const MAX_BODY: u64 = 512 << 20;
/// Size of one read.
const CHUNK: usize = 64 << 10;

/// The agent of the whole process, built on first use.
fn agent() -> &'static ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT.get_or_init(|| {
        ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(15))
            .timeout(Duration::from_secs(120))
            .max_idle_connections_per_host(PARALLEL * 2)
            .build()
    })
}

/// Reads `reader` to its end or to `limit` bytes, in chunks of up to [`CHUNK`] bytes; after each non-empty chunk
/// calls `progress(received so far, total)`.
fn read_body(
    reader: impl Read,
    limit: u64,
    total: u64,
    progress: &dyn Fn(u64, u64),
) -> std::io::Result<Vec<u8>> {
    let mut reader = reader.take(limit);
    let mut body = Vec::new();
    let mut chunk = vec![0u8; CHUNK];
    loop {
        match reader.read(&mut chunk) {
            Ok(0) => return Ok(body),
            Ok(n) => {
                body.extend_from_slice(&chunk[..n]);
                progress(body.len() as u64, total);
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
}

/// How one attempt failed.
enum Failure {
    /// Worth another attempt; the text of the error.
    Retry(String),
    /// Final.
    Stop(anyhow::Error),
}

/// One attempt.
fn attempt(url: &str, progress: &dyn Fn(u64, u64)) -> Result<Vec<u8>, Failure> {
    let resp = match agent().get(url).call() {
        Ok(resp) => resp,
        Err(ureq::Error::Status(code, _)) if (400..500).contains(&code) => {
            return Err(Failure::Stop(anyhow::anyhow!("{url}: HTTP {code}")));
        }
        Err(e) => return Err(Failure::Retry(e.to_string())),
    };
    let total = resp
        .header("Content-Length")
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0);
    read_body(resp.into_reader(), MAX_BODY, total, progress)
        .map_err(|e| Failure::Retry(e.to_string()))
}

/// GETs `url` into memory. Up to three attempts, with 1 s and 2 s of waiting between them; a 4xx status is final.
/// `progress(received, total)` (`total` is 0 when the server does not say) is called on the calling thread after every
/// chunk; a new attempt starts again from the first chunk.
pub fn get(url: &str, progress: &dyn Fn(u64, u64)) -> Result<Vec<u8>> {
    let mut last = String::new();
    for n in 0..ATTEMPTS {
        if n >= 1 {
            std::thread::sleep(Duration::from_millis(500 << n));
        }
        match attempt(url, progress) {
            Ok(body) => return Ok(body),
            Err(Failure::Stop(e)) => return Err(e),
            Err(Failure::Retry(msg)) => last = msg,
        }
    }
    bail!("{url}: {last}")
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io::Write;
    use std::net::{TcpListener, TcpStream};
    use std::sync::{Arc, Mutex};
    use std::time::Instant;

    /// What the test server answers.
    pub(crate) enum Reply {
        /// 200 with this body and its `Content-Length`.
        Ok(Vec<u8>),
        /// 200 with this body and no `Content-Length` (ends with the connection).
        NoLength(Vec<u8>),
        /// This status, an empty body.
        Status(u16),
        /// 200, a `Content-Length` of `declared`, but only `body` is sent before the connection is closed.
        Cut(Vec<u8>, usize),
    }

    /// A server on 127.0.0.1 and the paths it was asked for, in order.
    pub(crate) struct Server {
        pub base: String,
        pub log: Arc<Mutex<Vec<String>>>,
    }

    impl Server {
        pub(crate) fn requests(&self) -> Vec<String> {
            self.log.lock().unwrap().clone()
        }
        pub(crate) fn count(&self, path: &str) -> usize {
            self.requests().iter().filter(|p| *p == path).count()
        }
    }

    fn handle(mut s: TcpStream, log: &Mutex<Vec<String>>, f: &dyn Fn(usize, &str) -> Reply) {
        let mut head = Vec::new();
        let mut buf = [0u8; 1024];
        while !head.windows(4).any(|w| w == b"\r\n\r\n") {
            match s.read(&mut buf) {
                Ok(0) | Err(_) => return,
                Ok(n) => head.extend_from_slice(&buf[..n]),
            }
        }
        let head = String::from_utf8_lossy(&head).into_owned();
        let path = head
            .split_whitespace()
            .nth(1)
            .unwrap_or("/")
            .trim_start_matches('/')
            .to_string();
        let nth = {
            let mut log = log.lock().unwrap();
            let nth = log.iter().filter(|p| **p == path).count();
            log.push(path.clone());
            nth
        };
        let (status, headers, body) = match f(nth, &path) {
            Reply::Ok(b) => (200, format!("Content-Length: {}\r\n", b.len()), b),
            Reply::NoLength(b) => (200, String::new(), b),
            Reply::Status(c) => (c, "Content-Length: 0\r\n".to_string(), vec![]),
            Reply::Cut(b, declared) => (200, format!("Content-Length: {declared}\r\n"), b),
        };
        let _ = write!(
            s,
            "HTTP/1.1 {status} X\r\n{headers}Connection: close\r\n\r\n"
        );
        let _ = s.write_all(&body);
        let _ = s.flush();
    }

    type Handler = dyn Fn(usize, &str) -> Reply + Send + Sync;

    /// Starts a server; `f(n, path)` answers the `n`th (from 0) request for `path`.
    pub(crate) fn serve(f: impl Fn(usize, &str) -> Reply + Send + Sync + 'static) -> Server {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let log = Arc::new(Mutex::new(Vec::new()));
        let f: Arc<Handler> = Arc::new(f);
        let l = log.clone();
        std::thread::spawn(move || {
            for conn in listener.incoming() {
                let Ok(conn) = conn else { continue };
                let (l, f) = (l.clone(), f.clone());
                std::thread::spawn(move || handle(conn, &l, &*f));
            }
        });
        Server { base, log }
    }

    /// Serves the files of a directory (404 for anything else).
    pub(crate) fn serve_dir(dir: std::path::PathBuf) -> Server {
        serve(move |_, path| match std::fs::read(dir.join(path)) {
            Ok(b) => Reply::Ok(b),
            Err(_) => Reply::Status(404),
        })
    }

    fn noop(_: u64, _: u64) {}

    #[test]
    fn parallel_is_16() {
        assert_eq!(PARALLEL, 16);
    }

    #[test]
    fn get_returns_the_body_and_asks_once() {
        let s = serve(|_, _| Reply::Ok(b"hello".to_vec()));
        let url = format!("{}/a/b", s.base);
        assert_eq!(get(&url, &noop).unwrap(), b"hello");
        assert_eq!(s.requests(), ["a/b"]);
    }

    #[test]
    fn a_4xx_is_final_and_asked_once() {
        for code in [400u16, 404, 499] {
            let s = serve(move |_, _| Reply::Status(code));
            let url = format!("{}/x", s.base);
            let t = Instant::now();
            let e = get(&url, &noop).unwrap_err();
            assert_eq!(e.to_string(), format!("{url}: HTTP {code}"));
            assert_eq!(format!("{e:#}"), format!("{url}: HTTP {code}"));
            assert_eq!(s.count("x"), 1);
            assert!(t.elapsed() < Duration::from_millis(900));
        }
    }

    #[test]
    fn a_5xx_is_asked_three_times_with_one_and_two_seconds_between() {
        let s = serve(|_, _| Reply::Status(503));
        let url = format!("{}/x", s.base);
        let t = Instant::now();
        let e = get(&url, &noop).unwrap_err();
        let took = t.elapsed();
        assert_eq!(s.count("x"), 3);
        assert!(took >= Duration::from_millis(2900), "{took:?}");
        let msg = e.to_string();
        assert!(msg.starts_with(&format!("{url}: ")), "{msg}");
        assert!(msg.contains("503"), "{msg}");
        // no context: the whole text is the one message
        assert_eq!(format!("{e:#}"), msg);
    }

    #[test]
    fn a_5xx_then_success_waits_one_second() {
        let s = serve(|n, _| {
            if n == 0 {
                Reply::Status(500)
            } else {
                Reply::Ok(b"ok".to_vec())
            }
        });
        let url = format!("{}/x", s.base);
        let t = Instant::now();
        assert_eq!(get(&url, &noop).unwrap(), b"ok");
        let took = t.elapsed();
        assert_eq!(s.count("x"), 2);
        assert!(took >= Duration::from_millis(950), "{took:?}");
        assert!(took < Duration::from_millis(1900), "{took:?}");
    }

    #[test]
    fn a_transport_error_is_retried_and_reported_with_the_url() {
        // A port nobody listens on.
        let port = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let url = format!("http://127.0.0.1:{port}/x");
        let t = Instant::now();
        let e = get(&url, &noop).unwrap_err();
        assert!(t.elapsed() >= Duration::from_millis(2900));
        assert!(e.to_string().starts_with(&format!("{url}: ")), "{e}");
        assert_ne!(e.to_string(), format!("{url}: "));
    }

    #[test]
    fn a_body_cut_short_is_retried_and_progress_starts_again() {
        let s = serve(|n, _| {
            if n == 0 {
                Reply::Cut(vec![1; 10], 100)
            } else {
                Reply::Ok(vec![2; 100])
            }
        });
        let url = format!("{}/x", s.base);
        let calls = Mutex::new(Vec::new());
        let body = get(&url, &|r, t| calls.lock().unwrap().push((r, t))).unwrap();
        assert_eq!(body, vec![2; 100]);
        assert_eq!(s.count("x"), 2);
        let calls = calls.into_inner().unwrap();
        // the first attempt's partial chunk, then the second attempt from the first chunk again
        assert_eq!(calls.first(), Some(&(10, 100)));
        assert_eq!(calls.last(), Some(&(100, 100)));
        assert!(calls.len() >= 2);
    }

    #[test]
    fn a_body_always_cut_short_fails_after_three_attempts() {
        let s = serve(|_, _| Reply::Cut(vec![1; 10], 100));
        let url = format!("{}/x", s.base);
        let e = get(&url, &noop).unwrap_err();
        assert_eq!(s.count("x"), 3);
        assert!(e.to_string().starts_with(&format!("{url}: ")), "{e}");
    }

    #[test]
    fn progress_gets_the_running_total_and_the_content_length() {
        let body: Vec<u8> = (0..300_000u32).map(|i| i as u8).collect();
        let b = body.clone();
        let s = serve(move |_, _| Reply::Ok(b.clone()));
        let url = format!("{}/big", s.base);
        let calls = Mutex::new(Vec::new());
        let me = std::thread::current().id();
        let got = get(&url, &|r, t| {
            assert_eq!(std::thread::current().id(), me);
            calls.lock().unwrap().push((r, t));
        })
        .unwrap();
        assert_eq!(got, body);
        let calls = calls.into_inner().unwrap();
        assert!(calls.len() >= 5, "{} chunks", calls.len()); // at most 64 KiB each
        assert!(calls.iter().all(|c| c.1 == 300_000));
        assert!(calls.windows(2).all(|w| w[0].0 < w[1].0));
        assert!(calls.windows(2).all(|w| w[1].0 - w[0].0 <= 65_536));
        assert_eq!(calls.last().unwrap().0, 300_000);
    }

    #[test]
    fn without_content_length_the_total_is_zero() {
        let s = serve(|_, _| Reply::NoLength(b"abc".to_vec()));
        let url = format!("{}/x", s.base);
        let calls = Mutex::new(Vec::new());
        let got = get(&url, &|r, t| calls.lock().unwrap().push((r, t))).unwrap();
        assert_eq!(got, b"abc");
        let calls = calls.into_inner().unwrap();
        assert!(!calls.is_empty());
        assert!(calls.iter().all(|c| c.1 == 0));
        assert_eq!(calls.last().unwrap().0, 3);
    }

    #[test]
    fn an_empty_body_never_calls_progress() {
        let s = serve(|_, _| Reply::Ok(vec![]));
        let url = format!("{}/x", s.base);
        let called = Mutex::new(false);
        let got = get(&url, &|_, _| *called.lock().unwrap() = true).unwrap();
        assert!(got.is_empty());
        assert!(!*called.lock().unwrap());
    }

    #[test]
    fn read_body_cuts_silently_at_the_limit() {
        let data = vec![7u8; 1000];
        let calls = Mutex::new(Vec::new());
        let got = read_body(&data[..], 300, 1000, &|r, t| {
            calls.lock().unwrap().push((r, t))
        })
        .unwrap();
        assert_eq!(got, vec![7u8; 300]);
        assert_eq!(calls.into_inner().unwrap().last(), Some(&(300, 1000)));
        // a body shorter than the limit is whole
        assert_eq!(read_body(&data[..], 5000, 0, &noop).unwrap().len(), 1000);
        assert_eq!(MAX_BODY, 512 * 1024 * 1024);
    }

    #[test]
    fn read_body_reads_in_chunks_of_at_most_64_kib() {
        struct Big(usize);
        impl Read for Big {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                let n = buf.len().min(self.0);
                buf[..n].fill(1);
                self.0 -= n;
                Ok(n)
            }
        }
        let sizes = Mutex::new(Vec::new());
        let last = Mutex::new(0u64);
        let got = read_body(Big(200_000), u64::MAX, 0, &|r, _| {
            let mut l = last.lock().unwrap();
            sizes.lock().unwrap().push(r - *l);
            *l = r;
        })
        .unwrap();
        assert_eq!(got.len(), 200_000);
        let sizes = sizes.into_inner().unwrap();
        assert!(sizes.iter().all(|&s| s > 0 && s <= 65_536));
    }

    #[test]
    fn a_read_error_is_returned() {
        struct Bad;
        impl Read for Bad {
            fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
                Err(std::io::Error::other("boom"))
            }
        }
        let e = read_body(Bad, 10, 0, &noop).unwrap_err();
        assert_eq!(e.to_string(), "boom");
    }
}

#[cfg(test)]
mod diff;
#[cfg(test)]
pub(crate) mod oracle_v0;
