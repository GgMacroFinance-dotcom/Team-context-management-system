//! `tcms bench local`：桌面版那种用法（`docs/architecture.md` 5.1）。用 `bench read` 一样的数据，在临时目录里放一个
//! SQLite 文件，经过进程内接口（`tcms-embed`）量：
//!
//! - 第一次打开（空库：全量索引、取条目、建检索索引），和关掉以后再打开；
//! - 取上下文包、检索、读一条、问变化、提议各一次多久，不经过 MCP；
//! - 批准一条，到各个岗位看得到为止（含重建检索索引）；
//! - 打开以后和批准过以后，进程的物理内存。
//!
//! 不需要数据库，也不看 `TCMS_DATABASE_URL`。

use std::process::ExitCode;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use tcms_embed::{
    AcceptOptions, Agent, AgentIdentity, ChangesArgs, Draft, Options, PackRequest, ProposeArgs,
    ReadArgs, SearchArgs, Tcms,
};

use super::data::{Gen, make_repo};
use super::{Percentiles, ms, percentiles, rss_kb};

/// 第一次打开（空库，全量索引）的门槛（1 万条）：全量索引 3 秒加换上新索引 2 秒。
const FIRST_OPEN_LIMIT: Duration = Duration::from_secs(5);
/// 再打开的门槛（1 万条）。
const REOPEN_LIMIT: Duration = Duration::from_secs(2);
/// 取一个上下文包的 p95 门槛（1 万条、8 千 token），和 `bench read` 的编包一样。
const GET_P95_LIMIT: Duration = Duration::from_millis(20);
/// 检索的 p95 门槛，和 `bench read` 一样。
const SEARCH_P95_LIMIT: Duration = Duration::from_millis(10);
/// 读一条、问变化的 p95 门槛。
const READ_P95_LIMIT: Duration = Duration::from_millis(5);
/// 提议的 p95 门槛（找相近的条目、写库、落盘）。
const PROPOSE_P95_LIMIT: Duration = Duration::from_millis(15);
/// 批准一条，到看得到为止的 p95 门槛，和 `bench serve` 换上新索引的一样。
const ACCEPT_P95_LIMIT: Duration = Duration::from_secs(2);
/// 量几次批准。要比每个岗位没处理的提议上限（20）少。
const ACCEPTS: usize = 10;

pub async fn run(items: usize, requests: usize, budget: usize, check: bool) -> Result<ExitCode> {
    ensure!(items > 0 && requests > 0, "条数和次数都要大于 0");
    let (repo_dir, _, mut gen_, files) = make_repo(items)?;
    let data = tempfile::tempdir()?;
    let options = Options {
        db: data.path().join("tcms.db"),
        repo: repo_dir.path().to_owned(),
    };
    let m = measure(options, &mut gen_, requests, budget).await?;

    println!(
        "进程内接口的基准（SQLite）：{items} 条、{files} 个文件，取包（预算 {budget} token）、检索、读、问变化、提议各 {requests} 次，批准 {ACCEPTS} 次"
    );
    let scale = items as f64 / 10_000.0;
    let mut failed = false;
    for (name, took, limit) in [
        ("第一次打开（全量索引）", m.first_open, FIRST_OPEN_LIMIT),
        ("再打开", m.reopen, REOPEN_LIMIT),
    ] {
        let limit = limit.mul_f64(scale);
        println!(
            "  {name}  {:>8.1} 毫秒   门槛 {:.0} 毫秒",
            ms(took),
            ms(limit)
        );
        if took > limit {
            eprintln!("{name}超过门槛");
            failed = true;
        }
    }
    for (name, p, limit) in [
        ("取上下文包", &m.get, GET_P95_LIMIT),
        ("检索", &m.search, SEARCH_P95_LIMIT),
        ("读一条", &m.read, READ_P95_LIMIT),
        ("问变化", &m.changes, READ_P95_LIMIT),
        ("提议", &m.propose, PROPOSE_P95_LIMIT),
        ("批准一条，到看得到", &m.accept, ACCEPT_P95_LIMIT),
    ] {
        println!(
            "  {name}  中位数 {:>7.2} 毫秒   p95 {:>7.2} 毫秒   门槛 p95 {:.0} 毫秒",
            ms(p.p50),
            ms(p.p95),
            ms(limit)
        );
        if p.p95 > limit {
            eprintln!("{name}超过门槛");
            failed = true;
        }
    }
    println!("  数据库文件  {:.1} MB", m.db_bytes as f64 / 1_048_576.0);
    let mb = |kb: Option<u64>| kb.map_or("未知".to_owned(), |k| format!("{} MB", k / 1024));
    println!(
        "  整个基准进程的物理内存  打开以前 {}，再打开以后 {}，批准过以后 {}（不设门槛）",
        mb(m.rss_before),
        mb(m.rss_open),
        mb(m.rss_after)
    );
    Ok(if check && failed {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    })
}

