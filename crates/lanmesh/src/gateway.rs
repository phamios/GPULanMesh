//! HTTP gateway on every node:
//! * OpenAI API   – `/v1/chat/completions`, `/v1/completions`, `/v1/embeddings`, `/v1/models`
//! * Anthropic API – `/v1/messages`, `/v1/messages/count_tokens` (for Claude Code)
//! * Management   – `/api/*` + dashboard at `/`
//!
//! Any node can take any request: the router picks the least-loaded node in the
//! mesh that serves the requested model and forwards to it (one hop max).

use std::{net::SocketAddr, sync::Arc, time::Duration};

use axum::{
    body::{Body, Bytes},
    extract::{ConnectInfo, DefaultBodyLimit, Path, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use futures::StreamExt;
use lanmesh_anthropic as anth;
use lanmesh_proto::{verify_peer_token, HOP_HEADER, PEER_AUTH_HEADER};
use serde_json::{json, Value};

use crate::{
    discovery::local_ipv4s,
    engine::{Engine, Phase},
    node::Node,
};

type St = State<Arc<Node>>;

const DASHBOARD: &str = include_str!("dashboard.html");

pub fn router(node: Arc<Node>) -> Router {
    Router::new()
        .route("/", get(|| async { Html(DASHBOARD) }))
        .route("/health", get(|| async { Json(json!({"status": "ok"})) }))
        .route("/api/status", get(status))
        .route("/api/sharing", post(set_sharing))
        .route("/api/models/{id}/{action}", post(model_action))
        .route("/api/models/{id}/plan", get(model_plan))
        .route("/v1/models", get(list_models))
        .route("/v1/chat/completions", post(openai_chat))
        .route("/v1/completions", post(openai_completions))
        .route("/v1/embeddings", post(openai_embeddings))
        .route("/v1/messages", post(anthropic_messages))
        .route("/v1/messages/count_tokens", post(anthropic_count_tokens))
        .layer(DefaultBodyLimit::max(256 * 1024 * 1024))
        .layer(tower_http::cors::CorsLayer::permissive())
        .with_state(node)
}

// ---------------------------------------------------------------------------
// Errors & auth
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
enum Dialect {
    OpenAi,
    Anthropic,
}

struct ApiError {
    status: StatusCode,
    message: String,
    dialect: Dialect,
}

impl ApiError {
    fn new(status: StatusCode, message: impl Into<String>, dialect: Dialect) -> Self {
        Self {
            status,
            message: message.into(),
            dialect,
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let body = match self.dialect {
            Dialect::Anthropic => {
                let kind = match self.status.as_u16() {
                    400 => "invalid_request_error",
                    401 => "authentication_error",
                    404 => "not_found_error",
                    413 => "request_too_large",
                    429 => "rate_limit_error",
                    503 | 529 => "overloaded_error",
                    _ => "api_error",
                };
                anth::error_body(kind, &self.message)
            }
            Dialect::OpenAi => {
                json!({"error": {"message": self.message, "type": "lanmesh_error", "code": self.status.as_u16()}})
            }
        };
        (self.status, Json(body)).into_response()
    }
}

fn header_str<'a>(h: &'a HeaderMap, k: &str) -> Option<&'a str> {
    h.get(k).and_then(|v| v.to_str().ok())
}

fn is_peer(node: &Node, h: &HeaderMap) -> bool {
    header_str(h, PEER_AUTH_HEADER)
        .is_some_and(|t| verify_peer_token(&node.cfg.secret, &node.cfg.cluster, t))
}

fn authorize(node: &Node, h: &HeaderMap, remote: SocketAddr, d: Dialect) -> Result<(), ApiError> {
    let key = &node.cfg.api_key;
    if key.is_empty() || remote.ip().is_loopback() || is_peer(node, h) {
        return Ok(());
    }
    let bearer = header_str(h, "authorization")
        .and_then(|v| v.strip_prefix("Bearer ").or(v.strip_prefix("bearer ")));
    let given = header_str(h, "x-api-key").or(bearer).unwrap_or_default();
    if given == key {
        Ok(())
    } else {
        Err(ApiError::new(
            StatusCode::UNAUTHORIZED,
            "invalid or missing API key",
            d,
        ))
    }
}

// ---------------------------------------------------------------------------
// Routing
// ---------------------------------------------------------------------------

enum Target {
    Local(Arc<Engine>),
    Remote { base: String, name: String },
}

struct Route {
    target: Target,
    /// Model id the backend knows the model by.
    backend_model: String,
}

/// Pick the best backend for `requested`: best name match, then least active requests.
/// Remote nodes carry a small penalty (network hop). `hop` = request came from a peer: local only.
async fn select(node: &Node, requested: &str, hop: bool) -> Option<Route> {
    let mut best: Option<((u8, u32), Route)> = None;
    let mut consider = |score: (u8, u32), route: Route| {
        if best.as_ref().is_none_or(|(s, _)| score < *s) {
            best = Some((score, route));
        }
    };
    for e in &node.engines {
        let sm = e.served().await;
        if !sm.ready {
            continue;
        }
        if let Some(rank) = sm.match_rank(requested) {
            consider(
                (rank, sm.active_requests * 2),
                Route {
                    backend_model: sm.id.clone(),
                    target: Target::Local(e.clone()),
                },
            );
        }
    }
    if !hop {
        for p in node.peers_snapshot().await {
            for m in p.beacon.models.iter().filter(|m| m.ready) {
                if let Some(rank) = m.match_rank(requested) {
                    consider(
                        (rank, m.active_requests * 2 + 1),
                        Route {
                            backend_model: m.id.clone(),
                            target: Target::Remote {
                                base: p.api_base(),
                                name: p.beacon.name.clone(),
                            },
                        },
                    );
                }
            }
        }
    }
    if best.is_none() {
        // Friendly fallback: exactly one model is ready in the whole mesh -> use it.
        let mut ids: Vec<String> = Vec::new();
        for e in &node.engines {
            if e.phase().await == Phase::Ready {
                ids.push(e.cfg.id.clone());
            }
        }
        if !hop {
            for p in node.peers_snapshot().await {
                ids.extend(
                    p.beacon
                        .models
                        .iter()
                        .filter(|m| m.ready)
                        .map(|m| m.id.clone()),
                );
            }
        }
        ids.sort();
        ids.dedup();
        if ids.len() == 1 {
            return Box::pin(select(node, &ids[0], hop)).await;
        }
    }
    best.map(|(_, r)| r)
}

async fn mesh_model_ids(node: &Node) -> Vec<String> {
    let mut ids: Vec<String> = node.engines.iter().map(|e| e.cfg.id.clone()).collect();
    for p in node.peers_snapshot().await {
        ids.extend(p.beacon.models.iter().map(|m| m.id.clone()));
    }
    ids.sort();
    ids.dedup();
    ids
}

struct Upstream {
    resp: reqwest::Response,
    guard: Option<crate::engine::ActiveGuard>,
}

async fn send(
    node: &Node,
    route: &Route,
    path: &str,
    body: &Value,
    d: Dialect,
) -> Result<Upstream, ApiError> {
    let (url, guard, mut req) = match &route.target {
        Target::Local(e) => {
            let url = format!("{}{path}", e.base_url());
            (url.clone(), Some(e.acquire()), node.http.post(url))
        }
        Target::Remote { base, .. } => {
            let url = format!("{base}{path}");
            let r = node
                .http
                .post(&url)
                .header(HOP_HEADER, "1")
                .header(PEER_AUTH_HEADER, &node.peer_token);
            (url, None, r)
        }
    };
    req = req.json(body);
    match req.send().await {
        Ok(resp) => Ok(Upstream { resp, guard }),
        Err(e) => Err(ApiError::new(
            StatusCode::BAD_GATEWAY,
            format!("backend {url} unreachable: {e}"),
            d,
        )),
    }
}

fn no_model(requested: &str, available: Vec<String>, d: Dialect) -> ApiError {
    ApiError::new(
        if available.is_empty() { StatusCode::SERVICE_UNAVAILABLE } else { StatusCode::NOT_FOUND },
        format!(
            "no ready backend for model `{requested}`. Models in mesh: [{}]. Add an alias (e.g. \"claude-*\") or wait for the model to finish loading.",
            available.join(", ")
        ),
        d,
    )
}

fn parse_json(b: &Bytes, d: Dialect) -> Result<Value, ApiError> {
    serde_json::from_slice(b)
        .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, format!("invalid JSON: {e}"), d))
}

