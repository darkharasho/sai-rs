//! Machine identity key and the paired-devices store.

use std::io::{self, Write};
use std::path::{Path, PathBuf};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use blake2::{Blake2s256, Digest};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

const NOISE_PATTERN: &str = "Noise_IK_25519_ChaChaPoly_BLAKE2s";

fn other(e: impl std::fmt::Display) -> io::Error {
    io::Error::other(e.to_string())
}

/// The temp file for one write of `path`: unique per process and write,
/// so two writers at once (two stores of one folder) never share one and
/// each rename finds its own file.
fn temp_path(path: &Path) -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    path.with_file_name(format!(".{name}.{}.{n}.tmp", std::process::id()))
}

/// Write `bytes` to `path` via a temp file in the same dir plus rename.
fn write_atomic(path: &Path, bytes: &[u8], secret: bool) -> io::Result<()> {
    let tmp = temp_path(path);
    let r = write_then_rename(&tmp, path, bytes, secret);
    if r.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    r
}

fn write_then_rename(tmp: &Path, path: &Path, bytes: &[u8], secret: bool) -> io::Result<()> {
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    if secret {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    #[cfg(not(unix))]
    let _ = secret;
    let mut f = opts.open(tmp)?;
    f.write_all(bytes)?;
    f.sync_all()?;
    drop(f);
    std::fs::rename(tmp, path)
}

/// This machine's long-term Noise static keypair.
#[derive(Clone)]
pub struct Identity {
    pub private: [u8; 32],
    pub public: [u8; 32],
}

impl std::fmt::Debug for Identity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Identity")
            .field("public", &self.public)
            .finish_non_exhaustive()
    }
}

impl Identity {
    /// Load `dir/identity.key` (private ++ public, 64 bytes), creating it
    /// (mode 0600) when absent. A file of the wrong size is an error, never
    /// silently replaced.
    pub fn load_or_create(dir: &Path) -> io::Result<Identity> {
        let path = dir.join("identity.key");
        match std::fs::read(&path) {
            Ok(b) => {
                if b.len() != 64 {
                    return Err(other("identity.key is not 64 bytes"));
                }
                let mut private = [0u8; 32];
                let mut public = [0u8; 32];
                private.copy_from_slice(&b[..32]);
                public.copy_from_slice(&b[32..]);
                Ok(Identity { private, public })
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                std::fs::create_dir_all(dir)?;
                let id = Identity::generate()?;
                let mut bytes = Vec::with_capacity(64);
                bytes.extend_from_slice(&id.private);
                bytes.extend_from_slice(&id.public);
                write_atomic(&path, &bytes, true)?;
                Ok(id)
            }
            Err(e) => Err(e),
        }
    }

    /// A fresh keypair, kept in memory only.
    pub fn generate() -> io::Result<Identity> {
        let kp = snow::Builder::new(NOISE_PATTERN.parse().map_err(other)?)
            .generate_keypair()
            .map_err(other)?;
        let mut private = [0u8; 32];
        private.copy_from_slice(&kp.private);
        Ok(Identity::from_private(&private))
    }

    /// The identity whose X25519 private key is `private` (kept elsewhere,
    /// e.g. a phone's keychain). Nothing touches the disk.
    pub fn from_private(private: &[u8; 32]) -> Identity {
        let public = curve25519_dalek::montgomery::MontgomeryPoint::mul_base_clamped(*private);
        Identity {
            private: *private,
            public: public.to_bytes(),
        }
    }
}

/// Short stable id of a public key: 26 chars of lowercase base32.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct DesktopId(pub String);

