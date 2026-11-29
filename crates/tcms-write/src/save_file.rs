//! 人在编辑器里整页保存一个条目文件（`docs/editor.md` E2）：加条目、归档、排顺序、改几条，一次一个提交。
//!
//! 和改单条（[`crate::edit_item`]）排在同一个提交队列里，步骤也一样：配了远端时先拉 → 把索引带到 HEAD →
//! 看版本号 → 改文件（[`tcms_core::edit::rewrite`]）→ 提交（HEAD 没变才提交）→ 索引 → 配了远端时推上去。
//!
//! 怎么防止盖掉别人的改动：
//! - 要改、要留着、要归档的每一条都带打开时的版本号，有一条落后了就整页停下（[`WriteError::Stale`]）。
//! - 文件里现在的每一条都要写到（留着或归档）。多出打开时没有的条目（别人刚加的）就停下
//!   （[`WriteError::FileChanged`]），不会因为没写到就当成归档。
//!
//! 只挪位置不算改内容，版本号不变。类型、范围、负责人不在这里改；新加的条目可以给类型，不给时用文件开头的默认值。

use std::collections::HashMap;

use tcms_core::edit::{Block, ItemText, rewrite};
use tcms_core::{ItemId, Kind, normalize_body, normalize_title, parse_file, scope_of_path};
use tcms_git::{ContextRepo, FileEdit};
use tcms_store::Store;

use crate::accept::{WriteError, read_at};
use crate::edit_item::{Committer, ItemEdit, apply_change};
use crate::sync::{RemoteReport, pull_before, push_after};

/// 整页保存后文件里的一条，按先后排。
#[derive(Debug, Clone)]
pub enum PageItem {
    /// 文件里原有的一条：打开时的版本号，和要改的字段（都是 `None` 就是原样留着）。
    Existing {
        id: String,
        base_revision: i32,
        change: ItemEdit,
    },
    /// 新加的一条。`kind` 为空时用文件开头的默认值。
    New {
        kind: Option<String>,
        text: ItemEdit,
    },
}

/// 一次整页保存。
#[derive(Debug, Clone, Default)]
pub struct PageSave {
    /// 保存后文件里的条目，按先后排。
    pub items: Vec<PageItem>,
    /// 要归档的条目和打开时的版本号。
    pub archive: Vec<(String, i32)>,
}

/// 整页保存的结果。
#[derive(Debug, Clone)]
pub struct PageSaved {
    pub path: String,
    pub commit: String,
    /// 保存后文件里的条目和版本号，按先后排。
    pub items: Vec<(String, i32)>,
    pub added: Vec<String>,
    pub edited: Vec<String>,
    pub archived: Vec<String>,
    /// 顺序变了没有。
    pub moved: bool,
    /// 配了远端时，拉和推的结果。
    pub remote: Option<RemoteReport>,
}

fn bad<T>(m: impl Into<String>) -> Result<T, WriteError> {
    Err(WriteError::Invalid(m.into()))
}

