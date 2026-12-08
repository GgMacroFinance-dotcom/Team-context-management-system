//! 整理提议（`docs/spec.md` 第 5 节“整理”）：一次合并、归档一个范围里的一批 `memory` 条目。
//!
//! - 两种步骤：`merge`（几条说同一件事，`keep` 那条原样留下，其余归档；提交信息和提议里写并进了哪条）和
//!   `archive`（归档一条，理由只能是 stale、done、wrong）。没有改写、新增：改写走 update，新增走 create。
//!   被并掉的不标“被取代”（`supersedes` 只能写一条），就是归档。
//! - 一条提议只管一个范围，只动这个范围里生效的 `memory`；一次最多归档这个范围里记忆的五分之一
//!   （向上取整，至少 1 条）；最多 [`MAX_TIDY_STEPS`] 步。每步记下条目的 id 和版本号。
//! - 第一版只有人发起（审核页“可以整理的”、`tcms tidy`），agent 用 `context_propose` 提不了。
//!   提议人是人（岗位空着），和人发起的晋升一样，不占 agent 的 20 条。
//! - 批准（[`crate::accept`] 遇到整理提议时走这里）：和别的批准排同一个提交队列、同一把锁；逐步查版本号，
//!   对不上的那步跳过并写明原因（单条提议是整条停下），其余照做，同一个文件里连着改，一次提交，
//!   提交信息一步一行。做到一半断了（提交了没记下）再批准时，按提交信息里的 `Proposal:` 认出来，只记下。
//!   要撤销就 revert 那个提交，标题回来以后索引按“恢复”（`restored`）记。

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use tcms_core::edit::{Edit, apply};
use tcms_core::{ItemId, Kind, Scope, redact};
use tcms_git::{ContextRepo, FileEdit};
use tcms_search::Corpus;
use tcms_store::{Action, Decision, Identity, ItemRow, NewProposal, ProposalRow, Store};

use crate::accept::{AcceptOptions, Accepted, WriteError, bad, read_at};
use crate::propose::{MAX_REASON_CHARS, ProposeError, chars, hash_of, invalid, save_row};
use crate::sync::{pull_before, push_after};

/// 一条整理提议最多几步。
pub const MAX_TIDY_STEPS: usize = 50;
/// 做到一半断了再批准时，往回最多看几个提交找这条提议的提交。
const FIND_LIMIT: usize = 1000;

/// 一个范围里有 `memories` 条记忆时，一次最多归档几条：五分之一，向上取整，至少 1 条。
pub fn max_archive(memories: usize) -> usize {
    memories.div_ceil(5).max(1)
}

/// 归档的理由。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ArchiveReason {
    /// 过时了。
    Stale,
    /// 事情做完了。
    Done,
    /// 写错了。
    Wrong,
}

impl ArchiveReason {
    pub fn as_str(self) -> &'static str {
        match self {
            ArchiveReason::Stale => "stale",
            ArchiveReason::Done => "done",
            ArchiveReason::Wrong => "wrong",
        }
    }

    /// 给人看的说法。
    pub fn word(self) -> &'static str {
        match self {
            ArchiveReason::Stale => "过时",
            ArchiveReason::Done => "做完了",
            ArchiveReason::Wrong => "写错了",
        }
    }
}

impl FromStr for ArchiveReason {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim() {
            "stale" => Ok(ArchiveReason::Stale),
            "done" => Ok(ArchiveReason::Done),
            "wrong" => Ok(ArchiveReason::Wrong),
            other => Err(format!(
                "归档的理由只能是 stale（过时）、done（做完了）、wrong（写错了）：{other}"
            )),
        }
    }
}

impl fmt::Display for ArchiveReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// 步骤里的一条：id、提议时的版本号和标题（标题给人看，批准时不用）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpItem {
    pub id: String,
    pub revision: i32,
    #[serde(default)]
    pub title: String,
}

/// 整理的一步，存在提议的 `ops` 里。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "lowercase")]
pub enum TidyOp {
    /// 几条说同一件事：`keep` 原样留下，`merge` 里的归档。
    Merge { keep: OpItem, merge: Vec<OpItem> },
    /// 归档一条。
    Archive {
        #[serde(flatten)]
        item: OpItem,
        reason: ArchiveReason,
    },
}

