//! SQLite 后端自己的行为（`docs/architecture.md` 5.1）：迁移、回滚、排队、通知。不需要环境变量，总会跑。

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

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

/// 几个进程同时第一次打开同一个文件：都打得开，迁移只跑一次。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn first_opens_race_safely() {
    for _ in 0..30 {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("tcms.db");
        let opens: Vec<_> = (0..8)
            .map(|_| {
                let file = file.clone();
                tokio::spawn(async move { Store::open_sqlite(&file).await.map(drop) })
            })
            .collect();
        for open in opens {
            open.await.unwrap().unwrap();
        }
    }
}

/// 另一个写连接放开锁马上又抢，也要轮得到这边写。SQLite 自带的 `busy_timeout` 在这里会一直等到超时。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_busy_neighbour_does_not_starve_writes() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("tcms.db");
    let store = Store::open_sqlite(&file).await.unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let (locked, wait_locked) = std::sync::mpsc::channel();
    let neighbour = std::thread::spawn({
        let stop = stop.clone();
        move || {
            let other = rusqlite::Connection::open(&file).unwrap();
            other.busy_timeout(Duration::from_secs(60)).unwrap();
            other.execute_batch("BEGIN IMMEDIATE").unwrap();
            locked.send(()).unwrap();
            while !stop.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(12));
                other.execute_batch("COMMIT").unwrap();
                // 两次事务之间只空这么一小会儿，和连着写时差不多。
                let released = Instant::now();
                while released.elapsed() < Duration::from_micros(50) {
                    std::hint::spin_loop();
                }
                other.execute_batch("BEGIN IMMEDIATE").unwrap();
            }
        }
    });
    wait_locked.recv().unwrap();
    let mut results = Vec::new();
    for _ in 0..20 {
        // 只要写锁，不改内容。
        results.push(store.begin_index(None).await.map(drop));
        // 让那边把锁抢回去，下一次又要从头等。
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    // 先让那边停下再断言。
    stop.store(true, Ordering::Relaxed);
    neighbour.join().unwrap();
    assert!(results.iter().all(Result::is_ok), "{results:?}");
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
