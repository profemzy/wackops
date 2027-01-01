use crate::AiError;
use crate::client::{MAX_OUTPUT_TOKENS, is_token_limit_error};
use serde_json::Value;
use wackops_diagnostics::redact_text;
use wackops_domain::AiTokenUsage;

pub const MAX_SSE_EVENT_BYTES: usize = 256 * 1024;
/// Room for the longest answer a profile allows, at 1 KiB of JSON for each token.
pub const MAX_SSE_STREAM_BYTES: usize = MAX_OUTPUT_TOKENS as usize * 1024;

#[derive(Debug, Clone)]
pub enum SseParsedEvent {
    Heartbeat,
    Delta {
        content: Option<String>,
        usage: Option<AiTokenUsage>,
        finish_reason: Option<String>,
    },
    /// The server said that the answer is done. The end of the stream alone does not say that.
    Done,
}

/// Bounded, split-UTF-8-safe WHATWG SSE parser for OpenAI-compatible streams.
/// Supports `:` heartbeat comments, mid-stream JSON errors, `[DONE]` sentinels, and clean EOF flush
/// (Ollama / llama.cpp). Skips `reasoning_content`, which is unfinished thinking and not an answer.
pub struct SseParser {
    byte_buf: Vec<u8>,
    data_lines: Vec<String>,
    non_sse_json_buf: String,
    current_event_bytes: usize,
    total_stream_bytes: usize,
    saw_any_sse_frame: bool,
    done: bool,
}

impl Default for SseParser {
    fn default() -> Self {
        Self::new()
    }
}

impl SseParser {
    pub fn new() -> Self {
        Self {
            byte_buf: Vec::with_capacity(4096),
            data_lines: Vec::new(),
            non_sse_json_buf: String::new(),
            current_event_bytes: 0,
            total_stream_bytes: 0,
            saw_any_sse_frame: false,
            done: false,
        }
    }

    pub fn total_bytes(&self) -> usize {
        self.total_stream_bytes
    }

    pub fn is_done(&self) -> bool {
        self.done
    }

    pub fn feed(&mut self, chunk: &[u8]) -> Result<Vec<SseParsedEvent>, AiError> {
        if self.done {
            return Ok(Vec::new());
        }
        self.total_stream_bytes = self.total_stream_bytes.saturating_add(chunk.len());
        if self.total_stream_bytes > MAX_SSE_STREAM_BYTES {
            return Err(AiError::Protocol(format!(
                "AI stream exceeded hard cap of {} bytes.",
                MAX_SSE_STREAM_BYTES
            )));
        }

        self.byte_buf.extend_from_slice(chunk);
        let mut events = Vec::new();

        while let Some(nl_pos) = self.byte_buf.iter().position(|&b| b == b'\n') {
            let mut line_bytes: Vec<u8> = self.byte_buf.drain(..=nl_pos).collect();
            if line_bytes.last() == Some(&b'\n') {
                line_bytes.pop();
            }
            if line_bytes.last() == Some(&b'\r') {
                line_bytes.pop();
            }
            let line = String::from_utf8_lossy(&line_bytes).into_owned();
            if let Some(ev) = self.process_line(&line)? {
                let is_done = matches!(ev, SseParsedEvent::Done);
                events.push(ev);
                if is_done {
                    self.done = true;
                    break;
                }
            }
        }

        // Guard against an unbounded single line without newline
        if self.byte_buf.len() > MAX_SSE_EVENT_BYTES {
            return Err(AiError::Protocol(format!(
                "Single SSE line exceeded hard cap of {} bytes.",
                MAX_SSE_EVENT_BYTES
            )));
        }

        Ok(events)
    }