impl TidyOp {
    /// 这一步要归档的条目。
    pub fn archives(&self) -> &[OpItem] {
        match self {
            TidyOp::Merge { merge, .. } => merge,
            TidyOp::Archive { item, .. } => std::slice::from_ref(item),
        }
    }

    /// 这一步写到的所有条目（合并时 `keep` 在前）。
    pub fn items(&self) -> impl Iterator<Item = &OpItem> {
        let keep = match self {
            TidyOp::Merge { keep, .. } => Some(keep),
            TidyOp::Archive { .. } => None,
        };
        keep.into_iter().chain(self.archives())
    }

    /// 一句话说这一步做什么（提交信息、命令行用）。
    pub fn describe(&self) -> String {
        let one = |it: &OpItem| format!("{}「{}」", it.id, it.title);
        match self {
            TidyOp::Merge { keep, merge } => format!(
                "合并：{}并进 {}",
                merge.iter().map(one).collect::<Vec<_>>().join("、"),
                one(keep)
            ),
            TidyOp::Archive { item, reason } => format!("归档（{}）：{}", reason.word(), one(item)),
        }
    }
}

/// 存在提议里的步骤读出来。
pub fn tidy_ops(p: &ProposalRow) -> Result<Vec<TidyOp>, String> {
    let Some(ops) = &p.ops else {
        return Err(format!("{} 不是整理提议", p.id));
    };
    serde_json::from_value(ops.clone()).map_err(|e| format!("{} 的步骤读不出来：{e}", p.id))
}

/// 发起整理时写的一条：id，和人看到的版本号（不写时用现在的；写了和现在的不一样就挡下）。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StepRef {
    pub id: String,
    #[serde(default)]
    pub revision: Option<i32>,
}

impl StepRef {
    pub fn new(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            revision: None,
        }
    }
}

/// 发起整理时写的一步。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "op", rename_all = "lowercase", deny_unknown_fields)]
pub enum TidyStep {
    Merge {
        keep: StepRef,
        merge: Vec<StepRef>,
    },
    Archive {
        id: String,
        #[serde(default)]
        revision: Option<i32>,
        /// `stale`、`done`、`wrong`。
        reason: String,
    },
}

/// 发起一条整理提议。
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TidyArgs {
    /// 管哪个范围。不写时用第一步里第一条的范围。
    #[serde(default)]
    pub scope: Option<String>,
    pub steps: Vec<TidyStep>,
    /// 为什么要整理，审核的人会看到。
    pub reason: String,
}

/// 发起整理的结果。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TidyProposal {
    pub proposal_id: String,
    pub status: String,
    /// 一样的整理已经有一条在等审核，这次没有新建，返回的是那一条。
    pub duplicate: bool,
    pub scope: String,
    /// 摘要，比如“整理 role:macro 的记忆：合并 2 组、归档 3 条”。
    pub title: String,
    pub steps: Vec<TidyOp>,
    /// 批准以后一共归档几条（合并时并掉的也算）。
    pub archives: usize,
    /// 这个范围现在一次最多归档几条。
    pub max_archive: usize,
    /// 理由里抹掉了几处像密钥的东西。
    pub redacted: i32,
    pub note: String,
}

/// 摘要：`整理 role:macro 的记忆：合并 2 组、归档 3 条`。
fn title_of(scope: &str, merges: usize, archives: usize) -> String {
    let mut parts = Vec::new();
    if merges > 0 {
        parts.push(format!("合并 {merges} 组"));
    }
    if archives > 0 {
        parts.push(format!("归档 {archives} 条"));
    }
    format!("整理 {scope} 的记忆：{}", parts.join("、"))
}

/// 算重复用的内容：范围和步骤（理由不算）。
#[derive(Serialize)]
struct TidyKey<'a> {
    action: &'static str,
    scope: &'a str,
    ops: &'a [TidyOp],
}

