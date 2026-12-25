//! Cancellable curl transport. Secrets and bodies go through stdin, never argv.
use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

use crate::curl_config::{failure_reason, quote};

const MAX_RESPONSE: u64 = 8 * 1024 * 1024;
/// For a whole answer. A slow local model can need minutes; Ctrl+C ends a wait sooner.
const TIME_LIMIT: Duration = Duration::from_secs(600);
pub struct Reply {
    pub status: u16,
    pub body: String,
}
/// A failed attempt. `retry` is set only for failures another attempt can fix
/// (the network), never for ones that repeat identically (no curl, bad reply).
#[derive(Debug)]
struct Failure {
    message: String,
    retry: bool,
}
fn fatal(message: &str) -> Failure {
    Failure { message: message.into(), retry: false }
}
/// curl exit codes that describe the network at this moment: name resolution
/// (5, 6), HTTP/2 framing (16), partial transfer (18), timeout (28), TLS
/// handshake (35), empty reply (52), send / receive (55, 56), HTTP/2 stream
/// reset (92). Anything else (bad URL, `--proto`, `--max-filesize`, a signal)
/// fails the same way on every attempt. Connect failures (7) are not retried:
/// curl reports a refused and an unreachable host the same way, and a refused
/// one never recovers within the backoff.
fn transient_curl_exit(code: Option<i32>) -> bool {
    matches!(code, Some(5 | 6 | 16 | 18 | 28 | 35 | 52 | 55 | 56 | 92))
}
fn cancelled(flag: &AtomicBool) -> Result<(), String> {
    if flag.load(Ordering::Acquire) {
        Err("Cancelled".into())
    } else {
        Ok(())
    }
}
fn wait(flag: &AtomicBool, duration: Duration) -> Result<(), String> {
    let start = Instant::now();
    while start.elapsed() < duration {
        cancelled(flag)?;
        std::thread::sleep(Duration::from_millis(20).min(duration.saturating_sub(start.elapsed())));
    }
    cancelled(flag)
}
fn once(
    url: &str,
    headers: &[String],
    body: Option<&str>,
    limit: Duration,
    cancel: &Arc<AtomicBool>,
) -> Result<Reply, Failure> {
    cancelled(cancel).map_err(|e| fatal(&e))?;
    let mut config = format!("url = {}\n", quote(url));
    for h in headers {
        config.push_str(&format!("header = {}\n", quote(h)));
    }
    if let Some(b) = body {
        config.push_str("request = \"POST\"\n");
        // data-raw: data-binary treats a leading '@' as a local file to upload (CWE-73).
        config.push_str(&format!("data-raw = {}\n", quote(b)));
    }
    let bin = if std::path::Path::new("/usr/bin/curl").exists() {
        "/usr/bin/curl"
    } else {
        "curl"
    };
    let started = Instant::now();
    // No redirects: credentials must never follow a redirect to another origin.
    let mut child = Command::new(bin)
        .args([
            "--disable",
            "--silent",
            "--show-error",
            "--connect-timeout",
            "10",
            "--max-time",
            &limit.as_secs().to_string(),
            "--max-filesize",
            "8388608",
            "--proto",
            "=http,https",
            "--write-out",
            "\n%{http_code}",
            "--config",
            "-",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|_| fatal("Cannot start curl"))?;
    // Before curl gets its request: a quit does not wait for this thread to cancel it.
    let ends_with_app = crate::platform::exit_signals::kill_on_exit(&child);
    let mut stdin = child.stdin.take().ok_or_else(|| fatal("curl stdin unavailable"))?;
    let stdout = child.stdout.take().ok_or_else(|| fatal("curl stdout unavailable"))?;
    let stderr = child.stderr.take().ok_or_else(|| fatal("curl stderr unavailable"))?;
    // Drain both pipes concurrently: large requests/responses must not deadlock.
    let writer = std::thread::spawn(move || stdin.write_all(config.as_bytes()));
    let reader = std::thread::spawn(move || {
        let mut b = Vec::new();
        stdout
            .take(MAX_RESPONSE + 16)
            .read_to_end(&mut b)
            .map(|_| b)
    });
    let errors = std::thread::spawn(move || {
        let mut b = Vec::new();
        stderr.take(64 * 1024).read_to_end(&mut b).map(|_| b)
    });
    let status = loop {
        if cancel.load(Ordering::Acquire) {
            let _ = child.kill();
            let _ = child.wait();
            drop(ends_with_app);
            let _ = writer.join();
            let _ = reader.join();
            let _ = errors.join();
            return Err(fatal("Cancelled"));
        }
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                drop(ends_with_app);
                let _ = writer.join();
                let _ = reader.join();
                let _ = errors.join();
                return Err(fatal("Cannot wait for curl"));
            }
        }
    };
    drop(ends_with_app);
    let written = writer.join().map_err(|_| fatal("curl writer failed"))?;
    let bytes = reader
        .join()
        .map_err(|_| fatal("curl reader failed"))?
        .map_err(|_| fatal("Cannot read curl response"))?;
    let errors = errors.join().ok().and_then(Result::ok).unwrap_or_default();
    cancelled(cancel).map_err(|e| fatal(&e))?;
    if !status.success() || written.is_err() {
        // The next attempt would run out of time as well, and a paid one costs again.
        // An earlier timeout is the one for connecting.
        let used_up_its_time = status.code() == Some(28) && started.elapsed() >= limit;
        // curl exiting 0 while its stdin config could not be written is not a curl error.
        let reason = if status.success() { "cannot send the request to curl".to_string() } else { failure_reason(status, &errors) };
        return Err(Failure {
            message: format!("AI transport failed: {reason}"),
            retry: transient_curl_exit(status.code()) && !used_up_its_time,
        });
    }
    if bytes.len() as u64 > MAX_RESPONSE {
        return Err(fatal("AI response exceeds 8 MiB limit"));
    }
    let text = String::from_utf8(bytes).map_err(|_| fatal("AI response is not UTF-8"))?;
    let (body, code) = text.rsplit_once('\n').ok_or_else(|| fatal("Missing HTTP status"))?;
    Ok(Reply {
        status: code.parse().map_err(|_| fatal("Invalid HTTP status"))?,
        body: body.into(),
    })
}
pub fn request(
    url: &str,
    headers: &[String],
    body: Option<&str>,
    cancel: &Arc<AtomicBool>,
    status: &impl Fn(String),
    last: &mut String,
) -> Result<String, String> {
    request_within(TIME_LIMIT, url, headers, body, cancel, status, last)
}
fn request_within(
    limit: Duration,
    url: &str,
    headers: &[String],
    body: Option<&str>,
    cancel: &Arc<AtomicBool>,
    status: &impl Fn(String),
    last: &mut String,
) -> Result<String, String> {
    for attempt in 0..10 {
        cancelled(cancel)?;
        let result = once(url, headers, body, limit, cancel);
        let error = match result {
            Ok(reply) => {
                *last = reply.body.clone();
                if (200..300).contains(&reply.status) {
                    return Ok(reply.body);
                }
                let e = format!(
                    "AI HTTP {}. Use yo show last response for details.",
                    reply.status
                );
                if !retryable(reply.status) {
                    return Err(e);
                }
                e
            }
            Err(failure) if !failure.retry => return Err(failure.message),
            Err(failure) => failure.message,
        };
        if attempt == 9 {
            return Err(error);
        }
        status(format!("[attempt {}/10] Waiting...", attempt + 2));
        wait(cancel, Duration::from_secs((1u64 << attempt).min(60)))?;
        status(format!("[attempt {}/10] Thinking...", attempt + 2));
    }
    unreachable!()
}
fn retryable(status: u16) -> bool {
    matches!(status, 408 | 429 | 500..=599)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn retry_policy_and_cancelled_backoff() {
        for code in [408, 429, 500, 503, 599] {
            assert!(retryable(code));
        }
        for code in [400, 401, 403, 404, 422] {
            assert!(!retryable(code));
        }
        assert!(wait(&AtomicBool::new(true), Duration::from_secs(60)).is_err());
    }
}

