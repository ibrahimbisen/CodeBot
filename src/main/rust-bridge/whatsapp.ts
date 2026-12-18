import { readRustBridgeFlags } from "./flags";

const TRUE_VALUES = new Set(["1", "true", "on", "yes"]);

/**
 * Off by default. `CODEBOT_RUST_WHATSAPP=1` (with `CODEBOT_RUST_CORE=1`) selects the WhatsApp connector
 * written in Rust (crate `codebot-whatsapp`) instead of the Baileys connector in
 * `src/backend/messaging/whatsapp/`. When it is off, or the core is off, the TypeScript connector runs as before.
 *
 * `rustWhatsAppForApp` (whatsapp-driver.ts) reads it: the messaging service then gets the runtime and driver whose
 * stores, sessions, adapters and transports run in the Rust core (`whatsapp:*` methods, registered by
 * `crates/core`); see 69bec9a41:docs/rust-migration/status/whatsapp.md.
 */
export function rustWhatsAppEnabled(env: Readonly<Record<string, string | undefined>> = process.env): boolean {
  const value = (env.CODEBOT_RUST_WHATSAPP ?? "").trim().toLowerCase();
  return TRUE_VALUES.has(value) && readRustBridgeFlags(env).enabled;
}