/// Stream an upstream response through, keeping the active-request guard alive until done.
fn passthrough(up: Upstream) -> Response {
    let status = StatusCode::from_u16(up.resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let ctype = up
        .resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("application/json")
        .to_owned();
    let guard = up.guard;
    let mut inner = up.resp.bytes_stream();
    let s = async_stream::stream! {
        let _guard = guard;
        while let Some(chunk) = inner.next().await {
            yield chunk.map_err(std::io::Error::other);
        }
    };
    let mut r = Response::new(Body::from_stream(s));
    *r.status_mut() = status;
    r.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(&ctype).unwrap_or(HeaderValue::from_static("application/json")),
    );
    r.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    r
}

// ---------------------------------------------------------------------------
// OpenAI endpoints
// ---------------------------------------------------------------------------

async fn openai_forward(
    node: Arc<Node>,
    h: HeaderMap,
    remote: SocketAddr,
    body: Bytes,
    path: &str,
) -> Result<Response, ApiError> {
    let d = Dialect::OpenAi;
    authorize(&node, &h, remote, d)?;
    let mut v = parse_json(&body, d)?;
    let requested = v
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let hop = header_str(&h, HOP_HEADER).is_some() && is_peer(&node, &h);
    let route = match select(&node, &requested, hop).await {
        Some(r) => r,
        None => return Err(no_model(&requested, mesh_model_ids(&node).await, d)),
    };
    v["model"] = json!(route.backend_model);
    if let Target::Remote { name, .. } = &route.target {
        tracing::debug!("{path} `{requested}` -> peer {name}");
    }
    let up = send(&node, &route, path, &v, d).await?;
    Ok(passthrough(up))
}

