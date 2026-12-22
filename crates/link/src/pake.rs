//! SPAKE2 exchange over the typed pairing code. Both sides turn the 9-digit
//! code into the same 32-byte PSK for the Noise `XXpsk3` pairing handshake;
//! a wrong code yields an unrelated PSK, so that handshake then fails.

use std::io;
use std::time::Duration;

use blake2::{Blake2s256, Digest};
use spake2::{Ed25519Group, Identity, Password, Spake2};

use crate::wire::Wire;

const IDENTITY: &[u8] = b"sai-link pair v1";
const PEER_TIMEOUT: Duration = Duration::from_secs(60);

/// Which end of the exchange this is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    /// Shows the code (SPAKE2 side A).
    Desktop,
    /// Types the code (SPAKE2 side B).
    Device,
}

/// A fresh pairing code: 9 uniformly random digits, leading zeros allowed.
pub fn code() -> String {
    // Reject the top of the u32 range so the modulus is unbiased.
    const LIMIT: u32 = 4_000_000_000;
    loop {
        let mut b = [0u8; 4];
        getrandom::fill(&mut b).expect("OS RNG unavailable");
        let n = u32::from_le_bytes(b);
        if n < LIMIT {
            return format!("{:09}", n % 1_000_000_000);
        }
    }
}

fn invalid(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg)
}

/// Run SPAKE2 over `w` with the typed `code`; one message goes each way.
/// Returns `blake2s256(spake_key)`.
pub fn exchange(w: &mut dyn Wire, code: &str, side: Side) -> io::Result<[u8; 32]> {
    let pw = Password::new(code.as_bytes());
    let id = Identity::new(IDENTITY);
    let (state, msg) = match side {
        Side::Desktop => Spake2::<Ed25519Group>::start_a(&pw, &id, &id),
        Side::Device => Spake2::<Ed25519Group>::start_b(&pw, &id, &id),
    };
    w.send(&msg)?;
    let peer = w
        .recv(Some(PEER_TIMEOUT))?
        .ok_or_else(|| io::Error::new(io::ErrorKind::TimedOut, "no pairing message from peer"))?;
    let key = state
        .finish(&peer)
        .map_err(|_| invalid("malformed pairing message"))?;
    Ok(Blake2s256::digest(&key).into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::noise::{pair_initiator, pair_responder};
    use crate::{Identity as LinkId, mem_pair};

    fn run(code_a: &str, code_b: &str) -> ([u8; 32], [u8; 32]) {
        let (mut a, mut b) = mem_pair();
        let cb = code_b.to_string();
        let t = std::thread::spawn(move || exchange(&mut b, &cb, Side::Device).unwrap());
        let pa = exchange(&mut a, code_a, Side::Desktop).unwrap();
        (pa, t.join().unwrap())
    }

    #[test]
    fn same_code_same_psk() {
        let (a, b) = run("482913557", "482913557");
        assert_eq!(a, b);
    }

    #[test]
    fn wrong_code_fails_handshake() {
        let (pd, pv) = run("482913557", "482913558");
        assert_ne!(pd, pv);
        let d1 = tempfile::tempdir().unwrap();
        let d2 = tempfile::tempdir().unwrap();
        let idd = LinkId::load_or_create(d1.path()).unwrap();
        let idv = LinkId::load_or_create(d2.path()).unwrap();
        let (wd, wv) = mem_pair();
        let t = std::thread::spawn(move || pair_responder(Box::new(wd), &idd, &pd).map(|_| ()));
        let init = pair_initiator(Box::new(wv), &idv, &pv);
        assert!(t.join().unwrap().is_err());
        if let Ok(mut p) = init {
            assert!(p.channel.recv(Some(Duration::from_secs(5))).is_err());
        }
    }

    #[test]
    fn malformed_peer_message_is_invalid_data() {
        let (mut a, mut b) = mem_pair();
        b.send(b"short").unwrap();
        let e = exchange(&mut a, "000000000", Side::Desktop).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn code_is_nine_digits() {
        for _ in 0..200 {
            let c = code();
            assert_eq!(c.len(), 9);
            assert!(c.bytes().all(|b| b.is_ascii_digit()));
        }
    }
}
