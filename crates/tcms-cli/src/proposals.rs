//! `tcms proposals`、`tcms accept`、`tcms reject`：人处理 agent 的提议（`docs/spec.md` 第 5 节、6.2）。
//! `tcms promote`：人发起晋升，做成一条提议。`tcms tidy`、`tcms suggest-tidy`：人发起整理提议、看系统找的整理候选。

use std::io::Read;
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use clap::ValueEnum;
use serde_json::json;
use tcms_core::Scope;
use tcms_git::{ContextRepo, Remote};
use tcms_store::{HeldFrom, Identity, ItemRow, ProposalRow, Store};
use tcms_write::{
    AcceptOptions, Conflict, DiffLine, HeldView, StepRef, StepResult, TidyStep, held_ids,
    held_view, proposal_diff,
};

use crate::{actor, author};

#[derive(Clone, Copy, ValueEnum)]
pub enum Status {
    Open,
    Accepted,
    Rejected,
    All,
}

impl Status {
    fn filter(self) -> Option<&'static str> {
        match self {
            Status::Open => Some("open"),
            Status::Accepted => Some("accepted"),
            Status::Rejected => Some("rejected"),
            Status::All => None,
        }
    }
}

fn status_word(s: &str) -> &str {
    match s {
        "open" => "待审核",
        "accepted" => "已接受",
        "rejected" => "已拒绝",
        other => other,
    }
}

fn action_word(a: &str) -> &str {
    match a {
        "create" => "新建",
        "update" => "修改",
        "supersede" => "取代",
        "archive" => "归档",
        "tidy" => "整理",
        other => other,
    }
}

fn conflicts(p: &ProposalRow) -> Vec<Conflict> {
    serde_json::from_value(p.conflicts.clone()).unwrap_or_default()
}

/// 列出提议。
pub async fn list(store: &Store, status: Status, json: bool) -> Result<()> {
    let rows = store.list_proposals(status.filter()).await?;
    if json {
        println!("{}", serde_json::to_string_pretty(&rows)?);
        return Ok(());
    }
    if rows.is_empty() {
        println!(
            "{}",
            match status {
                Status::Open => "没有待审核的提议。",
                _ => "没有提议。",
            }
        );
        return Ok(());
    }
    for p in &rows {
        let target = p
            .item_id
            .as_deref()
            .map(|i| format!(" {i}"))
            .unwrap_or_default();
        let n = conflicts(p).len();
        println!(
            "{}  {}  {}{}  {} / {}  {}",
            p.id,
            status_word(&p.status),
            action_word(&p.action),
            target,
            p.scope,
            p.kind,
            p.title
        );
        println!(
            "  {}（{}）提于 {} UTC{}",
            p.proposer_name,
            p.proposer_token,
            p.created_at,
            if n > 0 {
                format!("；相近的条目 {n} 条")
            } else {
                String::new()
            }
        );
    }
    if matches!(status, Status::Open) {
        println!("看一条：tcms proposals <id>；处理：tcms accept <id> 或 tcms reject <id>");
    }
    Ok(())
}