async fn openai_chat(
    State(n): St,
    ConnectInfo(a): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    b: Bytes,
) -> Result<Response, ApiError> {
    openai_forward(n, h, a, b, "/v1/chat/completions").await
}
async fn openai_completions(
    State(n): St,
    ConnectInfo(a): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    b: Bytes,
) -> Result<Response, ApiError> {
    openai_forward(n, h, a, b, "/v1/completions").await
}
async fn openai_embeddings(
    State(n): St,
    ConnectInfo(a): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    b: Bytes,
) -> Result<Response, ApiError> {
    openai_forward(n, h, a, b, "/v1/embeddings").await
}

async fn list_models(State(node): St) -> Json<Value> {
    let mut data = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut push = |id: &str, ready: bool, owner: &str| {
        if seen.insert(id.to_lowercase()) {
            data.push(json!({
                "id": id, "object": "model", "type": "model", "display_name": id,
                "owned_by": owner, "created": 0, "created_at": "1970-01-01T00:00:00Z", "ready": ready
            }));
        }
    };
    for e in &node.engines {
        let sm = e.served().await;
        push(&sm.id, sm.ready, &node.cfg.node_name);
    }
    for p in node.peers_snapshot().await {
        for m in &p.beacon.models {
            push(&m.id, m.ready, &p.beacon.name);
        }
    }
    Json(json!({"object": "list", "data": data, "has_more": false}))
}

// ---------------------------------------------------------------------------
// Anthropic endpoints (Claude Code)
// ---------------------------------------------------------------------------

