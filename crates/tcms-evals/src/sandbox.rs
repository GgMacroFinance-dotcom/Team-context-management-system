//! 跑一次用的环境（照 `tcms bench serve`）：临时的上下文仓库（用例的文件做成一个提交）、PostgreSQL 里一个
//! 随机名字的 schema（索引进去、发一个令牌）、一个真的 `tcms serve --stdio` 子进程，和连上它的 MCP 客户端。
//! 跑完删掉 schema，子进程关掉标准输入就退出。
//!
//! 模型看到的文字都从这里取：`INSTRUCTIONS`（MCP 初始化时服务给的）和工具定义（`list_tools`）。

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use rmcp::ServiceExt;
use rmcp::model::{CallToolRequestParams, CallToolResult, JsonObject, Tool};
use rmcp::service::{RoleClient, RunningService, ServiceError};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tcms_core::ItemId;
use tcms_git::{Author, ContextRepo, FileEdit};
use tcms_store::{NewToken, Store};
use tokio::io::AsyncReadExt;
use tokio::process::Child;
use tokio::task::JoinHandle;

use crate::case::{Case, FileChange, Requirement};
use crate::model::{ENV_API_KEY, ENV_BASE_URL, ENV_MODEL};
use crate::report::Texts;

/// 起服务要的东西。
#[derive(Debug, Clone)]
pub struct Settings {
    /// `tcms` 可执行文件。
    pub tcms_bin: PathBuf,
    /// PostgreSQL 连接串（`TCMS_DATABASE_URL`）。每次跑建一个临时 schema，跑完删掉。
    pub database_url: String,
}

/// 等服务换上新索引最多等多久。
const SWAP_WAIT: Duration = Duration::from_secs(30);
/// 关掉标准输入以后等子进程退出最多等多久。
const EXIT_WAIT: Duration = Duration::from_secs(5);

pub struct Sandbox {
    _dir: tempfile::TempDir,
    repo: ContextRepo,
    store: Store,
    child: Child,
    client: RunningService<RoleClient, ()>,
    log: JoinHandle<String>,
    /// MCP 初始化时服务给的说明（`INSTRUCTIONS`）。
    pub instructions: String,
    /// `list_tools` 的结果。
    pub tools: Vec<Tool>,
    /// 服务报的版本。
    pub server_version: Option<String>,
}

fn temp_schema() -> String {
    format!(
        "tcms_eval_{}",
        ItemId::generate().as_str()[4..].to_lowercase()
    )
}

fn put(path: &str, content: Option<&str>) -> FileEdit {
    FileEdit {
        path: path.to_owned(),
        content: content.map(|c| c.as_bytes().to_vec()),
    }
}

impl Sandbox {
    /// 建仓库、索引、发令牌、起服务、握手、取工具。中途出错时把建了的 schema 删掉。
    pub async fn start(case: &Case, settings: &Settings) -> Result<Self> {
        let dir = tempfile::tempdir().context("建临时目录")?;
        let repo = ContextRepo::init(dir.path()).context("建上下文仓库")?;
        let edits: Vec<FileEdit> = case.files.iter().map(|(p, t)| put(p, Some(t))).collect();
        repo.commit(&edits, "评测用例的条目", &Author::default())
            .context("提交用例的条目")?;
        let schema = temp_schema();
        let store = Store::connect(&settings.database_url, &schema)
            .await
            .context("连接 PostgreSQL")?;
        match Self::start_in(case, settings, dir, repo, store.clone(), &schema).await {
            Ok(s) => Ok(s),
            Err(e) => {
                if let Err(drop) = store.drop_schema().await {
                    eprintln!("删临时 schema {schema} 失败：{drop}");
                }
                Err(e)
            }
        }
    }

