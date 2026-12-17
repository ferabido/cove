//! A fake forge API for the tests of migrations (E18.5 to E18.8): a small HTTP server on a loopback port that
//! answers from routes written by hand (JSON fixtures in the repository), pages lists like the real APIs do,
//! can ask for a rate-limit wait and records what it was asked (so a test can check that a token was sent, and
//! to which paths). No test reaches the internet.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// What the fake was asked.
#[derive(Clone, Debug)]
pub struct Asked {
    /// The path (without the query).
    pub path: String,
    /// The query as sent.
    pub query: String,
    /// The `Authorization` header, if any.
    pub authorization: Option<String>,
    /// The `PRIVATE-TOKEN` header, if any.
    pub private_token: Option<String>,
}

/// The answer for one path.
#[derive(Clone, Debug)]
pub enum Answer {
    /// A JSON document; an array is paged by `page` with `limit` or `per_page`.
    Json(Value),
    /// A file.
    File(Vec<u8>),
    /// A redirect to another address.
    Redirect(String),
    /// A status with no body.
    Status(u16),
}

#[derive(Default)]
struct State {
    routes: BTreeMap<String, Answer>,
    asked: Vec<Asked>,
    /// Paths that answer 429 with `Retry-After: 0` this many times before they answer for real.
    limited: BTreeMap<String, u32>,
    /// Paths that answer 500 this many times (a failure in the middle of a migration).
    broken: BTreeMap<String, u32>,
}

/// A running fake forge.
#[derive(Clone)]
pub struct FakeApi {
    addr: SocketAddr,
    state: Arc<Mutex<State>>,
}

impl FakeApi {
    /// Starts the server with `routes` (a path to an answer).
    pub async fn start(routes: impl IntoIterator<Item = (String, Answer)>) -> FakeApi {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("a loopback port");
        let addr = listener.local_addr().expect("an address");
        let state = Arc::new(Mutex::new(State {
            routes: routes.into_iter().collect(),
            ..State::default()
        }));
        let shared = Arc::clone(&state);
        tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    return;
                };
                tokio::spawn(serve(stream, Arc::clone(&shared)));
            }
        });
        FakeApi { addr, state }
    }

    /// Starts the server from a fixture: a JSON object whose keys are paths; a string value starting with
    /// `file:` is a file, one starting with `redirect:` a redirect. `{{BASE}}` in any text is replaced by the
    /// server's own address (known only after it is bound, so the routes are filled in a second step).
    pub async fn from_fixture(fixture: &str) -> FakeApi {
        let api = FakeApi::start([]).await;
        let text = fixture.replace("{{BASE}}", &api.base_url());
        let doc: Value = serde_json::from_str(&text).expect("a valid fixture");
        let mut state = api.state.lock().unwrap();
        for (path, value) in doc.as_object().expect("an object").iter() {
            let answer = match value.as_str() {
                Some(s) if s.starts_with("file:") => Answer::File(s["file:".len()..].as_bytes().to_vec()),
                Some(s) if s.starts_with("redirect:") => Answer::Redirect(s["redirect:".len()..].to_owned()),
                _ => Answer::Json(value.clone()),
            };
            state.routes.insert(path.clone(), answer);
        }
        drop(state);
        api
    }

    /// `http://127.0.0.1:<port>`.
    pub fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// Replaces or adds a route.
    pub fn set(&self, path: &str, answer: Answer) {
        self.state.lock().unwrap().routes.insert(path.to_owned(), answer);
    }

    /// Makes `path` answer 429 (`Retry-After: 0`) `times` times first.
    pub fn rate_limit(&self, path: &str, times: u32) {
        self.state.lock().unwrap().limited.insert(path.to_owned(), times);
    }

    /// Makes `path` answer 500 `times` times first (a fault that stops a migration).
    pub fn break_path(&self, path: &str, times: u32) {
        self.state.lock().unwrap().broken.insert(path.to_owned(), times);
    }

    /// Everything the server was asked, oldest first.
    pub fn asked(&self) -> Vec<Asked> {
        self.state.lock().unwrap().asked.clone()
    }

    /// How often `path` was asked.
    pub fn count(&self, path: &str) -> usize {
        self.asked().iter().filter(|a| a.path == path).count()
    }
}

async fn serve(mut stream: tokio::net::TcpStream, state: Arc<Mutex<State>>) {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let Ok(n) = stream.read(&mut chunk).await else {
            return;
        };
        if n == 0 {
            return;
        }
        buffer.extend_from_slice(&chunk[..n]);
        if buffer.windows(4).any(|w| w == b"\r\n\r\n") {
            break;
        }
    }
    let head = String::from_utf8_lossy(&buffer).into_owned();
    let mut lines = head.lines();
    let request = lines.next().unwrap_or_default();
    let target = request.split_whitespace().nth(1).unwrap_or("/");
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let header = |name: &str| {
        lines
            .clone()
            .find_map(|l| l.split_once(':').filter(|(n, _)| n.eq_ignore_ascii_case(name)))
            .map(|(_, v)| v.trim().to_owned())
    };
    let asked = Asked {
        path: path.to_owned(),
        query: query.to_owned(),
        authorization: header("authorization"),
        private_token: header("private-token"),
    };
    let response = {
        let mut state = state.lock().unwrap();
        state.asked.push(asked);
        if let Some(left) = state.limited.get_mut(path).filter(|n| **n > 0) {
            *left -= 1;
            Some((429, vec![("retry-after".to_owned(), "0".to_owned())], Vec::new()))
        } else if let Some(left) = state.broken.get_mut(path).filter(|n| **n > 0) {
            *left -= 1;
            Some((500, Vec::new(), Vec::new()))
        } else {
            None
        }
        .or_else(|| match state.routes.get(path) {
            None => Some((404, Vec::new(), b"{}".to_vec())),
            Some(Answer::Status(code)) => Some((*code, Vec::new(), Vec::new())),
            Some(Answer::File(bytes)) => Some((
                200,
                vec![("content-type".into(), "application/octet-stream".into())],
                bytes.clone(),
            )),
            Some(Answer::Redirect(to)) => Some((302, vec![("location".into(), to.clone())], Vec::new())),
            Some(Answer::Json(value)) => Some((
                200,
                vec![("content-type".into(), "application/json".into())],
                page(value, query).to_string().into_bytes(),
            )),
        })
    };
    let (status, headers, body) = response.unwrap_or((500, Vec::new(), Vec::new()));
    let mut out = format!(
        "HTTP/1.1 {status} X\r\ncontent-length: {}\r\nconnection: close\r\n",
        body.len()
    );
    for (name, value) in headers {
        out.push_str(&format!("{name}: {value}\r\n"));
    }
    out.push_str("\r\n");
    let _ = stream.write_all(out.as_bytes()).await;
    let _ = stream.write_all(&body).await;
    let _ = stream.shutdown().await;
}

/// An array is cut to the page asked for (`page` from 1, `limit` or `per_page`); anything else is as it is.
fn page(value: &Value, query: &str) -> Value {
    let Some(items) = value.as_array() else {
        return value.clone();
    };
    let get = |name: &str| {
        query
            .split('&')
            .find_map(|pair| pair.strip_prefix(&format!("{name}=")))
            .and_then(|v| v.parse::<usize>().ok())
    };
    let size = get("limit")
        .or_else(|| get("per_page"))
        .unwrap_or(usize::MAX)
        .max(1);
    let page = get("page").unwrap_or(1).max(1);
    let start = (page - 1).saturating_mul(size);
    Value::Array(items.iter().skip(start).take(size).cloned().collect())
}