    /// Flushes any trailing buffered data at stream EOF (handles Ollama EOF without `[DONE]`
    /// and non-SSE JSON responses when `Content-Type` was misconfigured).
    pub fn finish(&mut self) -> Result<Vec<SseParsedEvent>, AiError> {
        let mut events = Vec::new();
        if !self.non_sse_json_buf.is_empty() && !self.done {
            if !self.byte_buf.is_empty() {
                let tail = std::mem::take(&mut self.byte_buf);
                self.non_sse_json_buf
                    .push_str(&String::from_utf8_lossy(&tail));
            }
            let payload = std::mem::take(&mut self.non_sse_json_buf);
            if let Some(ev) = parse_openai_json_payload(payload.trim())? {
                events.push(ev);
            }
            self.done = true;
            events.push(SseParsedEvent::Done);
            return Ok(events);
        }
        if !self.byte_buf.is_empty() && !self.done {
            let tail = std::mem::take(&mut self.byte_buf);
            let line = String::from_utf8_lossy(&tail)
                .trim_end_matches(['\r', '\n'])
                .to_string();
            if !self.saw_any_sse_frame
                && self.data_lines.is_empty()
                && line.trim_start().starts_with('{')
            {
                // Non-SSE JSON fallback
                if let Some(ev) = parse_openai_json_payload(line.trim())? {
                    events.push(ev);
                }
                self.done = true;
                events.push(SseParsedEvent::Done);
                return Ok(events);
            }
            if let Some(ev) = self.process_line(&line)? {
                events.push(ev);
            }
        }
        if !self.data_lines.is_empty()
            && !self.done
            && let Some(ev) = self.flush_event()?
        {
            events.push(ev);
        }
        if !self.done && !self.saw_any_sse_frame {
            events.push(SseParsedEvent::Done);
        }
        self.done = true;
        Ok(events)
    }

    fn process_line(&mut self, line: &str) -> Result<Option<SseParsedEvent>, AiError> {
        if line.is_empty() {
            return self.flush_event();
        }
        if line.starts_with(':') {
            self.saw_any_sse_frame = true;
            return Ok(Some(SseParsedEvent::Heartbeat));
        }
        if let Some(rest) = line.strip_prefix("data:") {
            self.saw_any_sse_frame = true;
            let payload = rest.strip_prefix(' ').unwrap_or(rest);
            self.current_event_bytes = self.current_event_bytes.saturating_add(payload.len());
            if self.current_event_bytes > MAX_SSE_EVENT_BYTES {
                return Err(AiError::Protocol(format!(
                    "SSE event frame exceeded hard cap of {} bytes.",
                    MAX_SSE_EVENT_BYTES
                )));
            }
            self.data_lines.push(payload.to_string());
            return Ok(None);
        }
        // Ignore `event:`, `id:`, `retry:` fields per WHATWG SSE spec
        if line.starts_with("event:") || line.starts_with("id:") || line.starts_with("retry:") {
            self.saw_any_sse_frame = true;
            return Ok(None);
        }
        // Bare JSON (single-line or pretty-printed multi-line) streamed without `data:` prefix
        if !self.saw_any_sse_frame
            && (!self.non_sse_json_buf.is_empty() || line.trim_start().starts_with('{'))
        {
            if !self.non_sse_json_buf.is_empty() {
                self.non_sse_json_buf.push('\n');
            }
            self.non_sse_json_buf.push_str(line);
            if self.non_sse_json_buf.len() > MAX_SSE_EVENT_BYTES {
                return Err(AiError::Protocol(format!(
                    "Non-SSE JSON response exceeded hard cap of {} bytes.",
                    MAX_SSE_EVENT_BYTES
                )));
            }
            if let Ok(val) = serde_json::from_str::<Value>(self.non_sse_json_buf.trim()) {
                self.non_sse_json_buf.clear();
                let rendered = serde_json::to_string(&val).unwrap_or_default();
                return parse_openai_json_payload(&rendered);
            }
            return Ok(None);
        }
        if line.trim_start().starts_with('{') {
            return parse_openai_json_payload(line.trim());
        }
        Ok(None)
    }

    fn flush_event(&mut self) -> Result<Option<SseParsedEvent>, AiError> {
        if self.data_lines.is_empty() {
            return Ok(None);
        }
        let joined = self.data_lines.join("\n");
        self.data_lines.clear();
        self.current_event_bytes = 0;

        let trimmed = joined.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        if trimmed == "[DONE]" {
            return Ok(Some(SseParsedEvent::Done));
        }
        parse_openai_json_payload(trimmed)
    }
}

