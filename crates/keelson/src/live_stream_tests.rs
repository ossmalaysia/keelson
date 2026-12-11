//! Exercise the native framing and watcher independently of TCP.
use super::*;
use crate::{live_tests::{approve, audit, notify, test_app}, migrate_tests::Dir};
use keelson_core::{auth, users};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};

#[test]
fn live_stream_serializes_flushed_events_and_terminates() {
    #[derive(Default)]
    struct Writer(Vec<u8>, usize);
    impl Write for Writer {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> { self.0.write(bytes) }
        fn flush(&mut self) -> io::Result<()> { self.1 += 1; Ok(()) }
    }
    for chunked in [true, false] {
        let (tx, rx) = mpsc::sync_channel(3);
        tx.send(Frame::Live { id: "cursor".into(), data: json!({"types": ["Deal"]}) }).unwrap();
        tx.send(Frame::Heartbeat).unwrap();
        tx.send(Frame::End).unwrap();
        let response = http::Response { status: 200, content_type: "text/event-stream".into(),
            headers: vec![("Cache-Control".into(), "no-store, no-transform".into())], body: vec![], serve_file: None };
        let mut writer = Writer::default();
        write_stream(&mut writer, rx, response, chunked, || unreachable!()).unwrap();
        assert_eq!(writer.1, 4);
        let wire = String::from_utf8(writer.0).unwrap();
        let (head, body) = wire.split_once("\r\n\r\n").unwrap();
        assert!(head.contains("\r\nContent-Type: text/event-stream\r\n"));
        assert!(head.contains("\r\nCache-Control: no-store, no-transform"));
        let frames = ["event: live\nid: cursor\ndata: {\"types\":[\"Deal\"]}\n\n", ": hb\n\n", "event: end\ndata: {}\n\n"];
        if chunked {
            assert!(head.starts_with("HTTP/1.1 200 OK\r\n"));
            assert!(head.contains("\r\nTransfer-Encoding: chunked\r\n"));
            let expected = frames.map(|s| format!("{:x}\r\n{s}\r\n", s.len())).concat();
            assert_eq!(body, expected + "0\r\n\r\n");
        } else {
            assert!(head.starts_with("HTTP/1.0 200 OK\r\n"));
            assert!(!head.contains("Transfer-Encoding"));
            assert_eq!(body, frames.concat());
        }
    }
}

fn subscribe(commands: &mpsc::Sender<Command>, id: u64, db: &Db, credentials: live::Credentials) -> (mpsc::Receiver<Frame>, Arc<AtomicBool>) {
    let actor = credentials.actor(db).unwrap();
    let (frames, receiver) = mpsc::sync_channel(QUEUE);
    let aborted = Arc::new(AtomicBool::new(false));
    let aborted_flag = aborted.clone();
    let abort = Box::new(move || aborted_flag.store(true, Ordering::Relaxed));
    let now = Instant::now();
    let subscription = live::Subscription { actor, credentials, since: None };
    commands.send(Command::Open(Box::new(Subscriber { id, abort, subscription, frames,
        expires: now + Duration::from_secs(60), heartbeat: now, last: None }))).unwrap();
    (receiver, aborted)
}

fn next(receiver: &mpsc::Receiver<Frame>) -> Frame {
    receiver.recv_timeout(Duration::from_secs(3)).unwrap()
}

fn next_live(receiver: &mpsc::Receiver<Frame>) -> Value {
    loop {
        match next(receiver) {
            Frame::Live { data, .. } => return data,
            Frame::End => panic!("stream ended before its next event"),
            Frame::Heartbeat => {}
        }
    }
}

#[test]
fn live_watcher_filters_changes_and_never_waits_for_a_full_mailbox() {
    let dir = Dir::new("live-watcher");
    let mut app = test_app(&dir);
    let db = &app.db;
    users::create(db, "sue", "some secret password", Scope::Use).unwrap();
    let cookie = users::start_session(db, "sue").unwrap();
    let key = auth::create(db, "robot", Scope::Use, &["sales".into()]).unwrap();
    let timing = Timing { poll: Duration::from_millis(30), heartbeat: Duration::from_millis(150) };
    let (commands, rx) = mpsc::channel();
    let path = dir.s("data.db");
    let watcher = std::thread::spawn(move || watch(&path, rx, timing));
    let (session, _) = subscribe(&commands, 0, db, live::Credentials::session(&cookie));
    let (robot, _) = subscribe(&commands, 1, db, live::Credentials::bearer(&key));
    let (stalled, aborted) = subscribe(&commands, 2, db, live::Credentials::bearer(&key));
    assert_eq!(next_live(&session)["unread"], 0);
    assert_eq!(next_live(&robot)["contract_version"], 1);
    audit(db, "Task", "hidden");
    audit(db, "_user", "system");
    notify(db, "other", "theirs");
    assert!(matches!(next(&session), Frame::Heartbeat));
    assert!(matches!(next(&robot), Frame::Heartbeat));
    for i in 0..QUEUE + 1 {
        audit(db, "Deal", &i.to_string());
        assert_eq!(next_live(&session)["types"], json!(["Deal"]));
        assert_eq!(next_live(&robot)["types"], json!(["Deal"]));
    }
    assert!(aborted.load(Ordering::Relaxed));
    assert_eq!(stalled.into_iter().count(), QUEUE);
    notify(db, "sue", "mine");
    assert_eq!(next_live(&session)["unread"], 1);
    approve(&mut app);
    assert_eq!(next_live(&session)["contract_version"], 2);
    assert_eq!(next_live(&robot)["contract_version"], 2);
    users::set_roles(&app.db, "sue", &["sales".into()]).unwrap();
    audit(&app.db, "Task", "newly visible");
    assert_eq!(next_live(&session)["types"], json!(["Task"]));
    assert_eq!(next_live(&robot)["types"], json!(["Task"]));
    auth::revoke(&app.db, "robot");
    let path = dir.s("data.db");
    let reset = std::thread::spawn(move || {
        let db = crate::backends::open(&path).unwrap();
        users::set_password(&db, "sue", "a replacement password").unwrap();
    });
    for receiver in [session, robot] {
        let until = Instant::now() + Duration::from_secs(8);
        loop {
            match next(&receiver) {
                Frame::End => break,
                Frame::Heartbeat => assert!(Instant::now() < until, "revoked stream kept sending heartbeats"),
                Frame::Live { .. } => panic!("unexpected live event while closing"),
            }
        }
    }
    reset.join().unwrap();
    commands.send(Command::Stop).unwrap();
    watcher.join().unwrap();
}
