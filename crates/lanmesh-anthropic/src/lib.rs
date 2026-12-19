//! Anthropic Messages API  <->  OpenAI Chat Completions translation.
//!
//! llama.cpp's `llama-server` speaks the OpenAI dialect. Claude Code speaks the
//! Anthropic dialect (`POST /v1/messages`, SSE events, `tool_use` blocks).
//! This crate is a pure, I/O-free translation layer so it can be unit tested
//! exhaustively:
//!
//! * [`request_to_openai`]   – Anthropic request  -> OpenAI request
//! * [`response_from_openai`] – OpenAI response   -> Anthropic response
//! * [`StreamTranslator`]    – OpenAI SSE chunks  -> Anthropic SSE events
//! * [`SseDecoder`]          – incremental `text/event-stream` parser

use serde_json::{json, Map, Value};

#[derive(Debug, thiserror::Error)]
pub enum TranslateError {
    #[error("invalid request: {0}")]
    Invalid(String),
}

fn invalid(msg: impl Into<String>) -> TranslateError {
    TranslateError::Invalid(msg.into())
}

pub fn new_message_id() -> String {
    format!("msg_{}", uuid::Uuid::new_v4().simple())
}

pub fn new_tool_id() -> String {
    format!("toolu_{}", uuid::Uuid::new_v4().simple())
}

/// Anthropic-shaped error body.
pub fn error_body(kind: &str, message: &str) -> Value {
    json!({"type": "error", "error": {"type": kind, "message": message}})
}

// ---------------------------------------------------------------------------
// Request
// ---------------------------------------------------------------------------