async fn anthropic_messages(
    State(node): St,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    let d = Dialect::Anthropic;
    authorize(&node, &h, remote, d)?;
    let req = parse_json(&body, d)?;
    let requested = req
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let route = match select(&node, &requested, false).await {
        Some(r) => r,
        None => return Err(no_model(&requested, mesh_model_ids(&node).await, d)),
    };
    let oai = anth::request_to_openai(&req, &route.backend_model)
        .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, e.to_string(), d))?;
    let stream = oai.get("stream").and_then(Value::as_bool).unwrap_or(false);
    let up = send(&node, &route, "/v1/chat/completions", &oai, d).await?;

    if !up.resp.status().is_success() {
        let code = up.resp.status().as_u16();
        let text = up.resp.text().await.unwrap_or_default();
        let msg = serde_json::from_str::<Value>(&text)
            .ok()
            .and_then(|v| {
                v.pointer("/error/message")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .unwrap_or(text);
        let status = match code {
            400 => StatusCode::BAD_REQUEST,
            // llama.cpp returns 400 for "context exceeded"; anything 5xx = backend issue.
            503 => StatusCode::SERVICE_UNAVAILABLE,
            _ if code >= 500 => StatusCode::BAD_GATEWAY,
            _ => StatusCode::from_u16(code).unwrap_or(StatusCode::BAD_GATEWAY),
        };
        return Err(ApiError::new(status, format!("backend: {msg}"), d));
    }

    if !stream {
        let guard = up.guard;
        let v: Value = up.resp.json().await.map_err(|e| {
            ApiError::new(
                StatusCode::BAD_GATEWAY,
                format!("bad backend response: {e}"),
                d,
            )
        })?;
        drop(guard);
        return Ok(Json(anth::response_from_openai(&v, &requested)).into_response());
    }

    let guard = up.guard;
    let mut inner = up.resp.bytes_stream();
    let model = requested.clone();
    let s = async_stream::stream! {
        let _guard = guard;
        let mut dec = anth::SseDecoder::default();
        let mut tr = anth::StreamTranslator::new(&model);
        // Keep idle connections alive while a slow mesh produces the first token.
        let mut heartbeat = tokio::time::interval(Duration::from_secs(15));
        heartbeat.tick().await;
        loop {
            tokio::select! {
                chunk = inner.next() => {
                    match chunk {
                        Some(Ok(bytes)) => {
                            for data in dec.push(&bytes) {
                                for ev in tr.on_data(&data) {
                                    yield Ok::<Bytes, std::io::Error>(Bytes::from(ev));
                                }
                            }
                        }
                        Some(Err(e)) => {
                            yield Ok(Bytes::from(anth::sse_event("error", &anth::error_body("api_error", &format!("stream interrupted: {e}")))));
                            return;
                        }
                        None => break,
                    }
                }
                _ = heartbeat.tick() => {
                    yield Ok(Bytes::from(anth::sse_event("ping", &json!({"type": "ping"}))));
                }
            }
            if tr.is_finished() { break; }
        }
        for data in dec.finish() {
            for ev in tr.on_data(&data) { yield Ok(Bytes::from(ev)); }
        }
        for ev in tr.finish() { yield Ok(Bytes::from(ev)); }
    };
    let mut r = Response::new(Body::from_stream(s));
    let hdr = r.headers_mut();
    hdr.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/event-stream"),
    );
    hdr.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    hdr.insert("x-accel-buffering", HeaderValue::from_static("no"));
    Ok(r)
}

fn flatten_for_tokenize(req: &Value) -> String {
    let mut s = String::new();
    if let Ok(o) = anth::request_to_openai(req, "x") {
        for m in o["messages"].as_array().into_iter().flatten() {
            match &m["content"] {
                Value::String(t) => s.push_str(t),
                other => s.push_str(&other.to_string()),
            }
            if let Some(tc) = m.get("tool_calls") {
                s.push_str(&tc.to_string());
            }
            s.push('\n');
        }
        if let Some(t) = o.get("tools") {
            s.push_str(&t.to_string());
        }
    }
    s
}

async fn anthropic_count_tokens(
    State(node): St,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    let d = Dialect::Anthropic;
    authorize(&node, &h, remote, d)?;
    let req = parse_json(&body, d)?;
    let requested = req.get("model").and_then(Value::as_str).unwrap_or_default();
    let hop = header_str(&h, HOP_HEADER).is_some() && is_peer(&node, &h);
    if let Some(route) = select(&node, requested, hop).await {
        let counted = match &route.target {
            Target::Local(e) => node
                .http
                .post(format!("{}/tokenize", e.base_url()))
                .json(&json!({"content": flatten_for_tokenize(&req)}))
                .timeout(Duration::from_secs(30))
                .send()
                .await
                .ok()
                .and_then(|r| r.status().is_success().then_some(r)),
            Target::Remote { base, .. } => node
                .http
                .post(format!("{base}/v1/messages/count_tokens"))
                .header(HOP_HEADER, "1")
                .header(PEER_AUTH_HEADER, &node.peer_token)
                .json(&req)
                .timeout(Duration::from_secs(30))
                .send()
                .await
                .ok()
                .and_then(|r| r.status().is_success().then_some(r)),
        };
        if let Some(r) = counted {
            if let Ok(v) = r.json::<Value>().await {
                let n = v
                    .get("tokens")
                    .and_then(Value::as_array)
                    .map(|t| t.len() as u64)
                    .or_else(|| v.get("input_tokens").and_then(Value::as_u64));
                if let Some(n) = n {
                    return Ok(Json(json!({"input_tokens": n})).into_response());
                }
            }
        }
    }
    Ok(Json(json!({"input_tokens": anth::estimate_tokens(&req)})).into_response())
}

// ---------------------------------------------------------------------------
// Management API
// ---------------------------------------------------------------------------

