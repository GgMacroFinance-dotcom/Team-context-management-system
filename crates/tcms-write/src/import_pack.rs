//! 把另一个组织的上下文合进来（`docs/spec.md` 6.7，I.P. 桌面版导入 I.P. 包用），和退回这次导入。
//!
//! 包里只有当前内容，没有 git 历史，所以不做 git 合并，按条目的 id 比：
//!
//! | 包里 | 本机 | 做什么 |
//! | --- | --- | --- |
//! | 有 | 没有 | 加上 |
//! | 有 | 一样 | 不动 |
//! | 变了 | 上次导入以后没改过 | 换成包里的 |
//! | 没变 | 改过 | 留着本机的 |
//! | 变了 | 也改过 | 留着本机的，包里的做成一条修改提议，等人审 |
//! | 有 | 归档了 | 不加回来，列出来 |
//! | 没有了 | 还在 | 不删，列出来 |
//!
//! “上次导入以后改没改过”看 [`ImportArgs::baseline`]：上次导入同一来源的包时每条的内容哈希，由调用的人存着。
//!
//! 包是不可信的输入：只写条目文件、`teams.yaml` 和 `assets/` 下的附件；条目不能取代（`supersedes`）本机自己写的
//! 或改过的条目，不然一个包就能悄悄关掉本机的规则。条目要写成一个提交，做到一半出错时什么都不留。

use std::collections::{BTreeMap, BTreeSet, HashSet};

use serde::{Deserialize, Serialize};
use tcms_core::edit::{Edit, ItemText, apply};
use tcms_core::{
    ItemId, Kind, NOT_AN_ITEM, ParsedItem, Scope, TEAMS_FILE, Teams, parse_file, redact,
    scope_of_path, valid_name,
};
use tcms_git::{ContextRepo, FileEdit, ObjectId};
use tcms_store::{Action, Identity, ItemRow, NewProposal, Store};

use crate::accept::{WriteError, bad, read_at};
use crate::asset::{ASSET_DIR, is_asset_path};
use crate::edit_item::Committer;
use crate::propose::{ContentKey, content_hash};

/// 一个来源最多攒多少条没处理的提议。导入是人发起的，比 agent 的上限宽。
const MAX_OPEN_PER_IMPORT: i64 = 2_000;

/// 要合进来的一份上下文。
#[derive(Debug, Clone, Default)]
pub struct ImportArgs {
    /// 路径（用 `/` 分隔）到内容，和上下文仓库里的一样。
    pub files: BTreeMap<String, Vec<u8>>,
    /// 上次导入同一来源的包时每条的内容哈希（[`ImportReport::baseline`]）；第一次导入是空的。
    pub baseline: BTreeMap<String, String>,
    /// 来源的 id，认得出是不是同一个来源的提议。
    pub source: String,
    /// 给人看的来源，写进提交信息和提议的理由。
    pub label: String,
    pub by: Committer,
}

/// 报告里的一条。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportItem {
    pub id: String,
    pub scope: String,
    pub kind: String,
    pub title: String,
}

/// 没照包里做的一处，和为什么。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportSkip {
    /// 文件路径，或条目的标题。
    pub what: String,
    pub why: String,
}

/// 导入做了什么（预览时：会做什么）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportReport {
    /// 导入之前的 HEAD，退回时用（[`undo_import`]）。空仓库时是空的。
    pub previous: Option<String>,
    /// 这次的提交；没有要写的文件时是空的。
    pub commit: Option<String>,
    pub added: Vec<ImportItem>,
    pub updated: Vec<ImportItem>,
    /// 和本机一样的有几条。
    pub unchanged: usize,
    /// 本机改过或归档了、包里没变的，留着本机的。
    pub kept: Vec<ImportItem>,
    /// 两边都改过的，包里的做成了提议。
    pub conflicts: Vec<ImportItem>,
    /// 上次的包里有、这次没有的，本机还留着。
    pub gone: Vec<ImportItem>,
    /// 新加的附件有几个。
    pub assets: usize,
    /// `teams.yaml` 加了内容。
    pub teams: bool,
    pub skipped: Vec<ImportSkip>,
    /// 下次导入同一来源时交回来（[`ImportArgs::baseline`]）。
    pub baseline: BTreeMap<String, String>,
}

