mod common;

#[test]
fn the_bundled_roots_refuse_a_certificate_that_this_computer_does_not_trust() {
    codebot_tls::use_bundled_roots_first();
    common::a_made_up_certificate_is_refused();
}
