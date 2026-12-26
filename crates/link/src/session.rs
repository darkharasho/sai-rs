//! A live connection's request/subscription loop, and the resume buffers
//! (docs/link-protocol.md section 9).
//!
//! Resume: per (device key, topic) the server keeps the last
//! [`RESUME_EVENTS`] events (at most [`RESUME_BYTES`] of them) and a `seq`
//! that only grows while the server runs. When a connection ends its subscriptions are *parked*: the host
//! subscription stays alive and its events keep filling the buffer, so a
//! device that comes back with `sub{since}` gets exactly what it missed.
//! Parked subscriptions are dropped after [`PARK_TTL`].

use std::collections::{HashMap, VecDeque};
use std::io;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::SecureChannel;
use crate::proto::Msg;
use crate::server::{Host, Inner, Peer, SubGuard, lock};
use crate::wire::ConnCtl;

/// Events kept per (device, topic) for resume.
pub const RESUME_EVENTS: usize = 2048;
/// Most bytes of event data (as JSON) kept per (device, topic); past it the
/// oldest events go, so an older `since` gets a snapshot instead.
pub const RESUME_BYTES: usize = 8 << 20;
/// How long a disconnected device's subscriptions are kept alive.
pub const PARK_TTL: Duration = Duration::from_secs(10 * 60);
/// How often an idle session wakes to flush outgoing events.
const POLL: Duration = Duration::from_millis(20);
/// The error a replaced subscription gets.
const REPLACED: &str = "replaced by a newer subscription to this topic";
/// How long a version-refused connection is answered before it's closed.
const REFUSE_FOR: Duration = Duration::from_secs(10);

pub(crate) fn send_msg(ch: &mut SecureChannel, m: &Msg) -> io::Result<()> {
    let b = serde_json::to_vec(m).map_err(io::Error::other)?;
    ch.send(&b)
}

/// The next message, or `Ok(None)` when `timeout` passed. A frame that
/// isn't a JSON message is `InvalidData`.
pub(crate) fn recv_msg(
    ch: &mut SecureChannel,
    timeout: Option<Duration>,
) -> io::Result<Option<Msg>> {
    match ch.recv(timeout)? {
        Some(b) => serde_json::from_slice(&b)
            .map(Some)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "link: bad message")),
        None => Ok(None),
    }
}

/// After a version mismatch (our hello already sent): answer every request
/// and subscription with `text` for a while, then close.
pub(crate) fn refuse_version(ch: &mut SecureChannel, text: &str) {
    let end = Instant::now() + REFUSE_FOR;
    while let Some(left) = end.checked_duration_since(Instant::now()) {
        let id = match recv_msg(ch, Some(left)) {
            Ok(Some(Msg::Req { id, .. } | Msg::Sub { id, .. })) => id,
            Ok(Some(_)) => continue,
            Ok(None) | Err(_) => break,
        };
        let res = Msg::Res {
            id,
            ok: false,
            data: None,
            error: Some(text.to_string()),
        };
        if send_msg(ch, &res).is_err() {
            break;
        }
    }
    ch.close();
}

/// Serve a live connection until it ends or is killed.
pub(crate) fn serve(inner: &Arc<Inner>, mut ch: SecureChannel, peer: Peer, ctl: Arc<ConnCtl>) {
    let (out_tx, out_rx) = mpsc::channel::<Msg>();
    let (job_tx, job_rx) = mpsc::channel::<Msg>();
    let worker = {
        let (inner, peer, out) = (inner.clone(), peer.clone(), out_tx.clone());
        std::thread::Builder::new()
            .name("link-session".into())
            .spawn(move || work(&inner, &peer, job_rx, out))
    };
    drop(out_tx);
    let Ok(worker) = worker else {
        return;
    };
    run(&mut ch, &ctl, &job_tx, &out_rx);
    ch.close();
    drop(job_tx);
    let _ = worker.join();
    inner.resume.park(&peer.public, peer.conn);
}

fn run(ch: &mut SecureChannel, ctl: &ConnCtl, jobs: &Sender<Msg>, out: &Receiver<Msg>) {
    while !ctl.killed() {
        match recv_msg(ch, Some(POLL)) {
            Ok(Some(m @ (Msg::Req { .. } | Msg::Sub { .. } | Msg::Unsub { .. }))) => {
                let _ = jobs.send(m);
            }
            // A second hello, a late pair_confirm, unknown types: ignored.
            Ok(Some(_)) | Ok(None) => {}
            Err(e) => return ended(ctl, &e),
        }
        while let Ok(m) = out.try_recv() {
            if let Err(e) = send_msg(ch, &m) {
                return ended(ctl, &e);
            }
        }
    }
}