    async fn start_in(
        case: &Case,
        settings: &Settings,
        dir: tempfile::TempDir,
        repo: ContextRepo,
        store: Store,
        schema: &str,
    ) -> Result<Self> {
        let report = tcms_index::reindex(&repo, &store, false)
            .await
            .context("索引用例的条目")?;
        ensure!(
            report.warnings.is_empty(),
            "用例的条目索引时有提醒：{:?}",
            report.warnings
        );
        let token = NewToken {
            name: format!("评测 {}", case.id),
            role: case.role.clone(),
            team: case.team.clone(),
            projects: case.project.iter().cloned().collect(),
            expires_in_days: None,
        };
        let (_, secret) = store
            .create_token(&token, "tcms-evals")
            .await
            .context("发令牌")?;

        let mut cmd = tokio::process::Command::new(&settings.tcms_bin);
        cmd.args(["serve", "--stdio"])
            .env("TCMS_DATABASE_URL", &settings.database_url)
            .env("TCMS_SCHEMA", schema)
            .env("TCMS_TOKEN", &secret)
            .env("TCMS_REPO", dir.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        // 服务用不着模型的设置，密钥更不能给它；也不让它碰远端。
        for k in [
            ENV_API_KEY,
            ENV_BASE_URL,
            ENV_MODEL,
            "TCMS_REMOTE",
            "TCMS_GIT_TOKEN",
        ] {
            cmd.env_remove(k);
        }
        let mut child = cmd
            .spawn()
            .with_context(|| format!("起 {} serve --stdio", settings.tcms_bin.display()))?;
        let (Some(stdout), Some(stdin), Some(mut stderr)) =
            (child.stdout.take(), child.stdin.take(), child.stderr.take())
        else {
            bail!("拿不到子进程的标准输入输出");
        };
        let log = tokio::spawn(async move {
            let mut s = String::new();
            let _ = stderr.read_to_string(&mut s).await;
            s
        });
        let client = match ().serve((stdout, stdin)).await {
            Ok(c) => c,
            Err(e) => {
                let _ = child.kill().await;
                bail!(
                    "连不上 tcms serve --stdio：{e}\n{}",
                    log.await.unwrap_or_default()
                );
            }
        };
        let info = client.peer_info();
        let instructions = info
            .as_ref()
            .and_then(|i| i.instructions.clone())
            .unwrap_or_default();
        let server_version = info
            .as_ref()
            .and_then(|i| i.server_info.as_ref())
            .map(|s| s.version.clone());
        let tools = match client.list_all_tools().await {
            Ok(t) => t,
            Err(e) => {
                let _ = child.kill().await;
                bail!("取工具列表失败：{e}");
            }
        };
        Ok(Self {
            _dir: dir,
            repo,
            store,
            child,
            client,
            log,
            instructions,
            tools,
            server_version,
        })
    }

    /// 有没有这个工具。
    pub fn has_tool(&self, name: &str) -> bool {
        self.tools.iter().any(|t| t.name == name)
    }

    /// 调一个工具，原样返回服务的结果。
    pub async fn call(&self, name: &str, args: JsonObject) -> Result<CallToolResult, ServiceError> {
        self.client
            .call_tool(CallToolRequestParams::new(name.to_owned()).with_arguments(args))
            .await
    }

    /// 评测自己调（不给模型看），要成功并且有结构化的结果。
    pub async fn call_json(&self, name: &str, args: Value) -> Result<Value> {
        let Value::Object(args) = args else {
            bail!("参数要是对象");
        };
        let r = self
            .call(name, args)
            .await
            .with_context(|| format!("调 {name}"))?;
        if r.is_error == Some(true) {
            bail!("{name} 出错：{}", result_text(&r));
        }
        r.structured_content
            .with_context(|| format!("{name} 没有结构化的结果"))
    }

    /// 改上下文仓库（一个提交）、索引，等服务换上新索引（`context_search` 回的 cursor 跟上）。
    pub async fn apply(&self, changes: &[FileChange]) -> Result<()> {
        let edits: Vec<FileEdit> = changes
            .iter()
            .map(|c| put(&c.path, c.content.as_deref()))
            .collect();
        self.repo
            .commit(&edits, "评测：对话中途改条目", &Author::default())
            .context("提交对话中途的改动")?;
        let report = tcms_index::reindex(&self.repo, &self.store, false)
            .await
            .context("索引对话中途的改动")?;
        ensure!(
            report.warnings.is_empty(),
            "对话中途的改动索引时有提醒：{:?}",
            report.warnings
        );
        let latest = self.store.latest_cursor().await?;
        let t = Instant::now();
        loop {
            let v = self
                .call_json("context_search", json!({"query": "评测", "limit": 1}))
                .await?;
            if v["cursor"].as_i64().is_some_and(|c| c >= latest) {
                return Ok(());
            }
            ensure!(
                t.elapsed() < SWAP_WAIT,
                "{} 秒内服务没换上新索引",
                SWAP_WAIT.as_secs()
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// 服务端文字的版本：说明和工具定义各算一个 SHA-256。改了文字，这两个会变。
    pub fn texts(&self) -> Texts {
        let tools = serde_json::to_string(&self.tools).unwrap_or_default();
        Texts {
            server_version: self.server_version.clone(),
            instructions_sha256: sha256(&self.instructions),
            tools_sha256: sha256(&tools),
        }
    }

    /// 断开、等子进程退出、删 schema。返回子进程的标准错误（出错时放进记录）。
    pub async fn close(mut self) -> Result<String> {
        let cancel = self.client.cancel().await;
        if tokio::time::timeout(EXIT_WAIT, self.child.wait())
            .await
            .is_err()
        {
            let _ = self.child.kill().await;
        }
        let log = self.log.await.unwrap_or_default();
        self.store.drop_schema().await.context("删临时 schema")?;
        cancel.context("断开 MCP")?;
        Ok(log)
    }
}

/// 回给模型的结果：服务给的文本（结构化的结果服务也放了一份 JSON 文本）；没有文本时用结构化的结果。
pub fn result_text(r: &CallToolResult) -> String {
    let text: Vec<&str> = r
        .content
        .iter()
        .filter_map(|c| c.as_text().map(|t| t.text.as_str()))
        .collect();
    if text.is_empty() {
        r.structured_content
            .as_ref()
            .map(Value::to_string)
            .unwrap_or_default()
    } else {
        text.join("\n")
    }
}

fn sha256(s: &str) -> String {
    hex::encode(Sha256::digest(s.as_bytes()))
}

/// 服务支持什么：`seen` 看 `list_tools` 里 `context_get` 的参数，`summary` 看第一次 `context_get` 的返回。
pub fn capabilities(tools: &[Tool], first_get: Option<&Value>) -> BTreeSet<Requirement> {
    let mut caps = BTreeSet::new();
    let get_has = |param: &str| {
        tools
            .iter()
            .find(|t| t.name == "context_get")
            .and_then(|t| t.input_schema.get("properties"))
            .and_then(|p| p.get(param))
            .is_some()
    };
    if get_has("seen") {
        caps.insert(Requirement::Seen);
    }
    if first_get.is_some_and(|v| v.get("summarized").is_some()) {
        caps.insert(Requirement::Summary);
    }
    caps
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    fn tool(name: &str, props: Value) -> Tool {
        Tool::new(
            name.to_owned(),
            "x",
            Arc::new(
                json!({"type": "object", "properties": props})
                    .as_object()
                    .unwrap()
                    .clone(),
            ),
        )
    }

    #[test]
    fn capabilities_from_tools_and_pack() {
        let now = [tool("context_get", json!({"role": {}, "task": {}}))];
        assert!(capabilities(&now, Some(&json!({"included": []}))).is_empty());
        let c3 = [tool(
            "context_get",
            json!({"role": {}, "task": {}, "seen": {}}),
        )];
        assert_eq!(
            capabilities(&c3, None).into_iter().collect::<Vec<_>>(),
            vec![Requirement::Seen]
        );
        // 别的工具有 seen 不算。
        let other = [tool("context_read", json!({"seen": {}}))];
        assert!(capabilities(&other, None).is_empty());
        let c4 = capabilities(&now, Some(&json!({"summarized": []})));
        assert!(c4.contains(&Requirement::Summary));
    }

    #[test]
    fn result_text_prefers_text_content() {
        let r = CallToolResult::structured(json!({"a": 1}));
        assert_eq!(result_text(&r), "{\"a\":1}");
        let e = CallToolResult::error(vec![rmcp::model::ContentBlock::text("没有这一条")]);
        assert_eq!(result_text(&e), "没有这一条");
    }
}