/// 整页保存 `path`。
pub async fn save_file(
    repo: &ContextRepo,
    store: &Store,
    path: &str,
    save: &PageSave,
    by: &Committer,
) -> Result<PageSaved, WriteError> {
    if scope_of_path(path).is_none() {
        return bad(format!(
            "{path} 不是条目文件（第一层目录要是范围，扩展名 .md）"
        ));
    }
    // 先查请求本身：一条只能出现一次。
    let mut mentioned: HashMap<&str, i32> = HashMap::new();
    let existing = save.items.iter().filter_map(|it| match it {
        PageItem::Existing {
            id, base_revision, ..
        } => Some((id.as_str(), *base_revision)),
        PageItem::New { .. } => None,
    });
    for (id, rev) in existing.chain(save.archive.iter().map(|(i, r)| (i.as_str(), *r))) {
        if mentioned.insert(id, rev).is_some() {
            return bad(format!("{id} 写了不止一次"));
        }
    }

    let actor = by.actor.as_str();
    let lock = store.begin_commit().await?;
    let mut report = pull_before(by.remote.as_ref(), repo, &by.author).await?;
    tcms_index::reindex(repo, store, false).await?;
    let head = repo.head()?;
    let current = read_at(repo, head, path)?;
    let parsed = parse_file(path, current.as_deref().unwrap_or(""));
    let old: HashMap<&str, &tcms_core::ParsedItem> = parsed
        .items
        .iter()
        .filter_map(|it| Some((it.id.as_ref()?.as_str(), it)))
        .collect();

    // 写到的每一条都还在这个文件里、版本号没变。
    for (id, base) in &mentioned {
        let row = match store.get_item(id).await? {
            Some(r) if r.status == "active" && r.path == path && old.contains_key(id) => r,
            _ => return Err(WriteError::TargetGone((*id).to_owned())),
        };
        if row.revision != *base {
            return Err(WriteError::Stale {
                item: (*id).to_owned(),
                base: *base,
                current: row.revision,
            });
        }
    }
    // 文件里的每一条都写到了。
    let missed: Vec<&str> = parsed
        .items
        .iter()
        .filter_map(|it| it.id.as_ref().map(ItemId::as_str))
        .filter(|id| !mentioned.contains_key(id))
        .collect();
    if !missed.is_empty() {
        return Err(WriteError::FileChanged {
            path: path.to_owned(),
            items: missed.join("、"),
        });
    }

    let default_kind = parsed.defaults.kind.as_deref();
    let mut blocks = Vec::with_capacity(save.items.len());
    let (mut added, mut edited) = (Vec::new(), Vec::new());
    for it in &save.items {
        match it {
            PageItem::Existing { id, change, .. } => {
                let p = old[id.as_str()];
                let Some(mut text) = ItemText::from_parsed(p) else {
                    return Err(WriteError::TargetGone(id.clone()));
                };
                apply_change(&mut text, change)?;
                if text.matches(p) {
                    blocks.push(Block::Keep(text.id));
                } else {
                    edited.push(id.clone());
                    blocks.push(Block::Write(text));
                }
            }
            PageItem::New { kind, text: change } => {
                let kind: Kind = match kind.as_deref().or(default_kind) {
                    Some(k) => k.parse().map_err(WriteError::Invalid)?,
                    None => return bad("新加的条目要给类型（文件开头没有默认的 kind）"),
                };
                let mut text = ItemText {
                    id: ItemId::generate(),
                    kind,
                    title: normalize_title(change.title.as_deref().unwrap_or("")),
                    body: normalize_body(change.body.as_deref().unwrap_or("")),
                    tags: Vec::new(),
                    owner: None,
                    review_by: None,
                    supersedes: None,
                };
                // 没给标签时用文件开头的默认值，和人在 git 里新写一条一样。
                text.tags = parsed.defaults.tags.clone().unwrap_or_default();
                text.review_by = parsed.defaults.review_by.clone();
                text.owner = parsed.defaults.owner.clone();
                apply_change(&mut text, change)?;
                added.push(text.id.to_string());
                blocks.push(Block::Write(text));
            }
        }
    }
    let archived: Vec<String> = save.archive.iter().map(|(i, _)| i.clone()).collect();
    let before: Vec<&str> = parsed
        .items
        .iter()
        .filter_map(|it| it.id.as_ref().map(ItemId::as_str))
        .filter(|id| !archived.iter().any(|a| a == id))
        .collect();
    let after: Vec<&str> = save
        .items
        .iter()
        .filter_map(|it| match it {
            PageItem::Existing { id, .. } => Some(id.as_str()),
            PageItem::New { .. } => None,
        })
        .collect();
    let moved = before != after;
    if added.is_empty() && edited.is_empty() && archived.is_empty() && !moved {
        return bad("没有改动");
    }

    let content = rewrite(path, current.as_deref(), &blocks)?;
    let mut what = Vec::new();
    for (n, word) in [
        (added.len(), "加"),
        (edited.len(), "改"),
        (archived.len(), "归档"),
    ] {
        if n > 0 {
            what.push(format!("{word} {n} 条"));
        }
    }
    if moved {
        what.push("排顺序".to_owned());
    }
    let mut message = format!("人改整页：{path}（{}）", what.join("，"))
        .chars()
        .take(72)
        .collect::<String>();
    message.push_str("\n\n");
    for (word, ids) in [
        ("Added", &added),
        ("Edited", &edited),
        ("Archived", &archived),
    ] {
        for id in ids {
            message.push_str(&format!("{word}: {id}\n"));
        }
    }
    message.push_str(&format!("File: {path}\nEdited-by: {actor}\n"));
    let commit = repo.commit_on(
        head,
        &[FileEdit {
            path: path.to_owned(),
            content: content.map(String::into_bytes),
        }],
        &message,
        &by.author,
    )?;
    tcms_index::reindex(repo, store, false).await?;

    let mut items = Vec::with_capacity(blocks.len());
    for b in &blocks {
        let id = match b {
            Block::Keep(id) => id.as_str(),
            Block::Write(t) => t.id.as_str(),
        };
        let revision = store.get_item(id).await?.map_or(1, |r| r.revision);
        items.push((id.to_owned(), revision));
    }
    let commit = commit.to_string();
    let detail = serde_json::json!({
        "commit": commit, "added": added, "edited": edited, "archived": archived, "moved": moved,
    });
    lock.finish(actor, "file.edit", path, detail).await?;
    push_after(by.remote.as_ref(), repo, &mut report).await;
    Ok(PageSaved {
        path: path.to_owned(),
        commit,
        items,
        added,
        edited,
        archived,
        moved,
        remote: report,
    })
}
