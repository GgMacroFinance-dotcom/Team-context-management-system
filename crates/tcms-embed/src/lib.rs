//! 进程内接口（`docs/spec.md` 6.6）：桌面版的内核把 TCMS 编进自己里面，不另起 `tcms serve`，不走 MCP。
//!
//! - [`Tcms::open`] 打开一个 SQLite 文件和一个上下文仓库，一个进程里只开一次。
//! - [`Tcms::agent`] 是一个岗位的入口：取上下文包、搜索、读条目、问变化、提议。身份由内核按岗位给，不发令牌。
//!   行为和 MCP 的五个工具一样，走的是同一份代码。
//! - [`Tcms::reviewer`] 是人的入口：看提议、批准、拒绝，导入另一个组织导出的上下文（[`pack`]）。
//! - [`Tcms::review_page`] 是审核页，挂在内核自己的端口上，用一次性登录码打开。
//!
//! **agent 不能批准自己的提议**：[`Agent`] 上没有批准的方法，[`Agent::call`] 也只认那五个工具。所以内核只能把
//! [`Agent`] 交给员工，[`Reviewer`] 和审核页的登录码只在人点了以后用。
//!
//! 内核的 release 构建是 `panic = "abort"`：TCMS 里的 panic 会带走整个进程，见 `docs/architecture.md` 5.1。

pub mod pack;

use std::path::PathBuf;
use std::sync::{Arc, PoisonError, RwLock};
use std::time::Duration;

use serde_json::{Map, Value};
use tcms_core::{Teams, valid_name};
use tcms_git::{Author, ContextRepo};
use tcms_mcp::{Live, conversation_id, tools};
use tcms_review::{ReviewOptions, Writer};
use tcms_store::{ALL_PROJECTS, Identity, PROPOSALS_CHANNEL, Store};
use tokio::task::JoinHandle;

pub use tcms_mcp::tools::{
    ChangesArgs, INSTRUCTIONS, Outcome, ReadArgs, SearchArgs, list as tool_list,
};
pub use tcms_pack::Seen;
pub use tcms_review::ApiError as ReviewError;
pub use tcms_review::LocalLogins;
pub use tcms_store::{Listener, ProposalRow};
pub use tcms_write::{AcceptOptions, Draft, ProposeArgs};