/// 发起一条整理提议。`corpus` 是服务手上的那一份条目，`by` 是发起的人（岗位空着）。
/// 同样的整理还没处理时返回原来那条。
pub async fn propose_tidy(
    store: &Store,
    corpus: &Corpus,
    args: &TidyArgs,
    by: &Identity,
) -> Result<TidyProposal, ProposeError> {
    let reason = args.reason.trim();
    if reason.is_empty() {
        return invalid("写一句为什么要整理，审核的人要看");
    }
    if chars(reason) > MAX_REASON_CHARS {
        return invalid(format!("理由太长了，最多 {MAX_REASON_CHARS} 字"));
    }
    if args.steps.is_empty() {
        return invalid("至少要有一步：合并（merge）或归档（archive）");
    }
    if args.steps.len() > MAX_TIDY_STEPS {
        return invalid(format!(
            "一条整理提议最多 {MAX_TIDY_STEPS} 步，这次有 {} 步；分成几条提",
            args.steps.len()
        ));
    }
    let scope: Scope = match (&args.scope, args.steps.first()) {
        (Some(s), _) => s.trim().parse().map_err(ProposeError::Invalid)?,
        (None, Some(TidyStep::Merge { keep, .. })) => scope_of(corpus, &keep.id)?,
        (None, Some(TidyStep::Archive { id, .. })) => scope_of(corpus, id)?,
        (None, None) => unreachable!("上面查过不是空的"),
    };

    let mut seen = HashSet::new();
    let mut ops = Vec::with_capacity(args.steps.len());
    let (mut merges, mut archive_steps) = (0, 0);
    for step in &args.steps {
        ops.push(match step {
            TidyStep::Merge { keep, merge } => {
                if merge.is_empty() {
                    return invalid(format!(
                        "合并要写至少一条并进 {} 的（merge），只有一条不用合并",
                        keep.id
                    ));
                }
                merges += 1;
                TidyOp::Merge {
                    keep: op_item(corpus, &scope, keep, &mut seen)?,
                    merge: merge
                        .iter()
                        .map(|r| op_item(corpus, &scope, r, &mut seen))
                        .collect::<Result<_, _>>()?,
                }
            }
            TidyStep::Archive {
                id,
                revision,
                reason,
            } => {
                let reason: ArchiveReason = reason.parse().map_err(ProposeError::Invalid)?;
                archive_steps += 1;
                let r = StepRef {
                    id: id.clone(),
                    revision: *revision,
                };
                TidyOp::Archive {
                    item: op_item(corpus, &scope, &r, &mut seen)?,
                    reason,
                }
            }
        });
    }
    let archives: usize = ops.iter().map(|op| op.archives().len()).sum();
    let memories = corpus
        .items()
        .iter()
        .filter(|it| it.scope == scope && it.kind == Kind::Memory)
        .count();
    let cap = max_archive(memories);
    if archives > cap {
        return invalid(format!(
            "一次最多归档 {scope} 里记忆的五分之一：现在有 {memories} 条，最多归档 {cap} 条，这次要归档 {archives} 条；分几次提"
        ));
    }

    let (reason, redacted) = redact(reason);
    let scope_text = scope.to_string();
    let content_hash = hash_of(&TidyKey {
        action: Action::Tidy.as_str(),
        scope: &scope_text,
        ops: &ops,
    });
    let new = NewProposal {
        action: Action::Tidy,
        item_id: None,
        base_revision: None,
        scope: scope_text.clone(),
        kind: Kind::Memory.to_string(),
        title: title_of(&scope_text, merges, archive_steps),
        body: String::new(),
        tags: Vec::new(),
        review_by: None,
        reason,
        evidence: Vec::new(),
        conflicts: serde_json::json!([]),
        content_hash,
        redacted: i32::try_from(redacted).unwrap_or(i32::MAX),
        ops: Some(serde_json::to_value(&ops).expect("步骤总能序列化")),
        // 人发起的，没有 agent 手上的条目（C6）。
        seen: None,
    };
    let (row, duplicate) = save_row(store, by, &new).await?;
    let steps = tidy_ops(&row).map_err(ProposeError::Invalid)?;
    let archives = steps.iter().map(|op| op.archives().len()).sum();
    let note = if duplicate {
        "一样的整理已经有一条提议在等审核，没有再建".to_owned()
    } else {
        "已记下，等人审核；批准以后才归档".to_owned()
    };
    Ok(TidyProposal {
        proposal_id: row.id,
        status: row.status,
        duplicate,
        scope: row.scope,
        title: row.title,
        steps,
        archives,
        max_archive: cap,
        redacted: row.redacted,
        note,
    })
}

fn scope_of(corpus: &Corpus, id: &str) -> Result<Scope, ProposeError> {
    match corpus.get(id) {
        Some(it) => Ok(it.scope.clone()),
        None => invalid(format!("没有这一条，或者它已经不是生效的了：{id}")),
    }
}

