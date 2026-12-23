//! Push notifications to paired phones (docs/link-protocol.md, `push.*`;
//! relay/README.md, "Push routes").
//!
//! A phone that wants notifications sends `push.enable` with its relay
//! `push_id`, a `send_secret` the relay gave it for this desktop and a
//! fresh AES-256 key. They are kept per pairing in `<link>/push.json`
//! (owner-only on Unix, like the identity key; on Windows the file gets
//! the user profile folder's permissions). When a chat needs the user (a
//! [`ProjectEvent::Notify`](crate::project_model::ProjectEvent)) and that
//! phone has no live link, or told us with `push.state` that the app is
//! in the background, the note is sealed with the phone's key and posted
//! to the relay, which only sees the sealed blob and the kind.
//!
//! Link ops are answered on the link thread that asked (no UI thread, so
//! the disk write never blocks it); posts run on one worker thread, one at
//! a time with a deadline. Failures are quiet: each new kind of failure is
//! logged once, an unavailable relay or APNs pauses pushing for a while,
//! and nothing is retried.

use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, OnceLock, mpsc},
    time::{Duration, Instant},
};

use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use gpui::Global;
use ring::{
    aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey},
    rand::{SecureRandom, SystemRandom},
};
use sai_link::{Peer, proto::ops};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// How long one post may take.
const POST_TIMEOUT: Duration = Duration::from_secs(10);
/// Pushes one phone may get in [`RATE_WINDOW`]; more are dropped (the
/// relay allows 30 a minute).
const RATE_MAX: usize = 10;
const RATE_WINDOW: Duration = Duration::from_secs(60);
/// Posts waiting for the worker; more are dropped.
const QUEUE: usize = 32;
/// No pushes for this long after the relay says APNs isn't set up (503).
const PAUSE_UNAVAILABLE: Duration = Duration::from_secs(10 * 60);
/// No pushes to a phone for this long after the relay couldn't be reached
/// or said "too many" (429) for it.
const PAUSE_UNREACHABLE: Duration = Duration::from_secs(60);
/// The relay's limit on `sealed` (standard base64).
const SEALED_MAX: usize = 3500;

/// A note for the phone: what the chat needs and where it is.
#[derive(Clone, Debug)]
pub(super) struct Note {
    /// `done`, `approval`, `question` or `error`.
    pub kind: &'static str,
    pub project: String,
    pub chat_id: String,
    pub title: String,
    pub message: String,
}

/// What one phone gave us with `push.enable`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Entry {
    push_id: String,
    send_secret: String,
    /// The AES-256 key, standard base64.
    key: String,
}

/// `push.json`: entries by the phone's public key (standard base64).
type Book = BTreeMap<String, Entry>;

fn book_path(dir: &Path) -> PathBuf {
    dir.join("push.json")
}

/// A missing or unreadable file is an empty book (push is a convenience;
/// the phone sends `push.enable` again on its next connect).
fn load_book(dir: &Path) -> Book {
    std::fs::read(book_path(dir))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

/// Held while `push.json` is read for a change or written, so writes go
/// one at a time and the last one writes the latest book.
static SAVING: Mutex<()> = Mutex::new(());

/// Write the book through a temp file and a rename: owner-only (0600) on
/// Unix; on Windows it inherits the folder's ACL (the user's profile).
fn save_book(dir: &Path, book: &Book) -> io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let path = book_path(dir);
    // Unique per write: two writers never share a temp file.
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = dir.join(format!(".push.json.{}.{n}.tmp", std::process::id()));
    let bytes = serde_json::to_vec_pretty(book).map_err(io::Error::other)?;
    let r = (|| {
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts.open(&tmp)?;
        f.write_all(&bytes)?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, &path)
    })();
    if r.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    r
}

/// Forget `public`'s push settings in the book in `dir` (link is off),
/// on a thread of its own: the read and fsync'd write stay off the UI
/// thread.
pub(super) fn forget_in(dir: &Path, public: &[u8; 32]) {
    let (dir, phone) = (dir.to_path_buf(), STANDARD.encode(public));
    let _ = std::thread::Builder::new()
        .name("link-push-save".into())
        .spawn(move || {
            let _one = lock(&SAVING);
            let mut book = load_book(&dir);
            if book.remove(&phone).is_some()
                && let Err(e) = save_book(&dir, &book)
            {
                eprintln!("sai-rs: push: couldn't save push.json: {e}");
            }
        });
}

/// Seal `plain` for a phone: standard base64 of `nonce(12) ‖ ciphertext
/// ‖ tag(16)`, AES-256-GCM with no associated data (CryptoKit's
/// `AES.GCM.SealedBox(combined:)`).
pub(super) fn seal(key: &[u8; 32], nonce: [u8; NONCE_LEN], plain: &[u8]) -> String {
    let key = LessSafeKey::new(UnboundKey::new(&AES_256_GCM, key).expect("32-byte key"));
    let mut buf = plain.to_vec();
    key.seal_in_place_append_tag(Nonce::assume_unique_for_key(nonce), Aad::empty(), &mut buf)
        .expect("AES-GCM seal");
    let mut out = nonce.to_vec();
    out.extend_from_slice(&buf);
    STANDARD.encode(out)
}