/// 上下文仓库当前提交里能带走的内容。
#[derive(Debug, Clone, Default)]
pub struct Snapshot {
    pub commit: Option<String>,
    /// 条目文件、`teams.yaml`、`assets/` 下的附件。
    pub files: BTreeMap<String, Vec<u8>>,
    /// 仓库里有、但不带走的文件（`README.md` 之类）。
    pub left_out: Vec<String>,
}

/// 是导入、导出认的文件吗：条目文件、`teams.yaml`、`assets/` 下的附件。
fn portable(path: &str) -> bool {
    path == TEAMS_FILE || is_asset_path(path) || scope_of_path(path).is_some()
}

/// 读出当前提交的内容，不带历史。
pub fn snapshot(repo: &ContextRepo) -> Result<Snapshot, tcms_git::Error> {
    let Some(head) = repo.head()? else {
        return Ok(Snapshot::default());
    };
    let mut out = Snapshot {
        commit: Some(head.to_string()),
        ..Snapshot::default()
    };
    for (path, blob) in repo.files(head)? {
        if portable(&path) {
            out.files.insert(path, repo.read_blob(blob)?);
        } else {
            out.left_out.push(path);
        }
    }
    Ok(out)
}

impl Snapshot {
    /// 把岗位 `from` 改叫 `to`：岗位目录和 `teams.yaml` 一起改。接入方在两边用不同的岗位名时，导出前统一成它自己的，
    /// 因为包里带不走“哪个岗位对哪个”的设置。`teams.yaml` 里没写这个岗位、又给了 `team` 时补上。
    ///
    /// `to` 已经有自己的内容时报错，什么都不改：混在一起就分不清是谁的了。
    pub fn rename_role(&mut self, from: &str, to: &str, team: Option<&str>) -> Result<(), String> {
        for name in [Some(to), team].into_iter().flatten() {
            if !valid_name(name) {
                return Err(format!("名字不对：{name}"));
            }
        }
        let mut teams = match self.files.get(TEAMS_FILE) {
            Some(bytes) => Teams::parse(&String::from_utf8_lossy(bytes))?,
            None => Teams::default(),
        };
        let before = teams.clone();
        if from != to {
            let dir = |name: &str| format!("{}/", Scope::Role(name.to_owned()).dir());
            let (old, new) = (dir(from), dir(to));
            if teams.team_of_role(to).is_some() || self.files.keys().any(|p| p.starts_with(&new)) {
                return Err(format!("已经有另一个岗位叫 {to}"));
            }
            let moved: Vec<String> = self
                .files
                .keys()
                .filter(|p| p.starts_with(&old))
                .cloned()
                .collect();
            for path in moved {
                if let Some(bytes) = self.files.remove(&path) {
                    self.files
                        .insert(format!("{new}{}", &path[old.len()..]), bytes);
                }
            }
            for def in teams.teams.values_mut() {
                for role in def.roles.iter_mut().filter(|r| *r == from) {
                    to.clone_into(role);
                }
            }
        }
        if let Some(team) = team
            && teams.team_of_role(to).is_none()
        {
            teams
                .teams
                .entry(team.to_owned())
                .or_default()
                .roles
                .push(to.to_owned());
        }
        if teams != before {
            self.files
                .insert(TEAMS_FILE.to_owned(), teams.to_yaml().into_bytes());
        }
        Ok(())
    }
}

/// 算好了、还没写的一次导入。
struct Plan {
    report: ImportReport,
    edits: Vec<FileEdit>,
    proposals: Vec<NewProposal>,
}

