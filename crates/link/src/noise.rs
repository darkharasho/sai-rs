//! Noise handshakes over a `Wire`: XXpsk3 for pairing, IK for reconnects.

use std::io;
use std::time::Duration;

use crate::channel::{MAX_NOISE_MSG, SecureChannel};
use crate::identity::Identity;
use crate::wire::Wire;

const PAIR_PATTERN: &str = "Noise_XXpsk3_25519_ChaChaPoly_BLAKE2s";
const CONNECT_PATTERN: &str = "Noise_IK_25519_ChaChaPoly_BLAKE2s";
/// How long to wait for each handshake message.
const HANDSHAKE_STEP_TIMEOUT: Duration = Duration::from_secs(60);
/// Crockford base32.
const SAS_ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

/// The result of a pairing handshake. Show `sas` on both sides and let the
/// users confirm it matches before trusting `remote_public`.
///
/// A handshake `Ok` is not proof the peer is live or agrees:
/// - A pairing initiator can't tell a wrong psk (psk3 is mixed into its own
///   last message) until it gets an application frame from the responder.
/// - An IK responder's `Ok` doesn't prove liveness either: IK message 1 can
///   be replayed.
///
/// Callers must wait for the first authenticated application frame before
/// treating the connection as established.
#[derive(Debug)]
pub struct Paired {
    pub channel: SecureChannel,
    pub sas: String,
    pub remote_public: [u8; 32],
}

/// Map a snow error: anything raised while processing peer input is
/// `InvalidData`; setup problems on our side are `Other`.
fn snow_err(e: snow::Error) -> io::Error {
    match e {
        snow::Error::Decrypt | snow::Error::Input | snow::Error::Dh => {
            io::Error::new(io::ErrorKind::InvalidData, format!("link: handshake: {e}"))
        }
        e => io::Error::other(format!("link: handshake: {e}")),
    }
}

/// A handshake in progress over a wire. Any failure closes the wire, so the
/// peer sees `ConnectionAborted` instead of waiting.
struct Hs {
    wire: Box<dyn Wire>,
    state: snow::HandshakeState,
    buf: Vec<u8>,
}

impl Hs {
    fn new(wire: Box<dyn Wire>, state: snow::HandshakeState) -> Self {
        Hs {
            wire,
            state,
            buf: vec![0u8; MAX_NOISE_MSG],
        }
    }

    fn write(&mut self) -> io::Result<()> {
        let n = self
            .state
            .write_message(&[], &mut self.buf)
            .map_err(snow_err)?;
        self.wire.send(&self.buf[..n])
    }

    fn read(&mut self) -> io::Result<()> {
        let frame = self
            .wire
            .recv(Some(HANDSHAKE_STEP_TIMEOUT))?
            .ok_or_else(|| io::Error::new(io::ErrorKind::TimedOut, "link: handshake timed out"))?;
        if frame.len() > MAX_NOISE_MSG {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "link: handshake message too long",
            ));
        }
        // Handshake payloads are empty; whatever the peer sends is ignored.
        self.state
            .read_message(&frame, &mut self.buf)
            .map_err(snow_err)?;
        Ok(())
    }

    fn remote_public(&self) -> io::Result<[u8; 32]> {
        self.state
            .get_remote_static()
            .and_then(|k| k.try_into().ok())
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidData, "link: peer sent no static key")
            })
    }

    /// Finish: returns the channel and the handshake hash.
    fn finish(self) -> io::Result<(SecureChannel, Vec<u8>)> {
        let Hs {
            mut wire, state, ..
        } = self;
        let hash = state.get_handshake_hash().to_vec();
        match state.into_transport_mode() {
            Ok(t) => Ok((SecureChannel::new(wire, t), hash)),
            Err(e) => {
                wire.close();
                Err(snow_err(e))
            }
        }
    }

    fn close(&mut self) {
        self.wire.close();
    }
}

/// Run `steps` on `hs`, closing the wire if any of them fails.
fn run(mut hs: Hs, steps: impl FnOnce(&mut Hs) -> io::Result<()>) -> io::Result<Hs> {
    match steps(&mut hs) {
        Ok(()) => Ok(hs),
        Err(e) => {
            hs.close();
            Err(e)
        }
    }
}

fn builder<'a>(pattern: &str, id: &'a Identity) -> io::Result<snow::Builder<'a>> {
    let params: snow::params::NoiseParams = pattern.parse().map_err(snow_err)?;
    snow::Builder::new(params)
        .local_private_key(&id.private)
        .map_err(snow_err)
}