/// 看一条提议：内容、理由、证据、相近的条目、提议时 agent 手上的，和批准以后差在哪里。
pub async fn show(store: &Store, id: &str, json: bool) -> Result<()> {
    let Some(p) = store.get_proposal(id).await? else {
        bail!("没有这条提议：{id}");
    };
    if p.action == "tidy" {
        return show_tidy(store, &p, json).await;
    }
    let current: Option<ItemRow> = match &p.item_id {
        Some(item) => store.get_item(item).await?,
        None => None,
    };
    let mut rows = Vec::new();
    for item in held_ids(&p) {
        rows.extend(store.get_item(&item).await?);
    }
    let held = held_view(&p, &rows);
    let diff = proposal_diff(&p, current.as_ref());
    let stale = match (&current, p.base_revision) {
        (Some(c), Some(base)) => c.revision != base,
        _ => false,
    };
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "proposal": p,
                "current": current,
                "stale": stale,
                "diff": diff,
                "held": held,
            }))?
        );
        return Ok(());
    }
    println!(
        "{}  {}  {}  {} / {}",
        p.id,
        status_word(&p.status),
        action_word(&p.action),
        p.scope,
        p.kind
    );
    println!(
        "提议人：{}（{}，岗位 {}），{} UTC",
        p.proposer_name, p.proposer_token, p.proposer_role, p.created_at
    );
    println!("理由：{}", p.reason);
    if !p.evidence.is_empty() {
        println!("证据：");
        for e in &p.evidence {
            println!("  - {e}");
        }
    }
    if p.redacted > 0 {
        println!("脱敏：抹掉了 {} 处像密钥的内容", p.redacted);
    }
    if let Some(item) = &p.item_id {
        match &current {
            Some(c) if c.status != "active" => println!(
                "目标：{item} 现在是{}，这条提议只能拒绝",
                if c.status == "archived" {
                    "已归档"
                } else {
                    "被取代了"
                }
            ),
            Some(c) if stale => println!(
                "目标：{item}，提议时是第 {} 版，现在是第 {} 版（提议之后被人改过，下面和现在的比；接受时要加 --over {}）",
                p.base_revision.unwrap_or_default(),
                c.revision,
                c.revision
            ),
            Some(c) => println!("目标：{item}，第 {} 版，在 {}", c.revision, c.path),
            None => println!("目标：{item} 已经不在了"),
        }
    }
    let near = conflicts(&p);
    if !near.is_empty() {
        println!("相近的条目（可能重复或矛盾）：");
        for c in &near {
            println!(
                "  {} 第 {} 版  {}（相近 {}%）",
                c.id, c.revision, c.title, c.similarity
            );
        }
    }
    if let Some(h) = &held {
        print_held(h);
    }
    match p.status.as_str() {
        "open" => {}
        _ => println!(
            "处理：{} 于 {} UTC{}{}",
            p.decided_by.as_deref().unwrap_or("-"),
            p.decided_at.as_deref().unwrap_or("-"),
            p.decision_note
                .as_deref()
                .map(|n| format!("，备注：{n}"))
                .unwrap_or_default(),
            p.result_commit
                .as_deref()
                .map(|c| format!("，提交 {c}"))
                .unwrap_or_default()
        ),
    }
    println!();
    println!(
        "{}",
        match p.action.as_str() {
            "create" => "批准以后新加这一条：",
            "archive" => "批准以后归档这一条：",
            _ => "批准以后（- 现在的，+ 提议的）：",
        }
    );
    for line in &diff {
        match line {
            DiffLine::Same(l) => println!("  {l}"),
            DiffLine::Removed(l) => println!("- {l}"),
            DiffLine::Added(l) => println!("+ {l}"),
        }
    }
    Ok(())
}

/// “提议时 agent 手上的”：服务记的，不是 agent 说的。
fn print_held(h: &HeldView) {
    if !h.recorded {
        println!(
            "提议时 agent 手上的：没有记录（服务重启过，或者提议之前没取过上下文包、没读过条目）"
        );
        return;
    }
    match &h.conversation {
        Some(c) => println!(
            "提议时 agent 手上的（服务记的，对话 {c}，一共 {} 条）：",
            h.total
        ),
        None => println!(
            "提议时 agent 手上的（服务记的，一共 {} 条；没带对话 id，按令牌记的，同一个令牌同时有几个对话时可能不准）：",
            h.total
        ),
    }
    for l in &h.items {
        let role = if l.role == "target" {
            "目标"
        } else {
            "相近"
        };
        let have = match (l.held, l.from) {
            (Some(r), Some(HeldFrom::Read)) => format!("手上第 {r} 版（context_read 读的）"),
            (Some(r), _) => format!("手上第 {r} 版"),
            (None, _) => "手上没有 ←".to_owned(),
        };
        let then = l
            .at_proposal
            .map(|r| format!("，提议时第 {r} 版"))
            .unwrap_or_default();
        let now = match (l.current, l.status.as_deref()) {
            (Some(r), Some("active") | None) => format!("，现在第 {r} 版"),
            (Some(r), Some(s)) => format!("，现在第 {r} 版（{s}）"),
            (None, _) => "，现在不在索引里".to_owned(),
        };
        let old = matches!((l.held, l.current), (Some(a), Some(b)) if a != b)
            || matches!((l.held, l.at_proposal), (Some(a), Some(b)) if a != b);
        println!(
            "  {role} {} {}：{have}{then}{now}{}",
            l.id,
            l.title,
            if old {
                " ← 手上的不是最新的"
            } else {
                ""
            }
        );
    }
}