/// Undo [`seal`]; None if the key is wrong or the blob damaged.
#[cfg(test)]
pub(super) fn open(key: &[u8; 32], sealed: &str) -> Option<Vec<u8>> {
    let all = STANDARD.decode(sealed).ok()?;
    if all.len() < NONCE_LEN + 16 {
        return None;
    }
    let (nonce, ct) = all.split_at(NONCE_LEN);
    let key = LessSafeKey::new(UnboundKey::new(&AES_256_GCM, key).ok()?);
    let mut buf = ct.to_vec();
    let nonce = Nonce::try_assume_unique_for_key(nonce).ok()?;
    key.open_in_place(nonce, Aad::empty(), &mut buf)
        .ok()
        .map(|p| p.to_vec())
}

/// Cut `s` to at most `max` chars.
fn cut(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

/// The plaintext the phone decrypts: what to show and which chat a tap
/// opens. Title and message are shortened until the sealed blob fits the
/// relay's limit; None if even the bare note doesn't.
pub(super) fn plaintext(machine: &str, note: &Note) -> Option<Vec<u8>> {
    let (mut title, mut message) = (cut(&note.title, 200), cut(&note.message, 400));
    loop {
        let plain = serde_json::to_vec(&json!({
            "v": 1,
            "kind": note.kind,
            "machine": machine,
            "project": note.project,
            "chat_id": note.chat_id,
            "title": title,
            "message": message,
        }))
        .ok()?;
        // base64 of nonce + plaintext + tag.
        if (NONCE_LEN + plain.len() + 16).div_ceil(3) * 4 <= SEALED_MAX {
            return Some(plain);
        }
        if !message.is_empty() {
            message = cut(&message, message.chars().count() / 2);
        } else if !title.is_empty() {
            title = cut(&title, title.chars().count() / 2);
        } else {
            return None;
        }
    }
}

/// The relay's https base for a link relay URL (`wss://host` →
/// `https://host`).
pub(super) fn relay_base(link_relay: &str) -> String {
    let base = if let Some(rest) = link_relay.strip_prefix("wss://") {
        format!("https://{rest}")
    } else if let Some(rest) = link_relay.strip_prefix("ws://") {
        format!("http://{rest}")
    } else {
        link_relay.to_string()
    };
    base.trim_end_matches('/').to_string()
}

/// One post for the worker.
struct Job {
    /// The phone's key in the book.
    phone: String,
    entry: Entry,
    kind: &'static str,
    plain: Vec<u8>,
}

/// How a post went.
#[derive(Debug, PartialEq, Eq)]
enum Outcome {
    Sent,
    /// The relay no longer knows this secret or phone (401, 404).
    Gone,
    /// APNs isn't set up on the relay, or it is down (503).
    Unavailable,
    /// Too many pushes (429).
    Limited,
    /// No answer, or no connection.
    Unreachable,
    /// Anything else (410, 413, 502, ...).
    Dropped(u16),
}

struct State {
    book: Book,
    /// `push.state` as each connection last said it, by connection id.
    /// `push.state` as each phone last said it, by its key (standard
    /// base64), whichever connection said it: a reconnect inherits it.
    /// A phone that never said counts as in front while connected.
    foreground: HashMap<String, bool>,
    /// When each phone's recent pushes went, for the rate limit.
    recent: HashMap<String, VecDeque<Instant>>,
    /// No posts at all before this (APNs isn't set up on the relay).
    paused_until: Option<Instant>,
    /// No posts to a phone before this (the relay was unreachable, or
    /// said "too many", for it).
    phone_paused: HashMap<String, Instant>,
    /// The last failure logged, so each is logged once.
    logged: Option<String>,
}

struct Inner {
    dir: PathBuf,
    /// This desktop's id, as the phone knows it (set once the server has
    /// its identity).
    machine: OnceLock<String>,
    base: Mutex<String>,
    state: Mutex<State>,
    jobs: Mutex<Option<mpsc::SyncSender<Job>>>,
}

/// The push sender of one running link server.
#[derive(Clone)]
pub(super) struct Push(Arc<Inner>);

/// The running server's [`Push`], for revoking with link on.
pub(super) struct PushGlobal(pub(super) Push);

impl Global for PushGlobal {}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

fn bad(what: &str) -> String {
    format!("missing or bad argument: {what}")
}

/// `s` is `len` chars of unpadded base64url.
fn b64url_of_len(s: &str, len: usize) -> bool {
    s.len() == len
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        && URL_SAFE_NO_PAD.decode(s).is_ok()
}

impl Push {
    /// The sender for the link folder `dir` and the relay at `base`
    /// (https).
    pub(super) fn new(dir: PathBuf, base: String) -> Push {
        let book = load_book(&dir);
        Push(Arc::new(Inner {
            dir,
            machine: OnceLock::new(),
            base: Mutex::new(base),
            state: Mutex::new(State {
                book,
                foreground: HashMap::new(),
                recent: HashMap::new(),
                paused_until: None,
                phone_paused: HashMap::new(),
                logged: None,
            }),
            jobs: Mutex::new(None),
        }))
    }

    /// Write the book as it is now (never under the state lock).
    fn persist(&self) -> io::Result<()> {
        let _one = lock(&SAVING);
        let book = lock(&self.0.state).book.clone();
        save_book(&self.0.dir, &book)
    }

    /// [`Self::persist`] on a thread of its own (from the UI thread).
    fn persist_later(&self) {
        let me = self.clone();
        let spawned = std::thread::Builder::new()
            .name("link-push-save".into())
            .spawn(move || {
                if let Err(e) = me.persist() {
                    eprintln!("sai-rs: push: couldn't save push.json: {e}");
                }
            });
        if let Err(e) = spawned {
            eprintln!("sai-rs: push: couldn't save push.json: {e}");
        }
    }

    /// This desktop's id (`DesktopId`), which notes carry.
    pub(super) fn set_machine(&self, id: String) {
        let _ = self.0.machine.set(id);
    }

    /// Point at another relay (tests).
    #[cfg(test)]
    pub(super) fn set_base(&self, base: String) {
        *lock(&self.0.base) = base;
    }

    /// Answer a `push.*` op from `peer`, or None for any other op. Runs on
    /// the link thread that asked.
    pub(super) fn request(
        &self,
        peer: &Peer,
        op: &str,
        args: &Value,
    ) -> Option<Result<Value, String>> {
        let r = match op {
            ops::PUSH_ENABLE => self.enable(peer, args),
            ops::PUSH_DISABLE => {
                self.forget(&peer.public);
                Ok(())
            }
            ops::PUSH_STATE => match args.get("foreground").and_then(Value::as_bool) {
                Some(fg) => {
                    lock(&self.0.state)
                        .foreground
                        .insert(STANDARD.encode(peer.public), fg);
                    Ok(())
                }
                None => Err(bad("foreground")),
            },
            _ => return None,
        };
        Some(r.map(|()| json!({})))
    }

    fn enable(&self, peer: &Peer, args: &Value) -> Result<(), String> {
        let s = |k: &str| args.get(k).and_then(Value::as_str).unwrap_or_default();
        let (push_id, send_secret, key) = (s("push_id"), s("send_secret"), s("key"));
        if !b64url_of_len(push_id, 22) {
            return Err(bad("push_id"));
        }
        if !b64url_of_len(send_secret, 43) {
            return Err(bad("send_secret"));
        }
        if STANDARD.decode(key).map(|k| k.len()) != Ok(32) {
            return Err(bad("key"));
        }
        let entry = Entry {
            push_id: push_id.into(),
            send_secret: send_secret.into(),
            key: key.into(),
        };
        let phone = STANDARD.encode(peer.public);
        {
            let mut st = lock(&self.0.state);
            if st.book.get(&phone) == Some(&entry) {
                return Ok(());
            }
            st.phone_paused.remove(&phone);
            st.book.insert(phone, entry);
        }
        // On the link thread that asked, outside the lock.
        self.persist()
            .map_err(|e| format!("couldn't save push settings: {e}"))
    }

    /// Forget `public`'s push settings (`push.disable`, or the pairing was
    /// revoked).
    /// The write happens on a thread of its own.
    pub(super) fn forget(&self, public: &[u8; 32]) {
        if self.drop_entry(&STANDARD.encode(public), |_| true) {
            self.persist_later();
        }
    }

    /// Drop `phone`'s entry if `still(entry)`, in memory; true if it went.
    fn drop_entry(&self, phone: &str, still: impl FnOnce(&Entry) -> bool) -> bool {
        let mut st = lock(&self.0.state);
        if !st.book.get(phone).is_some_and(still) {
            return false;
        }
        st.book.remove(phone);
        st.phone_paused.remove(phone);
        true
    }

    /// Whether a phone with push settings gets this note: it is still
    /// paired, and it has no live connection or last said it is in the
    /// background.
    /// `peers` are the live connections, `paired` the paired keys.
    pub(super) fn notify(&self, note: &Note, peers: &[Peer], paired: &[[u8; 32]]) {
        let now = Instant::now();
        let jobs: Vec<Job> = {
            let mut st = lock(&self.0.state);
            if st.paused_until.is_some_and(|t| now < t) {
                return;
            }
            st.phone_paused.retain(|_, t| now < *t);
            let State {
                book,
                foreground,
                recent,
                phone_paused,
                ..
            } = &mut *st;
            let mut jobs = Vec::new();
            for (phone, entry) in book.iter() {
                let Ok(public) = STANDARD.decode(phone) else {
                    continue;
                };
                if !paired.iter().any(|p| p[..] == public[..]) {
                    continue;
                }
                let connected = peers.iter().any(|p| p.public[..] == public[..]);
                let in_front = connected && foreground.get(phone).copied().unwrap_or(true);
                if in_front || phone_paused.contains_key(phone) {
                    continue;
                }
                let sent = recent.entry(phone.clone()).or_default();
                while sent
                    .front()
                    .is_some_and(|t| now.duration_since(*t) > RATE_WINDOW)
                {
                    sent.pop_front();
                }
                if sent.len() >= RATE_MAX {
                    continue;
                }
                let machine = self.0.machine.get().map_or("", String::as_str);
                let Some(plain) = plaintext(machine, note) else {
                    continue;
                };
                sent.push_back(now);
                jobs.push(Job {
                    phone: phone.clone(),
                    entry: entry.clone(),
                    kind: note.kind,
                    plain,
                });
            }
            jobs
        };
        if jobs.is_empty() {
            return;
        }
        let tx = self.worker();
        for job in jobs {
            // A full queue drops the push: never block the UI thread.
            let _ = tx.try_send(job);
        }
    }

    /// The worker's queue, started on first use.
    fn worker(&self) -> mpsc::SyncSender<Job> {
        let mut jobs = lock(&self.0.jobs);
        if let Some(tx) = jobs.as_ref() {
            return tx.clone();
        }
        let (tx, rx) = mpsc::sync_channel::<Job>(QUEUE);
        // The worker holds only a weak handle: it ends with the server.
        let weak = Arc::downgrade(&self.0);
        let spawned = std::thread::Builder::new()
            .name("link-push".into())
            .spawn(move || {
                let agent = agent();
                while let Ok(job) = rx.recv() {
                    let Some(inner) = weak.upgrade() else { break };
                    Push(inner).run(&agent, job);
                }
            });
        if let Err(e) = spawned {
            eprintln!("sai-rs: push: couldn't start its thread: {e}");
        }
        *jobs = Some(tx.clone());
        tx
    }

    /// Post one job and act on the answer (worker thread).
    fn run(&self, agent: &ureq::Agent, job: Job) {
        {
            let st = lock(&self.0.state);
            let now = Instant::now();
            if st.paused_until.is_some_and(|t| now < t)
                || st.phone_paused.get(&job.phone).is_some_and(|t| now < *t)
            {
                return;
            }
        }
        let outcome = self.post(agent, &job);
        let now = Instant::now();
        let note = match &outcome {
            Outcome::Sent => None,
            Outcome::Gone => {
                // Already on the worker thread: write here.
                if self.drop_entry(&job.phone, |e| *e == job.entry)
                    && let Err(e) = self.persist()
                {
                    eprintln!("sai-rs: push: couldn't save push.json: {e}");
                }
                Some("the relay no longer knows a phone; its notifications are off until it enables them again".to_string())
            }
            Outcome::Unavailable => {
                lock(&self.0.state).paused_until = Some(now + PAUSE_UNAVAILABLE);
                Some("the relay can't send notifications now (APNs unavailable)".to_string())
            }
            Outcome::Limited => {
                lock(&self.0.state)
                    .phone_paused
                    .insert(job.phone.clone(), now + PAUSE_UNREACHABLE);
                Some("the relay says too many notifications".to_string())
            }
            Outcome::Unreachable => {
                lock(&self.0.state)
                    .phone_paused
                    .insert(job.phone.clone(), now + PAUSE_UNREACHABLE);
                Some("couldn't reach the relay".to_string())
            }
            Outcome::Dropped(code) => Some(format!("the relay refused a notification ({code})")),
        };
        let mut st = lock(&self.0.state);
        match note {
            None => st.logged = None,
            Some(n) if st.logged.as_ref() != Some(&n) => {
                eprintln!("sai-rs: push: {n}");
                st.logged = Some(n);
            }
            Some(_) => {}
        }
    }

    fn post(&self, agent: &ureq::Agent, job: &Job) -> Outcome {
        let Ok(key) = <[u8; 32]>::try_from(STANDARD.decode(&job.entry.key).unwrap_or_default())
        else {
            return Outcome::Dropped(0);
        };
        let mut nonce = [0u8; NONCE_LEN];
        if SystemRandom::new().fill(&mut nonce).is_err() {
            return Outcome::Dropped(0);
        }
        let body = json!({
            "pushId": job.entry.push_id,
            "sendSecret": job.entry.send_secret,
            "sealed": seal(&key, nonce, &job.plain),
            "kind": job.kind,
        });
        let url = format!("{}/v1/push", lock(&self.0.base));
        let mut resp = match agent.post(&url).send_json(&body) {
            Ok(r) => r,
            Err(_) => return Outcome::Unreachable,
        };
        match resp.status().as_u16() {
            200..=299 => Outcome::Sent,
            code @ (401 | 404) => {
                // Only the relay's own `{error}` answer: a misrouted URL's
                // HTML 404 must not wipe the phone's settings.
                let text = resp
                    .body_mut()
                    .with_config()
                    .limit(2048)
                    .read_to_string()
                    .unwrap_or_default();
                let relay = serde_json::from_str::<Value>(&text)
                    .ok()
                    .is_some_and(|v| v.get("error").is_some_and(Value::is_string));
                if relay {
                    Outcome::Gone
                } else {
                    Outcome::Dropped(code)
                }
            }
            503 => Outcome::Unavailable,
            429 => Outcome::Limited,
            code => Outcome::Dropped(code),
        }
    }
}

fn agent() -> ureq::Agent {
    // ring, as the rest of the app uses (sai-github installs the same).
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_global(Some(POST_TIMEOUT))
        .build()
        .into()
}

#[cfg(test)]
mod tests {
    use std::{
        io::{BufRead, BufReader, Read},
        net::TcpListener,
    };

    use gpui::TestAppContext;
    use sai_link::LinkClient;

    use super::super::tests::{T, call, setup, until, wait};
    use super::super::*;
    use super::*;
    use crate::notifications;

    /// One request the relay got.
    #[derive(Clone, Debug)]
    struct Got {
        path: String,
        body: Value,
        raw: String,
    }

    /// A relay on loopback that records each request and answers with
    /// `answer` (status and body).
    struct Relay {
        url: String,
        got: Arc<Mutex<Vec<Got>>>,
        answer: Arc<Mutex<(u16, String)>>,
        /// Answers for one `pushId`, before `answer`.
        by_id: Arc<Mutex<HashMap<String, (u16, String)>>>,
    }

    impl Relay {
        fn start() -> Relay {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("http://{}", l.local_addr().unwrap());
            let got = Arc::new(Mutex::new(Vec::new()));
            let answer = Arc::new(Mutex::new((202, r#"{"ok":true}"#.to_string())));
            let by_id = Arc::new(Mutex::new(HashMap::<String, (u16, String)>::new()));
            let (g, a, b) = (got.clone(), answer.clone(), by_id.clone());
            std::thread::spawn(move || {
                for s in l.incoming() {
                    let Ok(mut s) = s else { break };
                    let mut r = BufReader::new(s.try_clone().unwrap());
                    let mut line = String::new();
                    r.read_line(&mut line).unwrap();
                    let path = line.split(' ').nth(1).unwrap_or_default().to_string();
                    let mut len = 0;
                    loop {
                        let mut h = String::new();
                        r.read_line(&mut h).unwrap();
                        if h.trim().is_empty() {
                            break;
                        }
                        if let Some(v) = h.to_ascii_lowercase().strip_prefix("content-length:") {
                            len = v.trim().parse().unwrap();
                        }
                    }
                    let mut body = vec![0; len];
                    r.read_exact(&mut body).unwrap();
                    let raw = String::from_utf8(body).unwrap();
                    let body: Value = serde_json::from_str(&raw).unwrap();
                    let id = body["pushId"].as_str().unwrap_or_default().to_string();
                    let (code, text) = b
                        .lock()
                        .unwrap()
                        .get(&id)
                        .cloned()
                        .unwrap_or_else(|| a.lock().unwrap().clone());
                    g.lock().unwrap().push(Got { path, body, raw });
                    let _ = write!(
                        s,
                        "HTTP/1.1 {code} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{text}",
                        text.len()
                    );
                }
            });
            Relay {
                url,
                got,
                answer,
                by_id,
            }
        }

        fn got(&self) -> Vec<Got> {
            self.got.lock().unwrap().clone()
        }

        fn answer(&self, code: u16, body: &str) {
            *self.answer.lock().unwrap() = (code, body.to_string());
        }

        fn answer_for(&self, push_id: &str, code: u16, body: &str) {
            self.by_id
                .lock()
                .unwrap()
                .insert(push_id.into(), (code, body.to_string()));
        }
    }

    const PUSH_ID: &str = "AQIDBAUGBwgJCgsMDQ4PEA";
    const SECRET: &str = "ICEiIyQlJicoKSorLC0uLzAxMjM0NTY3ODk6Ozw9Pj8";
    const KEY: [u8; 32] = [7; 32];

    fn enable_args(push_id: &str) -> Value {
        json!({"push_id": push_id, "send_secret": SECRET, "key": STANDARD.encode(KEY)})
    }

    /// Point the server's sender at `relay`.
    fn use_relay(cx: &mut TestAppContext, relay: &Relay) {
        cx.update(|cx| cx.global::<PushGlobal>().0.set_base(relay.url.clone()));
    }

    /// A chat in the fixture's project asks for something (`kind` as the
    /// desktop's notifications have it).
    fn emit(
        fx: &super::super::tests::Fx,
        kind: notifications::Kind,
        title: &str,
        cx: &mut TestAppContext,
    ) {
        fx.model.update(cx, |_, cx| {
            cx.emit(ProjectEvent::Notify {
                kind,
                chat_id: "c-secret-chat".into(),
                title: title.into(),
                message: "message for the phone".into(),
            })
        });
        cx.run_until_parked();
    }

    fn req(
        cx: &mut TestAppContext,
        client: &Arc<LinkClient>,
        op: &str,
        args: Value,
    ) -> Result<Value, String> {
        let (tx, rx) = mpsc::channel();
        let (c, op) = (client.clone(), op.to_string());
        std::thread::spawn(move || {
            let _ = tx.send(c.request(&op, args, T));
        });
        wait(cx, || rx.try_recv().ok())
    }

    /// Wait until the relay got `n` requests.
    fn got_n(cx: &mut TestAppContext, relay: &Relay, n: usize) -> Vec<Got> {
        until(cx, |_| relay.got().len() >= n);
        relay.got()
    }

    #[gpui::test]
    fn notify_pushes_only_when_phone_not_foreground(cx: &mut TestAppContext) {
        let fx = setup(cx);
        let relay = Relay::start();
        use_relay(cx, &relay);
        call(cx, &fx, "push.enable", enable_args(PUSH_ID)).unwrap();
        // Connected and never said otherwise: in the foreground.
        emit(&fx, notifications::Kind::Done, "one", cx);
        call(cx, &fx, "push.state", json!({"foreground": false})).unwrap();
        emit(&fx, notifications::Kind::NeedsYou, "two", cx);
        let got = got_n(cx, &relay, 1);
        assert_eq!(got[0].path, "/v1/push");
        assert_eq!(got[0].body["kind"], "approval");
        assert_eq!(got[0].body["pushId"], PUSH_ID);
        assert_eq!(got[0].body["sendSecret"], SECRET);
        call(cx, &fx, "push.state", json!({"foreground": true})).unwrap();
        emit(&fx, notifications::Kind::Done, "three", cx);
        // Gone from the link altogether: pushed again.
        fx.client.close();
        until(cx, |cx| cx.update(|cx| peers(cx).is_empty()));
        emit(&fx, notifications::Kind::Failed, "four", cx);
        let got = got_n(cx, &relay, 2);
        // The worker posts in order: "three" never went.
        assert_eq!(got[1].body["kind"], "error");
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(relay.got().len(), 2);
        // Agent notes aren't one of the protocol's kinds.
        emit(&fx, notifications::Kind::Agent, "five", cx);
        emit(&fx, notifications::Kind::Done, "six", cx);
        let got = got_n(cx, &relay, 3);
        assert_eq!(got[2].body["kind"], "done");
        cx.update(stop);
    }

    #[gpui::test]
    fn revoked_phone_gets_no_push(cx: &mut TestAppContext) {
        let fx = setup(cx);
        let relay = Relay::start();
        use_relay(cx, &relay);
        call(cx, &fx, "push.enable", enable_args(PUSH_ID)).unwrap();
        call(cx, &fx, "push.state", json!({"foreground": false})).unwrap();
        let other = fx.pair_another("iPad", cx);
        let other_id = "BQIDBAUGBwgJCgsMDQ4PEA";
        req(cx, &other, "push.enable", enable_args(other_id)).unwrap();
        req(cx, &other, "push.state", json!({"foreground": false})).unwrap();
        let first = sai_link::Identity::load_or_create(&fx.dev).unwrap().public;
        let book = std::fs::read_to_string(fx.desk.join("push.json")).unwrap();
        assert!(book.contains(PUSH_ID), "{book}");
        cx.update(|cx| revoke(cx, &first).unwrap());
        // The secret went with the pairing, on disk too (written off the
        // UI thread).
        until(cx, |_| {
            !std::fs::read_to_string(fx.desk.join("push.json"))
                .unwrap()
                .contains(PUSH_ID)
        });
        let book = std::fs::read_to_string(fx.desk.join("push.json")).unwrap();
        assert!(book.contains(other_id), "{book}");
        emit(&fx, notifications::Kind::NeedsYou, "after revoke", cx);
        let got = got_n(cx, &relay, 1);
        std::thread::sleep(Duration::from_millis(100));
        let got_now = relay.got();
        assert_eq!(got_now.len(), 1, "{got_now:?}");
        assert_eq!(got[0].body["pushId"], other_id);
        other.close();
        cx.update(stop);
        // With link off, revoking clears the file as well.
        cx.update(|cx| {
            let other_pub = PairingStore::load(&fx.desk).unwrap().list()[0].public;
            revoke(cx, &other_pub).unwrap();
        });
        until(cx, |_| {
            !std::fs::read_to_string(fx.desk.join("push.json"))
                .unwrap()
                .contains(other_id)
        });
    }

    #[gpui::test]
    fn a_reconnect_inherits_background_state(cx: &mut TestAppContext) {
        let fx = setup(cx);
        let relay = Relay::start();
        use_relay(cx, &relay);
        call(cx, &fx, "push.enable", enable_args(PUSH_ID)).unwrap();
        call(cx, &fx, "push.state", json!({"foreground": false})).unwrap();
        // The link drops and comes back before the phone says anything.
        fx.client.close();
        until(cx, |cx| cx.update(|cx| peers(cx).is_empty()));
        let again = fx.reconnect();
        until(cx, |cx| cx.update(|cx| !peers(cx).is_empty()));
        emit(&fx, notifications::Kind::Done, "x", cx);
        got_n(cx, &relay, 1);
        // Until it says it's in front.
        req(cx, &again, "push.state", json!({"foreground": true})).unwrap();
        emit(&fx, notifications::Kind::Done, "y", cx);
        std::thread::sleep(Duration::from_millis(200));
        cx.run_until_parked();
        assert_eq!(relay.got().len(), 1);
        again.close();
        cx.update(stop);
    }

    #[gpui::test]
    fn one_phones_429_doesnt_stop_another(cx: &mut TestAppContext) {
        let fx = setup(cx);
        let relay = Relay::start();
        use_relay(cx, &relay);
        relay.answer_for(PUSH_ID, 429, r#"{"error":"rate_limited"}"#);
        call(cx, &fx, "push.enable", enable_args(PUSH_ID)).unwrap();
        call(cx, &fx, "push.state", json!({"foreground": false})).unwrap();
        let other = fx.pair_another("iPad", cx);
        let other_id = "BQIDBAUGBwgJCgsMDQ4PEA";
        req(cx, &other, "push.enable", enable_args(other_id)).unwrap();
        req(cx, &other, "push.state", json!({"foreground": false})).unwrap();
        emit(&fx, notifications::Kind::Done, "x", cx);
        got_n(cx, &relay, 2);
        // The limited phone is paused; the other one isn't.
        until(cx, |cx| {
            cx.update(|cx| {
                !lock(&cx.global::<PushGlobal>().0.0.state)
                    .phone_paused
                    .is_empty()
            })
        });
        emit(&fx, notifications::Kind::Done, "y", cx);
        let got = got_n(cx, &relay, 3);
        assert_eq!(got[2].body["pushId"], other_id);
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(relay.got().len(), 3);
        other.close();
        fx.stop(cx);
    }

    #[gpui::test]
    fn payload_is_sealed(cx: &mut TestAppContext) {
        let fx = setup(cx);
        let relay = Relay::start();
        use_relay(cx, &relay);
        call(cx, &fx, "push.enable", enable_args(PUSH_ID)).unwrap();
        call(cx, &fx, "push.state", json!({"foreground": false})).unwrap();
        emit(&fx, notifications::Kind::NeedsYou, "secret chat title", cx);
        let got = got_n(cx, &relay, 1).remove(0);
        // Nothing readable reaches the relay: only ids, the kind and the
        // sealed blob.
        let root = fx.root.to_string_lossy().to_string();
        for plain in [
            "secret chat title",
            "message for the phone",
            "c-secret-chat",
            &root,
        ] {
            assert!(!got.raw.contains(plain), "{plain} in {}", got.raw);
        }
        let mut keys: Vec<&str> = got
            .body
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort();
        assert_eq!(keys, ["kind", "pushId", "sealed", "sendSecret"]);
        let sealed = got.body["sealed"].as_str().unwrap();
        assert!(open(&[8; 32], sealed).is_none());
        let plain: Value = serde_json::from_slice(&open(&KEY, sealed).unwrap()).unwrap();
        let machine = cx.update(|cx| {
            let s = cx.global::<LinkHandle>().0.as_ref().unwrap();
            sai_link::DesktopId::of(&s.public_key()).0
        });
        assert_eq!(
            plain,
            json!({
                "v": 1,
                "kind": "approval",
                "machine": machine,
                "project": root,
                "chat_id": "c-secret-chat",
                "title": "secret chat title",
                "message": "message for the phone",
            })
        );
        fx.stop(cx);
    }

    #[gpui::test]
    fn push_ops_check_their_args_and_disable_forgets(cx: &mut TestAppContext) {
        let fx = setup(cx);
        let relay = Relay::start();
        use_relay(cx, &relay);
        for (k, v) in [("push_id", "short"), ("send_secret", "x"), ("key", "AAAA")] {
            let mut a = enable_args(PUSH_ID);
            a[k] = json!(v);
            let e = call(cx, &fx, "push.enable", a).unwrap_err();
            assert!(e.contains(k), "{e}");
        }
        let e = call(cx, &fx, "push.state", json!({})).unwrap_err();
        assert!(e.contains("foreground"), "{e}");
        call(cx, &fx, "push.enable", enable_args(PUSH_ID)).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let m = std::fs::metadata(fx.desk.join("push.json")).unwrap();
            assert_eq!(m.permissions().mode() & 0o777, 0o600);
        }
        call(cx, &fx, "push.disable", json!({})).unwrap();
        call(cx, &fx, "push.state", json!({"foreground": false})).unwrap();
        emit(&fx, notifications::Kind::Done, "x", cx);
        std::thread::sleep(Duration::from_millis(200));
        cx.run_until_parked();
        assert!(relay.got().is_empty());
        fx.stop(cx);
    }

    #[gpui::test]
    fn relay_that_forgot_the_phone_drops_its_settings(cx: &mut TestAppContext) {
        let fx = setup(cx);
        let relay = Relay::start();
        use_relay(cx, &relay);
        relay.answer(401, r#"{"error":"unauthorized"}"#);
        call(cx, &fx, "push.enable", enable_args(PUSH_ID)).unwrap();
        call(cx, &fx, "push.state", json!({"foreground": false})).unwrap();
        emit(&fx, notifications::Kind::Done, "x", cx);
        got_n(cx, &relay, 1);
        until(cx, |_| {
            !std::fs::read_to_string(fx.desk.join("push.json"))
                .unwrap()
                .contains(PUSH_ID)
        });
        relay.answer(202, r#"{"ok":true}"#);
        emit(&fx, notifications::Kind::Done, "y", cx);
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(relay.got().len(), 1);
        fx.stop(cx);
    }

    #[gpui::test]
    fn unavailable_relay_pauses_pushes(cx: &mut TestAppContext) {
        let fx = setup(cx);
        let relay = Relay::start();
        use_relay(cx, &relay);
        relay.answer(503, r#"{"error":"apns_not_configured"}"#);
        call(cx, &fx, "push.enable", enable_args(PUSH_ID)).unwrap();
        call(cx, &fx, "push.state", json!({"foreground": false})).unwrap();
        emit(&fx, notifications::Kind::Done, "x", cx);
        got_n(cx, &relay, 1);
        until(cx, |cx| {
            cx.update(|cx| {
                lock(&cx.global::<PushGlobal>().0.0.state)
                    .paused_until
                    .is_some()
            })
        });
        for _ in 0..5 {
            emit(&fx, notifications::Kind::Done, "again", cx);
        }
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(relay.got().len(), 1);
        // The settings stay: APNs may be set up later.
        let book = std::fs::read_to_string(fx.desk.join("push.json")).unwrap();
        assert!(book.contains(PUSH_ID));
        fx.stop(cx);
    }

    #[test]
    fn rate_limit_per_phone() {
        let dir = tempfile::tempdir().unwrap();
        let push = Push::new(dir.path().into(), "http://127.0.0.1:9".into());
        let phone = [3u8; 32];
        let peer = Peer {
            public: phone,
            name: "p".into(),
            kind: sai_link::PeerKind::Phone,
            conn: 1,
        };
        push.request(&peer, "push.enable", &enable_args(PUSH_ID))
            .unwrap()
            .unwrap();
        let note = Note {
            kind: "done",
            project: "/p".into(),
            chat_id: "c".into(),
            title: "t".into(),
            message: "m".into(),
        };
        for _ in 0..RATE_MAX + 5 {
            push.notify(&note, &[], &[phone]);
        }
        let st = lock(&push.0.state);
        assert_eq!(st.recent[&STANDARD.encode(phone)].len(), RATE_MAX);
    }

    #[test]
    fn long_notes_are_cut_to_fit_the_relay() {
        let note = Note {
            kind: "question",
            project: "/p".into(),
            chat_id: "c".into(),
            title: "t".repeat(5000),
            message: "\u{1F600}".repeat(5000),
        };
        let plain = plaintext("m", &note).unwrap();
        let sealed = seal(&KEY, [0; 12], &plain);
        assert!(sealed.len() <= SEALED_MAX);
        let v: Value = serde_json::from_slice(&plain).unwrap();
        assert_eq!(v["chat_id"], "c");
        let huge = Note {
            project: "/".repeat(4000),
            ..note
        };
        assert!(plaintext("m", &huge).is_none());
    }

    #[test]
    fn relay_base_from_link_url() {
        assert_eq!(
            relay_base("wss://sai-assist-relay.project96.workers.dev"),
            "https://sai-assist-relay.project96.workers.dev"
        );
        assert_eq!(relay_base("ws://127.0.0.1:8787/"), "http://127.0.0.1:8787");
    }

    /// `fixtures/v1/push/sealed.json` is what this code seals (the phone
    /// opens the same bytes with CryptoKit). `SAI_UPDATE_FIXTURES=1`
    /// rewrites it.
    #[test]
    fn push_fixture_is_desktop_output() {
        let path =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../link/fixtures/v1/push/sealed.json");
        let key: [u8; 32] = std::array::from_fn(|i| 64 + i as u8);
        let nonce: [u8; 12] = std::array::from_fn(|i| i as u8);
        let note = Note {
            kind: "approval",
            project: "/home/u/code/app".into(),
            chat_id: "c1".into(),
            title: "Run cargo test".into(),
            message: "cargo test -p app".into(),
        };
        let plain = plaintext("egqkm322atir3qvb43ysijvge4", &note).unwrap();
        let want = json!({
            "key": STANDARD.encode(key),
            "nonce": STANDARD.encode(nonce),
            "plain": serde_json::from_slice::<Value>(&plain).unwrap(),
            "plain_text": String::from_utf8(plain.clone()).unwrap(),
            "sealed": seal(&key, nonce, &plain),
        });
        if std::env::var_os("SAI_UPDATE_FIXTURES").is_some() {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, serde_json::to_string_pretty(&want).unwrap() + "\n").unwrap();
        }
        let have: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(have, want);
        let sealed = have["sealed"].as_str().unwrap();
        assert_eq!(open(&key, sealed).unwrap(), plain);
    }
}
