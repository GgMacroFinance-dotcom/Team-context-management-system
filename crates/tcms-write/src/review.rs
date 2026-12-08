//! 给审核的人看的：一条提议和现在的条目差在哪里（命令行 `tcms proposals <id>` 和第 5 步的审核页共用）。
//!
//! 比的是条目“读起来”的样子：标题、类型、标签、复核日期各一行，空一行，接着正文。按行比。
//!
//! 还有“提议时 agent 手上的”（[`held_view`]）：目标条目和相近的条目，提议时 agent 手上是哪一版、现在是哪一版。

use serde::Serialize;
use similar::{ChangeTag, TextDiff};
use tcms_store::{HeldFrom, ItemRow, ProposalRow};

use crate::conflicts::Conflict;

/// 一行差异。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "op", content = "line", rename_all = "lowercase")]
pub enum DiffLine {
    Same(String),
    Removed(String),
    Added(String),
}

/// 条目读起来的样子。
pub fn item_text(
    title: &str,
    kind: &str,
    tags: &[String],
    review_by: Option<&str>,
    body: &str,
) -> String {
    let mut s = format!("标题：{title}\n类型：{kind}\n");
    if !tags.is_empty() {
        s.push_str(&format!("标签：{}\n", tags.join("、")));
    }
    if let Some(d) = review_by {
        s.push_str(&format!("复核：{d}\n"));
    }
    s.push('\n');
    s.push_str(body);
    if !body.ends_with('\n') {
        s.push('\n');
    }
    s
}

fn row_text(r: &ItemRow) -> String {
    item_text(&r.title, &r.kind, &r.tags, r.review_by.as_deref(), &r.body)
}

/// 两段文字按行比。
pub fn diff(old: &str, new: &str) -> Vec<DiffLine> {
    TextDiff::from_lines(old, new)
        .iter_all_changes()
        .map(|c| {
            let line = c.value().trim_end_matches('\n').to_owned();
            match c.tag() {
                ChangeTag::Equal => DiffLine::Same(line),
                ChangeTag::Delete => DiffLine::Removed(line),
                ChangeTag::Insert => DiffLine::Added(line),
            }
        })
        .collect()
}

/// 批准以后会变成什么样：`current` 是要改、要取代、要归档的那一条现在的样子（新建时没有）。
/// 新建全是加的；归档全是删的；修改、取代和现在的那一条比。
pub fn proposal_diff(p: &ProposalRow, current: Option<&ItemRow>) -> Vec<DiffLine> {
    let old = current.map(row_text).unwrap_or_default();
    let new = if p.action == "archive" {
        String::new()
    } else {
        item_text(&p.title, &p.kind, &p.tags, p.review_by.as_deref(), &p.body)
    };
    diff(&old, &new)
}

/// 提议时 agent 手上的目标条目和相近的条目（`docs/ade-context.md` C6）。服务在内存里记的，不是 agent 说的。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HeldView {
    /// 有没有记录。服务重启过、agent 提议之前没取过包也没读过、加这一块以前的提议，都没有记录。
    pub recorded: bool,
    /// 对话 id（MCP 请求 `_meta` 里的 `tcms/conversation`）。
    pub conversation: Option<String>,
    /// 有记录、但没带对话 id，是按令牌记的：同一个令牌同时有几个对话时可能不准。
    pub by_token: bool,
    /// 提议时手上一共几条。
    pub total: usize,
    /// 目标条目在前，相近的条目照提议里的顺序。
    pub items: Vec<HeldLine>,
}

/// 一条：提议时手上的版本、提议时的版本、现在的版本。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HeldLine {
    pub id: String,
    /// `target`（要改、取代、归档的那一条）或 `conflict`（相近的条目）。
    pub role: &'static str,
    pub title: String,
    /// 提议时 agent 手上的版本号；手上没有时为空。
    pub held: Option<i32>,
    /// 手上那一版是从哪来的（`context_get` 或 `context_read`）。
    pub from: Option<HeldFrom>,
    /// 提议时它是第几版：目标是 `base_revision`，相近的是找到它时的版本。
    pub at_proposal: Option<i32>,
    /// 现在是第几版、什么状态；条目不在索引里时为空。
    pub current: Option<i32>,
    pub status: Option<String>,
}

fn conflicts_of(p: &ProposalRow) -> Vec<Conflict> {
    serde_json::from_value(p.conflicts.clone()).unwrap_or_default()
}

/// [`held_view`] 要看哪几条：目标条目和相近的条目，目标在前，不重复。调用方按这些 id 取现在的条目。
pub fn held_ids(p: &ProposalRow) -> Vec<String> {
    let mut ids: Vec<String> = p.item_id.iter().cloned().collect();
    for c in conflicts_of(p) {
        if !ids.contains(&c.id) {
            ids.push(c.id);
        }
    }
    ids
}

