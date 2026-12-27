//! SQLite 后端自己的行为（`docs/architecture.md` 5.1）：迁移、回滚、排队、通知。不需要环境变量，总会跑。

mod common;

use std::time::Duration;

use common::{open, write};
use tcms_store::{Error, Store};

#[tokio::test]
async fn reopens_and_refuses_newer() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path()).await;
    let mut tx = store.begin_index(None).await.unwrap();
    tx.write(&[write("A", "org", 1)]).await.unwrap();
    tx.finish("c1").await.unwrap();
    drop(store);
    // 再打开：迁移不重做，内容还在。
    let store = open(dir.path()).await;
    assert_eq!(store.indexed_commit().await.unwrap().as_deref(), Some("c1"));
    assert_eq!(store.all_items().await.unwrap().len(), 1);
    drop(store);

    // 比程序新的库：不打开，一个字节都不改。
    let file = dir.path().join("newer.db");
    let conn = rusqlite::Connection::open(&file).unwrap();
    conn.execute_batch("CREATE TABLE later (x); PRAGMA user_version = 999")
        .unwrap();
    conn.close().unwrap();
    let before = std::fs::read(&file).unwrap();
    match Store::open_sqlite(&file).await {
        Err(Error::TooNew { found: 999, .. }) => {}
        other => panic!("应该拒绝：{:?}", other.err()),
    }
    assert_eq!(std::fs::read(&file).unwrap(), before);
}

#[tokio::test]
async fn dropped_index_rolls_back() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path()).await;
    let mut tx = store.begin_index(None).await.unwrap();
    tx.write(&[write("A", "org", 1)]).await.unwrap();
    // 没提交以前别人看不到，读也不用等写。
    assert!(store.all_items().await.unwrap().is_empty());
    drop(tx);
    assert!(store.all_items().await.unwrap().is_empty());
    assert_eq!(store.indexed_commit().await.unwrap(), None);
    // 写连接还能用。
    let mut tx = store.begin_index(None).await.unwrap();
    tx.write(&[write("B", "org", 1)]).await.unwrap();
    tx.finish("c1").await.unwrap();
    assert_eq!(store.all_items().await.unwrap().len(), 1);
    // 起点不对：报冲突。
    assert!(matches!(
        store.begin_index(None).await.err(),
        Some(Error::Conflict { .. })
    ));
}

#[tokio::test]
async fn commit_queue_is_shared_between_stores() {
    let dir = tempfile::tempdir().unwrap();
    // 两个各开各的，像两个进程（文件锁按打开的文件算，同一个进程里开两次也互斥）。
    let (a, b) = (open(dir.path()).await, open(dir.path()).await);
    let held = a.begin_commit().await.unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(200), b.begin_commit())
            .await
            .is_err()
    );
    // 排队的时候索引照样能写：批准的中间要更新索引。
    let mut tx = a.begin_index(None).await.unwrap();
    tx.write(&[write("A", "org", 1)]).await.unwrap();
    tx.finish("c1").await.unwrap();
    drop(held);
    tokio::time::timeout(Duration::from_secs(5), b.begin_commit())
        .await
        .expect("放开以后就轮到了")
        .unwrap();
}

#[tokio::test]
async fn listeners_hear_other_connections() {
    let dir = tempfile::tempdir().unwrap();
    // 按地址开的会看别的进程有没有写过。
    let url = format!("sqlite:{}", dir.path().display());
    let a = Store::connect(&url, "tcms").await.unwrap();
    let mut near = a.listen().await.unwrap();
    let b = Store::connect(&url, "tcms").await.unwrap();
    let mut far = b.listen().await.unwrap();
    let mut tx = a.begin_index(None).await.unwrap();
    tx.write(&[write("A", "org", 1)]).await.unwrap();
    tx.finish("c1").await.unwrap();
    for l in [&mut near, &mut far] {
        tokio::time::timeout(Duration::from_secs(10), l.recv())
            .await
            .expect("收得到")
            .unwrap();
    }
    assert_eq!(b.indexed_commit().await.unwrap().as_deref(), Some("c1"));
}