pub struct AcceptArgs {
    pub id: String,
    pub title: Option<String>,
    pub body_file: Option<PathBuf>,
    pub file: Option<String>,
    pub over: Option<i32>,
    pub note: Option<String>,
    /// 整理提议：去掉这几步（从 1 数）。
    pub skip: Vec<usize>,
    pub json: bool,
}

/// 批准：写进 git，提交，索引。
pub async fn accept(
    repo: &ContextRepo,
    store: &Store,
    remote: Option<Remote>,
    a: AcceptArgs,
) -> Result<()> {
    let body = match &a.body_file {
        None => None,
        Some(p) if p.as_os_str() == "-" => {
            let mut s = String::new();
            std::io::stdin()
                .read_to_string(&mut s)
                .context("从标准输入读正文")?;
            Some(s)
        }
        Some(p) => Some(
            std::fs::read_to_string(p).with_context(|| format!("读正文文件 {}", p.display()))?,
        ),
    };
    let opts = AcceptOptions {
        actor: actor(),
        author: author(),
        title: a.title,
        body,
        file: a.file,
        over_revision: a.over,
        note: a.note,
        remote,
        skip: a.skip,
    };
    let done = tcms_write::accept(repo, store, &a.id, &opts).await?;
    if a.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "proposal": done.proposal,
                "item": done.item,
                "commit": done.commit,
                "path": done.path,
                "already_applied": done.already_applied,
                "remote": done.remote,
                "tidy": done.tidy,
            }))?
        );
    } else if let Some(t) = &done.tidy {
        if done.already_applied {
            println!(
                "{} 之前已经做过了（提交 {}），这次只记下接受。",
                a.id, done.commit
            );
        } else {
            println!(
                "已接受 {}：{}，提交 {}，改了 {}。",
                a.id,
                done.proposal.scope,
                done.commit,
                t.files.join("、")
            );
        }
        println!("{}。", t.summary());
        println!(
            "要撤销：git revert {}，再 tcms reindex（标题回来，索引按恢复记）。",
            done.commit
        );
    } else if done.already_applied {
        println!(
            "{} 之前已经写进去了（{}，提交 {}），这次只记下接受。",
            a.id, done.path, done.commit
        );
    } else {
        println!(
            "已接受 {}：{} {}，写进 {}，提交 {}。",
            a.id,
            action_word(&done.proposal.action),
            done.item,
            done.path,
            done.commit
        );
        println!("索引已更新；运行中的 tcms serve 收到通知后换上新索引。");
    }
    if !a.json
        && let Some(r) = &done.remote
    {
        crate::print_remote(r);
    }
    Ok(())
}

/// 人发起的提议：岗位空着，是人提的，不是哪个岗位的 agent（不占 agent 的 20 条）。
fn human() -> Identity {
    Identity {
        token_id: "cli".to_owned(),
        name: actor(),
        role: String::new(),
        team: None,
        projects: Vec::new(),
    }
}

/// 看一条整理提议：每一步；待审核时照现在的索引写明批准时哪几步会跳过、为什么。
async fn show_tidy(store: &Store, p: &ProposalRow, json: bool) -> Result<()> {
    let open = p.status == "open";
    let steps: Vec<StepResult> = if open {
        tcms_write::tidy_preview(store, p).await?
    } else {
        tcms_write::tidy_ops(p)
            .map_err(anyhow::Error::msg)?
            .into_iter()
            .enumerate()
            .map(|(i, op)| StepResult {
                step: i + 1,
                op,
                done: true,
                reason: None,
            })
            .collect()
    };
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({"proposal": p, "steps": steps}))?
        );
        return Ok(());
    }
    println!("{}  {}  整理  {}", p.id, status_word(&p.status), p.scope);
    println!("{}", p.title);
    let who = if p.proposer_role.is_empty() {
        "审核的人".to_owned()
    } else {
        format!("岗位 {}", p.proposer_role)
    };
    println!(
        "提议人：{}（{}，{who}），{} UTC",
        p.proposer_name, p.proposer_token, p.created_at
    );
    println!("理由：{}", p.reason);
    if p.redacted > 0 {
        println!("脱敏：抹掉了 {} 处像密钥的内容", p.redacted);
    }
    if !open {
        println!(
            "处理：{} 于 {} UTC{}{}",
            p.decided_by.as_deref().unwrap_or("-"),
            p.decided_at.as_deref().unwrap_or("-"),
            p.decision_note
                .as_deref()
                .map(|n| format!("，备注：{n}"))
                .unwrap_or_default(),
            p.result_commit
                .as_deref()
                .map(|c| format!("，提交 {c}（做了哪几步、跳过哪几步写在提交信息里）"))
                .unwrap_or_default()
        );
    }
    println!();
    println!(
        "{}",
        if open {
            "步骤（批准时版本号对不上的那步跳过，其余照做，一次提交）："
        } else {
            "步骤："
        }
    );
    for s in &steps {
        match &s.reason {
            Some(why) => println!("  {}. {}\n     会跳过：{why}", s.step, s.op.describe()),
            None => println!("  {}. {}", s.step, s.op.describe()),
        }
    }
    if open {
        println!();
        println!(
            "批准：tcms accept {}（--skip 2,3 去掉几步）；不要：tcms reject {}",
            p.id, p.id
        );
    }
    Ok(())
}

