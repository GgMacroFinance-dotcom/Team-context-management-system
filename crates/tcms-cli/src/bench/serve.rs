//! `tcms bench serve`：用 `bench read` 一样的数据，起一个真的 `tcms serve --stdio` 子进程（就是正在跑的这个程序），
//! 用 MCP 客户端连上去量：
//!
//! - 启动：取条目、建检索索引、握手；
//! - `context_get`、`context_search` 经过 stdio 的一次往返（含每次调用核对令牌）；
//! - `context_get` 带 20 个 `seen_proposals`（10 条批准的、10 条拒掉的）的往返：多查一次库（按主键，只查自己令牌的），
//!   更新说明里多一段提议的结果，门槛和 `context_get` 一样；
//! - `context_read`、`context_changes` 经过 stdio 的一次往返（在带令牌范围的只读事务里查 PostgreSQL，行级安全按范围放行）；
//!   `context_read` 整条读和分段读（`max_chars`、`offset`）各量一次，门槛一样；
//! - 令牌核对本身（查一次 PostgreSQL）；
//! - 加一个文件、`tcms reindex` 以后，服务多久能搜到新内容（收到通知后整份重建）；
//! - 子进程处理过请求以后的物理内存，换过 1 次和 5 次索引以后的（看重建会不会让内存越涨越多），
//!   以及换过以后不发请求、空闲下来的物理内存（放掉的内存还给系统以后）；
//! - `context_propose` 经过 stdio 的一次往返（检查、找相近的条目、写进 PostgreSQL；量完马上拒掉，免得撞上每个令牌 20 条的上限）；
//! - 批准一条（排队、把索引带到 HEAD、改文件、提交、增量索引）；
//! - 批准一条整理提议（10 步：5 组合并、5 条归档，改好几个文件，一个提交），门槛和批准一条一样；
//! - 整页保存一次（编辑器用，和批准一样排队、提交、增量索引；倒过来排、改一条正文）。不设门槛，和批准一条比。
//! - 传一个附件（编辑器里的图片，100 KB，排队、提交、索引跟上）和取一个附件（审核页 `GET /api/assets/…` 做的事：
//!   打开仓库、找 HEAD、顺着路径读出来）。不设门槛。
//! - 多人同时改一条（编辑器 E5）：一个房间 10 个人，接着 1 万字的正文打字，服务端收到一个改动、用到自己的文档上、
//!   转发给别人要多久（不经过网络）。不设门槛。

