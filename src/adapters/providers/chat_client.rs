//! Shared HTTP transport for model providers.

use super::HttpError;
use std::io::Read;

use reqwest::{
    IntoUrl,
    blocking::{Client, Response},
    header::{AUTHORIZATION, HeaderValue},
    redirect::Policy,
};
use serde::{Serialize, de::DeserializeOwned};

use crate::engine::ports::provider::ProviderError;

use crate::configs::provider::MAX_RESPONSE_BYTES;

/// A reusable HTTP client for bounded JSON chat requests.
pub(super) struct ChatClient {
    client: Client,
}

impl ChatClient {
    pub(super) fn ping(&self, url: &str) -> Result<PingInfo, ProviderError> {
        let request = self
            .client
            .head(url)
            .timeout(crate::configs::provider::PING_TIMEOUT);
        let start = std::time::Instant::now();
        let response = request.send();
        let latency_ms = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
        let reachable = match response {
            Ok(_) => true,
            Err(error) if error.is_builder() => return Err(error.into()),
            Err(_) => false,
        };
        Ok(PingInfo {
            reachable,
            latency_ms,
        })
    }

    pub(super) fn try_new() -> Result<Self, ProviderError> {
        let client = Client::builder()
            .no_proxy()
            .redirect(Policy::none())
            .timeout(crate::configs::provider::TIMEOUT)
            .build()?;
        Ok(Self { client })
    }

    pub(super) fn post_json<T: DeserializeOwned>(
        &self,
        endpoint: impl IntoUrl,
        request: &impl Serialize,
        authorization: Option<HeaderValue>,
    ) -> Result<T, ProviderError> {
        Self::read_json_response(self.post(endpoint, request, authorization)?)
    }

    pub(super) fn post(
        &self,
        endpoint: impl IntoUrl,
        request: &impl Serialize,
        authorization: Option<HeaderValue>,
    ) -> Result<Response, ProviderError> {
        let mut post = self.client.post(endpoint).json(request);
        if let Some(authorization) = authorization {
            post = post.header(AUTHORIZATION, authorization);
        }
        let response = post.send()?;
        let status = response.status();
        if !status.is_success() {
            return Err(ProviderError::HttpStatus(status.as_u16()));
        }

        Ok(response)
    }

    pub(super) fn read_json_response<T: DeserializeOwned>(
        response: Response,
    ) -> Result<T, ProviderError> {
        let mut body = Vec::new();
        // Read one extra byte to distinguish a full response from an oversized one.
        response
            .take(MAX_RESPONSE_BYTES + 1)
            .read_to_end(&mut body)
            .map_err(HttpError::Read)?;
        if body.len() as u64 > MAX_RESPONSE_BYTES {
            return Err(ProviderError::Unavailable);
        }
        Ok(serde_json::from_slice(&body).map_err(HttpError::Json)?)
    }
}

pub(crate) struct PingInfo {
    pub reachable: bool,
    pub latency_ms: u64,
}
