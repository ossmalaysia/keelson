//! The native transport for live updates. Only the watcher reads the feed.
//! Each client has its own writer and a bounded mailbox.
use keelson_core::{auth::{Actor, Scope}, db::{Db, DbErr}, http, live, push, ApiErr};
use std::collections::HashMap;
use std::io::{self, Write};
use std::net::{Shutdown, TcpStream};
use std::sync::{mpsc, Arc, Condvar, Mutex, Weak};
use std::time::{Duration, Instant};

#[cfg(test)]
#[path = "live_stream_tests.rs"]
mod tests;

// A person can keep several tabs open. Separately cap sockets and threads
// across the server, including clients with ownerless API keys.
const PER_PERSON: usize = 6;
const TOTAL: usize = 200;
const QUEUE: usize = 4;
const SOCKET_CHECK: Duration = Duration::from_millis(250);

#[derive(Clone, Copy)]
pub(crate) struct Timing {
    pub poll: Duration,
    pub heartbeat: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self { poll: Duration::from_secs(1), heartbeat: Duration::from_secs(15) }
    }
}

type Principal = (bool, String);

#[derive(Default)]
struct Slots {
    next: u64,
    stopping: bool,
    active: HashMap<u64, (Principal, Arc<TcpStream>)>,
}

pub(crate) struct Streams {
    commands: mpsc::Sender<Command>,
    slots: Mutex<Slots>,
    released: Condvar,
}

enum Command {
    Open(Box<Subscriber>),
    Gone(u64),
    Stop,
}

enum Frame {
    Live { id: String, data: serde_json::Value },
    Heartbeat,
    End,
}

struct Subscriber {
    id: u64,
    abort: Box<dyn Fn() + Send>,
    subscription: live::Subscription,
    frames: mpsc::SyncSender<Frame>,
    expires: Instant,
    heartbeat: Instant,
    last: Option<(i64, i64)>,
}

pub(crate) struct Pending {
    subscriber: Subscriber,
    socket: Arc<TcpStream>,
    receiver: mpsc::Receiver<Frame>,
    lease: Lease,
}

struct Lease {
    streams: Arc<Streams>,
    id: u64,
}

impl Drop for Lease {
    fn drop(&mut self) {
        self.streams.slots.lock().unwrap().active.remove(&self.id);
        self.streams.released.notify_all();
        let _ = self.streams.commands.send(Command::Gone(self.id));
    }
}

static SERVER: Mutex<Option<Weak<Streams>>> = Mutex::new(None);

pub(crate) fn stop_server() {
    let streams = SERVER.lock().unwrap().as_ref().and_then(Weak::upgrade);
    if let Some(streams) = streams { streams.stop(); }
}

impl Streams {
    pub(crate) fn start(db_path: &str, timing: Timing) -> io::Result<Arc<Self>> {
        let (commands, rx) = mpsc::channel();
        let path = db_path.to_string();
        std::thread::Builder::new().name("keelson-live".into()).spawn(move || watch(&path, rx, timing))?;
        Ok(Arc::new(Self { commands, slots: Default::default(), released: Condvar::new() }))
    }

    pub(crate) fn install_shutdown(self: &Arc<Self>) {
        *SERVER.lock().unwrap() = Some(Arc::downgrade(self));
        crate::tunnel::on_stop(stop_server);
    }

    pub(crate) fn stop(&self) {
        let mut slots = self.slots.lock().unwrap();
        if slots.stopping { return; }
        slots.stopping = true;
        let _ = self.commands.send(Command::Stop);
        // Let healthy clients receive the closing event and terminating chunk.
        let (slots, _) = self.released.wait_timeout_while(slots, Duration::from_secs(1), |s| !s.active.is_empty()).unwrap();
        for (_, socket) in slots.active.values() {
            let _ = socket.shutdown(Shutdown::Both);
        }
    }