pub struct TidyArgs {
    pub scope: Option<String>,
    /// 每个是 `<留下的>,<并进去的>,...`。
    pub merge: Vec<String>,
    /// 每个是 `<id>:<stale|done|wrong>`。
    pub archive: Vec<String>,
    pub reason: String,
    pub json: bool,
}

/// `tcms tidy`：人发起一条整理提议（`docs/spec.md` 第 5 节“整理”），合并在前、归档在后，打印它的 id。
pub async fn tidy(store: &Store, a: TidyArgs) -> Result<()> {
    let mut steps = Vec::with_capacity(a.merge.len() + a.archive.len());
    for m in &a.merge {
        let ids: Vec<&str> = m
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        match ids.as_slice() {
            [keep, rest @ ..] if !rest.is_empty() => steps.push(TidyStep::Merge {
                keep: StepRef::new(*keep),
                merge: rest.iter().map(|id| StepRef::new(*id)).collect(),
            }),
            _ => bail!("--merge 要写 <留下的>,<并进去的>,…（至少两条）：{m}"),
        }
    }
    for x in &a.archive {
        let Some((id, why)) = x.split_once(':') else {
            bail!(
                "--archive 要写 <id>:<理由>，理由是 stale（过时）、done（做完了）、wrong（写错了）：{x}"
            );
        };
        steps.push(TidyStep::Archive {
            id: id.trim().to_owned(),
            revision: None,
            reason: why.trim().to_owned(),
        });
    }
    if steps.is_empty() {
        bail!("至少写一个 --merge 或 --archive");
    }
    let index = crate::read::load(store).await?;
    let args = tcms_write::TidyArgs {
        scope: a.scope,
        steps,
        reason: a.reason,
    };
    let p = tcms_write::propose_tidy(store, index.corpus(), &args, &human()).await?;
    if a.json {
        println!("{}", serde_json::to_string_pretty(&p)?);
    } else if p.duplicate {
        println!("一样的整理已经有一条在等审核：{}。", p.proposal_id);
    } else {
        println!(
            "已做成整理提议 {}：{}（批准以后归档 {} 条，这个范围一次最多 {} 条）。",
            p.proposal_id, p.title, p.archives, p.max_archive
        );
        for (i, op) in p.steps.iter().enumerate() {
            println!("  {}. {}", i + 1, op.describe());
        }
        println!(
            "用 tcms accept {} 批准（--skip 2,3 去掉几步），或在审核页处理。",
            p.proposal_id
        );
    }
    Ok(())
}

/// `tcms suggest-tidy`：系统找的整理候选，同一范围里相近的记忆（`docs/spec.md` 第 5 节“整理”）。只列出来，不提议。
pub async fn suggest_tidy(store: &Store, json: bool) -> Result<()> {
    let index = crate::read::load(store).await?;
    let found = tcms_write::tidy_candidates(index.corpus());
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({ "scopes": found }))?
        );
        return Ok(());
    }
    if found.is_empty() {
        println!("现在没有可以整理的记忆（同一个范围里没有相近的）。");
        return Ok(());
    }
    for s in &found {
        println!(
            "{}：{} 条记忆，一次最多归档 {} 条；{} 组相近的（“留”是建议留下的，最近改过的那条）：",
            s.scope,
            s.memories,
            s.max_archive,
            s.groups.len()
        );
        for g in &s.groups {
            println!();
            for it in &g.items {
                println!(
                    "  {} {}  第 {} 版  {}  （{}）",
                    if it.id == g.keep { "留" } else { "  " },
                    it.id,
                    it.revision,
                    it.title,
                    it.path
                );
            }
        }
        println!();
    }
    println!(
        "挑好每组留哪条：tcms tidy --merge <留下的>,<并进去的>,… [--archive <id>:stale|done|wrong] --reason \"...\"，批准以后才生效。"
    );
    Ok(())
}