fn text_of_blocks(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter_map(|b| match b.get("type").and_then(Value::as_str) {
                Some("text") => b.get("text").and_then(Value::as_str).map(str::to_owned),
                Some("image") => Some("[image omitted]".to_owned()),
                Some("document") => document_text(b),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn document_text(b: &Value) -> Option<String> {
    let src = b.get("source")?;
    match src.get("type").and_then(Value::as_str) {
        Some("text") => src.get("data").and_then(Value::as_str).map(str::to_owned),
        Some("content") => Some(text_of_blocks(src.get("content")?)),
        _ => Some("[document omitted]".to_owned()),
    }
}

fn image_part(b: &Value) -> Option<Value> {
    let src = b.get("source")?;
    let url = match src.get("type").and_then(Value::as_str)? {
        "base64" => format!(
            "data:{};base64,{}",
            src.get("media_type")
                .and_then(Value::as_str)
                .unwrap_or("image/png"),
            src.get("data").and_then(Value::as_str)?
        ),
        "url" => src.get("url").and_then(Value::as_str)?.to_owned(),
        _ => return None,
    };
    Some(json!({"type": "image_url", "image_url": {"url": url}}))
}

fn push_user(out: &mut Vec<Value>, parts: Vec<Value>) {
    if parts.is_empty() {
        return;
    }
    let all_text = parts.iter().all(|p| p["type"] == "text");
    let content = if all_text {
        Value::String(
            parts
                .iter()
                .filter_map(|p| p["text"].as_str())
                .collect::<Vec<_>>()
                .join("\n"),
        )
    } else {
        Value::Array(parts)
    };
    out.push(json!({"role": "user", "content": content}));
}

fn convert_user(content: &Value, out: &mut Vec<Value>) {
    let blocks = match content {
        Value::String(s) => {
            out.push(json!({"role": "user", "content": s}));
            return;
        }
        Value::Array(b) => b,
        _ => return,
    };
    // OpenAI requires `tool` messages to directly follow the assistant tool_calls,
    // so tool results are emitted first, then any remaining user content.
    let mut parts = Vec::new();
    for b in blocks {
        match b.get("type").and_then(Value::as_str) {
            Some("tool_result") => {
                let mut text = b.get("content").map(text_of_blocks).unwrap_or_default();
                if b.get("is_error").and_then(Value::as_bool) == Some(true) {
                    text = format!("[tool error] {text}");
                }
                out.push(json!({
                    "role": "tool",
                    "tool_call_id": b.get("tool_use_id").and_then(Value::as_str).unwrap_or_default(),
                    "content": text,
                }));
            }
            Some("text") => {
                if let Some(t) = b.get("text").and_then(Value::as_str) {
                    parts.push(json!({"type": "text", "text": t}));
                }
            }
            Some("image") => {
                if let Some(p) = image_part(b) {
                    parts.push(p);
                }
            }
            Some("document") => {
                if let Some(t) = document_text(b) {
                    parts.push(json!({"type": "text", "text": t}));
                }
            }
            _ => {}
        }
    }
    push_user(out, parts);
}

fn convert_assistant(content: &Value, out: &mut Vec<Value>) {
    let blocks = match content {
        Value::String(s) => {
            out.push(json!({"role": "assistant", "content": s}));
            return;
        }
        Value::Array(b) => b,
        _ => return,
    };
    let mut text = String::new();
    let mut reasoning = String::new();
    let mut tool_calls = Vec::new();
    for b in blocks {
        match b.get("type").and_then(Value::as_str) {
            Some("text") => {
                text.push_str(b.get("text").and_then(Value::as_str).unwrap_or_default())
            }
            Some("thinking") => reasoning.push_str(
                b.get("thinking")
                    .and_then(Value::as_str)
                    .unwrap_or_default(),
            ),
            Some("tool_use") => {
                let input = b.get("input").cloned().unwrap_or_else(|| json!({}));
                tool_calls.push(json!({
                    "id": b.get("id").and_then(Value::as_str).map(str::to_owned).unwrap_or_else(new_tool_id),
                    "type": "function",
                    "function": {
                        "name": b.get("name").and_then(Value::as_str).unwrap_or_default(),
                        "arguments": serde_json::to_string(&input).unwrap_or_else(|_| "{}".into()),
                    }
                }));
            }
            _ => {}
        }
    }
    let mut msg = Map::new();
    msg.insert("role".into(), json!("assistant"));
    msg.insert("content".into(), json!(text));
    if !reasoning.is_empty() {
        msg.insert("reasoning_content".into(), json!(reasoning));
    }
    if !tool_calls.is_empty() {
        msg.insert("tool_calls".into(), Value::Array(tool_calls));
    }
    out.push(Value::Object(msg));
}

/// Translate an Anthropic `/v1/messages` body into an OpenAI `/v1/chat/completions` body.
/// `model` is the backend model id to put in the request.
pub fn request_to_openai(req: &Value, model: &str) -> Result<Value, TranslateError> {
    let obj = req
        .as_object()
        .ok_or_else(|| invalid("body must be a JSON object"))?;
    let messages = obj
        .get("messages")
        .and_then(Value::as_array)
        .ok_or_else(|| invalid("`messages` must be an array"))?;

    let mut out = Vec::with_capacity(messages.len() + 1);
    if let Some(sys) = obj.get("system") {
        let s = text_of_blocks(sys);
        if !s.is_empty() {
            out.push(json!({"role": "system", "content": s}));
        }
    }
    for m in messages {
        let content = m.get("content").unwrap_or(&Value::Null);
        match m.get("role").and_then(Value::as_str) {
            Some("user") => convert_user(content, &mut out),
            Some("assistant") => convert_assistant(content, &mut out),
            Some(other) => return Err(invalid(format!("unsupported role `{other}`"))),
            None => return Err(invalid("message without role")),
        }
    }

    let mut o = Map::new();
    o.insert("model".into(), json!(model));
    o.insert("messages".into(), Value::Array(out));
    if let Some(v) = obj.get("max_tokens") {
        o.insert("max_tokens".into(), v.clone());
    }
    for k in ["temperature", "top_p", "top_k"] {
        if let Some(v) = obj.get(k) {
            o.insert(k.into(), v.clone());
        }
    }
    if let Some(stops) = obj.get("stop_sequences").and_then(Value::as_array) {
        if !stops.is_empty() {
            o.insert("stop".into(), Value::Array(stops.clone()));
        }
    }

    // Tools: client tools only. Server tools (web_search_…, etc.) have no input_schema.
    if let Some(tools) = obj.get("tools").and_then(Value::as_array) {
        let conv: Vec<Value> = tools
            .iter()
            .filter_map(|t| {
                let schema = t.get("input_schema")?;
                Some(json!({
                    "type": "function",
                    "function": {
                        "name": t.get("name")?.as_str()?,
                        "description": t.get("description").and_then(Value::as_str).unwrap_or_default(),
                        "parameters": schema,
                    }
                }))
            })
            .collect();
        if !conv.is_empty() {
            o.insert("tools".into(), Value::Array(conv));
            if let Some(tc) = obj.get("tool_choice") {
                let mapped = match tc.get("type").and_then(Value::as_str) {
                    Some("any") => json!("required"),
                    Some("none") => json!("none"),
                    Some("tool") => {
                        json!({"type": "function", "function": {"name": tc.get("name").cloned().unwrap_or(Value::Null)}})
                    }
                    _ => json!("auto"),
                };
                o.insert("tool_choice".into(), mapped);
                if tc.get("disable_parallel_tool_use").and_then(Value::as_bool) == Some(true) {
                    o.insert("parallel_tool_calls".into(), json!(false));
                }
            }
        }
    }

    // Extended thinking -> ask reasoning-capable chat templates to think.
    let thinking = obj
        .get("thinking")
        .and_then(|t| t.get("type"))
        .and_then(Value::as_str)
        .is_some_and(|t| t == "enabled" || t == "adaptive");
    o.insert(
        "chat_template_kwargs".into(),
        json!({"enable_thinking": thinking, "thinking": thinking}),
    );

    let stream = obj.get("stream").and_then(Value::as_bool).unwrap_or(false);
    o.insert("stream".into(), json!(stream));
    if stream {
        o.insert("stream_options".into(), json!({"include_usage": true}));
    }
    Ok(Value::Object(o))
}

/// Rough token estimate (≈4 chars/token) for `/v1/messages/count_tokens`
/// when the backend tokenizer is unavailable.
pub fn estimate_tokens(req: &Value) -> u64 {
    let chars = serde_json::to_string(&req.get("messages"))
        .map(|s| s.len())
        .unwrap_or(0)
        + serde_json::to_string(&req.get("system"))
            .map(|s| s.len())
            .unwrap_or(0)
        + serde_json::to_string(&req.get("tools"))
            .map(|s| s.len())
            .unwrap_or(0);
    (chars as u64).div_ceil(4)
}

// ---------------------------------------------------------------------------
// Response
// ---------------------------------------------------------------------------

fn map_stop(finish: Option<&str>, had_tool_calls: bool) -> &'static str {
    match finish {
        Some("length") => "max_tokens",
        Some("tool_calls") | Some("function_call") => "tool_use",
        _ if had_tool_calls => "tool_use",
        _ => "end_turn",
    }
}

fn parse_args(s: &str) -> Value {
    if s.trim().is_empty() {
        return json!({});
    }
    match serde_json::from_str::<Value>(s) {
        Ok(v @ Value::Object(_)) => v,
        Ok(other) => json!({"value": other}),
        Err(_) => json!({"_raw_arguments": s}),
    }
}

fn usage_of(resp: &Value) -> (u64, u64) {
    let u = resp.get("usage");
    let get = |k: &str| {
        u.and_then(|u| u.get(k))
            .and_then(Value::as_u64)
            .unwrap_or(0)
    };
    (get("prompt_tokens"), get("completion_tokens"))
}

/// Translate a non-streaming OpenAI chat completion into an Anthropic message.
pub fn response_from_openai(resp: &Value, model: &str) -> Value {
    let choice = resp
        .get("choices")
        .and_then(|c| c.get(0))
        .cloned()
        .unwrap_or(Value::Null);
    let msg = choice.get("message").cloned().unwrap_or(Value::Null);
    let mut content = Vec::new();
    if let Some(r) = msg.get("reasoning_content").and_then(Value::as_str) {
        if !r.is_empty() {
            content.push(json!({"type": "thinking", "thinking": r, "signature": ""}));
        }
    }
    if let Some(t) = msg.get("content").and_then(Value::as_str) {
        if !t.is_empty() {
            content.push(json!({"type": "text", "text": t}));
        }
    }
    let tool_calls = msg
        .get("tool_calls")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for tc in &tool_calls {
        let f = tc.get("function").cloned().unwrap_or(Value::Null);
        let id = tc
            .get("id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(new_tool_id);
        content.push(json!({
            "type": "tool_use",
            "id": id,
            "name": f.get("name").and_then(Value::as_str).unwrap_or_default(),
            "input": parse_args(f.get("arguments").and_then(Value::as_str).unwrap_or_default()),
        }));
    }
    if content.is_empty() {
        content.push(json!({"type": "text", "text": ""}));
    }
    let (input_tokens, output_tokens) = usage_of(resp);
    json!({
        "id": new_message_id(),
        "type": "message",
        "role": "assistant",
        "model": model,
        "content": content,
        "stop_reason": map_stop(choice.get("finish_reason").and_then(Value::as_str), !tool_calls.is_empty()),
        "stop_sequence": null,
        "usage": {
            "input_tokens": input_tokens,
            "output_tokens": output_tokens,
            "cache_creation_input_tokens": 0,
            "cache_read_input_tokens": 0
        }
    })
}

// ---------------------------------------------------------------------------
// Streaming
// ---------------------------------------------------------------------------

/// Incremental parser for `text/event-stream`. Feed raw bytes, get `data:` payloads.
#[derive(Default)]
pub struct SseDecoder {
    buf: Vec<u8>,
    data: Vec<String>,
}

impl SseDecoder {
    pub fn push(&mut self, chunk: &[u8]) -> Vec<String> {
        self.buf.extend_from_slice(chunk);
        let mut events = Vec::new();
        while let Some(pos) = self.buf.iter().position(|&b| b == b'\n') {
            let mut line: Vec<u8> = self.buf.drain(..=pos).collect();
            line.pop();
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            let line = String::from_utf8_lossy(&line);
            if line.is_empty() {
                if !self.data.is_empty() {
                    events.push(self.data.join("\n"));
                    self.data.clear();
                }
            } else if let Some(d) = line.strip_prefix("data:") {
                self.data.push(d.strip_prefix(' ').unwrap_or(d).to_owned());
            }
            // `event:`, `id:`, `retry:` and comments are irrelevant for OpenAI streams.
        }
        events
    }

    /// Flush a trailing event that was not terminated by a blank line.
    pub fn finish(&mut self) -> Vec<String> {
        let mut ev = self.push(b"\n");
        if !self.data.is_empty() {
            ev.push(self.data.join("\n"));
            self.data.clear();
        }
        ev
    }
}

/// Format one Anthropic SSE event.
pub fn sse_event(name: &str, data: &Value) -> String {
    format!("event: {name}\ndata: {data}\n\n")
}

#[derive(Debug, Clone, PartialEq)]
enum Block {
    Thinking,
    Text,
    Tool { openai_index: u64 },
}

/// State machine: OpenAI `chat.completion.chunk`s in, Anthropic SSE events out.
pub struct StreamTranslator {
    model: String,
    id: String,
    started: bool,
    finished: bool,
    open: Option<Block>,
    next_index: u64,
    stop_reason: Option<&'static str>,
    saw_tool: bool,
    input_tokens: u64,
    output_tokens: u64,
}

impl StreamTranslator {
    pub fn new(model: &str) -> Self {
        Self {
            model: model.to_owned(),
            id: new_message_id(),
            started: false,
            finished: false,
            open: None,
            next_index: 0,
            stop_reason: None,
            saw_tool: false,
            input_tokens: 0,
            output_tokens: 0,
        }
    }

    fn start(&mut self, out: &mut Vec<String>) {
        if self.started {
            return;
        }
        self.started = true;
        out.push(sse_event(
            "message_start",
            &json!({"type": "message_start", "message": {
                "id": self.id, "type": "message", "role": "assistant", "model": self.model,
                "content": [], "stop_reason": null, "stop_sequence": null,
                "usage": {"input_tokens": self.input_tokens, "output_tokens": 0,
                          "cache_creation_input_tokens": 0, "cache_read_input_tokens": 0}
            }}),
        ));
        out.push(sse_event("ping", &json!({"type": "ping"})));
    }

    fn close(&mut self, out: &mut Vec<String>) {
        if let Some(block) = self.open.take() {
            let idx = self.next_index - 1;
            if block == Block::Thinking {
                out.push(sse_event(
                    "content_block_delta",
                    &json!({"type": "content_block_delta", "index": idx,
                            "delta": {"type": "signature_delta", "signature": ""}}),
                ));
            }
            out.push(sse_event(
                "content_block_stop",
                &json!({"type": "content_block_stop", "index": idx}),
            ));
        }
    }

    fn open_block(&mut self, block: Block, content_block: Value, out: &mut Vec<String>) -> u64 {
        self.close(out);
        let idx = self.next_index;
        self.next_index += 1;
        self.open = Some(block);
        out.push(sse_event(
            "content_block_start",
            &json!({"type": "content_block_start", "index": idx, "content_block": content_block}),
        ));
        idx
    }

    fn current_index(&self) -> u64 {
        self.next_index.saturating_sub(1)
    }

    /// Process one `data:` payload from the upstream OpenAI stream.
    pub fn on_data(&mut self, data: &str) -> Vec<String> {
        let mut out = Vec::new();
        if self.finished {
            return out;
        }
        if data.trim() == "[DONE]" {
            return self.finish();
        }
        let Ok(chunk) = serde_json::from_str::<Value>(data) else {
            return out;
        };
        if let Some(err) = chunk.get("error") {
            self.start(&mut out);
            let msg = err
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("upstream error");
            out.push(sse_event("error", &error_body("api_error", msg)));
            self.finished = true;
            return out;
        }
        if let Some(u) = chunk.get("usage").filter(|u| !u.is_null()) {
            self.input_tokens = u
                .get("prompt_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(self.input_tokens);
            self.output_tokens = u
                .get("completion_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(self.output_tokens);
        }
        self.start(&mut out);

        let Some(choice) = chunk.get("choices").and_then(|c| c.get(0)) else {
            return out;
        };
        let delta = choice.get("delta").cloned().unwrap_or(Value::Null);

        if let Some(r) = delta
            .get("reasoning_content")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            if self.open != Some(Block::Thinking) {
                self.open_block(
                    Block::Thinking,
                    json!({"type": "thinking", "thinking": "", "signature": ""}),
                    &mut out,
                );
            }
            out.push(sse_event(
                "content_block_delta",
                &json!({"type": "content_block_delta", "index": self.current_index(),
                        "delta": {"type": "thinking_delta", "thinking": r}}),
            ));
        }

        if let Some(t) = delta
            .get("content")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            if self.open != Some(Block::Text) {
                self.open_block(Block::Text, json!({"type": "text", "text": ""}), &mut out);
            }
            out.push(sse_event(
                "content_block_delta",
                &json!({"type": "content_block_delta", "index": self.current_index(),
                        "delta": {"type": "text_delta", "text": t}}),
            ));
        }

        if let Some(calls) = delta.get("tool_calls").and_then(Value::as_array) {
            for tc in calls {
                let oi = tc.get("index").and_then(Value::as_u64).unwrap_or(0);
                let func = tc.get("function").cloned().unwrap_or(Value::Null);
                let is_new = match &self.open {
                    Some(Block::Tool { openai_index }) => *openai_index != oi,
                    _ => true,
                };
                if is_new {
                    self.saw_tool = true;
                    let id = tc
                        .get("id")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                        .unwrap_or_else(new_tool_id);
                    let name = func.get("name").and_then(Value::as_str).unwrap_or_default();
                    self.open_block(
                        Block::Tool { openai_index: oi },
                        json!({"type": "tool_use", "id": id, "name": name, "input": {}}),
                        &mut out,
                    );
                }
                if let Some(args) = func
                    .get("arguments")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    out.push(sse_event(
                        "content_block_delta",
                        &json!({"type": "content_block_delta", "index": self.current_index(),
                                "delta": {"type": "input_json_delta", "partial_json": args}}),
                    ));
                }
            }
        }

        if let Some(fr) = choice.get("finish_reason").and_then(Value::as_str) {
            self.stop_reason = Some(map_stop(Some(fr), self.saw_tool));
        }
        out
    }

    /// Close the message. Safe to call more than once.
    pub fn finish(&mut self) -> Vec<String> {
        let mut out = Vec::new();
        if self.finished {
            return out;
        }
        self.start(&mut out);
        self.close(&mut out);
        let stop = self.stop_reason.unwrap_or(if self.saw_tool {
            "tool_use"
        } else {
            "end_turn"
        });
        out.push(sse_event(
            "message_delta",
            &json!({"type": "message_delta",
                    "delta": {"stop_reason": stop, "stop_sequence": null},
                    "usage": {"input_tokens": self.input_tokens, "output_tokens": self.output_tokens}}),
        ));
        out.push(sse_event("message_stop", &json!({"type": "message_stop"})));
        self.finished = true;
        out
    }

    pub fn is_finished(&self) -> bool {
        self.finished
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn events(raw: &[String]) -> Vec<Value> {
        raw.iter()
            .map(|e| {
                let data = e.lines().find_map(|l| l.strip_prefix("data: ")).unwrap();
                serde_json::from_str(data).unwrap()
            })
            .collect()
    }

    #[test]
    fn converts_claude_code_style_request() {
        let req = json!({
            "model": "claude-sonnet-4-5",
            "max_tokens": 1024,
            "system": [{"type": "text", "text": "You are Claude Code.", "cache_control": {"type": "ephemeral"}}],
            "tools": [
                {"name": "Bash", "description": "run", "input_schema": {"type": "object", "properties": {"command": {"type": "string"}}}},
                {"type": "web_search_20250305", "name": "web_search"}
            ],
            "tool_choice": {"type": "auto"},
            "messages": [
                {"role": "user", "content": "list files"},
                {"role": "assistant", "content": [
                    {"type": "thinking", "thinking": "need ls", "signature": "x"},
                    {"type": "text", "text": "Running ls"},
                    {"type": "tool_use", "id": "toolu_1", "name": "Bash", "input": {"command": "ls"}}
                ]},
                {"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": "toolu_1", "content": [{"type": "text", "text": "a.txt"}]},
                    {"type": "text", "text": "now cat it"}
                ]}
            ],
            "stream": true
        });
        let o = request_to_openai(&req, "deepseek").unwrap();
        assert_eq!(o["model"], "deepseek");
        let m = o["messages"].as_array().unwrap();
        assert_eq!(m[0]["role"], "system");
        assert_eq!(m[0]["content"], "You are Claude Code.");
        assert_eq!(
            m[2]["tool_calls"][0]["function"]["arguments"],
            "{\"command\":\"ls\"}"
        );
        assert_eq!(m[2]["reasoning_content"], "need ls");
        assert_eq!(m[3]["role"], "tool");
        assert_eq!(m[3]["tool_call_id"], "toolu_1");
        assert_eq!(m[3]["content"], "a.txt");
        assert_eq!(m[4]["role"], "user");
        assert_eq!(m[4]["content"], "now cat it");
        assert_eq!(
            o["tools"].as_array().unwrap().len(),
            1,
            "server tools dropped"
        );
        assert_eq!(o["tool_choice"], "auto");
        assert_eq!(o["stream_options"]["include_usage"], true);
    }

    #[test]
    fn converts_images() {
        let req = json!({"messages": [{"role": "user", "content": [
            {"type": "text", "text": "what is this"},
            {"type": "image", "source": {"type": "base64", "media_type": "image/jpeg", "data": "AAAA"}}
        ]}]});
        let o = request_to_openai(&req, "m").unwrap();
        let parts = o["messages"][0]["content"].as_array().unwrap();
        assert_eq!(parts[1]["image_url"]["url"], "data:image/jpeg;base64,AAAA");
    }

    #[test]
    fn non_stream_response_with_tools() {
        let resp = json!({
            "choices": [{"finish_reason": "tool_calls", "message": {
                "role": "assistant", "content": "Let me check.", "reasoning_content": "hmm",
                "tool_calls": [{"id": "call_9", "type": "function", "function": {"name": "Read", "arguments": "{\"file_path\":\"/a\"}"}}]
            }}],
            "usage": {"prompt_tokens": 12, "completion_tokens": 7}
        });
        let a = response_from_openai(&resp, "deepseek");
        assert_eq!(a["stop_reason"], "tool_use");
        assert_eq!(a["content"][0]["type"], "thinking");
        assert_eq!(a["content"][1]["text"], "Let me check.");
        assert_eq!(a["content"][2]["input"]["file_path"], "/a");
        assert_eq!(a["usage"]["input_tokens"], 12);
    }

    #[test]
    fn sse_decoder_handles_split_chunks() {
        let mut d = SseDecoder::default();
        assert!(d.push(b"data: {\"a\"").is_empty());
        let ev = d.push(b":1}\r\n\r\ndata: [DONE]\n\n");
        assert_eq!(ev, vec!["{\"a\":1}".to_string(), "[DONE]".to_string()]);
    }

    #[test]
    fn stream_text_thinking_and_tools() {
        let mut t = StreamTranslator::new("deepseek");
        let mut raw = Vec::new();
        for d in [
            r#"{"choices":[{"delta":{"role":"assistant","reasoning_content":"think"}}]}"#,
            r#"{"choices":[{"delta":{"content":"Hi"}}]}"#,
            r#"{"choices":[{"delta":{"content":" there"}}]}"#,
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"c1","type":"function","function":{"name":"Bash","arguments":""}}]}}]}"#,
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"{\"command\":"}}]}}]}"#,
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"ls\"}"}}]}}]}"#,
            r#"{"choices":[{"delta":{"tool_calls":[{"index":1,"id":"c2","function":{"name":"Read","arguments":"{}"}}]}}]}"#,
            r#"{"choices":[{"delta":{},"finish_reason":"tool_calls"}]}"#,
            r#"{"choices":[],"usage":{"prompt_tokens":5,"completion_tokens":9}}"#,
            "[DONE]",
        ] {
            raw.extend(t.on_data(d));
        }
        assert!(t.is_finished());
        let ev = events(&raw);
        let types: Vec<&str> = ev.iter().map(|e| e["type"].as_str().unwrap()).collect();
        assert_eq!(types[0], "message_start");
        assert_eq!(*types.last().unwrap(), "message_stop");
        let starts: Vec<&Value> = ev
            .iter()
            .filter(|e| e["type"] == "content_block_start")
            .collect();
        assert_eq!(starts.len(), 4);
        assert_eq!(starts[0]["content_block"]["type"], "thinking");
        assert_eq!(starts[1]["content_block"]["type"], "text");
        assert_eq!(starts[2]["content_block"]["name"], "Bash");
        assert_eq!(starts[3]["content_block"]["id"], "c2");
        assert_eq!(starts[3]["index"], 3);
        let json: String = ev
            .iter()
            .filter(|e| e["delta"]["type"] == "input_json_delta" && e["index"] == 2)
            .map(|e| e["delta"]["partial_json"].as_str().unwrap())
            .collect();
        assert_eq!(json, "{\"command\":\"ls\"}");
        let md = ev.iter().find(|e| e["type"] == "message_delta").unwrap();
        assert_eq!(md["delta"]["stop_reason"], "tool_use");
        assert_eq!(md["usage"]["output_tokens"], 9);
        // Every started block is stopped exactly once.
        let stops = ev
            .iter()
            .filter(|e| e["type"] == "content_block_stop")
            .count();
        assert_eq!(stops, 4);
    }

    #[test]
    fn stream_without_done_is_closed_by_finish() {
        let mut t = StreamTranslator::new("m");
        let mut raw =
            t.on_data(r#"{"choices":[{"delta":{"content":"x"},"finish_reason":"length"}]}"#);
        raw.extend(t.finish());
        raw.extend(t.finish());
        let ev = events(&raw);
        let md = ev.iter().find(|e| e["type"] == "message_delta").unwrap();
        assert_eq!(md["delta"]["stop_reason"], "max_tokens");
        assert_eq!(ev.iter().filter(|e| e["type"] == "message_stop").count(), 1);
    }
}