async fn status(State(node): St) -> Json<Value> {
    let caps = node.caps.read().await.clone();
    let mut workers = Vec::new();
    let endpoints = node.workers.endpoints(&caps, &node.cfg.sharing).await;
    for (w, ep) in node.workers.workers.iter().zip(endpoints) {
        let s = w.status.read().await.clone();
        workers.push(json!({
            "port": w.inst.port, "device": w.inst.device, "gpu": ep.gpu, "budget_mb": ep.budget_mb,
            "state": s.state, "message": s.message, "restarts": s.restarts, "command": s.command,
            "log_tail": s.log_tail.iter().rev().take(15).rev().collect::<Vec<_>>(),
        }));
    }
    let mut engines = Vec::new();
    for e in &node.engines {
        let st = e.status.read().await.clone();
        let p = e.proc.read().await.clone();
        engines.push(json!({
            "id": e.cfg.id, "mode": e.cfg.mode, "path": e.cfg.path, "aliases": e.cfg.aliases,
            "ctx_size": e.cfg.ctx_size, "status": st, "served": e.served().await,
            "process": {"state": p.state, "pid": p.pid, "restarts": p.restarts, "command": p.command,
                        "log_tail": p.log_tail.iter().rev().take(25).rev().collect::<Vec<_>>()}
        }));
    }
    let ips: Vec<String> = local_ipv4s().iter().map(|i| i.to_string()).collect();
    let port = node.cfg.api_listen.port();
    let base = format!(
        "http://{}:{port}",
        ips.first().cloned().unwrap_or_else(|| "127.0.0.1".into())
    );
    Json(json!({
        "node": {
            "id": node.node_id, "name": node.cfg.node_name, "version": crate::node::VERSION,
            "cluster": node.cfg.cluster, "llama_version": node.llama_version, "ips": ips, "api_port": port, "sharing": node.sharing(),
            "uptime_s": node.started.elapsed().as_secs(), "cpu_load_pct": *node.cpu_load.read().await,
            "caps": caps, "api_key_required": !node.cfg.api_key.is_empty(),
        },
        "workers": workers,
        "engines": engines,
        "peers": node.peers_snapshot().await,
        "claude_code": {
            "base_url": base,
            "env": {
                "ANTHROPIC_BASE_URL": base,
                "ANTHROPIC_AUTH_TOKEN": if node.cfg.api_key.is_empty() { "lanmesh" } else { "<your api_key>" },
                "ANTHROPIC_MODEL": node.engines.first().map(|e| e.cfg.id.clone()).unwrap_or_else(|| "deepseek-v4-flash".into()),
                "ANTHROPIC_SMALL_FAST_MODEL": node.engines.first().map(|e| e.cfg.id.clone()).unwrap_or_else(|| "deepseek-v4-flash".into()),
                "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC": "1",
                "API_TIMEOUT_MS": "3000000"
            }
        }
    }))
}

async fn set_sharing(
    State(node): St,
    ConnectInfo(a): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Json(v): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    authorize(&node, &h, a, Dialect::OpenAi)?;
    let on = v.get("enabled").and_then(Value::as_bool).unwrap_or(true);
    node.set_sharing(on).await;
    Ok(Json(json!({"sharing": on})))
}

fn find_engine(node: &Node, id: &str) -> Result<Arc<Engine>, ApiError> {
    node.engines
        .iter()
        .find(|e| e.cfg.id.eq_ignore_ascii_case(id))
        .cloned()
        .ok_or_else(|| {
            ApiError::new(
                StatusCode::NOT_FOUND,
                format!("model `{id}` is not configured on this node"),
                Dialect::OpenAi,
            )
        })
}

async fn model_action(
    State(node): St,
    ConnectInfo(a): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Path((id, action)): Path<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    authorize(&node, &h, a, Dialect::OpenAi)?;
    let e = find_engine(&node, &id)?;
    match action.as_str() {
        "start" => e.start(&node).await,
        "stop" => e.stop().await,
        "restart" => e.restart(&node).await,
        _ => {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "action must be start|stop|restart",
                Dialect::OpenAi,
            ))
        }
    }
    Ok(Json(
        json!({"ok": true, "model": e.cfg.id, "action": action}),
    ))
}

async fn model_plan(State(node): St, Path(id): Path<String>) -> Result<Json<Value>, ApiError> {
    let e = find_engine(&node, &id)?;
    match e.dry_plan(&node).await {
        Ok((info, plan)) => Ok(Json(json!({"gguf": info, "plan": plan}))),
        Err(err) => Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!("{err:#}"),
            Dialect::OpenAi,
        )),
    }
}