/// Some servers send an error field without content next to every piece of a good answer.
fn has_content(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64() != Some(0.0),
        Value::String(s) => !s.trim().is_empty(),
        Value::Array(items) => items.iter().any(has_content),
        Value::Object(fields) => fields.values().any(has_content),
    }
}

pub fn parse_openai_json_payload(raw: &str) -> Result<Option<SseParsedEvent>, AiError> {
    let val: Value = serde_json::from_str(raw)
        .map_err(|e| AiError::Protocol(format!("Malformed JSON payload in AI response: {e}")))?;

    // Mid-stream or top-level OpenAI error object
    if let Some(err_obj) = val.get("error").filter(|e| has_content(e)) {
        let msg = err_obj
            .get("message")
            .and_then(Value::as_str)
            .or_else(|| err_obj.as_str())
            .filter(|m| !m.trim().is_empty())
            .unwrap_or("no details given");
        let code = err_obj
            .get("code")
            .and_then(Value::as_str)
            .unwrap_or("");
        let lower = msg.to_ascii_lowercase();
        return Err(AiError::StreamError {
            context_length_exceeded: code == "context_length_exceeded"
                || is_token_limit_error(&lower),
            message: redact_text(msg),
        });
    }

    let usage = val.get("usage").and_then(parse_usage);

    let choice = val
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first());

    let mut content: Option<String> = None;
    let mut finish_reason: Option<String> = None;

    if let Some(c) = choice {
        finish_reason = c
            .get("finish_reason")
            .and_then(Value::as_str)
            .filter(|reason| !reason.is_empty())
            .map(String::from);

        // Streaming delta or non-SSE complete message (NEVER deserialize tool_calls/function_call)
        if let Some(delta) = c.get("delta") {
            content = extract_text_field(delta.get("content"));
        } else if let Some(msg) = c.get("message") {
            content = extract_text_field(msg.get("content"));
        }
    }

    if content.is_none() && usage.is_none() && finish_reason.is_none() {
        return Ok(None);
    }

    Ok(Some(SseParsedEvent::Delta {
        content,
        usage,
        finish_reason,
    }))
}

fn extract_text_field(val: Option<&Value>) -> Option<String> {
    match val? {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Array(parts) => {
            let joined: String = parts
                .iter()
                .filter_map(|p| {
                    p.get("text")
                        .and_then(Value::as_str)
                        .or_else(|| p.as_str())
                })
                .collect();
            (!joined.is_empty()).then_some(joined)
        }
        _ => None,
    }
}