/// 提议时 agent 手上的目标条目和相近的条目。`now` 是这些条目现在的样子（[`held_ids`] 取的，找不到的不用给）。
/// 人发起的提议（晋升，`proposer_role` 空着）没有这一块，返回 `None`。
pub fn held_view(p: &ProposalRow, now: &[ItemRow]) -> Option<HeldView> {
    if p.proposer_role.is_empty() {
        return None;
    }
    let current = |id: &str| now.iter().find(|r| r.id == id);
    let held = |id: &str| {
        p.seen
            .as_ref()
            .and_then(|s| s.items.iter().find(|h| h.id == id))
    };
    let line = |id: &str, role: &'static str, title: &str, at_proposal: Option<i32>| {
        let cur = current(id);
        let h = held(id);
        HeldLine {
            id: id.to_owned(),
            role,
            title: cur.map_or(title, |c| c.title.as_str()).to_owned(),
            held: h.map(|h| h.revision),
            from: h.map(|h| h.from),
            at_proposal,
            current: cur.map(|c| c.revision),
            status: cur.map(|c| c.status.clone()),
        }
    };
    let mut items = Vec::new();
    if let Some(id) = &p.item_id {
        items.push(line(id, "target", &p.title, p.base_revision));
    }
    for c in conflicts_of(p) {
        if p.item_id.as_deref() != Some(c.id.as_str()) {
            items.push(line(&c.id, "conflict", &c.title, Some(c.revision)));
        }
    }
    Some(HeldView {
        recorded: p.seen.is_some(),
        conversation: p.seen.as_ref().and_then(|s| s.conversation.clone()),
        by_token: p.seen.as_ref().is_some_and(|s| s.conversation.is_none()),
        total: p.seen.as_ref().map_or(0, |s| s.items.len()),
        items,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tcms_store::{HeldItem, ProposalSeen};

    fn proposal(seen: Option<ProposalSeen>) -> ProposalRow {
        ProposalRow {
            id: "prop_01".into(),
            action: "update".into(),
            item_id: Some("ctx_A".into()),
            base_revision: Some(2),
            scope: "role:macro".into(),
            kind: "fact".into(),
            title: "提议的标题".into(),
            body: "正文".into(),
            tags: Vec::new(),
            review_by: None,
            reason: "理由".into(),
            evidence: Vec::new(),
            conflicts: serde_json::json!([
                {"id": "ctx_B", "revision": 1, "scope": "role:macro", "kind": "fact", "title": "相近的", "similarity": 60},
                {"id": "ctx_C", "revision": 4, "scope": "role:macro", "kind": "fact", "title": "不在了的", "similarity": 50},
            ]),
            content_hash: "h".into(),
            redacted: 0,
            proposer_token: "tok_1".into(),
            proposer_name: "I.P. 宏观".into(),
            proposer_role: "macro".into(),
            status: "open".into(),
            created_at: "2026-12-08 00:00:00".into(),
            decided_at: None,
            decided_by: None,
            decision_note: None,
            result_item: None,
            result_commit: None,
            ops: None,
            seen,
        }
    }

    fn row(id: &str, revision: i32, title: &str) -> ItemRow {
        ItemRow {
            id: id.into(),
            scope: "role:macro".into(),
            kind: "fact".into(),
            authority: 2,
            title: title.into(),
            body: String::new(),
            tags: Vec::new(),
            owner: None,
            review_by: None,
            supersedes: None,
            status: "active".into(),
            revision,
            content_hash: String::new(),
            path: "role-macro/x.md".into(),
            commit_id: String::new(),
        }
    }

    #[test]
    fn held_lines() {
        let seen = ProposalSeen {
            conversation: None,
            items: vec![
                HeldItem {
                    id: "ctx_A".into(),
                    revision: 1,
                    from: HeldFrom::Get,
                },
                HeldItem {
                    id: "ctx_Z".into(),
                    revision: 1,
                    from: HeldFrom::Read,
                },
            ],
        };
        let p = proposal(Some(seen));
        assert_eq!(held_ids(&p), ["ctx_A", "ctx_B", "ctx_C"]);
        let now = [row("ctx_A", 3, "现在的标题"), row("ctx_B", 1, "相近的")];
        let v = held_view(&p, &now).unwrap();
        assert!(v.recorded && v.by_token && v.conversation.is_none());
        assert_eq!(v.total, 2);
        let brief: Vec<_> = v
            .items
            .iter()
            .map(|l| (l.id.as_str(), l.role, l.held, l.at_proposal, l.current))
            .collect();
        assert_eq!(
            brief,
            [
                ("ctx_A", "target", Some(1), Some(2), Some(3)),
                ("ctx_B", "conflict", None, Some(1), Some(1)),
                ("ctx_C", "conflict", None, Some(4), None),
            ]
        );
        assert_eq!(v.items[0].title, "现在的标题");
        assert_eq!(v.items[2].title, "不在了的");
        assert_eq!(v.items[0].from, Some(HeldFrom::Get));
        // 没有记录；人发起的没有这一块。
        let v = held_view(&proposal(None), &now).unwrap();
        assert!(!v.recorded && !v.by_token && v.items.iter().all(|l| l.held.is_none()));
        let mut human = proposal(None);
        human.proposer_role = String::new();
        assert!(held_view(&human, &now).is_none());
    }

    #[test]
    fn line_diff() {
        let old = item_text("CPI", "fact", &["数据".into()], None, "第一行\n第二行\n");
        let new = item_text(
            "CPI",
            "fact",
            &["数据".into()],
            Some("2027-01-01"),
            "第一行\n改过的第二行\n",
        );
        let d = diff(&old, &new);
        assert_eq!(
            d,
            [
                DiffLine::Same("标题：CPI".into()),
                DiffLine::Same("类型：fact".into()),
                DiffLine::Same("标签：数据".into()),
                DiffLine::Added("复核：2027-01-01".into()),
                DiffLine::Same(String::new()),
                DiffLine::Same("第一行".into()),
                DiffLine::Removed("第二行".into()),
                DiffLine::Added("改过的第二行".into()),
            ]
        );
        assert_eq!(
            serde_json::to_value(&d[3]).unwrap(),
            serde_json::json!({"op": "added", "line": "复核：2027-01-01"})
        );
        assert!(
            diff("", "a\n")
                .iter()
                .all(|l| matches!(l, DiffLine::Added(_)))
        );
    }
}
