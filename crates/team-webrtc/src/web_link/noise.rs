use ring::aead::{Aad, CHACHA20_POLY1305, LessSafeKey, Nonce, UnboundKey};
use ring::digest::{SHA256, digest};
use ring::hmac;
use ring::rand::{SecureRandom as _, SystemRandom};
use x25519_dalek::{PublicKey, StaticSecret};

use super::LinkError;

pub const PROTOCOL: &str = "Noise_NN_25519_ChaChaPoly_SHA256";
pub const TAG_BYTES: usize = 16;
pub const CLIENT_NOISE_BYTES: usize = KEY_BYTES;
pub const HOST_NOISE_BYTES: usize = KEY_BYTES + TAG_BYTES;

const KEY_BYTES: usize = 32;
const NONCE_COUNTER_OFFSET: usize = 4;

type Bytes32 = [u8; KEY_BYTES];

pub struct Cipher(LessSafeKey);

impl Cipher {
    pub fn new(key: &Bytes32) -> Result<Self, LinkError> {
        UnboundKey::new(&CHACHA20_POLY1305, key).map(|key| Self(LessSafeKey::new(key))).map_err(|_| LinkError::WrongKey)
    }

    pub fn seal(&self, counter: u64, header: &[u8], plain: &[u8]) -> Result<Vec<u8>, LinkError> {
        let mut sealed = Vec::with_capacity(plain.len() + TAG_BYTES);
        sealed.extend_from_slice(plain);
        self.0
            .seal_in_place_append_tag(nonce(counter), Aad::from(header), &mut sealed)
            .map_err(|_| LinkError::WrongKey)?;
        Ok(sealed)
    }

    pub fn open(&self, counter: u64, header: &[u8], sealed: &[u8]) -> Result<Vec<u8>, LinkError> {
        let mut plain = sealed.to_vec();
        let length =
            self.0.open_in_place(nonce(counter), Aad::from(header), &mut plain).map_err(|_| LinkError::WrongKey)?.len();
        plain.truncate(length);
        Ok(plain)
    }
}

pub struct Keys {
    pub to_host: Bytes32,
    pub to_client: Bytes32,
    pub handshake_hash: Bytes32,
}

pub fn new_secret() -> Result<StaticSecret, LinkError> {
    let mut bytes = [0; KEY_BYTES];
    random(&mut bytes)?;
    Ok(StaticSecret::from(bytes))
}

pub fn random(bytes: &mut [u8]) -> Result<(), LinkError> {
    SystemRandom::new().fill(bytes).map_err(|_| LinkError::Closed)
}

pub struct Initiator {
    state: SymmetricState,
    secret: StaticSecret,
}

pub fn start(prologue: &[u8], secret: StaticSecret, payload: &[u8]) -> (Initiator, Vec<u8>) {
    let mut state = SymmetricState::new(prologue);
    let public = PublicKey::from(&secret);
    state.mix_hash(public.as_bytes());
    state.mix_hash(payload);
    (Initiator { state, secret }, [&public.as_bytes()[..], payload].concat())
}

impl Initiator {
    pub fn finish(mut self, answer: &[u8]) -> Result<(Keys, Vec<u8>), LinkError> {
        let (other, sealed) = answer.split_first_chunk::<KEY_BYTES>().ok_or(LinkError::InvalidFrame)?;
        self.state.mix_hash(other);
        let key = self.state.mix_shared(&self.secret, other)?;
        let payload = key.open(0, &self.state.hash, sealed)?;
        self.state.mix_hash(sealed);
        Ok((self.state.split(), payload))
    }
}

pub struct Answer {
    pub message: Vec<u8>,
    pub keys: Keys,
    pub payload: Vec<u8>,
}

pub fn answer(prologue: &[u8], secret: &StaticSecret, payload: &[u8], hello: &[u8]) -> Result<Answer, LinkError> {
    let (other, received) = hello.split_first_chunk::<KEY_BYTES>().ok_or(LinkError::InvalidFrame)?;
    let mut state = SymmetricState::new(prologue);
    state.mix_hash(other);
    state.mix_hash(received);
    let public = PublicKey::from(secret);
    state.mix_hash(public.as_bytes());
    let key = state.mix_shared(secret, other)?;
    let sealed = key.seal(0, &state.hash, payload)?;
    state.mix_hash(&sealed);
    Ok(Answer { message: [&public.as_bytes()[..], &sealed].concat(), keys: state.split(), payload: received.to_vec() })
}

struct SymmetricState {
    hash: Bytes32,
    chaining_key: Bytes32,
}

impl SymmetricState {
    fn new(prologue: &[u8]) -> Self {
        let mut name = [0; KEY_BYTES];
        name.copy_from_slice(PROTOCOL.as_bytes());
        let mut state = Self { hash: name, chaining_key: name };
        state.mix_hash(prologue);
        state
    }

    fn mix_hash(&mut self, data: &[u8]) {
        let input = [&self.hash[..], data].concat();
        self.hash.copy_from_slice(digest(&SHA256, &input).as_ref());
    }

    fn mix_shared(&mut self, secret: &StaticSecret, other: &Bytes32) -> Result<Cipher, LinkError> {
        let shared = secret.diffie_hellman(&PublicKey::from(*other));
        if !shared.was_contributory() {
            return Err(LinkError::WrongKey);
        }
        let (chaining_key, key) = self.derive(shared.as_bytes());
        self.chaining_key = chaining_key;
        Cipher::new(&key)
    }

    fn split(&self) -> Keys {
        let (to_host, to_client) = self.derive(&[]);
        Keys { to_host, to_client, handshake_hash: self.hash }
    }

    fn derive(&self, secret: &[u8]) -> (Bytes32, Bytes32) {
        let extracted = authenticate(&self.chaining_key, &[secret]);
        let first = authenticate(&extracted, &[&[1]]);
        let second = authenticate(&extracted, &[&first, &[2]]);
        (first, second)
    }
}

fn authenticate(key: &Bytes32, parts: &[&[u8]]) -> Bytes32 {
    let mut context = hmac::Context::with_key(&hmac::Key::new(hmac::HMAC_SHA256, key));
    for part in parts {
        context.update(part);
    }
    let mut output = [0; KEY_BYTES];
    output.copy_from_slice(context.sign().as_ref());
    output
}

fn nonce(counter: u64) -> Nonce {
    let mut nonce = [0; ring::aead::NONCE_LEN];
    nonce[NONCE_COUNTER_OFFSET..].copy_from_slice(&counter.to_le_bytes());
    Nonce::assume_unique_for_key(nonce)
}