use std::process::{ExitCode, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use rmcp::ServiceExt;
use rmcp::model::{CallToolRequestParams, JsonObject};
use rmcp::service::{RoleClient, RunningService};
use serde_json::{Value, json};
use tcms_core::{ItemId, Kind, Scope};
use tcms_git::{Author, ContextRepo, FileEdit};
use tcms_store::{ALL_PROJECTS, Identity, NewToken, Store};
use tcms_write::{
    AcceptOptions, Committer, ItemEdit, PageItem, PageSave, StepRef, TidyArgs, TidyStep,
};
use tokio::io::AsyncReadExt;

/// 多人同时改的基准里一个房间几个人。
const RELAY_PEERS: usize = 10;

use super::data::{Gen, file_path, make_repo};
use super::{Percentiles, ms, percentiles, rss_kb, temp_schema};

/// `context_get` 经过 stdio 一次往返的 p95 门槛（1 万条、8 千 token）。编包本身的门槛是 20 毫秒。
const GET_P95_LIMIT: Duration = Duration::from_millis(30);
/// 量 `context_get` 带 `seen_proposals` 时传几个提议 id。
const SEEN_PROPOSALS: usize = 20;
/// `context_search` 经过 stdio 一次往返的 p95 门槛。检索本身的门槛是 10 毫秒。
const SEARCH_P95_LIMIT: Duration = Duration::from_millis(15);
/// `context_read` 经过 stdio 一次往返的 p95 门槛（带令牌范围的只读事务里查一两次 PostgreSQL）。
const READ_P95_LIMIT: Duration = Duration::from_millis(15);
/// `context_changes` 经过 stdio 一次往返的 p95 门槛（同上，默认最多 200 条）。
const CHANGES_P95_LIMIT: Duration = Duration::from_millis(15);
/// 核对一次令牌的 p95 门槛。
const IDENTIFY_P95_LIMIT: Duration = Duration::from_millis(5);
/// 加一个文件、索引完，到服务里搜得到的门槛（1 万条）。
const SWAP_LIMIT: Duration = Duration::from_secs(2);
/// 换几次索引，看物理内存稳不稳。
const SWAPS: usize = 5;
/// 换过 [`SWAPS`] 次索引以后子进程物理内存的门槛（MB，1 万条）。修之前 5 次约 220 MB，还在涨。
const RSS_LIMIT_MB: u64 = 160;
/// 换过 [`SWAPS`] 次索引、再空闲下来以后子进程物理内存的门槛（MB，1 万条）。
const IDLE_LIMIT_MB: u64 = 50;
/// 空闲时最少等多久再看稳没稳。jemalloc 的后台线程分几次把放掉的内存还给系统：1 万条时 5 秒左右降一大截，
/// 中间平几秒，15 秒左右再降一点，所以不能平了几秒就当稳了。
const IDLE_MIN_WAIT: Duration = Duration::from_secs(20);
/// 空闲时最多等多久。
const IDLE_MAX_WAIT: Duration = Duration::from_secs(40);
/// 新内容里的词，别的条目里没有。
const MARKER: &str = "benchswapmarker";
/// `context_propose` 经过 stdio 一次往返的 p95 门槛。
const PROPOSE_P95_LIMIT: Duration = Duration::from_millis(15);
/// 批准一条的 p95 门槛（1 万条）。
const ACCEPT_P95_LIMIT: Duration = Duration::from_millis(250);
/// 量几次批准。要比每个令牌没处理的提议上限（20）少。
const ACCEPTS: usize = 10;
/// 批准一条整理提议的 p95 门槛（1 万条、10 步），和批准一条一样。
const TIDY_P95_LIMIT: Duration = Duration::from_millis(250);
/// 量的整理提议几步。
const TIDY_STEPS: usize = 10;

pub async fn run(items: usize, requests: usize, budget: usize, check: bool) -> Result<ExitCode> {
    ensure!(items > 0 && requests > 0, "条数和次数都要大于 0");
    let url = crate::database_url()?;
    let (_dir, repo, mut gen_, files) = make_repo(items)?;
    let schema = temp_schema();
    let store = Store::connect(&url, &schema)
        .await
        .context("连接 PostgreSQL")?;
    let result = measure(&repo, &store, &url, &schema, &mut gen_, requests, budget).await;
    store.drop_schema().await?;
    let m = result?;

    println!(
        "服务的基准：{items} 条、{files} 个文件，tcms serve --stdio 子进程，context_get（预算 {budget} token）、context_search、context_read（整条、分段）、context_changes、令牌核对、context_propose 各 {requests} 次，批准、批准整理提议（{TIDY_STEPS} 步）、整页保存、传附件各 {ACCEPTS} 次，取附件 {requests} 次"
    );
    println!(
        "  启动（取条目、建索引、握手）        {:>8.1} 毫秒",
        ms(m.startup)
    );
    let row = |name: &str, p: &Percentiles, limit: Duration| {
        println!(
            "  {name}中位数 {:>6.2} 毫秒   p95 {:>6.2} 毫秒   门槛 p95 {:.0} 毫秒",
            ms(p.p50),
            ms(p.p95),
            ms(limit)
        );
    };
    row("context_get 往返  ", &m.get, GET_P95_LIMIT);
    row(
        &format!("context_get 带 {SEEN_PROPOSALS} 个 seen_proposals "),
        &m.get_proposals,
        GET_P95_LIMIT,
    );
    row("context_search 往返", &m.search, SEARCH_P95_LIMIT);
    row("context_read 往返 ", &m.read, READ_P95_LIMIT);
    row("context_read 分段读", &m.read_part, READ_P95_LIMIT);
    row("context_changes 往返", &m.changes, CHANGES_P95_LIMIT);
    row("核对令牌          ", &m.identify, IDENTIFY_P95_LIMIT);
    row("context_propose 往返", &m.propose, PROPOSE_P95_LIMIT);
    row("批准一条          ", &m.accept, ACCEPT_P95_LIMIT);
    match &m.tidy {
        Some(t) => row("批准整理提议（10 步）", t, TIDY_P95_LIMIT),
        None => println!("  批准整理提议      全公司的记忆不到 15 条，没量"),
    }
    println!(
        "  整页保存一次      中位数 {:>6.2} 毫秒   p95 {:>6.2} 毫秒   不设门槛",
        ms(m.save_file.p50),
        ms(m.save_file.p95)
    );
    println!(
        "  传一个附件        中位数 {:>6.2} 毫秒   p95 {:>6.2} 毫秒   不设门槛",
        ms(m.add_asset.p50),
        ms(m.add_asset.p95)
    );
    println!(
        "  取一个附件        中位数 {:>6.2} 毫秒   p95 {:>6.2} 毫秒   不设门槛",
        ms(m.read_asset.p50),
        ms(m.read_asset.p95)
    );
    println!(
        "  多人同时改，转发一个改动（{RELAY_PEERS} 人）中位数 {:>6.3} 毫秒   p95 {:>6.3} 毫秒   不设门槛",
        ms(m.relay.p50),
        ms(m.relay.p95)
    );
    println!(
        "  多人同时改，存一次房间（1 万字）    中位数 {:>6.3} 毫秒   p95 {:>6.3} 毫秒   不设门槛",
        ms(m.persist.p50),
        ms(m.persist.p95)
    );
    println!(
        "  加一个文件到服务里搜得到            {:>8.1} 毫秒（其中 tcms reindex {:.1} 毫秒）   门槛 {:.0} 毫秒",
        ms(m.swap),
        ms(m.reindex),
        ms(SWAP_LIMIT)
    );
    println!(
        "  子进程物理内存：处理过请求后 {}，换过 1 次索引后 {}，换过 {SWAPS} 次后 {}（门槛 {RSS_LIMIT_MB} MB）",
        mb(m.rss_served),
        mb(m.rss_swapped),
        mb(m.rss_swapped_all)
    );
    println!(
        "  空闲 {:.0} 秒以后的物理内存 {}（门槛 {IDLE_LIMIT_MB} MB）",
        m.idle_wait.as_secs_f64(),
        mb(m.rss_idle)
    );

    let mut failed = false;
    for (bad, what) in [
        (m.get.p95 > GET_P95_LIMIT, "context_get 往返"),
        (
            m.get_proposals.p95 > GET_P95_LIMIT,
            "context_get 带 seen_proposals 往返",
        ),
        (m.search.p95 > SEARCH_P95_LIMIT, "context_search 往返"),
        (m.read.p95 > READ_P95_LIMIT, "context_read 往返"),
        (m.read_part.p95 > READ_P95_LIMIT, "context_read 分段读往返"),
        (m.changes.p95 > CHANGES_P95_LIMIT, "context_changes 往返"),
        (m.identify.p95 > IDENTIFY_P95_LIMIT, "核对令牌"),
        (m.propose.p95 > PROPOSE_P95_LIMIT, "context_propose 往返"),
        (m.accept.p95 > ACCEPT_P95_LIMIT, "批准一条"),
        (
            m.tidy.as_ref().is_some_and(|t| t.p95 > TIDY_P95_LIMIT),
            "批准整理提议",
        ),
        (m.swap > SWAP_LIMIT, "换上新索引"),
        (
            m.rss_swapped_all.is_some_and(|kb| kb > RSS_LIMIT_MB * 1024),
            "换过几次索引后的物理内存",
        ),
        (
            m.rss_idle.is_some_and(|kb| kb > IDLE_LIMIT_MB * 1024),
            "空闲时的物理内存",
        ),
    ] {
        if bad {
            eprintln!("{what}超过门槛");
            failed = true;
        }
    }
    Ok(if check && failed {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    })
}

/// 量批准整理提议：全公司的记忆里每次挑新的 15 条，5 组两两合并（各并掉 1 条）、5 条归档，一共 [`TIDY_STEPS`] 步、
/// 归档 10 条。挑的条目散在好几个文件里，一个提交改好几个文件。提议不计时，只量批准
/// （排队、索引带到 HEAD、逐步查版本号、改文件、提交、增量索引）。全公司的记忆不够 15 条时不量。
async fn measure_tidy(
    repo: &ContextRepo,
    store: &Store,
    opts: &AcceptOptions,
) -> Result<Option<Percentiles>> {
    let corpus = tcms_search::Corpus::load(store).await?;
    let memories: Vec<&str> = corpus
        .items()
        .iter()
        .filter(|it| it.scope == Scope::Org && it.kind == Kind::Memory)
        .map(|it| it.id.as_str())
        .collect();
    let rounds = ACCEPTS.min(memories.len() / 15);
    if rounds == 0 {
        return Ok(None);
    }
    // 人发起：岗位空着。
    let by = Identity {
        token_id: "bench".to_owned(),
        name: "bench".to_owned(),
        role: String::new(),
        team: None,
        projects: Vec::new(),
    };
    let mut took = Vec::with_capacity(rounds);
    for pick in memories.as_chunks::<15>().0.iter().take(rounds) {
        let mut steps: Vec<TidyStep> = pick[..10]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| TidyStep::Merge {
                keep: StepRef::new(pair[0]),
                merge: vec![StepRef::new(pair[1])],
            })
            .collect();
        steps.extend(pick[10..].iter().map(|id| TidyStep::Archive {
            id: (*id).to_owned(),
            revision: None,
            reason: "stale".to_owned(),
        }));
        ensure!(steps.len() == TIDY_STEPS, "整理的步数不对");
        let args = TidyArgs {
            scope: None,
            steps,
            reason: "基准".to_owned(),
        };
        let p = tcms_write::propose_tidy(store, &corpus, &args, &by).await?;
        let t = Instant::now();
        let a = tcms_write::accept(repo, store, &p.proposal_id, opts).await?;
        took.push(t.elapsed());
        ensure!(
            a.tidy
                .is_some_and(|t| t.skipped == 0 && t.merged == 5 && t.archived == 5),
            "批准整理提议的结果不对"
        );
    }
    Ok(Some(percentiles(took)))
}

