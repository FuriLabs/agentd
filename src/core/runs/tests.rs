use super::SessionId;

#[test]
fn session_ids_accept_only_unsigned_decimal_digits() {
    assert_eq!("008".parse::<SessionId>().unwrap(), SessionId::new(8));
    for invalid in [
        "",
        "+8",
        "-8",
        " 8",
        "8 ",
        "0x8",
        "340282366920938463463374607431768211456",
    ] {
        assert!(invalid.parse::<SessionId>().is_err());
    }
}