/// 查一条能不能放进这条整理提议：生效的、`memory`、在这个范围里、只出现一次、版本号和人看到的一样。
fn op_item(
    corpus: &Corpus,
    scope: &Scope,
    r: &StepRef,
    seen: &mut HashSet<String>,
) -> Result<OpItem, ProposeError> {
    let id = r.id.trim();
    if !seen.insert(id.to_owned()) {
        return invalid(format!("{id} 写了不止一次：一条只能在一步里出现一次"));
    }
    let Some(it) = corpus.get(id) else {
        return invalid(format!("没有这一条，或者它已经不是生效的了：{id}"));
    };
    if it.kind != Kind::Memory {
        return invalid(format!(
            "只能整理记忆（memory）：{id} 是 {}。人写的条目在审核页、编辑器里改",
            it.kind
        ));
    }
    if &it.scope != scope {
        return invalid(format!(
            "{id} 在 {}，这条整理提议管的是 {scope}；一条只管一个范围",
            it.scope
        ));
    }
    if let Some(rev) = r.revision
        && rev != it.revision
    {
        return invalid(format!(
            "{id} 现在是第 {} 版，你看到的是第 {rev} 版；刷新以后再提",
            it.revision
        ));
    }
    Ok(OpItem {
        id: id.to_owned(),
        revision: it.revision,
        title: it.title.clone(),
    })
}

/// 一步现在的样子：批准时做还是跳过。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepResult {
    /// 第几步，从 1 数。
    pub step: usize,
    pub op: TidyOp,
    /// 做了（预览时：能做）。
    pub done: bool,
    /// 跳过的原因。
    pub reason: Option<String>,
}

/// 批准整理提议的结果：合并了几组、归档了几条、跳过几步和为什么。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TidyOutcome {
    /// 合并了几组。
    pub merged: usize,
    /// 合并时并掉（归档）了几条。
    pub merged_items: usize,
    /// 归档的步骤做了几条。
    pub archived: usize,
    /// 跳过了几步。
    pub skipped: usize,
    pub steps: Vec<StepResult>,
    /// 改了哪些文件（之前已经做过时是空的）。
    pub files: Vec<String>,
}

impl TidyOutcome {
    fn new(steps: Vec<StepResult>, files: Vec<String>) -> Self {
        let done = |s: &&StepResult| s.done;
        let merges: Vec<&StepResult> = steps
            .iter()
            .filter(done)
            .filter(|s| matches!(s.op, TidyOp::Merge { .. }))
            .collect();
        Self {
            merged: merges.len(),
            merged_items: merges.iter().map(|s| s.op.archives().len()).sum(),
            archived: steps
                .iter()
                .filter(done)
                .filter(|s| matches!(s.op, TidyOp::Archive { .. }))
                .count(),
            skipped: steps.iter().filter(|s| !s.done).count(),
            steps,
            files,
        }
    }

    /// 一句话：`合并了 2 组（并掉 3 条）、归档了 1 条；跳过 1 步：第 3 步（……）`。
    pub fn summary(&self) -> String {
        let mut parts = Vec::new();
        if self.merged > 0 {
            parts.push(format!(
                "合并了 {} 组（并掉 {} 条）",
                self.merged, self.merged_items
            ));
        }
        if self.archived > 0 {
            parts.push(format!("归档了 {} 条", self.archived));
        }
        let mut s = parts.join("、");
        if self.skipped > 0 {
            let why: Vec<String> = self
                .steps
                .iter()
                .filter(|r| !r.done)
                .map(|r| {
                    format!(
                        "第 {} 步（{}）",
                        r.step,
                        r.reason.as_deref().unwrap_or("跳过")
                    )
                })
                .collect();
            if !s.is_empty() {
                s.push('；');
            }
            s.push_str(&format!("跳过 {} 步：{}", self.skipped, why.join("；")));
        }
        s
    }
}

