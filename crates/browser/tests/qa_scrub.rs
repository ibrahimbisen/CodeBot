//! QA-BD: the Rust `CardValueScrub` (src/scrub.rs) against the outputs of the TS original, recorded in
//! src/main/rust-bridge/qa-browser-scrub.test.ts (same strings). Tracked bugs are `#[ignore = "QA bug #n"]`; the
//! `_today` tests pin what happens now (69bec9a41:docs/rust-migration/status/qa-browser-db.md).
use codebot_browser::scrub::CardValueScrub;

fn short_secret() -> CardValueScrub {
    let mut scrub = CardValueScrub::new();
    scrub.add_document_secret("pw1", false);
    scrub
}

/// TS: `(?<![\p{L}\p{N}])pw1(?![\p{L}\p{N}])`. Rust checked `char::is_alphabetic`, which also counts Other_Alphabetic
/// characters that are not letters (U+24B6 is So, U+093F is Mc), so the secret next to them stayed visible.
/// Fixed (REV-BD): `scrub.rs` tests the general categories L and N.
#[test]
fn short_secret_next_to_a_non_letter_alphabetic_char_is_hidden_like_ts() {
    let scrub = short_secret();
    assert_eq!(scrub.text("\u{24B6}pw1"), "\u{24B6}•••");
    assert_eq!(scrub.text("pw1\u{093F}"), "•••\u{093F}");
    // Where both always agreed (moved here from the removed "today" test).
    assert_eq!(scrub.text("apw1"), "apw1");
    assert_eq!(scrub.text("-pw1-"), "-•••-");
}

#[test]
fn agrees_on_js_whitespace_separators_and_digit_boundaries() {
    let mut scrub = CardValueScrub::new();
    scrub.add("4242424242424242", "737");
    assert_eq!(scrub.text("4242\u{A0}4242\u{2009}4242\u{3000}4242"), "•••• 4242");
    assert_eq!(scrub.text("x737y 1737 7370"), "x•••y 1737 7370");
}