/// 晋升：做成一条提议，打印它的 id。`to` 不写时提到近的那一级。
pub async fn promote(
    repo: &ContextRepo,
    store: &Store,
    id: &str,
    to: Option<&str>,
    reason: &str,
    json: bool,
) -> Result<()> {
    let index = crate::read::load(store).await?;
    let teams = match index.corpus().commit.as_deref() {
        Some(c) => tcms_write::read_teams(repo, c).map_err(anyhow::Error::msg)?,
        None => None,
    };
    let to: Scope = match to {
        Some(t) => t.parse().map_err(anyhow::Error::msg)?,
        None => {
            let Some(item) = index.corpus().get(id) else {
                bail!("没有这一条，或者它已经不是生效的了：{id}");
            };
            match tcms_write::promotion_targets(&item.scope, teams.as_ref()).first() {
                Some(s) => s.clone(),
                None => bail!("{id} 已经是全公司的了，没有更大的范围"),
            }
        }
    };
    let p = tcms_write::promote(store, &index, id, &to, reason, teams.as_ref(), &human()).await?;
    if json {
        println!("{}", serde_json::to_string_pretty(&p)?);
    } else if p.duplicate {
        println!("一样的晋升已经有一条在等审核：{}。", p.proposal_id);
    } else {
        println!(
            "已做成晋升提议 {}：{id} 提到 {to}，批准以后写成 {}。用 tcms accept {} 批准，或在审核页处理。",
            p.proposal_id, p.result_item_id, p.proposal_id
        );
    }
    Ok(())
}

/// 拒绝。
pub async fn reject(store: &Store, id: &str, note: Option<&str>) -> Result<()> {
    tcms_write::reject(store, id, &actor(), note).await?;
    println!("已拒绝 {id}。");
    Ok(())
}

/// `tcms suggest-promotions`：系统找的晋升候选（`docs/spec.md` 第 5 节）。只列出来，不提议。
pub async fn suggest_promotions(repo: &ContextRepo, store: &Store, json: bool) -> Result<()> {
    let index = crate::read::load(store).await?;
    let corpus = index.corpus();
    let teams = match corpus.commit.as_deref() {
        Some(c) => tcms_write::read_teams(repo, c).map_err(anyhow::Error::msg)?,
        None => None,
    };
    let found = tcms_write::promotion_candidates(corpus, teams.as_ref());
    let recent = store
        .recent_uses(&tcms_core::utc_today(), tcms_write::USE_WINDOW_DAYS as i32)
        .await?;
    let grouped: std::collections::HashSet<&str> = found
        .iter()
        .flat_map(|c| c.items.iter().map(|it| it.id.as_str()))
        .collect();
    let used = tcms_write::used_candidates(corpus, teams.as_ref(), &recent, &grouped);
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({ "similar": found, "used": used }))?
        );
        return Ok(());
    }
    if found.is_empty() && used.is_empty() {
        println!("现在没有可以晋升的条目。");
        return Ok(());
    }
    if !found.is_empty() {
        println!("{} 组可以晋升的条目（几个范围都写了相近的）：", found.len());
        for c in &found {
            println!();
            println!("建议提到 {}（{}）：", c.to, c.kind);
            for it in &c.items {
                println!("  {}  {}  {}", it.id, it.scope, it.title);
            }
        }
        println!();
    }
    if !used.is_empty() {
        println!(
            "{} 条用得多的（最近 {} 天用了至少 {} 次、在至少 {} 天里用过）：",
            used.len(),
            tcms_write::USE_WINDOW_DAYS,
            tcms_write::MIN_USES,
            tcms_write::MIN_USE_DAYS
        );
        println!();
        for c in &used {
            println!(
                "  {}  {}  {}  用了 {} 次（{} 天，岗位 {}），建议提到 {}",
                c.item.id,
                c.item.scope,
                c.item.title,
                c.uses,
                c.days,
                c.roles.join("、"),
                c.to
            );
        }
        println!();
    }
    println!("挑一条：tcms promote <id> --to <范围> --reason \"...\"，批准以后才生效。");
    Ok(())
}