/// 只看会做什么，什么都不写（索引会跟到 HEAD）。
pub async fn preview_import(
    repo: &ContextRepo,
    store: &Store,
    args: &ImportArgs,
) -> Result<ImportReport, WriteError> {
    let _lock = store.begin_commit().await?;
    Ok(plan(repo, store, args).await?.report)
}

/// 合进来：一个提交写完，再把两边都改过的做成提议。
///
/// 提交以后出错（索引、提议写不进库）时先退回再报错，仓库里的内容和导入前一样。
pub async fn import(
    repo: &ContextRepo,
    store: &Store,
    args: &ImportArgs,
) -> Result<ImportReport, WriteError> {
    if args.by.remote.is_some() {
        return bad("导入不和远端同步");
    }
    let lock = store.begin_commit().await?;
    let Plan {
        mut report,
        edits,
        proposals,
    } = plan(repo, store, args).await?;
    let head = repo.head()?;
    let written = async {
        if !edits.is_empty() {
            let message = format!(
                "导入：{}\n\n加 {} 条，改 {} 条\nSource: {}\nImported-by: {}\n",
                args.label.chars().take(60).collect::<String>(),
                report.added.len(),
                report.updated.len(),
                args.source,
                args.by.actor
            );
            let commit = repo.commit_on(head, &edits, &message, &args.by.author)?;
            report.commit = Some(commit.to_string());
            tcms_index::reindex(repo, store, false).await?;
        }
        let who = Identity {
            token_id: format!("import:{}", args.source),
            name: format!("导入：{}", args.label),
            role: "import".to_owned(),
            team: None,
            projects: Vec::new(),
        };
        for p in &proposals {
            crate::propose::save_row_up_to(store, &who, p, MAX_OPEN_PER_IMPORT)
                .await
                .map_err(|e| WriteError::Invalid(e.to_string()))?;
        }
        Ok::<_, WriteError>(())
    }
    .await;
    if let Err(e) = written {
        if repo.head()? != head {
            restore(repo, store, head, args).await?;
        }
        return Err(e);
    }
    let detail = serde_json::json!({
        "commit": report.commit,
        "added": report.added.len(),
        "updated": report.updated.len(),
        "conflicts": report.conflicts.len(),
    });
    lock.finish(&args.by.actor, "pack.import", &args.source, detail)
        .await?;
    Ok(report)
}

/// 退回一次导入：文件回到 `previous`（[`ImportReport::previous`]）的样子，做成一个新提交，索引跟上。
/// 只在导入刚做完、还没有别的提交时用。已经是那个样子时什么都不做。这次导入提的提议留着，等人处理。
pub async fn undo_import(
    repo: &ContextRepo,
    store: &Store,
    previous: Option<&str>,
    by: &Committer,
) -> Result<(), WriteError> {
    let previous = previous
        .map(|s| {
            s.parse::<ObjectId>()
                .map_err(|_| WriteError::Invalid(format!("提交号不对：{s}")))
        })
        .transpose()?;
    let lock = store.begin_commit().await?;
    let args = ImportArgs {
        by: by.clone(),
        ..ImportArgs::default()
    };
    restore(repo, store, previous, &args).await?;
    let detail = serde_json::json!({"previous": previous.map(|p| p.to_string())});
    lock.finish(&by.actor, "pack.undo", "", detail).await?;
    Ok(())
}

async fn restore(
    repo: &ContextRepo,
    store: &Store,
    previous: Option<ObjectId>,
    args: &ImportArgs,
) -> Result<(), WriteError> {
    repo.restore(previous, "退回导入", &args.by.author)?;
    tcms_index::reindex(repo, store, false).await?;
    Ok(())
}

fn item_of(it: &ParsedItem, id: &ItemId) -> ImportItem {
    ImportItem {
        id: id.to_string(),
        scope: it.scope.to_string(),
        kind: it.kind.to_string(),
        title: it.title.clone(),
    }
}

