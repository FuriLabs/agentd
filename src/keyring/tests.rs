use super::*;

#[test]
fn credential_identity_uses_the_normalized_url_and_stable_adapter_id() {
    let identity = CredentialId::try_new(
        SupportedProviders::OpenAiCompatible,
        "https://OPENROUTER.ai:443/api/./v1/chat/completions",
        "default",
    )
    .unwrap();

    assert_eq!(
        identity.attributes(),
        [
            ("application", "io.furios.Studio"),
            ("adapter", "openai-compatible"),
            ("endpoint", "https://openrouter.ai/api/v1/chat/completions"),
            ("profile", "default"),
        ]
    );
}

#[test]
fn different_adapters_endpoints_and_profiles_get_separate_entries() {
    let endpoint = "https://example.com/v1/chat";
    let id =
        CredentialId::try_new(SupportedProviders::OpenAiCompatible, endpoint, "personal").unwrap();
    for (provider, endpoint, profile) in [
        (SupportedProviders::Ollama, endpoint, "personal"),
        (
            SupportedProviders::OpenAiCompatible,
            "https://example.com/v2/chat",
            "personal",
        ),
        (
            SupportedProviders::OpenAiCompatible,
            "https://example.com:8443/v1/chat",
            "personal",
        ),
        (SupportedProviders::OpenAiCompatible, endpoint, "work"),
    ] {
        let other = CredentialId::try_new(provider, endpoint, profile).unwrap();
        assert_ne!(id.attributes(), other.attributes());
    }
}

#[test]
fn endpoints_with_credentials_or_request_parameters_are_rejected() {
    for endpoint in [
        "https://user:password@example.com/chat",
        "https://example.com/chat?token=placeholder",
        "https://example.com/chat#fragment",
        "file:///chat",
    ] {
        assert!(matches!(
            CredentialId::try_new(SupportedProviders::OpenAiCompatible, endpoint, "default"),
            Err(KeyringError::InvalidEndpoint)
        ));
    }
}

#[test]
fn invalid_profile_ids_are_rejected() {
    for profile in ["", " ", "work ", "work\0other"] {
        assert!(matches!(
            CredentialId::try_new(
                SupportedProviders::OpenAiCompatible,
                "https://example.com/chat",
                profile,
            ),
            Err(KeyringError::InvalidProfile)
        ));
    }
}