/// 一条条目现在还能不能照提议时的样子动；不能时说为什么。`taken` 是前面做了的步骤已经写到的条目。
fn check_item(
    it: &OpItem,
    rows: &HashMap<String, ItemRow>,
    scope: &str,
    taken: &HashSet<String>,
) -> Option<String> {
    let id = &it.id;
    if taken.contains(id) {
        return Some(format!("{id} 在前面的步骤里已经写到了"));
    }
    let Some(r) = rows.get(id) else {
        return Some(format!("{id} 已经不在了"));
    };
    match r.status.as_str() {
        "archived" => return Some(format!("{id} 已经归档了")),
        "superseded" => return Some(format!("{id} 已经被取代了")),
        _ => {}
    }
    if r.revision != it.revision {
        return Some(format!(
            "{id} 提议时是第 {} 版，现在是第 {} 版（提议之后被人改过）",
            it.revision, r.revision
        ));
    }
    if r.scope != scope {
        return Some(format!("{id} 现在在 {}，不在 {scope} 了", r.scope));
    }
    if r.kind != Kind::Memory.as_str() {
        return Some(format!("{id} 现在是 {}，不是 memory 了", r.kind));
    }
    None
}

/// 一步能不能做；不能时说为什么（第一个对不上的条目）。
fn check_step(
    op: &TidyOp,
    rows: &HashMap<String, ItemRow>,
    scope: &str,
    taken: &HashSet<String>,
) -> Option<String> {
    op.items().find_map(|it| check_item(it, rows, scope, taken))
}

/// 照现在的索引逐步看一遍：哪几步能做、哪几步会跳过和为什么（`skip` 是人要去掉的几步，从 1 数）。
fn plan(
    ops: &[TidyOp],
    rows: &HashMap<String, ItemRow>,
    scope: &str,
    skip: &[usize],
) -> Vec<StepResult> {
    let mut taken = HashSet::new();
    ops.iter()
        .enumerate()
        .map(|(i, op)| {
            let step = i + 1;
            let reason = if skip.contains(&step) {
                Some("审核的人去掉了这一步".to_owned())
            } else {
                check_step(op, rows, scope, &taken)
            };
            if reason.is_none() {
                taken.extend(op.items().map(|it| it.id.clone()));
            }
            StepResult {
                step,
                op: op.clone(),
                done: reason.is_none(),
                reason,
            }
        })
        .collect()
}

async fn rows_of(store: &Store, ops: &[TidyOp]) -> Result<HashMap<String, ItemRow>, WriteError> {
    let ids: Vec<String> = ops
        .iter()
        .flat_map(|op| op.items().map(|it| it.id.clone()))
        .collect();
    Ok(store
        .get_items(&ids)
        .await?
        .into_iter()
        .map(|r| (r.id.clone(), r))
        .collect())
}

/// 给审核的人看：照索引里现在的样子，批准时哪几步会做、哪几步会跳过和为什么。
/// `done` 为真的是现在能做的。
pub async fn tidy_preview(store: &Store, p: &ProposalRow) -> Result<Vec<StepResult>, WriteError> {
    let ops = tidy_ops(p).map_err(WriteError::Invalid)?;
    let rows = rows_of(store, &ops).await?;
    Ok(plan(&ops, &rows, &p.scope, &[]))
}

