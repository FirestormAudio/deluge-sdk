//! The view's local server: the page (`/`), the engine's messages over a WebSocket (`/events`), and the capture
//! exported as a Perfetto trace or JSON lines (`/export/*`). Every route that reads the stream or reaches the device
//! asks for the session's key, so another page in the browser cannot read it or set levels; the page itself holds
//! nothing and reads the key from its own URL.

use std::io::{self, BufRead as _, BufReader, Read as _, Write as _};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc::sync_channel;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tungstenite::handshake::server::{Request, Response};
use tungstenite::http::StatusCode;
use tungstenite::{Message, accept_hdr};

use super::engine::{Engine, SUBSCRIBER_DEPTH};
use super::protocol::{In, Out};

/// The page, built from `tools/deluge-view` into one file that holds its scripts and styles.
const PAGE: &[u8] = include_bytes!("page/index.html");
/// The page's URL holds the key: no referrer carries it on, and the page (its script and styles inline) reaches
/// nothing but its own origin.
const PAGE_HEADERS: &str = "Referrer-Policy: no-referrer\r\nContent-Security-Policy: default-src 'none'; \
     script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data:; connect-src 'self'\r\n";

/// How long a socket waits for a page's message before sending what the engine has.
const POLL: Duration = Duration::from_millis(20);

/// 32 hex characters from the system's randomness.
pub(crate) fn new_key() -> io::Result<String> {
    let mut bytes = [0u8; 16];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// The value of @p name in @p target's query string.
fn query<'a>(target: &'a str, name: &str) -> Option<&'a str> {
    let (_, q) = target.split_once('?')?;
    q.split('&')
        .find_map(|kv| kv.strip_prefix(name)?.strip_prefix('='))
}

/// Compares in time that does not depend on where the strings differ.
fn same_key(given: Option<&str>, key: &str) -> bool {
    given.is_some_and(|g| {
        g.len() == key.len() && g.bytes().zip(key.bytes()).fold(0, |d, (a, b)| d | (a ^ b)) == 0
    })
}

/// Serves @p engine on @p host:@p port (0 for a free one) in a thread of its own; the port it listens on.
pub(crate) fn serve(
    engine: Arc<Mutex<Engine>>,
    host: &str,
    port: u16,
    key: String,
) -> io::Result<u16> {
    let listener = TcpListener::bind((host, port))?;
    let port = listener.local_addr()?.port();
    let key: Arc<str> = key.into();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let (engine, key) = (engine.clone(), key.clone());
            std::thread::spawn(move || {
                if let Err(e) = connection(stream, &engine, &key) {
                    eprintln!("view: a connection ended: {e}");
                }
            });
        }
    });
    Ok(port)
}

fn lock(engine: &Mutex<Engine>) -> std::sync::MutexGuard<'_, Engine> {
    engine.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The request's target (`/path?query`), read without consuming the request, so the WebSocket handshake reads it
/// whole.
fn peek_target(stream: &TcpStream) -> io::Result<String> {
    let mut buf = [0u8; 2048];
    for _ in 0..100 {
        let n = stream.peek(&mut buf)?;
        if let Some(end) = buf[..n].windows(2).position(|w| w == b"\r\n") {
            let line = String::from_utf8_lossy(&buf[..end]);
            let mut parts = line.split(' ');
            let (_, target) = (parts.next(), parts.next());
            return Ok(target.unwrap_or("/").to_owned());
        }
        if n == 0 {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidData,
        "no request line",
    ))
}

fn respond(
    stream: &mut TcpStream,
    status: &str,
    kind: &str,
    extra: &str,
    body: &[u8],
) -> io::Result<()> {
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\n{extra}Cache-Control: no-store\r\n\
         Connection: close\r\n\r\n",
        body.len()
    )?;
    stream.write_all(body)?;
    stream.flush()
}

fn connection(mut stream: TcpStream, engine: &Mutex<Engine>, key: &str) -> io::Result<()> {
    let target = peek_target(&stream)?;
    let path = target.split('?').next().unwrap_or("/");
    if path == "/events" {
        return events(stream, engine, key);
    }
    // The rest of the request (its headers) is not needed.
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    while reader.read_line(&mut line)? > 2 {
        line.clear();
    }
    if !same_key(query(&target, "key"), key) {
        return respond(
            &mut stream,
            "403 Forbidden",
            "text/plain",
            "",
            b"this view needs its key\n",
        );
    }
    let window = |name| {
        query(&target, name)
            .and_then(|v| v.parse::<u64>().ok())
            .map(|ns| ns as f64 / 1e9)
    };
    match path {
        // The page holds no secret and reaches nothing without the key, which it reads from its own URL.
        "/" => respond(
            &mut stream,
            "200 OK",
            "text/html; charset=utf-8",
            PAGE_HEADERS,
            PAGE,
        ),
        "/export/perfetto" | "/export/jsonl" => {
            let perfetto = path == "/export/perfetto";
            let (frames, elf, elf_dirs) = lock(engine).export_input()?;
            let trace = std::env::temp_dir().join(format!(
                "cargo-deluge-view-{}-{}.pftrace",
                std::process::id(),
                {
                    use std::sync::atomic::{AtomicU32, Ordering};
                    static N: AtomicU32 = AtomicU32::new(0);
                    N.fetch_add(1, Ordering::Relaxed)
                }
            ));
            let args = deluge_events_tool::Args {
                elf,
                elf_dirs,
                json: !perfetto,
                perfetto: perfetto.then(|| trace.clone()),
                from: window("t0"),
                to: window("t1"),
                ..Default::default()
            };
            let mut out = Vec::new();
            let mut err = Vec::new();
            let status = deluge_events_tool::run(&args, frames.as_slice(), &mut out, &mut err);
            let body = if perfetto {
                std::fs::read(&trace).unwrap_or_default()
            } else {
                out
            };
            let _ = std::fs::remove_file(&trace);
            if status != 0 {
                return respond(
                    &mut stream,
                    "500 Internal Server Error",
                    "text/plain",
                    "",
                    &err,
                );
            }
            let (kind, name) = if perfetto {
                ("application/octet-stream", "capture.pftrace")
            } else {
                ("application/x-ndjson", "capture.jsonl")
            };
            let disposition = format!("Content-Disposition: attachment; filename=\"{name}\"\r\n");
            respond(&mut stream, "200 OK", kind, &disposition, &body)
        }
        _ => respond(
            &mut stream,
            "404 Not Found",
            "text/plain",
            "",
            b"no such page\n",
        ),
    }
}

