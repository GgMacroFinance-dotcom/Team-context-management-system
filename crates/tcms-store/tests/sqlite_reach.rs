//! SQLite 没有行级安全（`docs/architecture.md` 5.1）：库这一层每个替 agent 读的接口，低权限的身份都读不到
//! 范围外的条目。和 `row_security.rs` 用同一组条目。不需要环境变量，总会跑。

mod common;

use common::{open, who, write};
use tcms_store::{Action, Identity, ItemRead, NewProposal, Store};

async fn filled(dir: &std::path::Path) -> Store {
    let store = open(dir).await;
    // 第一个提交：各个范围一条；F 先在全公司，G 先在 legal 岗位。
    let mut tx = store.begin_index(None).await.unwrap();
    tx.write(&[
        write("A", "org", 1),
        write("B", "role:macro", 1),
        write("C", "role:legal", 1),
        write("D", "team:research", 1),
        write("E", "project:q4", 1),
        write("F", "org", 1),
        write("G", "role:legal", 1),
    ])
    .await
    .unwrap();
    tx.finish("c1").await.unwrap();
    // 第二个提交：F 挪到 legal 岗位，G 挪到全公司。
    let mut tx = store.begin_index(Some("c1")).await.unwrap();
    tx.write(&[write("F", "role:legal", 2), write("G", "org", 2)])
        .await
        .unwrap();
    tx.finish("c2").await.unwrap();
    store
}

async fn read(store: &Store, who: &Identity, id: &str, revision: Option<i32>) -> Option<ItemRead> {
    store.read_as(who, id, revision).await.unwrap()
}

#[tokio::test]
async fn read_as_stays_in_scope() {
    let dir = tempfile::tempdir().unwrap();
    let store = filled(dir.path()).await;
    let macro_ = who("macro", Some("research"), &[]);
    let legal = who("legal", None, &[]);

    for id in ["A", "B", "D", "G"] {
        assert!(read(&store, &macro_, id, None).await.is_some(), "{id}");
    }
    // 看不到的和不存在的一样；明写版本号也一样。
    for id in ["C", "E", "F", "nope"] {
        for revision in [None, Some(1), Some(2)] {
            assert!(
                read(&store, &macro_, id, revision).await.is_none(),
                "{id} {revision:?}"
            );
        }
    }
    let any_project = who("macro", None, &["*"]);
    assert!(read(&store, &any_project, "E", None).await.is_some());
    assert!(read(&store, &any_project, "D", None).await.is_none());

    // 现在的这一版看得到，旧版本当时在 legal 岗位：旧版本看不到。
    let g = read(&store, &macro_, "G", Some(1)).await.unwrap();
    assert_eq!(g.current.scope, "org");
    assert!(g.version.is_none());
    // legal 自己两版都看得到。
    for id in ["F", "G"] {
        let both = read(&store, &legal, id, Some(1)).await.unwrap();
        assert_eq!(both.version.unwrap().revision, 1);
    }
}

#[tokio::test]
async fn visible_changes_stay_in_scope() {
    let dir = tempfile::tempdir().unwrap();
    let store = filled(dir.path()).await;
    let macro_ = who("macro", Some("research"), &[]);
    let ch = store.visible_changes(&macro_, 0, 100).await.unwrap();
    let seen: Vec<(&str, &str, Option<&str>)> = ch
        .changes
        .iter()
        .map(|c| (c.id.as_str(), c.scope.as_str(), c.title.as_deref()))
        .collect();
    assert_eq!(
        seen,
        [
            ("A", "org", Some("标题 A")),
            ("B", "role:macro", Some("标题 B")),
            ("D", "team:research", Some("标题 D")),
            // 那次变更在全公司，但 F 现在在 legal 岗位：不带标题。
            ("F", "org", None),
            ("G", "org", Some("标题 G")),
        ]
    );
    assert_eq!(ch.cursor, store.latest_cursor().await.unwrap());
    assert!(!ch.more);

    // 一次一条地问，走到头，看到的一样多，也走得完。
    let (mut cursor, mut got) = (0, Vec::new());
    loop {
        let page = store.visible_changes(&macro_, cursor, 1).await.unwrap();
        got.extend(page.changes.into_iter().map(|c| c.id));
        cursor = page.cursor;
        if !page.more {
            break;
        }
    }
    assert_eq!(got, ["A", "B", "D", "F", "G"]);
}

#[tokio::test]
async fn own_proposals_are_only_mine() {
    let dir = tempfile::tempdir().unwrap();
    let store = filled(dir.path()).await;
    let mut mine = who("macro", None, &[]);
    mine.token_id = "local:macro".to_owned();
    let mut other = who("legal", None, &[]);
    other.token_id = "local:legal".to_owned();
    let new = |title: &str| NewProposal {
        action: Action::Create,
        item_id: None,
        base_revision: None,
        scope: "role:legal".to_owned(),
        kind: "memory".to_owned(),
        title: title.to_owned(),
        body: "正文".to_owned(),
        tags: Vec::new(),
        review_by: None,
        reason: "理由".to_owned(),
        evidence: Vec::new(),
        conflicts: serde_json::json!([]),
        content_hash: title.to_owned(),
        redacted: 0,
        ops: None,
        seen: None,
    };
    let a = store.create_proposal(&other, &new("甲"), 20).await.unwrap();
    let id = match a {
        tcms_store::Proposed::New(row) => row.id,
        other => panic!("{other:?}"),
    };
    let ids = [id];
    assert!(
        store
            .own_proposals(&mine.token_id, &ids)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        store
            .own_proposals(&other.token_id, &ids)
            .await
            .unwrap()
            .len(),
        1
    );
}
