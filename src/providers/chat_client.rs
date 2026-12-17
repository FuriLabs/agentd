//! Shared HTTP transport for model providers.

use std::{io::Read, time::Duration};

use reqwest::{
    IntoUrl,
    blocking::{Client, Response},
    header::{AUTHORIZATION, HeaderValue},
    redirect::Policy,
};
use serde::{Serialize, de::DeserializeOwned};

use crate::provider::ProviderError;

const MAX_RESPONSE_BYTES: u64 = 10 * 1024 * 1024;

/// A reusable HTTP client for bounded JSON chat requests.
pub(super) struct ChatClient {
    client: Client,
}

impl ChatClient {
    pub(super) fn try_new() -> Result<Self, ProviderError> {
        let client = Client::builder()
            .no_proxy()
            .redirect(Policy::none())
            .timeout(Duration::from_secs(120))
            .build()
            .map_err(|_| ProviderError::Unavailable)?;
        Ok(Self { client })
    }

    pub(super) fn post_json<T: DeserializeOwned>(
        &self,
        endpoint: impl IntoUrl,
        request: &impl Serialize,
        authorization: Option<HeaderValue>,
    ) -> Result<T, ProviderError> {
        let mut post = self.client.post(endpoint).json(request);
        if let Some(authorization) = authorization {
            post = post.header(AUTHORIZATION, authorization);
        }
        let response = post.send().map_err(|_| ProviderError::Unavailable)?;
        Self::read_json_response(response)
    }

    fn read_json_response<T: DeserializeOwned>(response: Response) -> Result<T, ProviderError> {
        let status = response.status();
        if status.is_client_error() {
            return Err(ProviderError::Rejected);
        }
        if !status.is_success() {
            return Err(ProviderError::Unavailable);
        }

        let mut body = Vec::new();
        // Read one extra byte to distinguish a full response from an oversized one.
        response
            .take(MAX_RESPONSE_BYTES + 1)
            .read_to_end(&mut body)
            .map_err(|_| ProviderError::Unavailable)?;
        if body.len() as u64 > MAX_RESPONSE_BYTES {
            return Err(ProviderError::Unavailable);
        }
        serde_json::from_slice(&body).map_err(|_| ProviderError::InvalidReply)
    }
}