/// Log why a session ended, unless this side ended it.
fn ended(ctl: &ConnCtl, e: &io::Error) {
    if !ctl.killed() {
        eprintln!("sai-link: a device's connection ended: {e}");
    }
}

/// Requests and subscriptions, in order, off the I/O thread so a slow host
/// call never holds up events.
fn work(inner: &Arc<Inner>, peer: &Peer, jobs: Receiver<Msg>, out: Sender<Msg>) {
    let mut subs: HashMap<u64, String> = HashMap::new();
    for m in jobs {
        match m {
            Msg::Req { id, op, args } => {
                let res = match inner.host.request(peer, &op, args) {
                    Ok(data) => Msg::Res {
                        id,
                        ok: true,
                        data: Some(data),
                        error: None,
                    },
                    Err(e) => Msg::Res {
                        id,
                        ok: false,
                        data: None,
                        error: Some(e),
                    },
                };
                let _ = out.send(res);
            }
            Msg::Sub {
                id,
                topic,
                since,
                args,
            } => {
                let r = inner
                    .resume
                    .subscribe(&*inner.host, peer, &out, id, &topic, since, args);
                match r {
                    Ok(()) => {
                        subs.insert(id, topic);
                    }
                    Err(e) => {
                        let _ = out.send(Msg::Res {
                            id,
                            ok: false,
                            data: None,
                            error: Some(e),
                        });
                    }
                }
            }
            Msg::Unsub { sub } => {
                if let Some(topic) = subs.remove(&sub) {
                    inner
                        .resume
                        .unsubscribe(&peer.public, &topic, peer.conn, sub);
                }
            }
            _ => {}
        }
    }
}

/// Where a topic's events go right now.
struct Live {
    conn: u64,
    sub: u64,
    out: Sender<Msg>,
}

#[derive(Default)]
struct TopicLog {
    /// Last seq handed out; never goes back.
    seq: u64,
    /// The buffer holds every event after `base`.
    base: u64,
    /// (seq, data, data's JSON size)
    buf: VecDeque<(u64, Value, usize)>,
    /// Sum of the sizes in `buf`.
    bytes: usize,
    /// Bumped whenever the host subscription is replaced or ended, so a
    /// stale sink's events are ignored.
    epoch: u64,
    live: Option<Live>,
    guard: Option<SubGuard>,
    args: Value,
    parked_at: Option<Instant>,
}

impl TopicLog {
    /// Forget the buffered events: only a snapshot can follow.
    fn reset(&mut self) {
        self.buf = VecDeque::new();
        self.bytes = 0;
        self.base = self.seq;
    }
}

type Log = Arc<Mutex<TopicLog>>;