fn mb(kb: Option<u64>) -> String {
    match kb {
        Some(kb) => format!("约 {:.0} MB", kb as f64 / 1024.0),
        None => "未知".to_owned(),
    }
}

struct Measured {
    startup: Duration,
    get: Percentiles,
    /// `context_get` 带 [`SEEN_PROPOSALS`] 个 `seen_proposals`。
    get_proposals: Percentiles,
    search: Percentiles,
    read: Percentiles,
    read_part: Percentiles,
    changes: Percentiles,
    identify: Percentiles,
    propose: Percentiles,
    accept: Percentiles,
    /// 批准一条整理提议（[`TIDY_STEPS`] 步）。全公司的记忆不够时没量。
    tidy: Option<Percentiles>,
    save_file: Percentiles,
    add_asset: Percentiles,
    read_asset: Percentiles,
    relay: Percentiles,
    persist: Percentiles,
    reindex: Duration,
    swap: Duration,
    rss_served: Option<u64>,
    rss_swapped: Option<u64>,
    rss_swapped_all: Option<u64>,
    rss_idle: Option<u64>,
    idle_wait: Duration,
}

/// 不发请求，等子进程的物理内存稳下来：等满 [`IDLE_MIN_WAIT`] 以后，3 秒里降得不到 1 MB 就算稳了，
/// 最多等 [`IDLE_MAX_WAIT`]。返回那时的物理内存（KB）和等了多久。
async fn settle(pid: Option<u32>) -> (Option<u64>, Duration) {
    const EVERY: Duration = Duration::from_millis(500);
    const WINDOW: usize = 6;
    let t = Instant::now();
    let Some(pid) = pid else {
        return (None, Duration::ZERO);
    };
    let mut samples = Vec::new();
    loop {
        let Some(kb) = rss_kb(Some(pid)) else {
            return (None, t.elapsed());
        };
        samples.push(kb);
        let steady =
            samples.len() > WINDOW && samples[samples.len() - 1 - WINDOW].saturating_sub(kb) < 1024;
        if (t.elapsed() >= IDLE_MIN_WAIT && steady) || t.elapsed() >= IDLE_MAX_WAIT {
            return (Some(kb), t.elapsed());
        }
        tokio::time::sleep(EVERY).await;
    }
}