async fn plan(repo: &ContextRepo, store: &Store, args: &ImportArgs) -> Result<Plan, WriteError> {
    tcms_index::reindex(repo, store, false).await?;
    let head = repo.head()?;
    let local: BTreeMap<String, ItemRow> = store
        .all_items()
        .await?
        .into_iter()
        .map(|r| (r.id.clone(), r))
        .collect();
    let existing = match head {
        Some(h) => repo.files(h)?,
        None => BTreeMap::new(),
    };
    // 有的系统不分大小写：`org/A.md` 和本机的 `org/a.md` 是同一个文件，写进本机的那个。
    let folded: BTreeMap<String, &String> =
        existing.keys().map(|p| (p.to_lowercase(), p)).collect();
    let mut report = ImportReport {
        previous: head.map(|h| h.to_string()),
        baseline: args.baseline.clone(),
        ..ImportReport::default()
    };
    // 改过的文件：现在的内容，`None` 是删掉。
    let mut files: BTreeMap<String, Option<String>> = BTreeMap::new();
    let mut assets: Vec<FileEdit> = Vec::new();
    let mut proposals = Vec::new();
    let skip = |report: &mut ImportReport, what: &str, why: String| {
        report.skipped.push(ImportSkip {
            what: what.to_owned(),
            why,
        });
    };

    // 先把包里的条目都读出来：判断能不能取代时要知道包里还有谁。
    let mut parsed = Vec::new();
    let mut hashes: BTreeMap<String, String> = BTreeMap::new();
    for (path, bytes) in &args.files {
        if path == TEAMS_FILE {
            match merged_teams(repo, head, bytes)? {
                Ok(Some(text)) => {
                    files.insert(TEAMS_FILE.to_owned(), Some(text));
                    report.teams = true;
                }
                Ok(None) => {}
                Err(why) => skip(&mut report, path, why),
            }
        } else if is_asset_path(path) {
            let old = match existing.get(path) {
                Some(blob) => Some(repo.read_blob(*blob)?),
                None => None,
            };
            match old {
                Some(old) if old == *bytes => {}
                Some(_) => skip(
                    &mut report,
                    path,
                    "本机有同名、内容不一样的附件，没有换".to_owned(),
                ),
                None => {
                    report.assets += 1;
                    assets.push(FileEdit {
                        path: path.clone(),
                        content: Some(bytes.clone()),
                    });
                }
            }
        } else if scope_of_path(path).is_none() {
            let why = if path.starts_with(&format!("{ASSET_DIR}/")) {
                "附件要直接放在 assets/ 下"
            } else {
                "不是条目文件、teams.yaml 或附件"
            };
            skip(&mut report, path, why.to_owned());
        } else {
            let Ok(text) = std::str::from_utf8(bytes) else {
                skip(&mut report, path, "不是 UTF-8 文本".to_owned());
                continue;
            };
            let path = folded.get(&path.to_lowercase()).copied().unwrap_or(path);
            let p = parse_file(path, text);
            for w in p.warnings.iter().filter(|w| w.message != NOT_AN_ITEM) {
                skip(&mut report, path, w.message.clone());
            }
            // 能原样写进仓库：读出来的每一条都有 id，没有重复的。
            let mut clean = !p.items.is_empty();
            let mut items = Vec::new();
            for it in p.items {
                let Some(id) = it.id.clone() else {
                    clean = false;
                    if !it.body.is_empty() {
                        skip(
                            &mut report,
                            &it.title,
                            "没有 id，来源要先运行 tcms assign-ids".to_owned(),
                        );
                    }
                    continue;
                };
                if hashes.contains_key(id.as_str()) {
                    clean = false;
                    skip(&mut report, &it.title, format!("{id} 在包里出现了不止一次"));
                    continue;
                }
                hashes.insert(id.to_string(), it.content_hash());
                items.push((id, it));
            }
            parsed.push((path.clone(), text.to_owned(), clean, items));
        }
    }

    // 本机自己写的，或导入以后改过的：不让包里的条目取代它。
    let ours = |id: &ItemId| {
        local.get(id.as_str()).is_some_and(|row| {
            row.status == "active"
                && args.baseline.get(id.as_str()) != Some(&row.content_hash)
                && hashes.get(id.as_str()) != Some(&row.content_hash)
        })
    };

    for (path, text, clean, items) in parsed {
        let mut verbatim = clean && !existing.contains_key(&path) && !files.contains_key(&path);
        let mut todo: Vec<(ItemId, ParsedItem, Option<&ItemRow>)> = Vec::new();
        for (id, mut it) in items {
            if let Some(s) = it.supersedes.clone()
                && ours(&s)
            {
                skip(
                    &mut report,
                    &it.title,
                    format!("包里写着它取代 {s}，本机的那条是自己写的或改过，两条都留着"),
                );
                it.supersedes = None;
                verbatim = false;
            }
            let hash = it.content_hash();
            let seen = args.baseline.get(id.as_str());
            report.baseline.insert(id.to_string(), hash.clone());
            let row = local.get(id.as_str());
            let entry = item_of(&it, &id);
            match row {
                // 归档过、但没有成功导入过（导入后退回的）算没有。
                Some(row) if row.status == "archived" && seen.is_some() => {
                    report.kept.push(entry);
                    verbatim = false;
                }
                Some(row) if row.status != "archived" => {
                    verbatim = false;
                    if row.content_hash == hash {
                        report.unchanged += 1;
                    } else if seen == Some(&row.content_hash) {
                        report.updated.push(entry);
                        todo.push((id, it, Some(row)));
                    } else if seen == Some(&hash) {
                        report.kept.push(entry);
                    } else if let Some(p) = proposal(&it, row, &args.label) {
                        report.conflicts.push(entry);
                        proposals.push(p);
                    } else {
                        report.kept.push(entry);
                    }
                }
                _ => {
                    report.added.push(entry);
                    todo.push((id, it, None));
                }
            }
        }
        if verbatim {
            files.insert(path, Some(text));
            continue;
        }
        let mut after: Option<ItemId> = None;
        for (id, it, row) in todo {
            let item = ItemText::from_parsed(&it).expect("上面确认过有 id");
            let done = match row {
                Some(row) if row.scope == it.scope.to_string() => {
                    change(repo, head, &mut files, &row.path, &Edit::Replace(item))
                }
                // 换了范围：从原来的文件挪到包里的位置。
                Some(row) => change(repo, head, &mut files, &row.path, &Edit::Remove(id.clone()))
                    .and_then(|()| change(repo, head, &mut files, &path, &Edit::Append(item))),
                None => {
                    let edit = match after.take() {
                        Some(after) => Edit::InsertAfter { after, item },
                        None => Edit::Append(item),
                    };
                    change(repo, head, &mut files, &path, &edit)
                }
            };
            match done {
                Ok(()) => {
                    // 新加的几条照包里的先后排。
                    after = row.is_none().then_some(id);
                }
                // 写不进去的只跳过这一条。下次导入时再试，所以不记它的哈希。
                Err(WriteError::Edit(e)) => {
                    report.added.retain(|x| x.id != id.as_str());
                    report.updated.retain(|x| x.id != id.as_str());
                    match args.baseline.get(id.as_str()) {
                        Some(h) => report.baseline.insert(id.to_string(), h.clone()),
                        None => report.baseline.remove(id.as_str()),
                    };
                    skip(&mut report, &it.title, e.to_string());
                }
                Err(e) => return Err(e),
            }
        }
    }

    for id in args.baseline.keys().filter(|id| !hashes.contains_key(*id)) {
        if let Some(row) = local.get(id).filter(|r| r.status != "archived") {
            report.gone.push(ImportItem {
                id: row.id.clone(),
                scope: row.scope.clone(),
                kind: row.kind.clone(),
                title: row.title.clone(),
            });
        }
    }
    let mut edits: Vec<FileEdit> = files
        .into_iter()
        .map(|(path, text)| FileEdit {
            path,
            content: text.map(String::into_bytes),
        })
        .collect();
    edits.extend(assets);
    Ok(Plan {
        report,
        edits,
        proposals,
    })
}

