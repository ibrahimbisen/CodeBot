import { WEB_PATH_NOISE_PROTOCOL } from "@codebot/contracts/team-protocol/web-path-v1";
import { chacha20poly1305 } from "@noble/ciphers/chacha.js";
import { x25519 } from "@noble/curves/ed25519.js";
import { hkdf } from "@noble/hashes/hkdf.js";
import { sha256 } from "@noble/hashes/sha2.js";
import { concatBytes, utf8ToBytes } from "@noble/hashes/utils.js";

const KEY_BYTES = 32;
const NONCE_BYTES = 12;
const NONCE_COUNTER_OFFSET = 4;
const EMPTY = new Uint8Array(0);

export interface WebPathKeys {
  send: Uint8Array;
  receive: Uint8Array;
  handshakeHash: Uint8Array;
}

export interface NoiseStart {
  prologue: Uint8Array;
  ephemeralSecretKey: Uint8Array;
  payload?: Uint8Array;
}

export interface NoiseInitiator {
  message: Uint8Array;
  finish(answer: Uint8Array): { keys: WebPathKeys; payload: Uint8Array };
}

export function startNoise({ prologue, ephemeralSecretKey, payload = EMPTY }: NoiseStart): NoiseInitiator {
  const state = new NoiseSymmetricState(prologue);
  const publicKey = x25519.getPublicKey(ephemeralSecretKey);
  state.mixHash(publicKey);
  state.mixHash(payload);
  return {
    message: concatBytes(publicKey, payload),
    finish(answer) {
      const otherPublicKey = answer.slice(0, KEY_BYTES);
      state.mixHash(otherPublicKey);
      const key = state.mixKey(x25519.getSharedSecret(ephemeralSecretKey, otherPublicKey));
      const received = state.openAndHash(key, answer.subarray(KEY_BYTES));
      const [toHost, toClient] = state.split();
      return { keys: { send: toHost, receive: toClient, handshakeHash: state.hash }, payload: received };
    },
  };
}

export function answerNoise({ prologue, ephemeralSecretKey, payload = EMPTY }: NoiseStart, hello: Uint8Array) {
  const state = new NoiseSymmetricState(prologue);
  const otherPublicKey = hello.slice(0, KEY_BYTES);
  const received = hello.slice(KEY_BYTES);
  state.mixHash(otherPublicKey);
  state.mixHash(received);
  const publicKey = x25519.getPublicKey(ephemeralSecretKey);
  state.mixHash(publicKey);
  const key = state.mixKey(x25519.getSharedSecret(ephemeralSecretKey, otherPublicKey));
  const sealed = state.sealAndHash(key, payload);
  const [toHost, toClient] = state.split();
  const keys: WebPathKeys = { send: toClient, receive: toHost, handshakeHash: state.hash };
  return { message: concatBytes(publicKey, sealed), keys, payload: received };
}

export function sealNoise(key: Uint8Array, counter: number, header: Uint8Array, plain: Uint8Array): Uint8Array {
  return chacha20poly1305(key, noiseNonce(counter), header).encrypt(plain);
}

export function openNoise(key: Uint8Array, counter: number, header: Uint8Array, sealed: Uint8Array): Uint8Array {
  return chacha20poly1305(key, noiseNonce(counter), header).decrypt(sealed);
}

class NoiseSymmetricState {
  hash: Uint8Array = utf8ToBytes(WEB_PATH_NOISE_PROTOCOL);
  #chainingKey: Uint8Array = this.hash;

  constructor(prologue: Uint8Array) {
    this.mixHash(prologue);
  }

  mixHash(data: Uint8Array): void {
    this.hash = sha256(concatBytes(this.hash, data));
  }

  mixKey(secret: Uint8Array): Uint8Array {
    const [chainingKey, key] = this.#derive(secret);
    this.#chainingKey = chainingKey;
    return key;
  }

  sealAndHash(key: Uint8Array, plain: Uint8Array): Uint8Array {
    const sealed = sealNoise(key, 0, this.hash, plain);
    this.mixHash(sealed);
    return sealed;
  }

  openAndHash(key: Uint8Array, sealed: Uint8Array): Uint8Array {
    const plain = openNoise(key, 0, this.hash, sealed);
    this.mixHash(sealed);
    return plain;
  }

  split(): [Uint8Array, Uint8Array] {
    return this.#derive(EMPTY);
  }

  #derive(secret: Uint8Array): [Uint8Array, Uint8Array] {
    const output = hkdf(sha256, secret, this.#chainingKey, EMPTY, 2 * KEY_BYTES);
    return [output.slice(0, KEY_BYTES), output.slice(KEY_BYTES)];
  }
}

function noiseNonce(counter: number): Uint8Array {
  const nonce = new Uint8Array(NONCE_BYTES);
  new DataView(nonce.buffer).setBigUint64(NONCE_COUNTER_OFFSET, BigInt(counter), true);
  return nonce;
}
