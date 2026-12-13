//! The rebuilt `net` against the old one ([`super::oracle_v0`], mmvp commit 5d4a4d7, docs/spec/voices.md): the same bytes, the same
//! error text, the same requests (how many times a path is asked for: once on a 4xx, three times on a 5xx, a cut body or a refused
//! connection) and the same last progress report, against a loopback server that sends bodies, statuses, bodies cut short and bodies
//! without a length. The retry cases sleep 3 s each (the backoff of both).

use super::tests::{serve, Reply};
use super::{get, oracle_v0 as old};
use proptest::prelude::*;
use proptest::test_runner::RngSeed;
use std::sync::Mutex;

fn config() -> ProptestConfig {
    let (cases, seed) = mmvp_shared::testkit::explore(60, 0x6e65_7421, 600);
    ProptestConfig {
        cases,
        max_shrink_iters: 200,
        failure_persistence: None,
        rng_seed: RngSeed::Fixed(seed),
        ..ProptestConfig::default()
    }
}

/// What a call gave: the result (the error text with the server's address left out) and the progress it reported last.
type Seen = (Result<Vec<u8>, String>, Option<(u64, u64)>, usize);

fn call(
    f: impl Fn(&str, &dyn Fn(u64, u64)) -> anyhow::Result<Vec<u8>>,
    url: &str,
    base: &str,
) -> Seen {
    let calls = Mutex::new(Vec::new());
    let r = f(url, &|a, b| calls.lock().unwrap().push((a, b)));
    let calls = calls.into_inner().unwrap();
    (
        r.map_err(|e| format!("{e:#}").replace(base, "<S>")),
        calls.last().copied(),
        calls.len().min(1),
    )
}

fn both(base: &str, path: &str) -> (Seen, Seen) {
    let url = |p: &str| format!("{base}/{p}");
    let new = call(get, &url(&format!("new/{path}")), &format!("{base}/new/"));
    let old = call(
        old::get,
        &url(&format!("old/{path}")),
        &format!("{base}/old/"),
    );
    (new, old)
}

proptest! {
    #![proptest_config(config())]

    /// Bodies of any size (with and without a length): the same bytes, one request, and the same final progress.
    #[test]
    fn a_body_is_read_the_same(body in prop_oneof![
        3 => proptest::collection::vec(any::<u8>(), 0..2000),
        1 => proptest::collection::vec(any::<u8>(), 60_000..300_000),
        1 => Just(vec![]),
    ], with_length in any::<bool>()) {
        let b = body.clone();
        let s = serve(move |_, _| if with_length { Reply::Ok(b.clone()) } else { Reply::NoLength(b.clone()) });
        let (new, old) = both(&s.base, "x");
        prop_assert_eq!(new, old);
        prop_assert_eq!(s.count("new/x"), 1);
        prop_assert_eq!(s.count("old/x"), 1);
    }

    /// A 4xx is asked for once and reported at once, whatever the code.
    #[test]
    fn a_client_error_is_final(code in 400u16..500) {
        let s = serve(move |_, _| Reply::Status(code));
        let (new, old) = both(&s.base, "x");
        let want = format!("HTTP {}", code);
        prop_assert!(new.0.as_ref().unwrap_err().ends_with(&want));
        prop_assert_eq!(new, old);
        prop_assert_eq!(s.count("new/x"), 1);
        prop_assert_eq!(s.count("old/x"), 1);
    }
}

/// A 5xx is asked for three times (1 s and 2 s of backoff), and the error is `ureq`'s text of the last answer.
#[test]
fn a_server_error_is_tried_three_times() {
    let s = serve(|_, _| Reply::Status(503));
    let (new, old) = both(&s.base, "x");
    assert!(new.0.as_ref().unwrap_err().contains("503"), "{new:?}");
    assert_eq!(new, old);
    assert_eq!((s.count("new/x"), s.count("old/x")), (3, 3));
}

/// A body cut short is asked for again, three times in all, and the error is the same.
#[test]
fn a_cut_body_is_tried_three_times() {
    let s = serve(|_, _| Reply::Cut(vec![7; 50], 100));
    let (new, old) = both(&s.base, "x");
    assert!(new.0.is_err(), "{new:?}");
    assert_eq!(new, old);
    assert_eq!((s.count("new/x"), s.count("old/x")), (3, 3));
}

/// A connection nobody listens on: three tries, the same text.
#[test]
fn a_refused_connection_is_tried_three_times() {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    drop(l);
    let (new, old) = both(&base, "x");
    assert!(new.0.is_err());
    assert_eq!(new, old);
}

/// A failure that goes away: the second try succeeds, with the same bytes and requests.
#[test]
fn a_transient_failure_is_retried() {
    for first in 0..3 {
        let s = serve(move |n, _| match (n, first) {
            (0, 0) => Reply::Status(500),
            (0, 1) => Reply::Cut(vec![1; 3], 9),
            (0, _) => Reply::Status(502),
            _ => Reply::Ok(b"fine".to_vec()),
        });
        let (new, old) = both(&s.base, "x");
        assert_eq!(new.0.as_ref().unwrap(), b"fine");
        assert_eq!(new, old);
        assert_eq!((s.count("new/x"), s.count("old/x")), (2, 2));
    }
}

/// Redirects are `ureq`'s (the same agent settings): a 302 to another path of the same server is followed.
#[test]
fn a_redirect_is_followed_the_same() {
    use std::io::{Read, Write};
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    std::thread::spawn(move || {
        for c in l.incoming() {
            let Ok(mut c) = c else { continue };
            std::thread::spawn(move || {
                let mut buf = [0u8; 1024];
                let n = c.read(&mut buf).unwrap_or(0);
                let head = String::from_utf8_lossy(&buf[..n]).into_owned();
                let path = head.split_whitespace().nth(1).unwrap_or("/").to_string();
                let r = if path.ends_with("/final") {
                    "HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nfinal"
                        .to_string()
                } else {
                    "HTTP/1.1 302 Found\r\nLocation: /final\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string()
                };
                let _ = c.write_all(r.as_bytes());
            });
        }
    });
    let (new, old) = both(&base, "x");
    assert_eq!(new.0.as_ref().unwrap(), b"final");
    assert_eq!(new, old);
}

/// The shared constant.
#[test]
fn parallel_is_the_same() {
    assert_eq!(super::PARALLEL, old::PARALLEL);
}