/// A page's WebSocket: the engine's messages out, the page's requests in, each answered.
fn events(stream: TcpStream, engine: &Mutex<Engine>, key: &str) -> io::Result<()> {
    let check = |req: &Request, resp: Response| {
        let target = req.uri().path_and_query().map_or("", |pq| pq.as_str());
        if same_key(query(target, "key"), key) {
            Ok(resp)
        } else {
            Err(Response::builder()
                .status(StatusCode::FORBIDDEN)
                .body(Some("this view needs its key".into()))
                .expect("a fixed response builds"))
        }
    };
    let mut ws = match accept_hdr(stream, check) {
        Ok(ws) => ws,
        // A refused key has had its answer.
        Err(_) => return Ok(()),
    };
    ws.get_ref().set_read_timeout(Some(POLL))?;
    let (tx, rx) = sync_channel(SUBSCRIBER_DEPTH);
    lock(engine).subscribe(tx);
    loop {
        while let Ok(msg) = rx.try_recv() {
            ws.send(Message::text(msg)).map_err(io::Error::other)?;
        }
        match ws.read() {
            Ok(Message::Text(text)) => {
                let answer = match serde_json::from_str::<In>(text.as_str()) {
                    Ok(request) => lock(engine).handle(request).unwrap_or_else(|e| {
                        Some(Out::Error {
                            message: e.to_string(),
                        })
                    }),
                    Err(e) => Some(Out::Error {
                        message: format!("not a request: {e}"),
                    }),
                };
                if let Some(out) = answer {
                    let msg = serde_json::to_string(&out).expect("a message always serializes");
                    ws.send(Message::text(msg)).map_err(io::Error::other)?;
                }
            }
            Ok(Message::Close(_))
            | Err(tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed) => {
                return Ok(());
            }
            Ok(_) => {}
            Err(tungstenite::Error::Io(e))
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) => {}
            Err(e) => return Err(io::Error::other(e)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A server over an engine with nothing to read; its port and the scratch its captures would go to.
    fn served() -> (u16, crate::view::testing::Scratch) {
        use crate::view::engine::Options;
        use crate::view::testing::{Script, scratch};
        let dir = scratch();
        let source = Script::new(vec![], Arc::new(Mutex::new(Vec::new())));
        let opts = Options {
            elf: None,
            elf_dirs: vec![],
            capture_dir: dir.0.clone(),
            replay_of: None,
            postmortem: None,
        };
        let engine = Arc::new(Mutex::new(Engine::new(Box::new(source), opts).unwrap()));
        (serve(engine, "127.0.0.1", 0, "k".into()).unwrap(), dir)
    }

    /// @p target fetched from the server on @p port: the response's head and body.
    fn get(port: u16, target: &str) -> (String, String) {
        let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        write!(s, "GET {target} HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
        let mut all = String::new();
        s.read_to_string(&mut all).unwrap();
        let (head, body) = all.split_once("\r\n\r\n").unwrap();
        (head.to_owned(), body.to_owned())
    }

    #[test]
    fn the_root_serves_the_page_whole() {
        let (port, _dir) = served();
        let (head, body) = get(port, "/?key=k");
        assert!(head.starts_with("HTTP/1.1 200"), "{head}");
        assert!(head.contains("text/html"), "{head}");
        // The key is in the page's URL: no referrer carries it on, no cache keeps the page, and the page reaches
        // nothing but its own origin.
        assert!(head.contains("Referrer-Policy: no-referrer\r\n"), "{head}");
        assert!(head.contains("Cache-Control: no-store\r\n"), "{head}");
        assert!(
            head.contains("Content-Security-Policy: default-src 'none'; "),
            "{head}"
        );
        assert!(head.contains("connect-src 'self'"), "{head}");
        assert!(body.contains(r#"<div id="app">"#), "the page");
        assert!(
            !body.contains(r#"src="./"#) && !body.contains(r#"href="./"#),
            "the page fetches nothing of its own"
        );
    }

    #[test]
    fn a_query_value_is_found_by_its_name() {
        assert_eq!(query("/events?key=ab&t0=5", "key"), Some("ab"));
        assert_eq!(query("/events?key=ab&t0=5", "t0"), Some("5"));
        assert_eq!(query("/events?keyx=ab", "key"), None);
        assert_eq!(query("/events", "key"), None);
    }

    #[test]
    fn keys_are_random_hex_and_compared_whole() {
        let (a, b) = (new_key().unwrap(), new_key().unwrap());
        assert_eq!(a.len(), 32);
        assert_ne!(a, b);
        assert!(same_key(Some(&a), &a));
        assert!(!same_key(Some(&a[..31]), &a));
        assert!(!same_key(None, &a));
    }
}
