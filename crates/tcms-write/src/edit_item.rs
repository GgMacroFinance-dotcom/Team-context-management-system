//! 人在审核页里改单条（`docs/spec.md` 6.4）：标题、正文、类型、标签、负责人、复核日期。
//!
//! 和批准提议排在同一个提交队列里，步骤也一样：配了远端时先拉 → 把索引带到 HEAD → 看版本号有没有变 → 改文件 →
//! 提交（HEAD 没变才提交）→ 索引 → 配了远端时推上去。
//! 这是人写的修改，可以改规则、改类型；不过脱敏（人自己负责）。范围不在这里改（换范围是晋升）。

use tcms_core::edit::{Edit, ItemText, apply};
use tcms_core::{ItemId, Kind, normalize_body, normalize_title, parse_file, valid_date};
use tcms_git::{Author, ContextRepo, FileEdit, Remote};
use tcms_store::Store;

use crate::accept::{WriteError, read_at};
use crate::sync::{RemoteReport, pull_before, push_after};

/// 改成什么样。`None` 的字段不动。
#[derive(Debug, Clone, Default)]
pub struct ItemEdit {
    pub title: Option<String>,
    pub body: Option<String>,
    pub tags: Option<Vec<String>>,
    /// `Some("")` 表示去掉复核日期。
    pub review_by: Option<String>,
    /// 类型（`rule`、`fact` 等，见 [`Kind`]）。
    pub kind: Option<String>,
    /// 负责人。`Some("")` 表示不写负责人（文件开头有默认的负责人时，写成空的盖掉它）。
    pub owner: Option<String>,
}

/// 谁改的、用谁的名字提交、提交以后推到哪里。
#[derive(Debug, Clone, Default)]
pub struct Committer {
    /// 审计里记的“谁”。
    pub actor: String,
    /// git 提交者。
    pub author: Author,
    /// 上下文仓库的远端，`None` 是没配。
    pub remote: Option<Remote>,
}

/// 改完的结果。
#[derive(Debug, Clone)]
pub struct Edited {
    pub item: String,
    pub revision: i32,
    pub commit: String,
    pub path: String,
    /// 配了远端时，拉和推的结果。
    pub remote: Option<RemoteReport>,
}

/// 改一条。`base_revision` 是改的人看到的版本号，落后了（别人刚改过）就停下来。
pub async fn edit_item(
    repo: &ContextRepo,
    store: &Store,
    id: &str,
    base_revision: i32,
    change: &ItemEdit,
    by: &Committer,
) -> Result<Edited, WriteError> {
    let actor = by.actor.as_str();
    let lock = store.begin_commit().await?;
    let mut report = pull_before(by.remote.as_ref(), repo, &by.author).await?;
    tcms_index::reindex(repo, store, false).await?;
    let head = repo.head()?;
    let row = match store.get_item(id).await? {
        Some(r) if r.status == "active" => r,
        _ => return Err(WriteError::TargetGone(id.to_owned())),
    };
    if row.revision != base_revision {
        return Err(WriteError::Stale {
            item: id.to_owned(),
            base: base_revision,
            current: row.revision,
        });
    }
    let current = read_at(repo, head, &row.path)?.unwrap_or_default();
    let parsed = parse_file(&row.path, &current);
    let Some(old) = parsed
        .items
        .iter()
        .find(|it| it.id.as_ref().map(ItemId::as_str) == Some(id))
    else {
        return Err(WriteError::TargetGone(id.to_owned()));
    };
    let Some(mut text) = ItemText::from_parsed(old) else {
        return Err(WriteError::TargetGone(id.to_owned()));
    };
    apply_change(&mut text, change)?;
    if text.matches(old) {
        return Err(WriteError::Invalid("没有改动".to_owned()));
    }
    let title = text.title.clone();
    let content = apply(&row.path, Some(&current), &Edit::Replace(text))?;
    let message = format!(
        "{}\n\nItem: {id}\nEdited-by: {actor}\n",
        format!("人改：{title}")
            .chars()
            .take(72)
            .collect::<String>()
    );
    let commit = repo.commit_on(
        head,
        &[FileEdit {
            path: row.path.clone(),
            content: content.map(String::into_bytes),
        }],
        &message,
        &by.author,
    )?;
    tcms_index::reindex(repo, store, false).await?;
    let revision = store
        .get_item(id)
        .await?
        .map(|r| r.revision)
        .unwrap_or(row.revision);
    let commit = commit.to_string();
    let detail = serde_json::json!({"commit": commit, "revision": revision, "path": row.path});
    lock.finish(actor, "item.edit", id, detail).await?;
    push_after(by.remote.as_ref(), repo, &mut report).await;
    Ok(Edited {
        item: id.to_owned(),
        revision,
        commit,
        path: row.path,
        remote: report,
    })
}

/// 把 `change` 里给了的字段写进 `text`（整理标题、正文、标签，检查复核日期）。标题不能空着。
pub(crate) fn apply_change(text: &mut ItemText, change: &ItemEdit) -> Result<(), WriteError> {
    if let Some(t) = &change.title {
        text.title = normalize_title(t);
    }
    if let Some(b) = &change.body {
        text.body = normalize_body(b);
    }
    if let Some(tags) = &change.tags {
        let mut seen = std::collections::HashSet::new();
        text.tags = tags
            .iter()
            .map(|t| t.trim().to_owned())
            .filter(|t| !t.is_empty() && seen.insert(t.clone()))
            .collect();
        if text.tags.iter().any(|t| t.contains([',', '\n', '"'])) {
            return Err(WriteError::Invalid(
                "标签里不能有逗号、换行、引号".to_owned(),
            ));
        }
    }
    if let Some(d) = &change.review_by {
        let d = d.trim();
        text.review_by = match d {
            "" => None,
            d if valid_date(d) => Some(d.to_owned()),
            d => return Err(WriteError::Invalid(format!("复核日期不是 YYYY-MM-DD：{d}"))),
        };
    }
    if let Some(k) = &change.kind {
        text.kind = k.trim().parse::<Kind>().map_err(WriteError::Invalid)?;
    }
    if let Some(o) = &change.owner {
        let o = o.trim();
        if o.contains(['\n', '\r']) || o.contains("--") {
            return Err(WriteError::Invalid(
                "负责人里不能有换行、连着的两个减号".to_owned(),
            ));
        }
        text.owner = (!o.is_empty()).then(|| o.to_owned());
    }
    if text.title.is_empty() {
        return Err(WriteError::Invalid("标题不能是空的".to_owned()));
    }
    Ok(())
}