struct Measured {
    first_open: Duration,
    reopen: Duration,
    get: Percentiles,
    search: Percentiles,
    read: Percentiles,
    changes: Percentiles,
    propose: Percentiles,
    accept: Percentiles,
    db_bytes: u64,
    rss_before: Option<u64>,
    rss_open: Option<u64>,
    rss_after: Option<u64>,
}

/// 第 `i` 次用哪个岗位，和 `bench read` 一样轮着来。
fn agent(tcms: &Tcms, i: usize) -> Result<Agent> {
    Ok(tcms.agent(AgentIdentity {
        name: "基准".to_owned(),
        role: format!("r{}", i % 10),
        team: Some(format!("t{}", i % 5)),
        projects: vec!["*".to_owned()],
    })?)
}

fn proposal(gen_: &mut Gen, i: usize) -> ProposeArgs {
    ProposeArgs {
        action: "create".to_owned(),
        item_id: None,
        draft: Some(Draft {
            title: Some(format!("基准 {i} {}", gen_.text(3))),
            body: Some(gen_.text(60)),
            ..Draft::default()
        }),
        reason: "基准".to_owned(),
        evidence: Vec::new(),
    }
}

async fn measure(
    options: Options,
    gen_: &mut Gen,
    requests: usize,
    budget: usize,
) -> Result<Measured> {
    let rss_before = rss_kb(None);
    let t = Instant::now();
    let tcms = Tcms::open(options.clone()).await?;
    let first_open = t.elapsed();
    tcms.close().await?;
    let db_bytes = std::fs::metadata(&options.db)?.len();
    let t = Instant::now();
    let tcms = Tcms::open(options).await?;
    let reopen = t.elapsed();
    let rss_open = rss_kb(None);
    let human = tcms.reviewer("基准")?;

    let agents: Vec<Agent> = (0..requests)
        .map(|i| agent(&tcms, i))
        .collect::<Result<_>>()?;
    let msg = anyhow::Error::msg;
    let (mut get, mut search, mut read) = (Vec::new(), Vec::new(), Vec::new());
    let (mut changes, mut propose) = (Vec::new(), Vec::new());
    let mut cursor = 0;
    for (i, a) in agents.iter().enumerate() {
        let n = gen_.rng.range(6, 30);
        let request = PackRequest {
            task: gen_.text(n),
            project: i.is_multiple_of(2).then(|| format!("p{}", i % 3)),
            budget_tokens: Some(budget),
            ..PackRequest::default()
        };
        let t = Instant::now();
        let pack = a.get(None, request).await.map_err(msg)?;
        get.push(t.elapsed());

        let query = SearchArgs {
            query: gen_.word(),
            ..SearchArgs::default()
        };
        let t = Instant::now();
        a.search(query).map_err(msg)?;
        search.push(t.elapsed());

        let included = pack["included"].as_array().context("包里没有 included")?;
        ensure!(!included.is_empty(), "包是空的");
        let id = included[i % included.len()]["id"]
            .as_str()
            .context("条目没有 id")?;
        let t = Instant::now();
        a.read(
            None,
            ReadArgs {
                id: id.to_owned(),
                ..ReadArgs::default()
            },
        )
        .await
        .map_err(msg)?;
        read.push(t.elapsed());

        let t = Instant::now();
        let v = a
            .changes(ChangesArgs {
                since_cursor: cursor,
                limit: None,
            })
            .await
            .map_err(msg)?;
        changes.push(t.elapsed());
        cursor = if v["more"] == true {
            v["cursor"].as_i64().unwrap_or(0)
        } else {
            0
        };

        let args = proposal(gen_, i);
        let t = Instant::now();
        let p = a.propose(None, args).await.map_err(msg)?;
        propose.push(t.elapsed());
        // 马上拒掉，免得撞上每个岗位 20 条的上限。
        human
            .reject(p["proposal_id"].as_str().context("没有提议 id")?, None)
            .await?;
    }

    let mut accept = Vec::new();
    for i in 0..ACCEPTS {
        let a = agent(&tcms, i)?;
        let p = a
            .propose(None, proposal(gen_, requests + i))
            .await
            .map_err(msg)?;
        let id = p["proposal_id"].as_str().context("没有提议 id")?;
        let t = Instant::now();
        human.accept(id, AcceptOptions::default()).await?;
        accept.push(t.elapsed());
        let title = p["title"].as_str().context("没有标题")?.to_owned();
        let hits = a
            .search(SearchArgs {
                query: title,
                ..SearchArgs::default()
            })
            .map_err(msg)?;
        ensure!(
            hits["hits"]
                .as_array()
                .is_some_and(|h| h.iter().any(|h| h["id"] == p["result_item_id"])),
            "批准以后搜不到"
        );
    }
    let rss_after = rss_kb(None);
    tcms.close().await?;
    Ok(Measured {
        first_open,
        reopen,
        get: percentiles(get),
        search: percentiles(search),
        read: percentiles(read),
        changes: percentiles(changes),
        propose: percentiles(propose),
        accept: percentiles(accept),
        db_bytes,
        rss_before,
        rss_open,
        rss_after,
    })
}
