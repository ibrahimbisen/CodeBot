mod common;

#[test]
fn a_certificate_that_this_computer_does_not_trust_is_refused() {
    common::a_made_up_certificate_is_refused();
}
