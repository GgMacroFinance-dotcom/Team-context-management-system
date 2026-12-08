//! 调模型：OpenAI 兼容的 Chat Completions，带工具调用（`POST {base}/chat/completions`）。大多数提供方都兼容。
//!
//! 地址、型号、密钥只从环境变量读（[`ModelConfig::from_env`]），不写进仓库，也不打印：出错时回的正文里
//! 要是带了密钥，先抹掉（密钥原样换成 `***`，再过一遍 `tcms_core::redact`）。
//! 连 https 的接口要开 `tls` 特性（rustls 加 ring，sqlx 已经在用的那一套，系统的根证书）；没开时只能连 http
//! （本机的兼容服务、测试里的假模型），给 https 的地址直接报错。

use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// 环境变量：模型接口的地址，比如 `https://api.example.com/v1`（后面接 `/chat/completions`）。
pub const ENV_BASE_URL: &str = "TCMS_EVAL_BASE_URL";
/// 环境变量：型号。命令行的 `--model` 优先。
pub const ENV_MODEL: &str = "TCMS_EVAL_MODEL";
/// 环境变量：密钥，放在 `Authorization: Bearer` 里。本机的兼容服务不要密钥时可以不设。
pub const ENV_API_KEY: &str = "TCMS_EVAL_API_KEY";

/// 一次请求最多等多久。
const TIMEOUT: Duration = Duration::from_secs(180);
/// 限流（429）、服务端出错（5xx）、连不上时最多重试几次。
const RETRIES: u32 = 3;
/// 出错时回的正文最多留多少字。
const ERROR_BODY_CHARS: usize = 500;

#[derive(Clone)]
pub struct ModelConfig {
    /// 接口地址，不带结尾的 `/`。
    pub base_url: String,
    pub model: String,
    pub api_key: Option<String>,
    /// 不写时不传，用提供方的默认值（有的推理模型不收这个参数）。
    pub temperature: Option<f64>,
}

impl std::fmt::Debug for ModelConfig {
    /// 不打印地址和密钥。
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ModelConfig")
            .field("model", &self.model)
            .field("temperature", &self.temperature)
            .finish_non_exhaustive()
    }
}

impl ModelConfig {
    /// 从环境变量读。`model` 是命令行给的型号，优先于环境变量。
    pub fn from_env(model: Option<String>, temperature: Option<f64>) -> Result<Self> {
        let var = |k: &str| {
            std::env::var(k)
                .ok()
                .map(|v| v.trim().to_owned())
                .filter(|v| !v.is_empty())
        };
        let Some(base_url) = var(ENV_BASE_URL) else {
            bail!("没有设环境变量 {ENV_BASE_URL}（OpenAI 兼容接口的地址，比如 https://…/v1）");
        };
        let Some(model) = model.or_else(|| var(ENV_MODEL)) else {
            bail!("没有给型号：用 --model，或者设环境变量 {ENV_MODEL}");
        };
        Ok(Self {
            base_url: base_url.trim_end_matches('/').to_owned(),
            model,
            api_key: var(ENV_API_KEY),
            temperature,
        })
    }
}

/// 对话里的一条消息（OpenAI 的格式）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "role", rename_all = "lowercase")]
pub enum Message {
    System {
        content: String,
    },
    User {
        content: String,
    },
    Assistant {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        content: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        tool_calls: Vec<ToolCallRequest>,
    },
    Tool {
        tool_call_id: String,
        content: String,
    },
}

/// 模型要调的一个工具。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolCallRequest {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub function: FunctionCall,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FunctionCall {
    pub name: String,
    /// JSON 字符串（模型写的，可能不合法）。
    pub arguments: String,
}

/// 用了多少 token（提供方报的）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
}

impl Usage {
    pub fn add(&mut self, other: Usage) {
        self.prompt_tokens += other.prompt_tokens;
        self.completion_tokens += other.completion_tokens;
    }
}

/// 模型的一次回答。
#[derive(Debug, Clone, PartialEq)]
pub struct Reply {
    pub content: Option<String>,
    pub tool_calls: Vec<ToolCallRequest>,
    pub usage: Usage,
}