async fn call(client: &RunningService<RoleClient, ()>, name: &str, args: Value) -> Result<Value> {
    let Value::Object(args) = args else {
        bail!("参数要是对象");
    };
    let args: JsonObject = args;
    let r = client
        .call_tool(CallToolRequestParams::new(name.to_owned()).with_arguments(args))
        .await
        .with_context(|| format!("调用 {name}"))?;
    if r.is_error == Some(true) {
        bail!("{name} 出错：{:?}", r.content);
    }
    r.structured_content
        .with_context(|| format!("{name} 没有结构化结果"))
}

async fn measure(
    repo: &ContextRepo,
    store: &Store,
    url: &str,
    schema: &str,
    gen_: &mut Gen,
    requests: usize,
    budget: usize,
) -> Result<Measured> {
    let r = tcms_index::reindex(repo, store, false).await?;
    ensure!(
        r.warnings.is_empty(),
        "基准数据有提醒：{:?}",
        &r.warnings[..1]
    );
    let token = NewToken {
        name: "基准".to_owned(),
        role: "r1".to_owned(),
        team: Some("t1".to_owned()),
        projects: vec![ALL_PROJECTS.to_owned()],
        expires_in_days: None,
    };
    let (_, secret) = store.create_token(&token, "bench").await?;

    let mut identify = Vec::with_capacity(requests);
    for _ in 0..requests {
        let t = Instant::now();
        let who = store.identify(&secret).await?;
        identify.push(t.elapsed());
        ensure!(who.is_some(), "刚发的令牌核对不上");
    }

    let mut child = tokio::process::Command::new(std::env::current_exe()?)
        .args(["serve", "--stdio"])
        .env("TCMS_DATABASE_URL", url)
        .env("TCMS_SCHEMA", schema)
        .env("TCMS_TOKEN", &secret)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .context("起 tcms serve --stdio")?;
    let pid = child.id();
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
    let t = Instant::now();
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
    let startup = t.elapsed();

    let tasks: Vec<(String, Option<String>)> = (0..requests)
        .map(|i| {
            let n = gen_.rng.range(6, 30);
            (
                gen_.text(n),
                i.is_multiple_of(2).then(|| format!("p{}", i % 3)),
            )
        })
        .collect();
    let queries: Vec<String> = (0..requests)
        .map(|_| {
            let n = gen_.rng.range(1, 3);
            (0..n).map(|_| gen_.word()).collect::<Vec<_>>().join(" ")
        })
        .collect();
    let get_args = |(task, project): &(String, Option<String>)| {
        let mut a = json!({"role": "r1", "team": "t1", "task": task, "budget_tokens": budget});
        if let Some(p) = project {
            a["project"] = json!(p);
        }
        a
    };

    // 先热一下，再量。
    call(&client, "context_get", get_args(&tasks[0])).await?;
    call(&client, "context_search", json!({"query": queries[0]})).await?;
    let mut get = Vec::with_capacity(requests);
    for task in &tasks {
        let t = Instant::now();
        let v = call(&client, "context_get", get_args(task)).await?;
        get.push(t.elapsed());
        ensure!(v["included"].is_array(), "context_get 的结果不对");
    }
    let mut search = Vec::with_capacity(requests);
    for q in &queries {
        let t = Instant::now();
        let v = call(&client, "context_search", json!({"query": q})).await?;
        search.push(t.elapsed());
        ensure!(v["hits"].is_array(), "context_search 的结果不对");
    }
    let rss_served = pid.and_then(|p| rss_kb(Some(p)));

    // 读单条、问变更：每次在带令牌范围的只读事务里查 PostgreSQL（行级安全，architecture.md 第 5 节）。
    let who = store
        .identify(&secret)
        .await?
        .context("刚发的令牌核对不上")?;
    let scopes = who.scope_strings();
    let visible: Vec<String> = store
        .snapshot()
        .await?
        .items
        .into_iter()
        .filter(|it| scopes.contains(&it.row.scope) || it.row.scope.starts_with("project:"))
        .map(|it| it.row.id)
        .collect();
    ensure!(!visible.is_empty(), "基准数据里没有令牌看得到的条目");
    let latest = store.latest_cursor().await?;
    call(&client, "context_read", json!({"id": visible[0]})).await?;
    let mut read = Vec::with_capacity(requests);
    for _ in 0..requests {
        let id = &visible[gen_.rng.below(visible.len())];
        let t = Instant::now();
        let v = call(&client, "context_read", json!({"id": id})).await?;
        read.push(t.elapsed());
        ensure!(v["id"] == id.as_str(), "context_read 的结果不对");
    }
    // 分段读（docs/ade-context.md 4.4）：从正文前 50 个字里的某处读 50 个字。条目和位置按次序轮着取，
    // 不用随机数，后面几项用到的随机数和以前一样。
    let mut read_part = Vec::with_capacity(requests);
    for i in 0..requests {
        let id = &visible[i.wrapping_mul(7919) % visible.len()];
        let t = Instant::now();
        let v = call(
            &client,
            "context_read",
            json!({"id": id, "offset": i % 50, "max_chars": 50}),
        )
        .await?;
        read_part.push(t.elapsed());
        ensure!(
            v["id"] == id.as_str()
                && v["total_chars"].is_u64()
                && v["body"].as_str().is_some_and(|b| b.chars().count() <= 50),
            "context_read 分段读的结果不对"
        );
    }
    let mut changes = Vec::with_capacity(requests);
    for _ in 0..requests {
        // 从任意一个序号往后问，默认最多 200 条。
        let since = gen_.rng.below(usize::try_from(latest.max(1))?);
        let t = Instant::now();
        let v = call(&client, "context_changes", json!({"since_cursor": since})).await?;
        changes.push(t.elapsed());
        ensure!(v["changes"].is_array(), "context_changes 的结果不对");
    }

    // 加一个文件，量到服务里搜得到要多久；再加几次，看物理内存稳不稳。
    let mut swaps = Vec::new();
    let mut reindex = Duration::ZERO;
    let mut rss_swapped = Vec::new();
    for round in 1..=SWAPS {
        let marker = format!("{MARKER}{round}");
        repo.commit(
            &[FileEdit {
                path: format!("org/换索引-{round}.md"),
                content: Some(
                    format!(
                        "## 换索引 {round}\n<!-- ctx id={} kind=fact -->\n{marker} 刚加的。\n",
                        ItemId::generate()
                    )
                    .into_bytes(),
                ),
            }],
            "加一个文件",
            &Author::default(),
        )?;
        let t = Instant::now();
        tcms_index::reindex(repo, store, false).await?;
        if round == 1 {
            reindex = t.elapsed();
        }
        loop {
            let v = call(&client, "context_search", json!({"query": marker})).await?;
            if v["hits"].as_array().is_some_and(|h| !h.is_empty()) {
                break;
            }
            ensure!(
                t.elapsed() < Duration::from_secs(60),
                "60 秒内服务没换上新索引"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        swaps.push(t.elapsed());
        for task in tasks.iter().take(50) {
            call(&client, "context_get", get_args(task)).await?;
        }
        // 等旧的那份放掉。
        tokio::time::sleep(Duration::from_millis(300)).await;
        rss_swapped.push(pid.and_then(|p| rss_kb(Some(p))));
    }
    let (rss_idle, idle_wait) = settle(pid).await;

    // 提议：量完一条马上拒掉，留下 ACCEPTS 条量批准。
    let mut propose = Vec::with_capacity(requests);
    let mut kept = Vec::with_capacity(ACCEPTS);
    let mut rejected = Vec::new();
    for i in 0..requests {
        let (t_len, b_len) = (gen_.rng.range(4, 12), gen_.rng.range(20, 80));
        let args = json!({
            "action": "create",
            "draft": {"title": format!("提议 {i} {}", gen_.text(t_len)), "body": gen_.text(b_len), "kind": "fact"},
            "reason": "基准",
        });
        let t = Instant::now();
        let v = call(&client, "context_propose", args).await?;
        propose.push(t.elapsed());
        let id = v["proposal_id"]
            .as_str()
            .context("context_propose 的结果不对")?
            .to_owned();
        if kept.len() < ACCEPTS {
            kept.push(id);
        } else {
            tcms_write::reject(store, &id, "bench", Some("基准：拒掉")).await?;
            rejected.push(id);
        }
    }
    let opts = AcceptOptions {
        actor: "bench".to_owned(),
        ..Default::default()
    };
    let mut accept = Vec::with_capacity(kept.len());
    for id in &kept {
        let t = Instant::now();
        let a = tcms_write::accept(repo, store, id, &opts).await?;
        accept.push(t.elapsed());
        ensure!(!a.already_applied, "批准的结果不对");
    }

    // context_get 带 seen_proposals（docs/spec.md 4.4）：批准的和拒掉的一共 SEEN_PROPOSALS 条，多查一次库、
    // 更新说明里多一段提议的结果。先等服务换上批准以后的索引（最后一条写成的条目有了版本号），免得量到后台重建。
    let mut seen_proposals = kept.clone();
    seen_proposals.extend(
        rejected
            .iter()
            .take(SEEN_PROPOSALS.saturating_sub(kept.len()))
            .cloned(),
    );
    let last = kept.last().context("没有批准的提议")?;
    let t = Instant::now();
    loop {
        let v = call(
            &client,
            "context_get",
            json!({"role": "r1", "task": "x", "budget_tokens": budget, "seen_proposals": [last]}),
        )
        .await?;
        if !v["update"]["proposals"][0]["revision"].is_null() {
            break;
        }
        ensure!(
            t.elapsed() < Duration::from_secs(60),
            "60 秒内服务没换上批准以后的索引"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    let get_proposals_args = |task: &(String, Option<String>)| {
        let mut a = get_args(task);
        a["seen_proposals"] = json!(seen_proposals);
        a
    };
    call(&client, "context_get", get_proposals_args(&tasks[0])).await?;
    let mut get_proposals = Vec::with_capacity(requests);
    for task in &tasks {
        let t = Instant::now();
        let v = call(&client, "context_get", get_proposals_args(task)).await?;
        get_proposals.push(t.elapsed());
        ensure!(
            v["update"]["proposals"]
                .as_array()
                .is_some_and(|p| p.len() == seen_proposals.len())
                && v["update"]["text"].as_str().is_some_and(|t| !t.is_empty()),
            "context_get 带 seen_proposals 的结果不对"
        );
    }

    // 整页保存：第一个文件倒过来排，第一条的正文改一下。
    let path = file_path(0);
    let by = Committer {
        actor: "bench".to_owned(),
        ..Default::default()
    };
    let mut save_file = Vec::with_capacity(ACCEPTS);
    for round in 0..ACCEPTS {
        let head = repo.head()?.context("仓库是空的")?;
        let blob = *repo.files(head)?.get(&path).context("没有第一个文件")?;
        let text = String::from_utf8(repo.read_blob(blob)?)?;
        let mut rows: Vec<(String, i32)> = Vec::new();
        for it in tcms_core::parse_file(&path, &text).items {
            let id = it.id.context("基准数据的条目没有 id")?.to_string();
            let row = store.get_item(&id).await?.context("条目不在索引里")?;
            rows.push((id, row.revision));
        }
        ensure!(!rows.is_empty(), "{path} 里没有条目");
        rows.reverse();
        let items = rows
            .iter()
            .enumerate()
            .map(|(i, (id, rev))| PageItem::Existing {
                id: id.clone(),
                base_revision: *rev,
                change: ItemEdit {
                    body: (i == 0).then(|| format!("整页保存第 {round} 次。")),
                    ..Default::default()
                },
            })
            .collect();
        let save = PageSave {
            items,
            archive: Vec::new(),
        };
        let t = Instant::now();
        tcms_write::save_file(repo, store, &path, &save, &by).await?;
        save_file.push(t.elapsed());
    }

    // 传附件：每次内容不一样（一张 100 KB 的“图”），都是一个新提交。
    let mut add_asset = Vec::with_capacity(ACCEPTS);
    let mut asset = String::new();
    for round in 0..ACCEPTS {
        let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
        bytes.extend(std::iter::repeat_n(u8::try_from(round % 256)?, 100 * 1024));
        let t = Instant::now();
        let added = tcms_write::add_asset(
            repo,
            store,
            &format!("图 {round}.png"),
            &bytes,
            5 * 1024 * 1024,
            &by,
        )
        .await?;
        add_asset.push(t.elapsed());
        ensure!(added.commit.is_some() && added.image, "传附件的结果不对");
        asset = added.path;
    }
    // 取附件：和审核页一样，每次重新打开仓库。
    let workdir = repo.workdir().context("仓库没有工作区")?.to_owned();
    let mut read_asset = Vec::with_capacity(requests);
    for _ in 0..requests {
        let t = Instant::now();
        let r = ContextRepo::open(&workdir)?;
        let head = r.head()?.context("仓库是空的")?;
        let bytes = r.read_file(head, &asset)?.context("附件不在仓库里")?;
        read_asset.push(t.elapsed());
        ensure!(bytes.len() > 100 * 1024, "附件读得不对");
    }

    let tidy = measure_tidy(repo, store, &opts).await?;

    // 多人同时改：一个房间 10 个人，转发一个改动。
    let relay = tcms_review::relay_bench(RELAY_PEERS, requests);
    // 有没写进去的改动时每秒最多一次：把整份文档编码好、准备存进 PostgreSQL（不含写库）。
    let persist = tcms_review::persist_bench(requests);

    client.cancel().await.context("断开 MCP")?;
    if tokio::time::timeout(Duration::from_secs(5), child.wait())
        .await
        .is_err()
    {
        let _ = child.kill().await;
        bail!("标准输入关了以后 tcms serve --stdio 5 秒内没退出");
    }
    Ok(Measured {
        startup,
        get: percentiles(get),
        get_proposals: percentiles(get_proposals),
        search: percentiles(search),
        read: percentiles(read),
        read_part: percentiles(read_part),
        changes: percentiles(changes),
        identify: percentiles(identify),
        propose: percentiles(propose),
        accept: percentiles(accept),
        tidy,
        save_file: percentiles(save_file),
        add_asset: percentiles(add_asset),
        read_asset: percentiles(read_asset),
        relay: percentiles(relay),
        persist: percentiles(persist),
        reindex,
        swap: swaps[0],
        rss_served,
        rss_swapped: rss_swapped[0],
        rss_swapped_all: rss_swapped[SWAPS - 1],
        rss_idle,
        idle_wait,
    })
}
