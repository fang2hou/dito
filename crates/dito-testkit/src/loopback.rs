//! A bare HTTP/1.1 server on loopback that counts the connections it accepts and records the head of every request,
//! for tests about connections rather than content. It reads bodies by `Content-Length` only.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Barrier;

/// How long a `HEAD` waits at the gate for the other servers' before it is answered anyway.
const GATE_WAIT: Duration = Duration::from_secs(3);

#[derive(Debug, Clone)]
pub struct SeenRequest {
    pub method: String,
    pub path: String,
    /// Lowercase.
    pub header_names: Vec<String>,
    /// For a `HEAD` at a gate: every server sharing the gate had a `HEAD` waiting at once.
    pub met_at_gate: bool,
}

impl SeenRequest {
    pub fn has_header(&self, name: &str) -> bool {
        self.header_names.iter().any(|seen| seen.eq_ignore_ascii_case(name))
    }
}

struct Shared {
    body: String,
    head_gate: Option<Arc<Barrier>>,
    connections: AtomicUsize,
    requests: Mutex<Vec<SeenRequest>>,
}

pub struct Loopback {
    pub url: String,
    shared: Arc<Shared>,
}

impl Loopback {
    /// Answers every `HEAD` with an empty 404 and every other request with `body` as JSON.
    pub async fn start(body: impl Into<String>) -> std::io::Result<Self> {
        Self::start_with_gate(body, None).await
    }

    /// As `start`, except that a `HEAD` is answered only once every server sharing `head_gate` has one waiting, or
    /// after a few seconds without them.
    pub async fn start_with_gate(body: impl Into<String>, head_gate: Option<Arc<Barrier>>) -> std::io::Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}", listener.local_addr()?);
        let shared = Arc::new(Shared {
            body: body.into(),
            head_gate,
            connections: AtomicUsize::new(0),
            requests: Mutex::default(),
        });
        let accepting = shared.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                accepting.connections.fetch_add(1, Ordering::SeqCst);
                tokio::spawn(serve(stream, accepting.clone()));
            }
        });
        Ok(Self { url, shared })
    }

    pub fn connections(&self) -> usize {
        self.shared.connections.load(Ordering::SeqCst)
    }

    pub fn requests(&self) -> Vec<SeenRequest> {
        self.shared.requests.lock().expect("requests mutex poisoned").clone()
    }
}

async fn serve(mut stream: TcpStream, shared: Arc<Shared>) {
    let mut buffer = Vec::new();
    loop {
        let Some(head_end) = read_head(&mut stream, &mut buffer).await else { return };
        let head = String::from_utf8_lossy(&buffer[..head_end]).into_owned();
        let mut lines = head.split("\r\n");
        let mut request_line = lines.next().unwrap_or_default().split(' ');
        let method = request_line.next().unwrap_or_default().to_owned();
        let path = request_line.next().unwrap_or_default().to_owned();
        let mut header_names = Vec::new();
        let mut length = 0;
        for (name, value) in lines.filter_map(|line| line.split_once(':')) {
            let name = name.trim().to_ascii_lowercase();
            if name == "content-length" {
                length = value.trim().parse().unwrap_or(0);
            }
            header_names.push(name);
        }
        while buffer.len() < head_end + length {
            if !read_more(&mut stream, &mut buffer).await {
                return;
            }
        }
        buffer.drain(..head_end + length);

        let head_only = method == "HEAD";
        let met_at_gate = match (&shared.head_gate, head_only) {
            (Some(gate), true) => tokio::time::timeout(GATE_WAIT, gate.wait()).await.is_ok(),
            _ => false,
        };
        shared.requests.lock().expect("requests mutex poisoned").push(SeenRequest {
            method,
            path,
            header_names,
            met_at_gate,
        });
        let answer = if head_only {
            "HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\n\r\n".to_owned()
        } else {
            format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{}",
                shared.body.len(),
                shared.body
            )
        };
        if stream.write_all(answer.as_bytes()).await.is_err() {
            return;
        }
    }
}

/// The length of the request head in `buffer`, reading until it is complete. `None` once the client closes.
async fn read_head(stream: &mut TcpStream, buffer: &mut Vec<u8>) -> Option<usize> {
    loop {
        if let Some(end) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
            return Some(end + 4);
        }
        if !read_more(stream, buffer).await {
            return None;
        }
    }
}

async fn read_more(stream: &mut TcpStream, buffer: &mut Vec<u8>) -> bool {
    let mut chunk = [0; 8192];
    match stream.read(&mut chunk).await {
        Ok(0) | Err(_) => false,
        Ok(read) => {
            buffer.extend_from_slice(&chunk[..read]);
            true
        }
    }
}