/// MCP 的工具定义换成 OpenAI 的 `tools`：名字、描述、参数的 JSON Schema 都原样从服务端来。
pub fn tool_definitions<'a>(tools: impl IntoIterator<Item = &'a rmcp::model::Tool>) -> Vec<Value> {
    tools
        .into_iter()
        .map(|t| {
            json!({
                "type": "function",
                "function": {
                    "name": t.name,
                    "description": t.description.as_deref().unwrap_or(""),
                    "parameters": t.input_schema.as_ref(),
                }
            })
        })
        .collect()
}

/// 请求体。
pub fn request_body(cfg: &ModelConfig, messages: &[Message], tools: &[Value]) -> Value {
    let mut body = json!({"model": cfg.model, "messages": messages});
    if !tools.is_empty() {
        body["tools"] = json!(tools);
        body["tool_choice"] = json!("auto");
    }
    if let Some(t) = cfg.temperature {
        body["temperature"] = json!(t);
    }
    body
}

/// 读回答：`choices[0].message` 的 `content`（字符串，或者一串 `{type: text, text}`）和 `tool_calls`，
/// 加上 `usage`。工具调用没有 id 的（有的提供方不给），按顺序补一个。
pub fn parse_reply(v: &Value) -> Result<Reply> {
    let msg = v
        .pointer("/choices/0/message")
        .context("回答里没有 choices[0].message")?;
    let content = match msg.get("content") {
        Some(Value::String(s)) => Some(s.clone()),
        Some(Value::Array(parts)) => {
            let text: Vec<&str> = parts
                .iter()
                .filter_map(|p| p.get("text").and_then(Value::as_str))
                .collect();
            (!text.is_empty()).then(|| text.concat())
        }
        _ => None,
    };
    let mut tool_calls = Vec::new();
    if let Some(Value::Array(calls)) = msg.get("tool_calls") {
        for (i, c) in calls.iter().enumerate() {
            let f = c.get("function").context("工具调用里没有 function")?;
            let name = f
                .get("name")
                .and_then(Value::as_str)
                .context("工具调用里没有名字")?;
            let arguments = match f.get("arguments") {
                Some(Value::String(s)) => s.clone(),
                // 有的提供方直接给对象。
                Some(other @ Value::Object(_)) => other.to_string(),
                _ => String::new(),
            };
            let id = c
                .get("id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map_or_else(|| format!("call_{i}"), str::to_owned);
            tool_calls.push(ToolCallRequest {
                id,
                kind: "function".to_owned(),
                function: FunctionCall {
                    name: name.to_owned(),
                    arguments,
                },
            });
        }
    }
    let n = |k: &str| v.pointer(&format!("/usage/{k}")).and_then(Value::as_u64);
    Ok(Reply {
        content,
        tool_calls,
        usage: Usage {
            prompt_tokens: n("prompt_tokens").unwrap_or(0),
            completion_tokens: n("completion_tokens").unwrap_or(0),
        },
    })
}

/// 抹掉回答正文里的密钥：密钥原样出现的换成 `***`，再按 `tcms_core::redact` 的规则抹一遍；截到前几百字。
pub fn scrub(text: &str, key: Option<&str>) -> String {
    let mut s = text.to_owned();
    if let Some(k) = key.filter(|k| !k.is_empty()) {
        s = s.replace(k, "***");
    }
    let (s, _) = tcms_core::redact(&s);
    let mut out: String = s.chars().take(ERROR_BODY_CHARS).collect();
    if s.chars().count() > ERROR_BODY_CHARS {
        out.push('…');
    }
    out
}

/// OpenAI 兼容接口的客户端。
pub struct ModelClient {
    http: reqwest::Client,
    cfg: ModelConfig,
}

impl ModelClient {
    pub fn new(cfg: ModelConfig) -> Result<Self> {
        if !cfg!(feature = "tls") && cfg.base_url.to_ascii_lowercase().starts_with("https://") {
            bail!(
                "这个 tcms-evals 编的时候没开 tls 特性，连不了 https 的接口：\
                 cargo build --release -p tcms-cli -p tcms-evals --features tcms-evals/tls"
            );
        }
        // reqwest 只开了 rustls-no-provider，用 ring 做加密（sqlx 也用它）。装过了就不再装。
        #[cfg(feature = "tls")]
        let _ = rustls::crypto::ring::default_provider().install_default();
        let http = reqwest::Client::builder()
            .timeout(TIMEOUT)
            .user_agent(concat!("tcms-evals/", env!("CARGO_PKG_VERSION")))
            .build()
            .context("建 HTTP 客户端")?;
        Ok(Self { http, cfg })
    }

    pub fn model(&self) -> &str {
        &self.cfg.model
    }

    /// 问一次。限流、服务端出错、连不上时等一会儿重试，最多 [`RETRIES`] 次。
    pub async fn chat(&self, messages: &[Message], tools: &[Value]) -> Result<Reply> {
        let url = format!("{}/chat/completions", self.cfg.base_url);
        let body = request_body(&self.cfg, messages, tools);
        let key = self.cfg.api_key.as_deref();
        let mut attempt = 0;
        loop {
            attempt += 1;
            let mut req = self.http.post(&url).json(&body);
            if let Some(k) = key {
                req = req.bearer_auth(k);
            }
            let wait = match req.send().await {
                Ok(resp) => {
                    let status = resp.status();
                    let retry_after = resp
                        .headers()
                        .get(reqwest::header::RETRY_AFTER)
                        .and_then(|v| v.to_str().ok())
                        .and_then(|v| v.trim().parse::<u64>().ok());
                    let text = resp.text().await.unwrap_or_default();
                    if status.is_success() {
                        let v: Value = serde_json::from_str(&text).with_context(|| {
                            format!("模型接口回的不是 JSON：{}", scrub(&text, key))
                        })?;
                        return parse_reply(&v)
                            .with_context(|| format!("读不懂模型的回答：{}", scrub(&text, key)));
                    }
                    let retry = status.as_u16() == 429 || status.is_server_error();
                    if !retry || attempt > RETRIES {
                        bail!("模型接口回了 {status}：{}", scrub(&text, key));
                    }
                    eprintln!("  模型接口回了 {status}，等一会儿重试（第 {attempt} 次）");
                    retry_after.map_or_else(|| backoff(attempt), |s| Duration::from_secs(s.min(60)))
                }
                Err(e) => {
                    // reqwest 的错误里可能带地址；不打印地址。
                    let e = e.without_url();
                    if attempt > RETRIES || !(e.is_connect() || e.is_timeout()) {
                        return Err(anyhow::Error::new(e).context("调模型接口"));
                    }
                    eprintln!("  连模型接口出错（{e}），等一会儿重试（第 {attempt} 次）");
                    backoff(attempt)
                }
            };
            tokio::time::sleep(wait).await;
        }
    }
}

/// 第 n 次重试前等多久：2、4、8 秒。
fn backoff(attempt: u32) -> Duration {
    Duration::from_secs(2u64.saturating_pow(attempt.min(5)))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    fn cfg() -> ModelConfig {
        ModelConfig {
            base_url: "http://127.0.0.1:1/v1".to_owned(),
            model: "m".to_owned(),
            api_key: Some("sk-test-0123456789abcdefghij".to_owned()),
            temperature: None,
        }
    }

    #[test]
    fn messages_serialize_like_openai() {
        let msgs = vec![
            Message::System {
                content: "s".to_owned(),
            },
            Message::Assistant {
                content: None,
                tool_calls: vec![ToolCallRequest {
                    id: "c1".to_owned(),
                    kind: "function".to_owned(),
                    function: FunctionCall {
                        name: "context_read".to_owned(),
                        arguments: "{\"id\":\"x\"}".to_owned(),
                    },
                }],
            },
            Message::Tool {
                tool_call_id: "c1".to_owned(),
                content: "r".to_owned(),
            },
            Message::Assistant {
                content: Some("答".to_owned()),
                tool_calls: vec![],
            },
        ];
        let v = serde_json::to_value(&msgs).unwrap();
        assert_eq!(v[0], json!({"role": "system", "content": "s"}));
        assert_eq!(
            v[1],
            json!({"role": "assistant", "tool_calls": [
                {"id": "c1", "type": "function", "function": {"name": "context_read", "arguments": "{\"id\":\"x\"}"}}
            ]})
        );
        assert_eq!(
            v[2],
            json!({"role": "tool", "tool_call_id": "c1", "content": "r"})
        );
        assert_eq!(v[3], json!({"role": "assistant", "content": "答"}));
        let back: Vec<Message> = serde_json::from_value(v).unwrap();
        assert_eq!(back, msgs);
    }

    #[test]
    fn body_has_tools_and_optional_temperature() {
        let mut c = cfg();
        let tool = rmcp::model::Tool::new(
            "context_read",
            "按 id 读一条",
            Arc::new(
                json!({"type": "object", "properties": {"id": {"type": "string"}}})
                    .as_object()
                    .unwrap()
                    .clone(),
            ),
        );
        let defs = tool_definitions([&tool]);
        assert_eq!(defs[0]["function"]["name"], "context_read");
        assert_eq!(defs[0]["function"]["description"], "按 id 读一条");
        assert_eq!(
            defs[0]["function"]["parameters"]["properties"]["id"]["type"],
            "string"
        );
        let b = request_body(&c, &[], &defs);
        assert_eq!(b["tool_choice"], "auto");
        assert!(b.get("temperature").is_none());
        // 密钥不进请求体。
        assert!(!b.to_string().contains("sk-test"));
        c.temperature = Some(0.0);
        assert_eq!(request_body(&c, &[], &[])["temperature"], 0.0);
        assert!(request_body(&c, &[], &[]).get("tools").is_none());
    }

    #[test]
    fn reads_replies() {
        let r = parse_reply(&json!({
            "choices": [{"message": {"role": "assistant", "content": null, "tool_calls": [
                {"id": "a", "type": "function", "function": {"name": "context_read", "arguments": "{\"id\":\"x\"}"}},
                {"type": "function", "function": {"name": "context_search", "arguments": {"query": "q"}}}
            ]}}],
            "usage": {"prompt_tokens": 10, "completion_tokens": 3}
        }))
        .unwrap();
        assert_eq!(r.content, None);
        assert_eq!(r.tool_calls.len(), 2);
        assert_eq!(r.tool_calls[1].id, "call_1");
        assert_eq!(r.tool_calls[1].function.arguments, "{\"query\":\"q\"}");
        assert_eq!(r.usage.prompt_tokens, 10);

        let r = parse_reply(&json!({"choices": [{"message": {"content": [
            {"type": "text", "text": "结论："}, {"type": "text", "text": "要核对"}
        ]}}]}))
        .unwrap();
        assert_eq!(r.content.as_deref(), Some("结论：要核对"));
        assert!(r.tool_calls.is_empty());
        assert_eq!(r.usage, Usage::default());

        assert!(parse_reply(&json!({"error": "x"})).is_err());
    }

    #[test]
    fn scrub_hides_keys() {
        let key = "sk-test-0123456789abcdefghij";
        let s = scrub(
            &format!("Incorrect API key provided: {key}. other sk-proj-ABCDEFGHIJKLMNOPQRSTUV"),
            Some(key),
        );
        assert!(!s.contains(key));
        assert!(!s.contains("sk-proj-ABCDEFGHIJKLMNOPQRSTUV"));
        let long = "x".repeat(2000);
        assert_eq!(scrub(&long, None).chars().count(), ERROR_BODY_CHARS + 1);
    }

    #[test]
    fn debug_hides_address_and_key() {
        let s = format!("{:?}", cfg());
        assert!(!s.contains("127.0.0.1"));
        assert!(!s.contains("sk-test"));
        assert!(s.contains("m"));
    }

    #[test]
    fn client_builds() {
        ModelClient::new(cfg()).unwrap();
        let https = ModelConfig {
            base_url: "HTTPS://api.example.com/v1".to_owned(),
            ..cfg()
        };
        let r = ModelClient::new(https);
        if cfg!(feature = "tls") {
            r.unwrap();
        } else {
            assert!(r.err().unwrap().to_string().contains("tls 特性"));
        }
    }
}
