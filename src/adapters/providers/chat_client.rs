//! Shared HTTP transport for model providers.

use super::HttpError;

use reqwest::{
    Client, IntoUrl, Response,
    header::{AUTHORIZATION, HeaderValue},
    redirect::Policy,
};
use serde::{Serialize, de::DeserializeOwned};

use crate::engine::ports::provider::ProviderError;

use crate::configs::provider::MAX_RESPONSE_BYTES;

/// A reusable HTTP client for bounded JSON chat requests.
#[derive(Clone)]
pub(crate) struct ChatClient {
    client: Client,
}

impl ChatClient {
    pub(crate) async fn ping(&self, url: &str) -> Result<PingInfo, ProviderError> {
        let request = self
            .client
            .head(url)
            .timeout(crate::configs::provider::PING_TIMEOUT);
        let start = std::time::Instant::now();
        let response = request.send().await;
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

    pub(crate) fn try_new() -> Result<Self, ProviderError> {
        let client = Client::builder()
            .no_proxy()
            .redirect(Policy::none())
            .timeout(crate::configs::provider::TIMEOUT)
            .build()?;
        Ok(Self { client })
    }

    pub(super) async fn post_json<T: DeserializeOwned>(
        &self,
        endpoint: impl IntoUrl,
        request: &impl Serialize,
        authorization: Option<HeaderValue>,
    ) -> Result<T, ProviderError> {
        Self::read_json_response(self.post(endpoint, request, authorization).await?).await
    }

    pub(super) async fn post(
        &self,
        endpoint: impl IntoUrl,
        request: &impl Serialize,
        authorization: Option<HeaderValue>,
    ) -> Result<Response, ProviderError> {
        let mut post = self.client.post(endpoint).json(request);
        if let Some(authorization) = authorization {
            post = post.header(AUTHORIZATION, authorization);
        }
        let response = post.send().await?;
        let status = response.status();
        if !status.is_success() {
            return Err(ProviderError::HttpStatus(status.as_u16()));
        }

        Ok(response)
    }

    pub(super) async fn read_json_response<T: DeserializeOwned>(
        mut response: Response,
    ) -> Result<T, ProviderError> {
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            if chunk.len() as u64 > MAX_RESPONSE_BYTES - body.len() as u64 {
                return Err(ProviderError::Unavailable);
            }
            body.extend_from_slice(&chunk);
        }
        Ok(serde_json::from_slice(&body).map_err(HttpError::Json)?)
    }
}

pub(crate) struct PingInfo {
    pub reachable: bool,
    pub latency_ms: u64,
}