#[cfg(test)]
mod cancellation_tests {
    use super::*;
    #[test]
    fn cancels_an_inflight_curl_process() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        let (release, released) = std::sync::mpsc::channel::<()>();
        // Cancels once curl is connected, then never answers: the connection
        // stays open until the test is over, so only the cancel can end curl.
        let server = std::thread::spawn(move || {
            let _stream = listener.accept().unwrap();
            flag.store(true, Ordering::Release);
            let _ = released.recv();
        });
        let (done_tx, done) = std::sync::mpsc::channel();
        std::thread::spawn(move || done_tx.send(once(&url, &[], Some("{}"), TIME_LIMIT, &cancel).err().map(|f| f.message)));
        // Far below curl's `--max-time`, far above what a loaded machine needs.
        let error = done.recv_timeout(Duration::from_secs(60)).expect("cancel does not stop curl");
        assert_eq!(error.as_deref(), Some("Cancelled"));
        drop(release);
        server.join().unwrap();
    }
}

#[cfg(test)]
mod quit_tests {
    use super::*;

    /// Runs only as the child of the test below: quits with a request in flight.
    #[test]
    #[ignore]
    fn child() {
        let (Ok(url), Ok(how)) = (std::env::var("LITTY_AI_QUIT_URL"), std::env::var("LITTY_AI_QUIT_HOW")) else {
            return;
        };
        // The shell that started the tests may have ignored it, which is inherited.
        // SAFETY: plain FFI; restores the default action.
        unsafe { libc::signal(libc::SIGTERM, libc::SIG_DFL) };
        std::thread::spawn(move || {
            let _ = once(&url, &[], Some("{}"), Duration::from_secs(60), &Arc::new(AtomicBool::new(false)));
        });
        // The parent writes once the request has arrived.
        let _ = std::io::stdin().read(&mut [0]);
        if how == "exit" {
            std::process::exit(0);
        }
        // SAFETY: plain FFI; only this process gets the signal.
        unsafe { libc::raise(libc::SIGTERM) };
    }