/// How many bytes `v` takes as JSON, without building the text.
fn json_size(v: &Value) -> usize {
    struct Count(usize);
    impl io::Write for Count {
        fn write(&mut self, b: &[u8]) -> io::Result<usize> {
            self.0 += b.len();
            Ok(b.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut c = Count(0);
    let _ = serde_json::to_writer(&mut c, v);
    c.0
}

/// Hands a host subscription's events to the device (and its resume
/// buffer).
#[derive(Clone)]
pub struct EventSink {
    log: Log,
    epoch: u64,
}

impl std::fmt::Debug for EventSink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EventSink").finish_non_exhaustive()
    }
}

impl EventSink {
    /// An incremental event.
    pub fn send(&self, data: Value) {
        self.push(data, false);
    }

    /// The topic's full state; it replaces what the device has and resets
    /// the replay buffer.
    pub fn snapshot(&self, data: Value) {
        self.push(data, true);
    }

    fn push(&self, data: Value, snapshot: bool) {
        let mut l = lock(&self.log);
        if l.epoch != self.epoch {
            return;
        }
        l.seq += 1;
        let seq = l.seq;
        if snapshot {
            l.reset();
        } else {
            let size = json_size(&data);
            l.buf.push_back((seq, data.clone(), size));
            l.bytes += size;
            while l.buf.len() > RESUME_EVENTS || l.bytes > RESUME_BYTES {
                let Some((s, _, n)) = l.buf.pop_front() else {
                    break;
                };
                l.base = s;
                l.bytes -= n;
            }
        }
        let gone = l.live.as_ref().is_some_and(|live| {
            live.out
                .send(Msg::Ev {
                    sub: live.sub,
                    seq,
                    snapshot,
                    data,
                })
                .is_err()
        });
        if gone {
            l.live = None;
        }
    }
}

type Key = ([u8; 32], String);

/// Every (device, topic) log of the server.
#[derive(Default)]
pub(crate) struct Resume {
    logs: Mutex<HashMap<Key, Log>>,
}

impl Resume {
    fn log(&self, public: &[u8; 32], topic: &str) -> Log {
        lock(&self.logs)
            .entry((*public, topic.to_string()))
            .or_default()
            .clone()
    }

    /// Serve `sub{id, topic, since}` for `peer`: replay from the buffer when
    /// it covers `since` and the host subscription is still alive, else
    /// subscribe afresh (the host then sends a snapshot).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn subscribe(
        &self,
        host: &dyn Host,
        peer: &Peer,
        out: &Sender<Msg>,
        id: u64,
        topic: &str,
        since: Option<u64>,
        args: Value,
    ) -> Result<(), String> {
        let log = self.log(&peer.public, topic);
        let live = Live {
            conn: peer.conn,
            sub: id,
            out: out.clone(),
        };
        let mut l = lock(&log);
        // One subscription per (device, topic): an older one still attached
        // elsewhere is told it was replaced (section 7).
        if let Some(old) = l.live.take()
            && (old.conn, old.sub) != (peer.conn, id)
        {
            let _ = old.out.send(Msg::Res {
                id: old.sub,
                ok: false,
                data: None,
                error: Some(REPLACED.into()),
            });
        }
        if let Some(s) = since
            && l.guard.is_some()
            && l.args == args
            && s >= l.base
            && s <= l.seq
        {
            // Under the lock, so no event slips between replay and live.
            for (seq, data, _) in l.buf.iter().filter(|(q, _, _)| *q > s) {
                let _ = out.send(Msg::Ev {
                    sub: id,
                    seq: *seq,
                    snapshot: false,
                    data: data.clone(),
                });
            }
            l.live = Some(live);
            l.parked_at = None;
            return Ok(());
        }
        l.epoch += 1;
        let epoch = l.epoch;
        let old = l.guard.take();
        l.live = Some(live);
        l.args = args.clone();
        l.parked_at = None;
        drop(l);
        // Dropping a guard may call into the host: never under our locks.
        drop(old);
        let sink = EventSink {
            log: log.clone(),
            epoch,
        };
        match host.subscribe(peer, topic, args, sink) {
            Ok(g) => {
                let mut l = lock(&log);
                if l.epoch == epoch {
                    l.guard = Some(g);
                } else {
                    drop(l);
                    drop(g);
                }
                Ok(())
            }
            Err(e) => {
                let mut l = lock(&log);
                if l.epoch == epoch {
                    l.epoch += 1;
                    l.live = None;
                    l.args = Value::Null;
                    l.reset();
                }
                Err(e)
            }
        }
    }

    /// End a subscription for good (`unsub`).
    pub(crate) fn unsubscribe(&self, public: &[u8; 32], topic: &str, conn: u64, sub: u64) {
        let Some(log) = lock(&self.logs).get(&(*public, topic.to_string())).cloned() else {
            return;
        };
        let guard = {
            let mut l = lock(&log);
            if !l
                .live
                .as_ref()
                .is_some_and(|x| x.conn == conn && x.sub == sub)
            {
                return;
            }
            l.live = None;
            l.epoch += 1;
            l.args = Value::Null;
            l.reset();
            l.guard.take()
        };
        drop(guard);
    }

    /// Connection `conn` of device `public` ended: keep its subscriptions
    /// buffering for a resume.
    pub(crate) fn park(&self, public: &[u8; 32], conn: u64) {
        let logs: Vec<Log> = lock(&self.logs)
            .iter()
            .filter(|(k, _)| &k.0 == public)
            .map(|(_, v)| v.clone())
            .collect();
        for log in logs {
            let mut l = lock(&log);
            if l.live.as_ref().is_some_and(|x| x.conn == conn) {
                l.live = None;
                l.parked_at = Some(Instant::now());
            }
        }
    }

    /// Drop subscriptions parked longer than `PARK_TTL`. Their `seq` stays.
    pub(crate) fn sweep(&self) {
        let logs: Vec<Log> = lock(&self.logs).values().cloned().collect();
        let mut guards = Vec::new();
        for log in logs {
            let mut l = lock(&log);
            if l.parked_at.is_some_and(|t| t.elapsed() >= PARK_TTL) {
                l.parked_at = None;
                l.epoch += 1;
                l.args = Value::Null;
                l.reset();
                guards.extend(l.guard.take());
            }
        }
        drop(guards);
    }

    /// A device was revoked: drop all of its state.
    pub(crate) fn forget_peer(&self, public: &[u8; 32]) {
        let logs: Vec<Log> = {
            let mut map = lock(&self.logs);
            let keys: Vec<Key> = map.keys().filter(|k| &k.0 == public).cloned().collect();
            keys.iter().filter_map(|k| map.remove(k)).collect()
        };
        Self::end(logs);
    }

    /// Server stop: end every subscription.
    pub(crate) fn clear(&self) {
        let logs: Vec<Log> = lock(&self.logs).drain().map(|(_, v)| v).collect();
        Self::end(logs);
    }

    fn end(logs: Vec<Log>) {
        let mut guards = Vec::new();
        for log in logs {
            let mut l = lock(&log);
            l.epoch += 1;
            l.live = None;
            guards.extend(l.guard.take());
        }
        drop(guards);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::PeerKind;
    use crate::testkit::{MockHost, MockRef};
    use serde_json::json;

    fn peer() -> Peer {
        Peer {
            public: [3; 32],
            name: "p".into(),
            kind: PeerKind::Phone,
            conn: 1,
        }
    }

    fn state(r: &Resume, topic: &str) -> (usize, usize, u64, u64) {
        let log = r.log(&peer().public, topic);
        let l = lock(&log);
        (l.buf.len(), l.bytes, l.base, l.seq)
    }

    #[test]
    fn unsubscribe_and_failed_subscribe_drop_the_buffer() {
        let (host, _a) = MockHost::new(true);
        let host = MockRef(host);
        let r = Resume::default();
        let (out, _rx) = mpsc::channel();
        r.subscribe(&host, &peer(), &out, 1, "count", None, json!(null))
            .unwrap();
        for i in 0..10 {
            host.0.push(i);
        }
        let (n, bytes, _, seq) = state(&r, "count");
        assert_eq!((n, seq), (10, 11));
        assert!(bytes > 0);
        r.unsubscribe(&peer().public, "count", 1, 1);
        assert_eq!(state(&r, "count"), (0, 0, 11, 11));
        assert_eq!(host.0.live_sinks(), 0);

        // A failed subscribe on a topic with buffered events (a resume the
        // buffer can't serve, and the host then refuses) leaves none either.
        r.subscribe(&host, &peer(), &out, 2, "count", None, json!(null))
            .unwrap();
        host.0.push(1);
        r.park(&peer().public, 1);
        assert_eq!(state(&r, "count").0, 1);
        assert!(
            r.subscribe(&Refuse, &peer(), &out, 2, "count", Some(0), json!(null))
                .is_err()
        );
        let (n, bytes, base, seq) = state(&r, "count");
        assert_eq!((n, bytes, base), (0, 0, seq));
        assert_eq!(host.0.live_sinks(), 0);
    }

    /// A host that refuses every subscription.
    struct Refuse;

    impl Host for Refuse {
        fn info(&self) -> crate::HostInfo {
            unreachable!()
        }
        fn request(&self, _: &Peer, _: &str, _: Value) -> Result<Value, String> {
            Err("no".into())
        }
        fn subscribe(&self, _: &Peer, _: &str, _: Value, _: EventSink) -> Result<SubGuard, String> {
            Err("no".into())
        }
        fn approve_pairing(&self, _: crate::PairingRequest) -> bool {
            false
        }
        fn peers_changed(&self) {}
    }

    #[test]
    fn byte_cap_drops_oldest_and_old_since_gets_a_snapshot() {
        let (host, _a) = MockHost::new(true);
        let host = MockRef(host);
        let r = Resume::default();
        let (out, rx) = mpsc::channel();
        r.subscribe(&host, &peer(), &out, 1, "count", None, json!(null))
            .unwrap();
        let big = "x".repeat(1 << 20);
        let sinks: Vec<EventSink> = {
            let log = r.log(&peer().public, "count");
            let epoch = lock(&log).epoch;
            vec![EventSink { log, epoch }]
        };
        for _ in 0..12 {
            sinks[0].send(json!({ "n": 0, "pad": big }));
        }
        let (n, bytes, base, seq) = state(&r, "count");
        assert!(bytes <= RESUME_BYTES, "{bytes}");
        assert!((7..12).contains(&n), "{n}");
        assert!(base > 1);
        assert_eq!(seq, 13);
        // Parked, then back with a `since` the buffer no longer covers: a
        // fresh host subscription (snapshot), not a partial replay.
        r.park(&peer().public, 1);
        while rx.try_recv().is_ok() {}
        let before = host.0.subscribes.load(std::sync::atomic::Ordering::SeqCst);
        r.subscribe(&host, &peer(), &out, 1, "count", Some(1), json!(null))
            .unwrap();
        assert_eq!(
            host.0.subscribes.load(std::sync::atomic::Ordering::SeqCst),
            before + 1
        );
        assert!(matches!(rx.try_recv(), Ok(Msg::Ev { snapshot: true, .. })));
        // A `since` it still covers replays.
        for _ in 0..3 {
            host.0.push(5);
        }
        r.park(&peer().public, 1);
        while rx.try_recv().is_ok() {}
        let seq = state(&r, "count").3;
        r.subscribe(&host, &peer(), &out, 1, "count", Some(seq - 2), json!(null))
            .unwrap();
        let replay: Vec<Msg> = rx.try_iter().collect();
        assert_eq!(replay.len(), 2);
    }
}