impl DesktopId {
    pub fn of(public: &[u8; 32]) -> DesktopId {
        let hash = Blake2s256::digest(public);
        let mut s = base32::encode(base32::Alphabet::Rfc4648Lower { padding: false }, &hash);
        s.truncate(26);
        DesktopId(s)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PeerKind {
    Phone,
    Tablet,
    Desktop,
}

mod b64_key {
    use super::*;

    pub fn serialize<S: Serializer>(k: &[u8; 32], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&STANDARD.encode(k))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<[u8; 32], D::Error> {
        let s = String::deserialize(d)?;
        let v = STANDARD.decode(s).map_err(serde::de::Error::custom)?;
        v.try_into()
            .map_err(|_| serde::de::Error::custom("public key must be 32 bytes"))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pairing {
    pub name: String,
    #[serde(with = "b64_key")]
    pub public: [u8; 32],
    pub kind: PeerKind,
    pub added: u64,
    #[serde(default)]
    pub last_seen: Option<u64>,
    #[serde(default)]
    pub relay: Option<String>,
    #[serde(default)]
    pub lan_addr: Option<String>,
    #[serde(default)]
    pub may_open_workspaces: bool,
    #[serde(default)]
    pub may_start_agent_chats: bool,
}

/// Paired devices, persisted as `dir/pairings.json`.
#[derive(Debug)]
pub struct PairingStore {
    path: PathBuf,
    items: Vec<Pairing>,
}

impl PairingStore {
    /// A missing file is an empty store; an unreadable or corrupt one is an
    /// error and is left untouched.
    pub fn load(dir: &Path) -> io::Result<Self> {
        let path = dir.join("pairings.json");
        let items = match std::fs::read(&path) {
            Ok(b) => serde_json::from_slice(&b).map_err(other)?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(e),
        };
        Ok(PairingStore { path, items })
    }

    pub fn list(&self) -> &[Pairing] {
        &self.items
    }

    pub fn find(&self, public: &[u8; 32]) -> Option<&Pairing> {
        self.items.iter().find(|p| &p.public == public)
    }

    /// Adds, replacing any entry with the same public key.
    pub fn add(&mut self, pairing: Pairing) -> io::Result<()> {
        let mut next = self.items.clone();
        next.retain(|p| p.public != pairing.public);
        next.push(pairing);
        self.commit(next)
    }

    pub fn revoke(&mut self, public: &[u8; 32]) -> io::Result<bool> {
        let mut next = self.items.clone();
        next.retain(|p| &p.public != public);
        if next.len() == self.items.len() {
            return Ok(false);
        }
        self.commit(next)?;
        Ok(true)
    }

    /// Change the pairing with key `public` in place. False when there is
    /// none.
    pub fn update(&mut self, public: &[u8; 32], f: impl FnOnce(&mut Pairing)) -> io::Result<bool> {
        let mut next = self.items.clone();
        let Some(p) = next.iter_mut().find(|p| &p.public == public) else {
            return Ok(false);
        };
        f(p);
        self.commit(next)?;
        Ok(true)
    }

    pub fn touch(&mut self, public: &[u8; 32], now: u64) -> io::Result<()> {
        let mut next = self.items.clone();
        if let Some(p) = next.iter_mut().find(|p| &p.public == public) {
            p.last_seen = Some(now);
            self.commit(next)?;
        }
        Ok(())
    }

    /// Persist first, then adopt, so memory never gets ahead of disk.
    fn commit(&mut self, next: Vec<Pairing>) -> io::Result<()> {
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let bytes = serde_json::to_vec_pretty(&next).map_err(other)?;
        write_atomic(&self.path, &bytes, false)?;
        self.items = next;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pairing(name: &str, b: u8) -> Pairing {
        Pairing {
            name: name.into(),
            public: [b; 32],
            kind: PeerKind::Phone,
            added: 1,
            last_seen: None,
            relay: None,
            lan_addr: None,
            may_open_workspaces: false,
            may_start_agent_chats: false,
        }
    }

    /// Pinned to the relay's TypeScript `desktopId` (relay/test/link.test.ts).
    #[test]
    fn desktop_id_vector() {
        assert_eq!(DesktopId::of(&[7u8; 32]).0, "egqkm322atir3qvb43ysijvge4");
    }

    #[test]
    fn persists_across_loads() {
        let tmp = tempfile::tempdir().unwrap();
        let a = Identity::load_or_create(tmp.path()).unwrap();
        let b = Identity::load_or_create(tmp.path()).unwrap();
        assert_eq!(a.public, b.public);
        assert_eq!(a.private, b.private);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let m = std::fs::metadata(tmp.path().join("identity.key")).unwrap();
            assert_eq!(m.permissions().mode() & 0o777, 0o600);
        }
    }

    #[test]
    fn from_private_derives_the_snow_public_key() {
        for _ in 0..8 {
            let kp = snow::Builder::new(NOISE_PATTERN.parse().unwrap())
                .generate_keypair()
                .unwrap();
            let id = Identity::from_private(&kp.private.clone().try_into().unwrap());
            assert_eq!(id.public.to_vec(), kp.public);
        }
        let g = Identity::generate().unwrap();
        assert_eq!(Identity::from_private(&g.private).public, g.public);
        assert_ne!(g.private, Identity::generate().unwrap().private);
    }

    #[test]
    fn desktop_id_is_stable_and_26_chars() {
        let a = DesktopId::of(&[7; 32]);
        assert_eq!(a, DesktopId::of(&[7; 32]));
        assert_eq!(a.0.len(), 26);
        assert!(a.0.chars().all(|c| matches!(c, 'a'..='z' | '2'..='7')));
        assert_ne!(a, DesktopId::of(&[8; 32]));
    }

    #[test]
    fn pairing_store_add_find_revoke_roundtrip() {
        let tmp = tempfile::tempdir().unwrap();
        let mut s = PairingStore::load(tmp.path()).unwrap();
        s.add(pairing("a", 1)).unwrap();
        s.add(pairing("b", 2)).unwrap();
        let mut s = PairingStore::load(tmp.path()).unwrap();
        assert_eq!(s.list().len(), 2);
        assert_eq!(s.find(&[1; 32]).unwrap().name, "a");
        s.touch(&[1; 32], 99).unwrap();
        assert!(s.revoke(&[1; 32]).unwrap());
        assert!(!s.revoke(&[9; 32]).unwrap());
        let s = PairingStore::load(tmp.path()).unwrap();
        assert_eq!(s.list().len(), 1);
        assert_eq!(s.list()[0].name, "b");
    }

    #[test]
    fn concurrent_writes_never_share_a_temp_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pairings.json");
        let threads: Vec<_> = (0..8)
            .map(|i| {
                let path = path.clone();
                std::thread::spawn(move || {
                    for j in 0..50 {
                        write_atomic(&path, format!("{i}-{j}").as_bytes(), false).unwrap();
                    }
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        let left: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(left, vec![std::ffi::OsString::from("pairings.json")]);
    }

    #[test]
    fn add_replaces_same_key_and_touch_persists() {
        let tmp = tempfile::tempdir().unwrap();
        let mut s = PairingStore::load(tmp.path()).unwrap();
        s.add(pairing("old", 1)).unwrap();
        s.add(pairing("new", 1)).unwrap();
        s.touch(&[1; 32], 42).unwrap();
        assert!(
            s.update(&[1; 32], |p| p.may_start_agent_chats = true)
                .unwrap()
        );
        assert!(!s.update(&[9; 32], |_| {}).unwrap());
        let s = PairingStore::load(tmp.path()).unwrap();
        assert!(s.list()[0].may_start_agent_chats);
        assert_eq!(s.list().len(), 1);
        assert_eq!(s.list()[0].name, "new");
        assert_eq!(s.list()[0].last_seen, Some(42));
    }

    #[test]
    fn corrupt_pairings_file_is_an_error_not_a_wipe() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("pairings.json");
        std::fs::write(&p, "{").unwrap();
        assert!(PairingStore::load(tmp.path()).is_err());
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "{");
    }

    #[test]
    fn pairing_without_optional_fields_loads() {
        let tmp = tempfile::tempdir().unwrap();
        let key = base64::engine::general_purpose::STANDARD.encode([3u8; 32]);
        let json = format!(r#"[{{"name":"p","public":"{key}","kind":"phone","added":5}}]"#);
        std::fs::write(tmp.path().join("pairings.json"), json).unwrap();
        let s = PairingStore::load(tmp.path()).unwrap();
        let p = &s.list()[0];
        assert_eq!(p.public, [3u8; 32]);
        assert_eq!(p.last_seen, None);
        assert!(!p.may_open_workspaces && !p.may_start_agent_chats);
    }
}