    #[test]
    fn curl_ends_when_the_app_quits() {
        for how in ["exit", "signal"] {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let mut app = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "ai::http::quit_tests::child", "--ignored", "--nocapture", "--test-threads=1"])
                .env("LITTY_AI_QUIT_URL", format!("http://{}", listener.local_addr().unwrap()))
                .env("LITTY_AI_QUIT_HOW", how)
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .spawn()
                .unwrap();
            listener.set_nonblocking(true).unwrap();
            let deadline = Instant::now() + Duration::from_secs(30);
            let mut stream = loop {
                if let Ok((stream, _)) = listener.accept() {
                    break stream;
                }
                assert!(Instant::now() < deadline, "{how}: curl never connected");
                std::thread::sleep(Duration::from_millis(5));
            };
            stream.set_nonblocking(false).unwrap();
            // Far below the time limit of the request.
            stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"{}") {
                let mut chunk = [0; 1024];
                let n = stream.read(&mut chunk).unwrap();
                assert_ne!(n, 0, "{how}: curl ended before the quit");
                request.extend_from_slice(&chunk[..n]);
            }
            app.stdin.take().unwrap().write_all(b"q").unwrap();
            app.wait().unwrap();
            // Only curl still holds the other end.
            match stream.read(&mut [0; 16]) {
                Ok(0) => {}
                Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => {}
                other => panic!("{how}: curl outlives the app: {other:?}"),
            }
        }
    }
}

#[cfg(test)]
mod body_tests {
    use super::*;

    /// Serves one request and returns the raw request body it received.
    fn capture_body(payload: &'static str) -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut raw = Vec::new();
            let mut buf = [0u8; 1024];
            loop {
                let n = stream.read(&mut buf).unwrap();
                raw.extend_from_slice(&buf[..n]);
                let text = String::from_utf8_lossy(&raw);
                if let Some((head, body)) = text.split_once("\r\n\r\n") {
                    let len = head
                        .lines()
                        .find_map(|l| {
                            l.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .map(|v| v.trim().parse::<usize>().unwrap())
                        })
                        .unwrap_or(0);
                    if body.len() >= len || n == 0 {
                        break;
                    }
                }
                if n == 0 {
                    break;
                }
            }
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .unwrap();
            String::from_utf8_lossy(&raw)
                .split_once("\r\n\r\n")
                .map(|(_, b)| b.to_string())
                .unwrap_or_default()
        });
        let cancel = Arc::new(AtomicBool::new(false));
        let reply = once(&url, &[], Some(payload), TIME_LIMIT, &cancel).unwrap();
        assert_eq!(reply.status, 200);
        server.join().unwrap()
    }

    #[test]
    fn payload_starting_with_at_is_sent_literally() {
        // CWE-73: curl's data-binary would read /etc/hosts from disk.
        assert_eq!(capture_body("@/etc/hosts"), "@/etc/hosts");
    }

    #[test]
    fn plain_payload_is_sent_verbatim() {
        assert_eq!(capture_body("{\"a\":\"b\\n\"}"), "{\"a\":\"b\\n\"}");
    }
}