    pub(crate) fn admit(self: &Arc<Self>, subscription: live::Subscription, socket: Option<TcpStream>) -> Result<Pending, ApiErr> {
        let socket = Arc::new(socket.ok_or((503, "stream_unavailable", "could not hand off the connection; use GET /api/v1/live".into(), None))?);
        let principal = principal(&subscription.actor);
        let mut slots = self.slots.lock().unwrap();
        if slots.stopping {
            return Err((503, "stream_unavailable", "server is stopping".into(), None));
        }
        if slots.active.len() >= TOTAL || slots.active.values().filter(|(p, _)| p == &principal).count() >= PER_PERSON {
            return Err((429, "too_many_streams", "too many live streams; use GET /api/v1/live".into(), None));
        }
        let id = slots.next;
        slots.next += 1;
        slots.active.insert(id, (principal, socket.clone()));
        let (frames, receiver) = mpsc::sync_channel(QUEUE);
        let now = Instant::now();
        let mut jitter = [0; 2];
        let _ = ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut jitter);
        let expires = now + Duration::from_secs(55 * 60 + u64::from(u16::from_ne_bytes(jitter)) % 601);
        let abort_socket = socket.clone();
        let abort = Box::new(move || { let _ = abort_socket.shutdown(Shutdown::Both); });
        let subscriber = Subscriber { id, abort, subscription, frames, expires, heartbeat: now, last: None };
        Ok(Pending { subscriber, socket, receiver, lease: Lease { streams: self.clone(), id } })
    }
}

fn principal(actor: &Actor) -> Principal {
    match &actor.owner {
        Some(owner) => (false, owner.clone()),
        None => (actor.key, actor.name.clone()),
    }
}

impl Pending {
    pub(crate) fn start(self, req: tiny_http::Request, response: http::Response) {
        let Self { subscriber, socket, receiver, lease } = self;
        let chunked = *req.http_version() >= (1, 1);
        let writer = req.into_writer();
        let _ = lease.streams.commands.send(Command::Open(Box::new(subscriber)));
        let _ = std::thread::Builder::new().name("keelson-live-writer".into()).spawn(move || {
            let _lease = lease;
            if socket.set_write_timeout(Some(Duration::from_secs(2))).is_ok()
                && socket.set_read_timeout(Some(Duration::from_millis(20))).is_ok() {
                let _ = write_stream(writer, receiver, response, chunked, || {
                    // There are no further HTTP requests on this connection.
                    // Peek releases its slot promptly when the caller leaves.
                    socket.peek(&mut [0]).is_err_and(|e| matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut | io::ErrorKind::Interrupted))
                });
            }
            let _ = socket.shutdown(Shutdown::Both);
        });
    }
}

fn write_stream(mut writer: impl Write, receiver: mpsc::Receiver<Frame>, response: http::Response, chunked: bool, connected: impl Fn() -> bool) -> io::Result<()> {
    let version = if chunked { "HTTP/1.1" } else { "HTTP/1.0" };
    write!(writer, "{version} 200 OK\r\nContent-Type: {}\r\nConnection: close\r\n", response.content_type)?;
    write!(writer, "{}\r\n", tiny_http::date_header())?;
    if chunked { writer.write_all(b"Transfer-Encoding: chunked\r\n")?; }
    for (key, value) in response.headers {
        write!(writer, "{key}: {value}\r\n")?;
    }
    writer.write_all(b"\r\n")?;
    loop {
        let frame = match receiver.recv_timeout(SOCKET_CHECK) {
            Ok(frame) => frame,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) if connected() => continue,
            Err(mpsc::RecvTimeoutError::Timeout) => return Ok(()),
        };
        let text = match &frame {
            Frame::Live { id, data } => format!("event: live\nid: {id}\ndata: {data}\n\n"),
            Frame::Heartbeat => ": hb\n\n".into(),
            Frame::End => "event: end\ndata: {}\n\n".into(),
        };
        if chunked { write!(writer, "{:x}\r\n", text.len())?; }
        writer.write_all(text.as_bytes())?;
        if chunked { writer.write_all(b"\r\n")?; }
        writer.flush()?;
        if matches!(frame, Frame::End) { break; }
    }
    if chunked { writer.write_all(b"0\r\n\r\n")?; }
    writer.flush()
}

