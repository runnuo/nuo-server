//! Anonymous loopback job service. Record even rejected requests, so a test can
//! distinguish a local refusal from a prompt sent to the wrong destination.
use crate::support::{Result, eventually};
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    sync::{Arc, Mutex, mpsc},
    thread,
    time::Duration,
};

// 16x16 solid teal generated with FFmpeg's color source, one MPEG-4 frame.
pub(super) const PNG: &[u8] = include_bytes!("teal.png");
pub(super) const MP4: &[u8] = include_bytes!("teal.mp4");

#[derive(Default)]
pub(super) enum Mode {
    #[default]
    Running,
    Ready,
    Malformed,
    AcceptCancelOnce,
    Redirect(String),
}

#[derive(Clone, Debug)]
struct Call {
    method: String,
    path: String,
    key: Option<String>,
    auth: bool,
    body: Value,
}

#[derive(Default)]
struct State {
    calls: Vec<Call>,
    mode: Mode,
    hold: Option<mpsc::Sender<DelayedPoll>>,
    stop: bool,
}

pub(super) struct Studio {
    addr: SocketAddr,
    state: Arc<Mutex<State>>,
    worker: Option<thread::JoinHandle<()>>,
}

impl Studio {
    pub(super) fn start() -> Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let addr = listener.local_addr()?;
        let state = Arc::new(Mutex::new(State::default()));
        let shared = state.clone();
        let worker = thread::spawn(move || {
            for socket in listener.incoming() {
                if shared.lock().unwrap().stop {
                    break;
                }
                let Ok(socket) = socket else { break };
                // A process killed during a poll can drop its socket at any time.
                let _ = serve(socket, &shared);
            }
        });
        Ok(Self {
            addr,
            state,
            worker: Some(worker),
        })
    }

    pub(super) fn endpoint(&self) -> String {
        format!("http://{}/v1", self.addr)
    }

    pub(super) fn set(&self, mode: Mode) {
        self.state.lock().unwrap().mode = mode;
    }

    pub(super) fn hold_poll(&self) -> mpsc::Receiver<DelayedPoll> {
        let (send, recv) = mpsc::channel();
        self.state.lock().unwrap().hold = Some(send);
        recv
    }

    pub(super) fn total(&self) -> usize {
        self.state.lock().unwrap().calls.len()
    }

    pub(super) fn count(&self, method: &str, job: &str) -> usize {
        let path = format!("/v1/jobs/{job}");
        self.state
            .lock()
            .unwrap()
            .calls
            .iter()
            .filter(|c| c.method == method && c.path == path)
            .count()
    }

    pub(super) fn wait_for(&self, method: &str, job: &str, count: usize) -> Result<()> {
        eventually(Duration::from_secs(20), || {
            (self.count(method, job) >= count).then_some(())
        })
    }

    pub(super) fn assert_one_put(&self, id: &str, body: Value) {
        let calls = self.state.lock().unwrap().calls.clone();
        let path = format!("/v1/jobs/{id}");
        let puts: Vec<_> = calls
            .iter()
            .filter(|c| c.method == "PUT" && c.path == path)
            .collect();
        assert_eq!(puts.len(), 1, "{puts:?}");
        assert_eq!(puts[0].key.as_deref(), Some(id));
        assert_eq!(puts[0].body, body);
        assert!(calls.iter().all(|c| !c.auth));
    }
}

impl Drop for Studio {
    fn drop(&mut self) {
        self.state.lock().unwrap().stop = true;
        let _ = TcpStream::connect(self.addr);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

pub(super) struct DelayedPoll(TcpStream, String);

impl DelayedPoll {
    pub(super) fn ready(self) {
        // A cancelled client may have already closed this connection.
        let _ = status(self.0, &self.1, "ready");
    }
}

fn serve(socket: TcpStream, shared: &Mutex<State>) -> Result<()> {
    socket.set_read_timeout(Some(Duration::from_secs(5)))?;
    let mut reader = BufReader::new(socket);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let mut words = line.split_ascii_whitespace();
    let method = words.next().ok_or("missing HTTP method")?.to_owned();
    let path = words.next().ok_or("missing HTTP path")?.to_owned();
    let (mut len, mut key, mut auth) = (0, None, false);
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 || line.trim().is_empty() {
            break;
        }
        let (name, value) = line.split_once(':').ok_or("bad HTTP header")?;
        match name.to_ascii_lowercase().as_str() {
            "content-length" => len = value.trim().parse::<usize>()?,
            "idempotency-key" => key = Some(value.trim().to_owned()),
            "authorization" | "cookie" => auth = true,
            _ => {}
        }
    }
    let mut bytes = vec![0; len.min(65536)];
    reader.read_exact(&mut bytes)?;
    let mut socket = reader.into_inner();
    let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    let mut state = shared.lock().unwrap();
    state.calls.push(Call {
        method: method.clone(),
        path: path.clone(),
        key,
        auth,
        body,
    });
    let job = path
        .strip_prefix("/v1/jobs/")
        .ok_or("unexpected job endpoint")?;
    match method.as_str() {
        "PUT" => {
            if let Mode::Redirect(target) = &state.mode {
                write!(
                    socket,
                    "HTTP/1.1 307 Temporary Redirect\r\nLocation: {target}/jobs/{job}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                )?;
                return Ok(());
            }
            status(socket, job, "queued")
        }
        "DELETE" if matches!(state.mode, Mode::AcceptCancelOnce) => {
            state.mode = Mode::Running;
            write!(
                socket,
                "HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            )?;
            Ok(())
        }
        "DELETE" => status(socket, job, "cancelled"),
        "GET" if job.ends_with("/content") => {
            let id = job.trim_end_matches("/content");
            let put = state
                .calls
                .iter()
                .find(|c| c.method == "PUT" && c.body["id"] == id)
                .ok_or("content without PUT")?;
            if matches!(state.mode, Mode::Malformed) {
                reply(socket, "image/png", b"\x89PNG\r\n\x1a\ntruncated")
            } else if put.body["kind"] == "video" {
                reply(socket, "video/mp4", MP4)
            } else {
                reply(socket, "image/png", PNG)
            }
        }
        "GET" => {
            if let Some(tx) = state.hold.take() {
                let _ = tx.send(DelayedPoll(socket, job.to_owned()));
                return Ok(());
            }
            let phase = if matches!(state.mode, Mode::Running) {
                "running"
            } else {
                "ready"
            };
            status(socket, job, phase)
        }
        _ => Err("unexpected media method".into()),
    }
}

fn status(socket: TcpStream, id: &str, status: &str) -> Result<()> {
    let body = json!({"id":id,"status":status}).to_string();
    reply(socket, "application/json", body.as_bytes())
}

fn reply(mut socket: TcpStream, mime: &str, data: &[u8]) -> Result<()> {
    write!(
        socket,
        "HTTP/1.1 200 OK\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        data.len()
    )?;
    socket.write_all(data)?;
    Ok(())
}