/// 批准一条整理提议（[`crate::accept`] 拿到锁、确认还是 `open` 以后交给这里）。
pub(crate) async fn accept_tidy(
    repo: &ContextRepo,
    store: &Store,
    decision: Decision,
    opts: &AcceptOptions,
) -> Result<Accepted, WriteError> {
    let p = decision.proposal.clone();
    let ops = tidy_ops(&p).map_err(WriteError::Invalid)?;
    if opts.title.is_some()
        || opts.body.is_some()
        || opts.file.is_some()
        || opts.over_revision.is_some()
    {
        return bad(
            "整理提议不能改标题、正文、文件，也不用 --over（版本号对不上的那步会跳过）；要去掉几步用 --skip",
        );
    }
    if let Some(s) = opts.skip.iter().find(|s| **s == 0 || **s > ops.len()) {
        return bad(format!(
            "没有第 {s} 步：这条整理提议有 {} 步，从 1 数",
            ops.len()
        ));
    }

    let mut report = pull_before(opts.remote.as_ref(), repo, &opts.author).await?;
    tcms_index::reindex(repo, store, false).await?;
    let head = repo.head()?;
    let rows = rows_of(store, &ops).await?;

    // 做到一半断过（提交了没记下）：要归档的条目有不生效的，就往回找提交信息里带这条提议 id 的提交。
    let some_gone = ops.iter().flat_map(TidyOp::archives).any(|it| {
        rows.get(&it.id)
            .is_none_or(|r| r.status.as_str() != "active")
    });
    if some_gone
        && let Some(h) = head
        && let Some(found) = repo.find_message(h, &format!("\nProposal: {}\n", p.id), FIND_LIMIT)?
    {
        let steps = ops
            .iter()
            .enumerate()
            .map(|(i, op)| {
                let done = op
                    .archives()
                    .iter()
                    .all(|it| rows.get(&it.id).is_some_and(|r| r.status == "archived"));
                StepResult {
                    step: i + 1,
                    op: op.clone(),
                    done,
                    reason: (!done).then(|| "之前那次批准没做这一步".to_owned()),
                }
            })
            .collect();
        let outcome = TidyOutcome::new(steps, Vec::new());
        let commit = found.to_string();
        let summary = serde_json::to_value(&outcome).expect("结果总能序列化");
        let proposal = decision
            .accept_tidy(&opts.actor, opts.note.as_deref(), &commit, summary)
            .await?;
        push_after(opts.remote.as_ref(), repo, &mut report).await;
        return Ok(Accepted {
            proposal,
            item: String::new(),
            commit,
            path: String::new(),
            already_applied: true,
            remote: report,
            tidy: Some(outcome),
        });
    }

    let steps = plan(&ops, &rows, &p.scope, &opts.skip);
    // 按文件分开，同一个文件里按步骤的先后连着删。
    let mut files: Vec<(String, Vec<ItemId>)> = Vec::new();
    for s in steps.iter().filter(|s| s.done) {
        for it in s.op.archives() {
            let row = &rows[&it.id];
            let id: ItemId = it.id.parse().map_err(WriteError::Invalid)?;
            match files.iter_mut().find(|(path, _)| *path == row.path) {
                Some((_, ids)) => ids.push(id),
                None => files.push((row.path.clone(), vec![id])),
            }
        }
    }
    if files.is_empty() {
        let why: Vec<String> = steps
            .iter()
            .map(|s| {
                format!(
                    "第 {} 步：{}",
                    s.step,
                    s.reason.as_deref().unwrap_or("跳过")
                )
            })
            .collect();
        return bad(format!(
            "每一步都做不了，这条整理提议只能拒绝（{}）",
            why.join("；")
        ));
    }
    let mut edits = Vec::with_capacity(files.len());
    for (path, ids) in &files {
        let mut text = read_at(repo, head, path)?;
        for id in ids {
            text = apply(path, text.as_deref(), &Edit::Remove(id.clone()))?;
        }
        edits.push(FileEdit {
            path: path.clone(),
            content: text.map(String::into_bytes),
        });
    }
    let outcome = TidyOutcome::new(steps, files.into_iter().map(|(p, _)| p).collect());
    let message = commit_message(&p, &outcome, &opts.actor);
    let commit = repo.commit_on(head, &edits, &message, &opts.author)?;
    tcms_index::reindex(repo, store, false).await?;
    let commit = commit.to_string();
    let summary = serde_json::to_value(&outcome).expect("结果总能序列化");
    let proposal = decision
        .accept_tidy(&opts.actor, opts.note.as_deref(), &commit, summary)
        .await?;
    push_after(opts.remote.as_ref(), repo, &mut report).await;
    Ok(Accepted {
        proposal,
        item: String::new(),
        commit,
        path: outcome.files.join("、"),
        already_applied: false,
        remote: report,
        tidy: Some(outcome),
    })
}