impl Subscriber {
    fn send(&self, frame: Frame) -> bool {
        if self.frames.try_send(frame).is_ok() { return true; }
        (self.abort)();
        false
    }
}

fn watch(path: &str, rx: mpsc::Receiver<Command>, timing: Timing) {
    let mut clients = HashMap::new();
    let mut db = None;
    let mut contract = live::Contract::default();
    let mut next = Instant::now();
    loop {
        let command = if clients.is_empty() {
            db = None;
            contract = live::Contract::default();
            rx.recv().map_err(|_| mpsc::RecvTimeoutError::Disconnected)
        } else {
            rx.recv_timeout(next.saturating_duration_since(Instant::now()))
        };
        match command {
            Ok(Command::Open(client)) => {
                if db.is_none() { db = crate::backends::open_reader(path).ok(); }
                if let Some(db) = &db {
                    clients.insert(client.id, *client);
                    // A new connection gets its first frame immediately.
                    let all = Instant::now() >= next;
                    poll(db, &mut contract, &mut clients, timing, all);
                    if all { next = Instant::now() + timing.poll; }
                } else {
                    client.send(Frame::End);
                }
            }
            Ok(Command::Gone(id)) => { clients.remove(&id); }
            Ok(Command::Stop) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                poll(db.as_ref().unwrap(), &mut contract, &mut clients, timing, true);
                next = Instant::now() + timing.poll;
            }
        }
    }
    for client in clients.values() { client.send(Frame::End); }
}

fn poll(db: &Db, contract: &mut live::Contract, clients: &mut HashMap<u64, Subscriber>, timing: Timing, all: bool) {
    let mut ranges = HashMap::new();
    let mut counts = HashMap::new();
    let mut build = None;
    let now = Instant::now();
    let result = db.read_snapshot(|| -> Result<(), DbErr> {
        let (version, contract) = contract.get(db)?;
        let mut closed = Vec::new();
        for client in clients.values_mut().filter(|c| all || c.last.is_none()) {
            if now >= client.expires {
                client.send(Frame::End);
                closed.push(client.id);
                continue;
            }
            let sub = &mut client.subscription;
            let since = &sub.since;
            if !ranges.contains_key(since) {
                ranges.insert(since.clone(), live::delta(db, since.as_deref())?);
            }
            let delta = &ranges[since];
            let who = (sub.actor.key, sub.actor.name.clone());
            if !counts.contains_key(&who) {
                counts.insert(who.clone(), push::unread_count(db, &sub.actor)?);
            }
            let unread = counts[&who];
            let changed = client.last != Some((unread, version));
            let heartbeat = client.last.is_some() && now >= client.heartbeat;
            let mut keep = true;
            if changed || delta.has_changes() || heartbeat {
                let actor = sub.credentials.actor(db).filter(|a| a.scope >= Scope::Use && a.name == sub.actor.name && principal(a) == principal(&sub.actor));
                if let Some(actor) = actor {
                    let types = delta.visible_types(contract, &actor);
                    if changed || delta.reset || !types.is_empty() {
                        let build = build.get_or_insert_with(http::ui_build);
                        keep = client.send(Frame::Live { id: delta.cursor.clone(), data: delta.answer(types, unread, version, build) });
                    }
                    if keep && heartbeat { keep = client.send(Frame::Heartbeat); }
                } else {
                    client.send(Frame::End);
                    keep = false;
                }
            }
            if keep {
                if heartbeat || client.last.is_none() { client.heartbeat = now + timing.heartbeat; }
                client.last = Some((unread, version));
                client.subscription.since = Some(delta.cursor.clone());
            } else {
                closed.push(client.id);
            }
        }
        for id in closed { clients.remove(&id); }
        Ok(())
    });
    if !matches!(result, Ok(Ok(()))) {
        for (_, client) in clients.drain() { client.send(Frame::End); }
    }
}