fn parse_usage(u: &Value) -> Option<AiTokenUsage> {
    let prompt_tokens = u
        .get("prompt_tokens")
        .and_then(Value::as_u64)
        .map(|n| n as u32);
    let completion_tokens = u
        .get("completion_tokens")
        .and_then(Value::as_u64)
        .map(|n| n as u32);
    let total_tokens = u
        .get("total_tokens")
        .and_then(Value::as_u64)
        .map(|n| n as u32);
    if prompt_tokens.is_none() && completion_tokens.is_none() && total_tokens.is_none() {
        None
    } else {
        Some(AiTokenUsage {
            prompt_tokens,
            completion_tokens,
            total_tokens,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_split_utf8_heartbeats_and_done_without_reasoning() {
        let mut parser = SseParser::new();
        let full = concat!(
            ": ping\n\n",
            "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"checking logs\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"Ìṣàkóso\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\" ready\"},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":4,\"total_tokens\":14}}\n\n",
            "data: [DONE]\n\n"
        )
        .as_bytes();

        // Feed in awkward 7-byte chunks that split multi-byte UTF-8 characters mid-codepoint
        let mut out_content = String::new();
        let mut saw_hb = false;
        let mut saw_done = false;
        let mut usage = None;

        for chunk in full.chunks(7) {
            for ev in parser.feed(chunk).unwrap() {
                match ev {
                    SseParsedEvent::Heartbeat => saw_hb = true,
                    SseParsedEvent::Delta {
                        content, usage: u, ..
                    } => {
                        if let Some(c) = content {
                            out_content.push_str(&c);
                        }
                        if u.is_some() {
                            usage = u;
                        }
                    }
                    SseParsedEvent::Done => saw_done = true,
                }
            }
        }
        assert!(saw_hb);
        assert!(saw_done);
        assert_eq!(out_content, "Ìṣàkóso ready");
        assert_eq!(usage.unwrap().total_tokens, Some(14));
    }

    #[test]
    fn handles_ollama_eof_without_done_and_non_sse_json() {
        let mut p1 = SseParser::new();
        let evs = p1
            .feed(b"data: {\"choices\":[{\"delta\":{\"content\":\"hello\"}}]}\n\n")
            .unwrap();
        assert_eq!(evs.len(), 1);
        let tail = p1.finish().unwrap();
        assert!(tail.is_empty());
        assert!(p1.is_done());

        let mut p2 = SseParser::new();
        let body = br#"{"choices":[{"message":{"content":"plain json response"},"finish_reason":"stop"}]}"#;
        assert!(p2.feed(body).unwrap().is_empty());
        let evs2 = p2.finish().unwrap();
        assert!(evs2.iter().any(|e| matches!(
            e,
            SseParsedEvent::Delta { content: Some(c), .. } if c == "plain json response"
        )));

        // Pretty-printed multi-line non-SSE JSON response
        let mut p3 = SseParser::new();
        let pretty = b"{\n  \"choices\": [\n    {\n      \"message\": {\n        \"content\": \"pretty json ok\"\n      },\n      \"finish_reason\": \"stop\"\n    }\n  ]\n}\n";
        let mut evs3 = p3.feed(pretty).unwrap();
        evs3.extend(p3.finish().unwrap());
        assert!(evs3.iter().any(|e| matches!(
            e,
            SseParsedEvent::Delta { content: Some(c), .. } if c == "pretty json ok"
        )));
    }

    #[test]
    fn answer_at_the_highest_output_limit_fits_in_the_stream_cap() {
        // Servers usually send one token per event, wrapped in up to about 500 bytes of JSON.
        let padding = "x".repeat(450);
        let event = format!(
            "data: {{\"id\":\"{padding}\",\"choices\":[{{\"delta\":{{\"content\":\"a\"}}}}]}}\n\n"
        );
        let mut parser = SseParser::new();
        for token in 0..MAX_OUTPUT_TOKENS {
            let events = parser.feed(event.as_bytes());
            assert!(events.is_ok(), "stopped at token {token}: {events:?}");
        }
    }

    #[test]
    fn an_error_field_without_content_is_not_an_error() {
        for empty in [
            "null",
            "false",
            "\"\"",
            "{}",
            r#"{"message":"","type":"","param":null,"code":0}"#,
        ] {
            let chunk =
                format!(r#"{{"error":{empty},"choices":[{{"delta":{{"content":"Yes"}}}}]}}"#);
            let event = parse_openai_json_payload(&chunk);
            assert!(
                matches!(&event, Ok(Some(SseParsedEvent::Delta { content: Some(c), .. })) if c == "Yes"),
                "{empty}: {event:?}"
            );
        }
        for (error, shown) in [
            (r#""overloaded""#, "overloaded"),
            (r#"{"message":"overloaded"}"#, "overloaded"),
            (r#"{"code":529}"#, "no details given"),
            (
                r#"{"message":"bad header Bearer abcdef123456"}"#,
                "bad header Bearer [REDACTED]",
            ),
        ] {
            let chunk = format!(r#"{{"error":{error},"choices":[]}}"#);
            let event = parse_openai_json_payload(&chunk);
            assert!(
                matches!(&event, Err(AiError::StreamError { message, .. }) if message == shown),
                "{error}: {event:?}"
            );
        }
    }

    #[test]
    fn detects_mid_stream_error_and_enforces_frame_cap() {
        let mut p = SseParser::new();
        let err = p
            .feed(b"data: {\"error\":{\"message\":\"context length exceeded\",\"code\":\"context_length_exceeded\"}}\n\n")
            .unwrap_err();
        assert!(matches!(
            err,
            AiError::StreamError {
                context_length_exceeded: true,
                ..
            }
        ));

        let mut p2 = SseParser::new();
        let huge = format!("data: {}\n\n", "a".repeat(MAX_SSE_EVENT_BYTES + 16));
        assert!(matches!(p2.feed(huge.as_bytes()), Err(AiError::Protocol(_))));
    }
}