#[cfg(test)]
mod retry_tests {
    use super::*;

    #[test]
    fn permanent_transport_errors_are_not_retried() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            // Non-blocking accept with a deadline: if curl never connects the
            // test fails instead of hanging.
            listener.set_nonblocking(true).unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut stream = loop {
                if let Ok((s, _)) = listener.accept() {
                    break s;
                }
                assert!(Instant::now() < deadline, "curl never connected");
                std::thread::sleep(Duration::from_millis(5));
            };
            stream.set_nonblocking(false).unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut raw = Vec::new();
            let mut buf = [0u8; 1024];
            while !raw.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = stream.read(&mut buf).unwrap();
                if n == 0 {
                    break;
                }
                raw.extend_from_slice(&buf[..n]);
            }
            // A body that is not UTF-8: no later attempt can change that.
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1\r\nConnection: close\r\n\r\n\xff")
                .unwrap();
        });
        let cancel = Arc::new(AtomicBool::new(false));
        let statuses = std::sync::Mutex::new(Vec::new());
        let mut last = String::new();
        let result = request(
            &url,
            &[],
            None,
            &cancel,
            &|text| {
                statuses.lock().unwrap().push(text);
                // A retry would back off for seconds; cancel so unfixed code fails fast.
                cancel.store(true, Ordering::Release);
            },
            &mut last,
        );
        server.join().unwrap();
        assert_eq!(result.err().as_deref(), Some("AI response is not UTF-8"));
        assert!(statuses.lock().unwrap().is_empty(), "a retry was announced: {:?}", statuses.lock().unwrap());
    }

    #[test]
    fn a_request_that_used_up_its_time_is_not_repeated() {
        // Takes the connection and never answers.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let cancel = Arc::new(AtomicBool::new(false));
        let statuses = std::sync::Mutex::new(Vec::new());
        let result = request_within(
            Duration::from_secs(1),
            &url,
            &[],
            Some("{}"),
            &cancel,
            &|text| {
                statuses.lock().unwrap().push(text);
                // A retry would wait for seconds; cancel so unfixed code fails fast.
                cancel.store(true, Ordering::Release);
            },
            &mut String::new(),
        );
        let error = result.err().unwrap();
        assert!(statuses.lock().unwrap().is_empty(), "a retry was announced: {:?}", statuses.lock().unwrap());
        assert!(error.starts_with("AI transport failed: (28) "), "{error}");
    }

    /// A local URL where nothing ever listened: connecting is refused at once. The port of a
    /// listener that was dropped will not do: a child that another test forks meanwhile holds a
    /// copy until it execs, so the port still accepts and is then reset.
    const REFUSED_URL: &str = "http://127.0.0.1:1";

    #[test]
    fn transport_failure_shows_curls_error() {
        let cancel = Arc::new(AtomicBool::new(false));
        let message = once(REFUSED_URL, &[], None, TIME_LIMIT, &cancel).err().unwrap().message;
        assert!(message.starts_with("AI transport failed: (7) Failed to connect to 127.0.0.1"), "{message}");
        assert!(!message.contains("Some("), "{message}");
    }

    #[test]
    fn refused_connection_is_not_retried() {
        let cancel = Arc::new(AtomicBool::new(false));
        let statuses = std::sync::Mutex::new(Vec::new());
        let mut last = String::new();
        let result = request(
            REFUSED_URL,
            &[],
            None,
            &cancel,
            &|text| {
                statuses.lock().unwrap().push(text);
                // A retry would back off for seconds; cancel so unfixed code fails fast.
                cancel.store(true, Ordering::Release);
            },
            &mut last,
        );
        let error = result.err().unwrap();
        assert!(error.starts_with("AI transport failed: (7) "), "{error}");
        assert!(statuses.lock().unwrap().is_empty(), "a retry was announced: {:?}", statuses.lock().unwrap());
    }

    #[test]
    fn only_network_curl_exits_are_transient() {
        for code in [5, 6, 16, 18, 28, 35, 52, 55, 56, 92] {
            assert!(transient_curl_exit(Some(code)), "{code}");
        }
        // Success with a failed stdin write, unsupported protocol, malformed
        // URL, connect failed (refused or unreachable: curl cannot tell them
        // apart), write error, --max-filesize, killed by a signal.
        for code in [Some(0), Some(1), Some(3), Some(7), Some(23), Some(63), None] {
            assert!(!transient_curl_exit(code), "{code:?}");
        }
    }
}
