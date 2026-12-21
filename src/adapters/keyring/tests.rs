use super::*;

#[test]
fn credential_identity_uses_the_normalized_url_and_stable_adapter_id() {
    let identity = ProviderAccount::new(
        "https://EXAMPLE.org:443/api/./v1/chat/completions",
        "default",
    )
    .unwrap();

    assert_eq!(
        identity.keyring_attributes(),
        [
            ("application", "io.furios.Agent"),
            ("adapter", "openai-compatible"),
            ("endpoint", "https://example.org/api/v1/chat/completions"),
            ("profile", "default"),
        ]
    );
}

#[test]
fn different_endpoints_and_profiles_get_separate_entries() {
    let endpoint = "https://example.com/v1/chat";
    let account = ProviderAccount::new(endpoint, "personal").unwrap();
    for (url, profile) in [
        ("https://example.com/v2/chat", "personal"),
        ("https://example.com:8443/v1/chat", "personal"),
        (endpoint, "work"),
    ] {
        let other = ProviderAccount::new(url, profile).unwrap();
        assert_ne!(account.keyring_attributes(), other.keyring_attributes());
    }
}