fn paired(mut hs: Hs) -> io::Result<Paired> {
    let remote_public = match hs.remote_public() {
        Ok(k) => k,
        Err(e) => {
            hs.close();
            return Err(e);
        }
    };
    let (channel, hash) = hs.finish()?;
    Ok(Paired {
        channel,
        sas: sas(&hash),
        remote_public,
    })
}

/// Pairing, initiator side (the device that scanned or typed the code).
/// `Noise_XXpsk3`: both static keys are exchanged and `psk` must match.
pub fn pair_initiator(w: Box<dyn Wire>, id: &Identity, psk: &[u8; 32]) -> io::Result<Paired> {
    let state = builder(PAIR_PATTERN, id)
        .and_then(|b| b.psk(3, psk).map_err(snow_err))
        .and_then(|b| b.build_initiator().map_err(snow_err));
    let hs = match state {
        Ok(s) => Hs::new(w, s),
        Err(e) => return Err(close_with(w, e)),
    };
    let hs = run(hs, |hs| {
        hs.write()?; // -> e
        hs.read()?; // <- e, ee, s, es
        hs.write() // -> s, se, psk
    })?;
    paired(hs)
}

/// Pairing, responder side (the desktop showing the code).
pub fn pair_responder(w: Box<dyn Wire>, id: &Identity, psk: &[u8; 32]) -> io::Result<Paired> {
    let state = builder(PAIR_PATTERN, id)
        .and_then(|b| b.psk(3, psk).map_err(snow_err))
        .and_then(|b| b.build_responder().map_err(snow_err));
    let hs = match state {
        Ok(s) => Hs::new(w, s),
        Err(e) => return Err(close_with(w, e)),
    };
    let hs = run(hs, |hs| {
        hs.read()?; // -> e
        hs.write()?; // <- e, ee, s, es
        hs.read() // -> s, se, psk
    })?;
    paired(hs)
}

/// Reconnect to a paired peer whose static key is `remote_public`
/// (`Noise_IK`).
pub fn connect_initiator(
    w: Box<dyn Wire>,
    id: &Identity,
    remote_public: &[u8; 32],
) -> io::Result<SecureChannel> {
    let state = builder(CONNECT_PATTERN, id)
        .and_then(|b| b.remote_public_key(remote_public).map_err(snow_err))
        .and_then(|b| b.build_initiator().map_err(snow_err));
    let hs = match state {
        Ok(s) => Hs::new(w, s),
        Err(e) => return Err(close_with(w, e)),
    };
    let hs = run(hs, |hs| {
        hs.write()?; // -> e, es, s, ss
        hs.read() // <- e, ee, se
    })?;
    Ok(hs.finish()?.0)
}

/// Accept a reconnect. The initiator's static key is checked with
/// `is_known` as soon as it is decrypted; an unknown key gets
/// `PermissionDenied` and the wire is closed without replying.
pub fn connect_responder(
    w: Box<dyn Wire>,
    id: &Identity,
    is_known: &dyn Fn(&[u8; 32]) -> bool,
) -> io::Result<(SecureChannel, [u8; 32])> {
    let state = builder(CONNECT_PATTERN, id).and_then(|b| b.build_responder().map_err(snow_err));
    let hs = match state {
        Ok(s) => Hs::new(w, s),
        Err(e) => return Err(close_with(w, e)),
    };
    let mut remote = [0u8; 32];
    let hs = run(hs, |hs| {
        hs.read()?; // -> e, es, s, ss
        remote = hs.remote_public()?;
        if !is_known(&remote) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "link: unknown device key",
            ));
        }
        hs.write() // <- e, ee, se
    })?;
    Ok((hs.finish()?.0, remote))
}

fn close_with(mut w: Box<dyn Wire>, e: io::Error) -> io::Error {
    w.close();
    e
}