/// 提交信息：第一行是这次实际做了什么，一步一行（跳过的也写，写明为什么），最后是和别的批准一样的几行。
fn commit_message(p: &ProposalRow, outcome: &TidyOutcome, actor: &str) -> String {
    let first: String = title_of(&p.scope, outcome.merged, outcome.archived)
        .chars()
        .take(72)
        .collect();
    let mut m = format!("{first}\n\n{}\n\n", p.reason);
    for s in &outcome.steps {
        if s.done {
            m.push_str(&s.op.describe());
        } else {
            m.push_str(&format!(
                "跳过第 {} 步（{}）：{}",
                s.step,
                s.op.describe(),
                s.reason.as_deref().unwrap_or("")
            ));
        }
        m.push('\n');
    }
    m.push_str(&format!(
        "\nProposal: {}\nProposed-by: {} ({})\nAccepted-by: {actor}\n",
        p.id, p.proposer_name, p.proposer_token
    ));
    m
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cap_is_a_fifth_rounded_up() {
        assert_eq!(max_archive(0), 1);
        assert_eq!(max_archive(1), 1);
        assert_eq!(max_archive(5), 1);
        assert_eq!(max_archive(6), 2);
        assert_eq!(max_archive(10), 2);
        assert_eq!(max_archive(11), 3);
        assert_eq!(max_archive(250), 50);
    }

    #[test]
    fn ops_json_shape() {
        let ops = vec![
            TidyOp::Merge {
                keep: OpItem {
                    id: "ctx_a".into(),
                    revision: 2,
                    title: "A".into(),
                },
                merge: vec![OpItem {
                    id: "ctx_b".into(),
                    revision: 1,
                    title: "B".into(),
                }],
            },
            TidyOp::Archive {
                item: OpItem {
                    id: "ctx_c".into(),
                    revision: 3,
                    title: "C".into(),
                },
                reason: ArchiveReason::Stale,
            },
        ];
        let v = serde_json::to_value(&ops).unwrap();
        assert_eq!(
            v,
            serde_json::json!([
                {"op": "merge", "keep": {"id": "ctx_a", "revision": 2, "title": "A"},
                 "merge": [{"id": "ctx_b", "revision": 1, "title": "B"}]},
                {"op": "archive", "id": "ctx_c", "revision": 3, "title": "C", "reason": "stale"},
            ])
        );
        let back: Vec<TidyOp> = serde_json::from_value(v).unwrap();
        assert_eq!(back, ops);
        assert_eq!(ops[0].describe(), "合并：ctx_b「B」并进 ctx_a「A」");
        assert_eq!(ops[1].describe(), "归档（过时）：ctx_c「C」");
        assert_eq!(
            ops[0].items().map(|i| i.id.as_str()).collect::<Vec<_>>(),
            ["ctx_a", "ctx_b"]
        );
        // 发起时写的步骤：版本号可以不写，多写字段、理由不对的读不进来或挡下。
        let steps: Vec<TidyStep> = serde_json::from_value(serde_json::json!([
            {"op": "merge", "keep": {"id": "ctx_a"}, "merge": [{"id": "ctx_b", "revision": 1}]},
            {"op": "archive", "id": "ctx_c", "reason": "done"},
        ]))
        .unwrap();
        assert_eq!(
            steps[0],
            TidyStep::Merge {
                keep: StepRef::new("ctx_a"),
                merge: vec![StepRef {
                    id: "ctx_b".into(),
                    revision: Some(1)
                }],
            }
        );
        assert!(
            serde_json::from_value::<StepRef>(serde_json::json!({"id": "x", "rev": 1})).is_err()
        );
        assert!(
            serde_json::from_value::<TidyStep>(
                serde_json::json!({"op": "archive", "id": "x", "reason": "stale", "why": 1})
            )
            .is_err()
        );
        assert!(
            serde_json::from_value::<TidyStep>(serde_json::json!({"op": "rewrite", "id": "x"}))
                .is_err()
        );
        assert!("later".parse::<ArchiveReason>().is_err());
    }

    #[test]
    fn titles_and_summaries() {
        assert_eq!(
            title_of("role:macro", 2, 3),
            "整理 role:macro 的记忆：合并 2 组、归档 3 条"
        );
        assert_eq!(title_of("org", 0, 1), "整理 org 的记忆：归档 1 条");
        let item = |id: &str| OpItem {
            id: id.into(),
            revision: 1,
            title: id.into(),
        };
        let steps = vec![
            StepResult {
                step: 1,
                op: TidyOp::Merge {
                    keep: item("a"),
                    merge: vec![item("b"), item("c")],
                },
                done: true,
                reason: None,
            },
            StepResult {
                step: 2,
                op: TidyOp::Archive {
                    item: item("d"),
                    reason: ArchiveReason::Done,
                },
                done: false,
                reason: Some("d 已经归档了".into()),
            },
        ];
        let o = TidyOutcome::new(steps, vec!["role-macro/记忆.md".into()]);
        assert_eq!(
            (o.merged, o.merged_items, o.archived, o.skipped),
            (1, 2, 0, 1)
        );
        assert_eq!(
            o.summary(),
            "合并了 1 组（并掉 2 条）；跳过 1 步：第 2 步（d 已经归档了）"
        );
    }
}