/// 在 `files` 里（没有时从 HEAD 读）改一个文件。写不进去时 `files` 不变。
fn change(
    repo: &ContextRepo,
    head: Option<ObjectId>,
    files: &mut BTreeMap<String, Option<String>>,
    path: &str,
    edit: &Edit,
) -> Result<(), WriteError> {
    let current = match files.get(path) {
        Some(text) => text.clone(),
        None => read_at(repo, head, path)?,
    };
    let next = apply(path, current.as_deref(), edit)?;
    files.insert(path.to_owned(), next);
    Ok(())
}

/// 两边都改过的一条做成修改提议。提议改不了范围、负责人和取代关系：除了这些没有别的不同时是 `None`。
fn proposal(it: &ParsedItem, row: &ItemRow, label: &str) -> Option<NewProposal> {
    let (title, a) = redact(&it.title);
    let (body, b) = redact(&it.body);
    if row.title == title
        && row.body == body
        && row.kind == it.kind.as_str()
        && row.tags == it.tags
        && row.review_by == it.review_by
    {
        return None;
    }
    let mut reason = format!("导入“{label}”时，这一条包里的和本机的都改过，留着本机的，这是包里的");
    if row.scope != it.scope.to_string() {
        reason.push_str(&format!("（包里它在 {}）", it.scope));
    }
    let content_hash = content_hash(&ContentKey {
        action: Action::Update.as_str(),
        item_id: Some(&row.id),
        scope: row.scope.clone(),
        kind: it.kind.as_str(),
        title: &title,
        body: &body,
        tags: &it.tags,
        review_by: it.review_by.as_deref(),
    });
    Some(NewProposal {
        action: Action::Update,
        item_id: Some(row.id.clone()),
        base_revision: Some(row.revision),
        scope: row.scope.clone(),
        kind: Kind::to_string(&it.kind),
        title,
        body,
        tags: it.tags.clone(),
        review_by: it.review_by.clone(),
        reason,
        evidence: Vec::new(),
        conflicts: serde_json::json!([]),
        content_hash,
        redacted: i32::try_from(a + b).unwrap_or(i32::MAX),
        ops: None,
        seen: None,
    })
}