/// 这个程序认识的库是第几版（SQLite 的 `PRAGMA user_version`）。打开前想先备份、先看是不是更新的程序建的时用。
pub const SCHEMA_VERSION: i64 = tcms_store::SQLITE_SCHEMA_VERSION;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Store(#[from] tcms_store::Error),
    #[error("上下文仓库 {path}：{source}")]
    Repo {
        path: String,
        source: tcms_git::Error,
    },
    #[error(transparent)]
    Live(#[from] tcms_mcp::Error),
    #[error(transparent)]
    Writer(#[from] tcms_review::Error),
    /// 把索引带到仓库的 HEAD 时出错。
    #[error("索引：{0}")]
    Index(ReviewError),
    #[error("{0}")]
    Invalid(String),
}

/// 打开时要给的。
#[derive(Debug, Clone)]
pub struct Options {
    /// SQLite 文件，比如 `<数据目录>/tcms.db`。没有就建。
    pub db: PathBuf,
    /// 上下文仓库的目录，比如 `<数据目录>/context`。没有就建一个空的。
    pub repo: PathBuf,
}

/// 开着的 TCMS。放掉时后台任务跟着停；正常退出先调 [`Tcms::close`]。
pub struct Tcms {
    live: Arc<Live>,
    writer: Writer,
    follow: JoinHandle<()>,
    /// 上下文仓库里的 `teams.yaml`，打开、[`Tcms::reindex`] 和导入时读。
    teams: Arc<RwLock<Teams>>,
}

/// 审核页：路由挂在自己的 HTTP 服务上，`logins` 给打开它的登录码。
pub struct ReviewPage {
    /// `/review`、`/review/...`、`/api/...`、`/collab/...`。只认本机的 `Host`。
    pub router: axum::Router,
    pub logins: Arc<LocalLogins>,
}

/// 一个岗位的身份。
#[derive(Debug, Clone, Default)]
pub struct AgentIdentity {
    /// 给审核的人看的名字，写进提议和提交信息。
    pub name: String,
    pub role: String,
    pub team: Option<String>,
    /// 能声明的项目，含 `*` 是任何项目。
    pub projects: Vec<String>,
}

impl Tcms {
    /// 打开（没有就建），把索引带到仓库的 HEAD，取出条目、建好检索索引。空仓库也能开。
    pub async fn open(options: Options) -> Result<Self, Error> {
        open_or_init(&options.repo).map_err(|source| Error::Repo {
            path: options.repo.display().to_string(),
            source,
        })?;
        let store = Store::open_sqlite(&options.db).await?;
        let writer = Writer::spawn(&store, options.repo, None, Duration::ZERO)?;
        writer.reindex().await.map_err(Error::Index)?;
        let live = Live::load(store).await?;
        let follow = live.spawn_follow();
        let teams = Arc::new(RwLock::new(read_teams(&writer, &live)));
        Ok(Self {
            live,
            writer,
            follow,
            teams,
        })
    }

    /// 一个岗位的入口。名字不对时报错。同一个岗位的员工共用没处理的提议的上限。
    pub fn agent(&self, who: AgentIdentity) -> Result<Agent, Error> {
        let check = |what: &str, name: &str| {
            if valid_name(name) {
                Ok(())
            } else {
                Err(Error::Invalid(format!("{what}的名字不对：{name}")))
            }
        };
        check("岗位", &who.role)?;
        if let Some(t) = &who.team {
            check("团队", t)?;
        }
        for p in who.projects.iter().filter(|p| *p != ALL_PROJECTS) {
            check("项目", p)?;
        }
        Ok(Agent {
            live: self.live.clone(),
            who: Arc::new(Identity {
                // 令牌的 id 以 tok_ 开头，不会撞上。
                token_id: format!("local:{}", who.role),
                name: one_line("员工的名字", &who.name)?,
                role: who.role,
                team: who.team,
                projects: who.projects,
            }),
        })
    }

    /// 人的入口。`name` 写进审计和提交信息。
    pub fn reviewer(&self, name: &str) -> Result<Reviewer, Error> {
        Ok(Reviewer {
            live: self.live.clone(),
            writer: self.writer.clone(),
            teams: self.teams.clone(),
            name: one_line("审核的人的名字", name)?,
        })
    }

    /// `teams.yaml` 里这个岗位属于哪个团队，没写时是 `None`。[`AgentIdentity`] 的团队由调用方决定，不自动填。
    pub fn team_of(&self, role: &str) -> Option<String> {
        let teams = self.teams.read().unwrap_or_else(PoisonError::into_inner);
        teams.team_of_role(role).map(str::to_owned)
    }

    /// 审核页。`name` 是打开它的人，写进审计和提交信息。一个进程里只要一份。
    pub fn review_page(&self, name: &str) -> Result<ReviewPage, Error> {
        let logins = Arc::new(LocalLogins::new(one_line("审核的人的名字", name)?));
        let router = tcms_review::local_router(
            self.live.clone(),
            self.writer.clone(),
            ReviewOptions::default(),
            logins.clone(),
        );
        Ok(ReviewPage { router, logins })
    }

    /// 仓库里直接加了提交以后（比如刚导入），把索引带到 HEAD。返回时各个 [`Agent`] 已经看得到。
    pub async fn reindex(&self) -> Result<(), Error> {
        self.writer.reindex().await.map_err(Error::Index)?;
        self.live.refresh().await?;
        reload_teams(&self.teams, &self.writer, &self.live);
        Ok(())
    }

    /// 订阅提议的变化（新提的、批准了、拒绝了），收到以后自己查。
    pub async fn listen_proposals(&self) -> Result<Listener, Error> {
        Ok(self.live.store().listen_to(&[PROPOSALS_CHANNEL]).await?)
    }

    /// 把攒着的“条目用了几次”写进库。
    pub async fn flush(&self) -> Result<(), Error> {
        self.live.flush_uses().await?;
        Ok(())
    }

    /// 停下，先 [`Tcms::flush`]。
    pub async fn close(self) -> Result<(), Error> {
        self.follow.abort();
        self.flush().await
    }
}

impl Drop for Tcms {
    fn drop(&mut self) {
        self.follow.abort();
    }
}

fn reload_teams(teams: &RwLock<Teams>, writer: &Writer, live: &Live) {
    *teams.write().unwrap_or_else(PoisonError::into_inner) = read_teams(writer, live);
}

/// 索引到的那个提交里的 `teams.yaml`。没有时是空的；读不了时当没有，写一行日志。
fn read_teams(writer: &Writer, live: &Live) -> Teams {
    let index = live.current();
    let Some(commit) = index.corpus().commit.as_deref() else {
        return Teams::default();
    };
    ContextRepo::open(writer.repo())
        .map_err(|e| e.to_string())
        .and_then(|repo| tcms_write::read_teams(&repo, commit))
        .unwrap_or_else(|e| {
            eprintln!("读 teams.yaml 出错，岗位都当作没有团队：{e}");
            None
        })
        .unwrap_or_default()
}

/// 只在目录里还没有仓库时新建；有但打不开时报错，不在上面另建一个。
fn open_or_init(dir: &std::path::Path) -> Result<(), tcms_git::Error> {
    if dir.join(".git").exists() {
        ContextRepo::open(dir)?;
    } else {
        ContextRepo::init(dir)?;
    }
    Ok(())
}

/// 名字要写进提交信息的一行里：不能是空的，不能有换行这类控制字符和尖括号。
fn one_line(what: &str, name: &str) -> Result<String, Error> {
    let name = name.trim();
    if name.is_empty() || name.contains(|c: char| c.is_control() || c == '<' || c == '>') {
        return Err(Error::Invalid(format!(
            "{what}不能是空的，不能有换行和尖括号"
        )));
    }
    Ok(name.to_owned())
}

/// 取上下文包要给的。岗位和团队从身份来，不用给。
#[derive(Debug, Clone, Default)]
pub struct PackRequest {
    pub task: String,
    pub project: Option<String>,
    /// 不写时 8000。
    pub budget_tokens: Option<usize>,
    /// 手上已有的条目，给了就多返回更新说明（`docs/spec.md` 4.4）。
    pub seen: Option<Vec<Seen>>,
    /// 自己提的、还没看到结果的提议 id。
    pub seen_proposals: Option<Vec<String>>,
}

/// 一个岗位能做的事。返回的 JSON 和 MCP 工具的一样；出错时是一句给模型看的话。
///
/// `conversation` 是对话 id：提议时记下这个对话手上有哪些条目，给审核的人看。
#[derive(Clone)]
pub struct Agent {
    live: Arc<Live>,
    who: Arc<Identity>,
}

impl Agent {
    /// 取上下文包（`context_get`）。
    pub async fn get(&self, conversation: Option<&str>, r: PackRequest) -> Outcome {
        let args = tools::GetArgs {
            role: self.who.role.clone(),
            team: None,
            project: r.project,
            task: r.task,
            budget_tokens: r.budget_tokens,
            seen: r.seen,
            seen_proposals: r.seen_proposals,
        };
        tools::get(&self.live, &self.who, clean(conversation).as_deref(), args).await
    }

    /// 全文检索（`context_search`）。
    pub fn search(&self, args: SearchArgs) -> Outcome {
        tools::search(&self.live, &self.who, args)
    }

    /// 读一条（`context_read`）。看不到的和不存在的回答一样。
    pub async fn read(&self, conversation: Option<&str>, args: ReadArgs) -> Outcome {
        tools::read(&self.live, &self.who, clean(conversation).as_deref(), args).await
    }

    /// 从上次以后有什么变了（`context_changes`）。
    pub async fn changes(&self, args: ChangesArgs) -> Outcome {
        tools::changes(&self.live, &self.who, args).await
    }

    /// 提议（`context_propose`）。只是记下，人批准以前不生效。
    pub async fn propose(&self, conversation: Option<&str>, args: ProposeArgs) -> Outcome {
        tools::propose(&self.live, &self.who, clean(conversation).as_deref(), args).await
    }

    /// 模型发起的工具调用：名字和参数照 [`tool_list`] 的定义。不认识的名字返回 `None`。
    pub async fn call(
        &self,
        conversation: Option<&str>,
        name: &str,
        args: Map<String, Value>,
    ) -> Option<Outcome> {
        let conversation = clean(conversation);
        tools::call(&self.live, &self.who, conversation.as_deref(), name, args).await
    }
}

/// 和 MCP 那头一样整理对话 id。
fn clean(conversation: Option<&str>) -> Option<String> {
    conversation_id(conversation.map(Value::from).as_ref())
}

/// 审核的人能做的事。只在人点了批准、拒绝以后用，不要交给员工。
#[derive(Clone)]
pub struct Reviewer {
    live: Arc<Live>,
    writer: Writer,
    teams: Arc<RwLock<Teams>>,
    name: String,
}

impl Reviewer {
    /// 待审核的提议，先提的在前。
    pub async fn open_proposals(&self) -> Result<Vec<ProposalRow>, Error> {
        Ok(self.live.store().list_proposals(Some("open")).await?)
    }

    /// 一条提议的全部内容：差异、相近的条目、目标条目现在的样子，和审核页的 `GET /api/proposals/{id}` 一样。
    pub async fn proposal(&self, id: &str) -> Result<Value, ReviewError> {
        tcms_review::proposal_detail(self.live.store(), id).await
    }

    /// 批准：写进上下文仓库、提交、更新索引。`opts` 里可以改了标题、正文再批准；审核的人、提交者、远端不用填，
    /// 填了也不看。返回时各个 [`Agent`] 已经看得到。
    pub async fn accept(&self, id: &str, opts: AcceptOptions) -> Result<Value, ReviewError> {
        let opts = AcceptOptions {
            actor: self.actor(),
            author: Author {
                name: self.name.clone(),
                ..Author::default()
            },
            remote: None,
            ..opts
        };
        let done = self.writer.accept(id.to_owned(), opts).await?;
        // 已经写进去了：这里换不上时后台还会再换，不算批准失败。
        if let Err(e) = self.live.refresh().await {
            eprintln!("批准以后更新检索索引失败，过一会儿再试：{e}");
        }
        Ok(done)
    }

    /// 拒绝，返回那条提议。
    pub async fn reject(&self, id: &str, note: Option<&str>) -> Result<Value, ReviewError> {
        tcms_review::reject_proposal(self.live.store(), id, &self.actor(), note).await
    }

    fn actor(&self) -> String {
        format!("{}（本机）", self.name)
    }
}
