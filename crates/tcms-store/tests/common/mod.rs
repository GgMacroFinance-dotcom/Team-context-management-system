//! SQLite 的几个测试共用的。

use std::path::Path;

use tcms_store::{ChangeKind, Identity, ItemRow, ItemWrite, Store};

/// 临时目录里的一个库。
pub async fn open(dir: &Path) -> Store {
    Store::open_sqlite(&dir.join("tcms.db")).await.unwrap()
}

#[allow(dead_code)] // 不是每个测试都用。
pub fn who(role: &str, team: Option<&str>, projects: &[&str]) -> Identity {
    Identity {
        token_id: "tok_test".to_owned(),
        name: "测试".to_owned(),
        role: role.to_owned(),
        team: team.map(str::to_owned),
        projects: projects.iter().map(|p| (*p).to_owned()).collect(),
    }
}

pub fn write(id: &str, scope: &str, revision: i32) -> ItemWrite {
    ItemWrite {
        row: ItemRow {
            id: id.to_owned(),
            scope: scope.to_owned(),
            kind: "fact".to_owned(),
            authority: 1,
            title: format!("标题 {id}"),
            body: format!("正文 {id} {revision}"),
            tags: Vec::new(),
            owner: None,
            review_by: None,
            supersedes: None,
            status: "active".to_owned(),
            revision,
            content_hash: format!("h{id}{revision}"),
            path: "x.md".to_owned(),
            commit_id: format!("c{revision}"),
        },
        change: if revision == 1 {
            ChangeKind::Created
        } else {
            ChangeKind::Updated
        },
    }
}