/// 把包里的 `teams.yaml` 合进本机的：只加团队、岗位和项目，不删不挪。没有要加的返回 `Ok(None)`，
/// 包里的读不出来返回 `Err(原因)`。
fn merged_teams(
    repo: &ContextRepo,
    head: Option<ObjectId>,
    bytes: &[u8],
) -> Result<Result<Option<String>, String>, WriteError> {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return Ok(Err("不是 UTF-8 文本".to_owned()));
    };
    let theirs = match Teams::parse(text) {
        Ok(t) => t,
        Err(e) => return Ok(Err(e)),
    };
    let current = read_at(repo, head, TEAMS_FILE)?.unwrap_or_default();
    let mut ours = match Teams::parse(&current) {
        Ok(t) => t,
        Err(e) => return Ok(Err(format!("本机的 {e}，没有合并"))),
    };
    let before = ours.clone();
    let mut taken: HashSet<String> = ours
        .teams
        .values()
        .flat_map(|d| d.roles.iter().cloned())
        .collect();
    for (team, def) in theirs.teams {
        let mine = ours.teams.entry(team).or_default();
        for role in def.roles {
            // 本机已经在别的团队的岗位不挪。
            if taken.insert(role.clone()) {
                mine.roles.push(role);
            }
        }
    }
    let known: BTreeSet<String> = ours.projects.iter().cloned().collect();
    ours.projects
        .extend(theirs.projects.into_iter().filter(|p| !known.contains(p)));
    Ok(Ok((ours != before).then(|| ours.to_yaml())))
}