/// Short authentication string: the first 30 bits of the handshake hash as
/// 6 Crockford base32 characters. Short input is zero-padded.
pub fn sas(handshake_hash: &[u8]) -> String {
    let mut first = [0u8; 4];
    for (d, s) in first.iter_mut().zip(handshake_hash) {
        *d = *s;
    }
    let bits = u32::from_be_bytes(first) >> 2;
    (0..6)
        .map(|i| SAS_ALPHABET[((bits >> (25 - 5 * i)) & 31) as usize] as char)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::mem_pair;
    use std::thread;
    use std::time::Duration;

    fn identity() -> Identity {
        let kp = snow::Builder::new("Noise_IK_25519_ChaChaPoly_BLAKE2s".parse().unwrap())
            .generate_keypair()
            .unwrap();
        Identity {
            private: kp.private.try_into().unwrap(),
            public: kp.public.try_into().unwrap(),
        }
    }

    const T: Option<Duration> = Some(Duration::from_secs(5));

    #[test]
    fn pair_both_sides_agree_on_sas_and_keys() {
        let (wa, wb) = mem_pair();
        let (desk, phone) = (identity(), identity());
        let psk = [9u8; 32];
        let d = desk.clone();
        let resp = thread::spawn(move || pair_responder(Box::new(wb), &d, &psk));
        let mut a = pair_initiator(Box::new(wa), &phone, &psk).unwrap();
        let mut b = resp.join().unwrap().unwrap();
        assert_eq!(a.sas.len(), 6);
        assert!(
            a.sas
                .chars()
                .all(|c| "0123456789ABCDEFGHJKMNPQRSTVWXYZ".contains(c))
        );
        assert_eq!(a.sas, b.sas);
        assert_eq!(a.remote_public, desk.public);
        assert_eq!(b.remote_public, phone.public);
        a.channel.send(b"hello").unwrap();
        assert_eq!(b.channel.recv(T).unwrap().as_deref(), Some(&b"hello"[..]));
        b.channel.send(b"back").unwrap();
        assert_eq!(a.channel.recv(T).unwrap().as_deref(), Some(&b"back"[..]));
    }

    #[test]
    fn pair_with_different_psk_fails() {
        let (wa, wb) = mem_pair();
        let (desk, phone) = (identity(), identity());
        let resp = thread::spawn(move || pair_responder(Box::new(wb), &desk, &[1u8; 32]));
        let init = pair_initiator(Box::new(wa), &phone, &[2u8; 32]);
        let resp = resp.join().expect("responder must not panic");
        let r_err = resp.as_ref().err().map(|e| e.kind());
        assert_eq!(r_err, Some(io::ErrorKind::InvalidData));
        // The initiator cannot tell from the handshake alone (psk3 is mixed
        // into its last message), but its channel is dead: the responder
        // closed the wire.
        if let Ok(mut p) = init {
            assert!(p.channel.recv(T).is_err());
        }
    }

    #[test]
    fn ik_known_key_connects_and_unknown_is_refused() {
        let (desk, phone) = (identity(), identity());

        // Known key.
        let (wa, wb) = mem_pair();
        let (d, phone_pub) = (desk.clone(), phone.public);
        let resp = thread::spawn(move || {
            connect_responder(Box::new(wb), &d, &|k: &[u8; 32]| *k == phone_pub)
        });
        let mut ci = connect_initiator(Box::new(wa), &phone, &desk.public).unwrap();
        let (mut cr, remote) = resp.join().unwrap().unwrap();
        assert_eq!(remote, phone.public);
        ci.send(b"ping").unwrap();
        assert_eq!(cr.recv(T).unwrap().as_deref(), Some(&b"ping"[..]));
        cr.send(b"pong").unwrap();
        assert_eq!(ci.recv(T).unwrap().as_deref(), Some(&b"pong"[..]));

        // Unknown key: refused before the handshake finishes.
        let (wa, wb) = mem_pair();
        let d = desk.clone();
        let resp =
            thread::spawn(move || connect_responder(Box::new(wb), &d, &|_: &[u8; 32]| false));
        let init = connect_initiator(Box::new(wa), &phone, &desk.public);
        let e = resp.join().unwrap().unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(init.unwrap_err().kind(), io::ErrorKind::ConnectionAborted);

        // Initiator expecting a different desktop key: the responder cannot
        // decrypt the first message.
        let (wa, wb) = mem_pair();
        let d = desk.clone();
        let resp = thread::spawn(move || connect_responder(Box::new(wb), &d, &|_: &[u8; 32]| true));
        let init = connect_initiator(Box::new(wa), &phone, &identity().public);
        let e = resp.join().unwrap().unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::InvalidData);
        assert!(init.is_err());
    }

    #[test]
    fn garbage_first_message_is_invalid_data() {
        let (mut wa, wb) = mem_pair();
        let desk = identity();
        let resp = thread::spawn(move || connect_responder(Box::new(wb), &desk, &|_| true));
        wa.send(&[0xFF; 7]).unwrap();
        let e = resp.join().unwrap().unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn sas_is_first_30_bits_in_crockford_base32() {
        assert_eq!(sas(&[0u8; 32]), "000000");
        assert_eq!(sas(&[0xFF; 32]), "ZZZZZZ");
        // 0b00001_00010_00011_00100_00101_00110_xx = 0x08_86_42_98 | low bits
        assert_eq!(sas(&[0x08, 0x86, 0x42, 0x9B, 0xAA]), "123456");
        assert_eq!(sas(&[]), "000000");
    }
}
