//! Bounded Chat Completions text stream. Tool proposals use the JSON path.
use super::HttpError;
use crate::{
    configs::provider::MAX_RESPONSE_BYTES,
    engine::ports::provider::{ProviderError, TextSink},
};
use futures_util::TryStreamExt;
use serde::{Deserialize, de::IgnoredAny};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, Take};
use tokio_util::io::StreamReader;

#[derive(Deserialize)]
struct Chunk {
    error: Option<IgnoredAny>,
    #[serde(default)]
    choices: Vec<Choice>,
}

#[derive(Deserialize)]
struct Choice {
    #[serde(default)]
    index: usize,
    delta: Delta,
    finish_reason: Option<String>,
    error: Option<IgnoredAny>,
}

#[derive(Deserialize)]
struct Delta {
    content: Option<String>,
    tool_calls: Option<IgnoredAny>,
    function_call: Option<IgnoredAny>,
}

pub(super) fn is_event_stream(response: &reqwest::Response) -> bool {
    response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|content_type| content_type.split(';').next())
        .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("text/event-stream"))
}

impl Choice {
    fn into_text(self) -> Result<Option<String>, ProviderError> {
        if self.error.is_some() {
            return Err(ProviderError::Unavailable);
        }
        match self.finish_reason.as_deref() {
            None | Some("stop") => (),
            Some("content_filter") => return Err(ProviderError::Rejected),
            Some("error") => return Err(ProviderError::Unavailable),
            _ => return Err(ProviderError::InvalidReply),
        }
        if self.delta.tool_calls.is_some() || self.delta.function_call.is_some() {
            return Err(ProviderError::UnexpectedToolRequest);
        }
        let text = self.delta.content.filter(|text| !text.is_empty());
        if text.as_ref().is_some_and(|text| text.contains('\0')) {
            return Err(ProviderError::InvalidReply);
        }
        Ok(text)
    }
}

pub(super) async fn read_reply(
    response: reqwest::Response,
    sink: &mut dyn TextSink,
) -> Result<String, ProviderError> {
    let chunks = response
        .bytes_stream()
        .map_err(|error| std::io::Error::other(error.without_url()));
    let mut reader = StreamReader::new(chunks).take(MAX_RESPONSE_BYTES + 1);
    let mut reply = String::new();
    let mut line = String::new();
    let mut event = String::new();
    loop {
        read_event(&mut reader, &mut line, &mut event).await?;
        if event.trim() == "[DONE]" {
            break;
        }
        let chunk: Chunk = serde_json::from_str(&event).map_err(HttpError::Json)?;
        if chunk.error.is_some() {
            return Err(ProviderError::Unavailable);
        }
        for choice in chunk.choices.into_iter().filter(|choice| choice.index == 0) {
            let Some(text) = choice.into_text()? else {
                continue;
            };
            reply.push_str(&text);
            sink.push(text).await?;
        }
    }
    if reply.is_empty() {
        return Err(ProviderError::InvalidReply);
    }
    Ok(reply)
}

/// A blank line ends a server-sent event. EOF before `[DONE]` is a partial reply.
async fn read_event(
    reader: &mut Take<impl AsyncBufRead + Unpin>,
    line: &mut String,
    event: &mut String,
) -> Result<(), ProviderError> {
    event.clear();
    loop {
        line.clear();
        if reader.read_line(line).await.map_err(HttpError::Read)? == 0 || reader.limit() == 0 {
            return Err(ProviderError::InvalidReply);
        }
        let line = line.trim_end_matches(['\r', '\n']);
        if let Some(data) = line.strip_prefix("data:") {
            event.push_str(data.trim_start());
            event.push('\n');
        }
        if line.is_empty() && !event.is_empty() {
            return Ok(());
        }
    }
}
