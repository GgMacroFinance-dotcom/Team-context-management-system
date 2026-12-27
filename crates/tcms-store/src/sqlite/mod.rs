//! SQLite 后端（`docs/architecture.md` 5.1）：桌面版用，一个文件。
//!
//! - 一个写连接，写都在 `BEGIN IMMEDIATE` 里、一次一个；读走另外几个连接，WAL 模式，读写互不等。
//! - rusqlite 是同步的，每次操作放到 tokio 的阻塞线程里做，不占异步的工作线程。
//! - 变更通知走进程内的广播，提交以后才发。
//! - 批准提议、改单条要跨好几步（写 git、索引、记下结果），中间索引自己也要写库，所以这段时间不占着写事务，
//!   靠单独的提交队列锁：进程里一把互斥锁，跨进程一把文件锁。

use std::fs::{File, TryLockError};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rusqlite::types::Type;
use rusqlite::{
    Connection, ErrorCode, OpenFlags, OptionalExtension, Row, Transaction, TransactionBehavior,
    params,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::sync::{Mutex, OwnedMutexGuard, Semaphore, broadcast};

use crate::{
    ActiveItem, ChangeRow, Error, ItemRow, ItemState, ItemWrite, NOTIFY_CHANNEL, Result, Snapshot,
};

/// 取整条的 SELECT，后面接条件。列的顺序和 [`item_row`] 对应。
macro_rules! select_row {
    ($tail:expr) => {
        concat!(
            "SELECT id, scope, kind, authority, title, body, tags, owner, review_by, supersedes, ",
            "status, revision, content_hash, path, commit_id, updated_us FROM items ",
            $tail
        )
    };
}

mod collab;
mod proposals;
mod tokens;
mod uses;

pub(crate) use proposals::{SqliteCommitLock, SqliteDecision};

/// 迁移，按顺序。跑到第几个记在 `PRAGMA user_version`。
const MIGRATIONS: &[&str] = &[include_str!("../../migrations-sqlite/0001_init.sql")];
/// 这个程序认识的库是第几版（`PRAGMA user_version`）。
pub const SCHEMA_VERSION: i64 = MIGRATIONS.len() as i64;
/// 别的连接（别的进程）正在写时最多等多久。
const BUSY: Duration = Duration::from_secs(10);
/// 等写锁时多久再试一次。
const BUSY_RETRY: Duration = Duration::from_millis(1);
/// 同时最多几个读。
const READERS: usize = 4;
/// 提交队列的文件锁被别的进程拿着时，多久再试一次。
const LOCK_RETRY: Duration = Duration::from_millis(20);
/// 要看别的进程有没有写过时，多久看一次。
const WATCH: Duration = Duration::from_secs(1);

#[derive(Clone)]
pub(crate) struct SqliteStore {
    db: Arc<Db>,
}

struct Db {
    path: PathBuf,
    name: String,
    writer: Arc<Mutex<Connection>>,
    readers: Arc<Semaphore>,
    /// 闲着的读连接，用到时才开。
    idle: std::sync::Mutex<Vec<Connection>>,
    /// 本进程里排队处理提议。
    commit_queue: Arc<Mutex<()>>,
    events: broadcast::Sender<&'static str>,
    /// 订阅时也看别的进程有没有写过。
    watch: bool,
}

/// 现在（UTC 的 Unix 微秒）。
fn now_us() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_micros()).unwrap_or(i64::MAX))
}

/// 放到阻塞线程里做。
async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| Error::Task(e.to_string()))?
}

fn open_connection(path: &Path, create: bool) -> Result<Connection> {
    let mut flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    flags.set(OpenFlags::SQLITE_OPEN_CREATE, create);
    let mut conn = Connection::open_with_flags(path, flags)?;
    conn.busy_handler(Some(wait_for_lock(BUSY)))?;
    Ok(conn)
}

/// 锁被占着时 SQLite 会来问要不要再等；参数是这次等待里已经问过几次。
///
/// 不用自带的 `busy_timeout`：它越等越久，最后每 100 毫秒才试一次，另一个写连接提交后马上又开事务时，
/// 总是错过中间那一小会儿，能一直等到超时。
fn wait_for_lock(timeout: Duration) -> impl FnMut(i32) -> bool + Send + 'static {
    let mut started = Instant::now();
    move |tried| {
        if tried == 0 {
            started = Instant::now();
        }
        // 按实际过去的时间算，不按次数：睡 1 毫秒实际多久，各系统不一样。
        if started.elapsed() >= timeout {
            return false;
        }
        std::thread::sleep(BUSY_RETRY);
        true
    }
}

/// 换成 WAL 模式。几个进程同时第一次打开时，SQLite 为了避免死锁会不等锁、直接报忙，所以自己重试。
fn enable_wal(conn: &Connection) -> Result<()> {
    let started = Instant::now();
    loop {
        match conn.pragma_update_and_check(None, "journal_mode", "WAL", |_| Ok(())) {
            Err(e)
                if e.sqlite_error_code() == Some(ErrorCode::DatabaseBusy)
                    && started.elapsed() < BUSY =>
            {
                std::thread::sleep(BUSY_RETRY);
            }
            other => return Ok(other?),
        }
    }
}

fn open_writer(path: &Path) -> Result<Connection> {
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir)?;
    }
    let mut conn = open_connection(path, true)?;
    // 先看版本再动别的：比程序新的库一个字节都不改。
    check_version(&conn)?;
    enable_wal(&conn)?;
    // 提交了就落盘，和 PostgreSQL 一样：提议、审计只在这里有，断电不能丢。
    conn.pragma_update(None, "synchronous", "FULL")?;
    migrate(&mut conn)?;
    Ok(conn)
}

fn check_version(conn: &Connection) -> Result<usize> {
    let found: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    let known = i64::try_from(MIGRATIONS.len()).unwrap_or(i64::MAX);
    match usize::try_from(found) {
        Ok(v) if found <= known => Ok(v),
        _ => Err(Error::TooNew { found, known }),
    }
}

fn migrate(conn: &mut Connection) -> Result<()> {
    if check_version(conn)? == MIGRATIONS.len() {
        return Ok(());
    }
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    // 拿到写锁以后再看一次：可能别的进程刚迁移完。
    for sql in &MIGRATIONS[check_version(&tx)?..] {
        tx.execute_batch(sql)?;
    }
    tx.pragma_update(None, "user_version", MIGRATIONS.len() as i64)?;
    tx.commit()?;
    Ok(())
}

impl SqliteStore {
    pub(crate) async fn open(path: &Path, watch: bool) -> Result<Self> {
        let path = path.to_owned();
        let (path, conn) = blocking(move || {
            let conn = open_writer(&path)?;
            Ok((path, conn))
        })
        .await?;
        let name = path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        Ok(Self {
            db: Arc::new(Db {
                path,
                name,
                writer: Arc::new(Mutex::new(conn)),
                readers: Arc::new(Semaphore::new(READERS)),
                idle: Default::default(),
                commit_queue: Default::default(),
                events: broadcast::channel(16).0,
                watch,
            }),
        })
    }

    pub(crate) fn schema(&self) -> &str {
        &self.db.name
    }

    /// 删掉文件。别的克隆还开着时，类 Unix 系统上它们接着读写一个已经没有名字的文件；Windows 上删不掉，会报错。
    pub(crate) async fn drop_schema(self) -> Result<()> {
        let path = self.db.path.clone();
        drop(self);
        blocking(move || {
            std::fs::remove_file(&path)?;
            for suffix in ["-wal", "-shm", LOCK_SUFFIX] {
                match std::fs::remove_file(beside(&path, suffix)) {
                    Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
                    _ => {}
                }
            }
            Ok(())
        })
        .await
    }

    /// 在一个写事务里做。`f` 出错就回滚。
    async fn write<T: Send + 'static>(
        &self,
        f: impl FnOnce(&Transaction<'_>) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let mut conn = self.db.writer.clone().lock_owned().await;
        blocking(move || {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let out = f(&tx)?;
            tx.commit()?;
            Ok(out)
        })
        .await
    }

    /// 在一个读事务里做：几次查询看到的是同一个快照。
    async fn read<T: Send + 'static>(
        &self,
        f: impl FnOnce(&Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let permit = self
            .db
            .readers
            .clone()
            .acquire_owned()
            .await
            .map_err(|e| Error::Task(e.to_string()))?;
        let db = self.db.clone();
        blocking(move || {
            let _permit = permit;
            let idle = db.idle.lock().unwrap_or_else(|e| e.into_inner()).pop();
            let mut conn = match idle {
                Some(c) => c,
                None => {
                    let c = open_connection(&db.path, false)?;
                    c.pragma_update(None, "query_only", true)?;
                    c
                }
            };
            let tx = conn.transaction()?;
            let out = f(&tx);
            tx.finish()?;
            db.idle.lock().unwrap_or_else(|e| e.into_inner()).push(conn);
            out
        })
        .await
    }

    /// 提交以后告诉订阅的一方。没有人订阅时什么都不发生。
    fn notify(&self, channel: &'static str) {
        let _ = self.db.events.send(channel);
    }

    pub(crate) async fn listen_to(&self, channels: &[&'static str]) -> Result<SqliteListener> {
        // 先订阅再看别的进程写到哪了，中间的不会漏。
        let events = self.db.events.subscribe();
        let watch = if self.db.watch {
            let path = self.db.path.clone();
            Some(
                blocking(move || {
                    let conn = open_connection(&path, false)?;
                    let version = data_version(&conn)?;
                    Ok(Watch {
                        conn: Arc::new(std::sync::Mutex::new(conn)),
                        version,
                    })
                })
                .await?,
            )
        } else {
            None
        };
        Ok(SqliteListener {
            events,
            channels: channels.to_vec(),
            watch,
        })
    }

    /// 排进提交队列：先拿进程里的锁，再拿文件锁（别的进程也排在这里）。
    async fn lock_commit_queue(&self) -> Result<QueueLock> {
        let queue = self.db.commit_queue.clone().lock_owned().await;
        let file = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(beside(&self.db.path, LOCK_SUFFIX))?;
        loop {
            match file.try_lock() {
                Ok(()) => break,
                Err(TryLockError::WouldBlock) => tokio::time::sleep(LOCK_RETRY).await,
                Err(TryLockError::Error(e)) => return Err(e.into()),
            }
        }
        Ok(QueueLock {
            _file: file,
            _queue: queue,
        })
    }

    pub(crate) async fn indexed_commit(&self) -> Result<Option<String>> {
        self.read(indexed_commit).await
    }

    pub(crate) async fn begin_index(&self, expected_base: Option<&str>) -> Result<SqliteIndexTx> {
        let conn = self.db.writer.clone().lock_owned().await;
        let expected = expected_base.map(str::to_owned);
        let tx = blocking(move || {
            conn.execute_batch("BEGIN IMMEDIATE")?;
            let tx = OpenTx(conn);
            let found = indexed_commit(&tx.0)?;
            if found != expected {
                return Err(Error::Conflict { expected, found });
            }
            Ok(tx)
        })
        .await?;
        Ok(SqliteIndexTx {
            tx: Some(tx),
            store: self.clone(),
        })
    }

    pub(crate) async fn get_item(&self, id: &str) -> Result<Option<ItemRow>> {
        let id = id.to_owned();
        self.read(move |c| {
            Ok(c.prepare_cached(select_row!("WHERE id = ?1"))?
                .query_row([id], item_row)
                .optional()?)
        })
        .await
    }

    pub(crate) async fn get_items(&self, ids: &[String]) -> Result<Vec<ItemRow>> {
        let ids = json(ids);
        self.read(move |c| items_by_id(c, &ids)).await
    }

    pub(crate) async fn items_due(&self, today: &str, within_days: i32) -> Result<Vec<ItemRow>> {
        let today = today.to_owned();
        self.read(move |c| {
            all(
                c,
                select_row!(
                    "WHERE status = 'active' AND review_by IS NOT NULL AND review_by <= date(?1, ?2) \
                     ORDER BY review_by, scope, id"
                ),
                params![today, format!("{within_days:+} days")],
                item_row,
            )
        })
        .await
    }

    pub(crate) async fn all_items(&self) -> Result<Vec<ItemRow>> {
        self.read(|c| all(c, select_row!("ORDER BY id"), [], item_row))
            .await
    }

    pub(crate) async fn snapshot(&self) -> Result<Snapshot> {
        self.read(|c| {
            Ok(Snapshot {
                items: all(
                    c,
                    select_row!("WHERE status = 'active' ORDER BY id"),
                    [],
                    |r| {
                        Ok(ActiveItem {
                            row: item_row(r)?,
                            updated_ms: r.get::<_, i64>(15)?.div_euclid(1000),
                        })
                    },
                )?,
                cursor: latest_seq(c)?,
                commit: indexed_commit(c)?,
            })
        })
        .await
    }

    pub(crate) async fn changes_since(&self, after: i64) -> Result<Vec<ChangeRow>> {
        self.read(move |c| {
            all(
                c,
                "SELECT seq, item_id, scope, revision, change, commit_id FROM changes WHERE seq > ?1 ORDER BY seq",
                [after],
                |r| {
                    Ok(ChangeRow {
                        seq: r.get(0)?,
                        item_id: r.get(1)?,
                        scope: r.get(2)?,
                        revision: r.get(3)?,
                        change: r.get(4)?,
                        commit_id: r.get(5)?,
                    })
                },
            )
        })
        .await
    }

    pub(crate) async fn version_snapshot(
        &self,
        id: &str,
        revision: i32,
    ) -> Result<Option<serde_json::Value>> {
        let id = id.to_owned();
        self.read(move |c| {
            Ok(c.prepare_cached(
                "SELECT snapshot FROM item_versions WHERE item_id = ?1 AND revision = ?2",
            )?
            .query_row(params![id, revision], |r| from_json(r, 0))
            .optional()?)
        })
        .await
    }
}

const LOCK_SUFFIX: &str = "-commit.lock";

/// 数据库文件旁边的文件：`tcms.db` 加后缀。
fn beside(path: &Path, suffix: &str) -> PathBuf {
    let mut p = path.as_os_str().to_owned();
    p.push(suffix);
    p.into()
}

/// 提交队列的锁。先放文件锁，再放进程里的锁（按字段顺序）。
pub(crate) struct QueueLock {
    _file: File,
    _queue: OwnedMutexGuard<()>,
}

/// 开着的写事务。放掉时没提交就回滚，放在哪个线程、是不是中途取消了都一样。
struct OpenTx(OwnedMutexGuard<Connection>);

impl Drop for OpenTx {
    fn drop(&mut self) {
        if !self.0.is_autocommit()
            && let Err(e) = self.0.execute_batch("ROLLBACK")
        {
            eprintln!("回滚索引的事务失败：{e}");
        }
    }
}

/// 一次索引的事务，开着的时候别的写都等着。
pub(crate) struct SqliteIndexTx {
    /// 只在一次操作进行中时是空的；操作中途被取消以后这个事务已经回滚，不能再用。
    tx: Option<OpenTx>,
    store: SqliteStore,
}

impl SqliteIndexTx {
    async fn run<T: Send + 'static>(
        &mut self,
        f: impl FnOnce(&Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let tx = self
            .tx
            .take()
            .ok_or_else(|| Error::Task("索引的事务已经回滚".to_owned()))?;
        let (tx, out) = blocking(move || {
            let out = f(&tx.0)?;
            Ok((tx, out))
        })
        .await?;
        self.tx = Some(tx);
        Ok(out)
    }

    pub(crate) async fn states(&mut self) -> Result<Vec<ItemState>> {
        self.run(|c| {
            all(
                c,
                "SELECT id, status, revision, content_hash, path, supersedes FROM items ORDER BY id",
                [],
                |r| {
                    Ok(ItemState {
                        id: r.get(0)?,
                        status: r.get(1)?,
                        revision: r.get(2)?,
                        content_hash: r.get(3)?,
                        path: r.get(4)?,
                        supersedes: r.get(5)?,
                    })
                },
            )
        })
        .await
    }

    pub(crate) async fn rows(&mut self, ids: &[String]) -> Result<Vec<ItemRow>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let ids = json(ids);
        self.run(move |c| items_by_id(c, &ids)).await
    }

    pub(crate) async fn write(&mut self, writes: &[ItemWrite]) -> Result<()> {
        if writes.is_empty() {
            return Ok(());
        }
        let writes = writes.to_vec();
        self.run(move |c| write_items(c, &writes)).await
    }

    pub(crate) async fn finish(mut self, commit: &str) -> Result<()> {
        let commit = commit.to_owned();
        self.run(move |c| {
            c.execute(
                "INSERT INTO index_state (singleton, commit_id, indexed_us) VALUES (1, ?1, ?2)
                 ON CONFLICT (singleton) DO UPDATE SET commit_id = excluded.commit_id, indexed_us = excluded.indexed_us",
                params![commit, now_us()],
            )?;
            c.execute_batch("COMMIT")?;
            Ok(())
        })
        .await?;
        // 先放掉写连接再通知。
        self.tx = None;
        self.store.notify(NOTIFY_CHANNEL);
        Ok(())
    }
}

/// 一个事务里逐行写。语句只准备一次。
fn write_items(c: &Connection, writes: &[ItemWrite]) -> Result<()> {
    let now = now_us();
    let mut item = c.prepare_cached(
        "INSERT INTO items (id, scope, kind, authority, title, body, tags, owner, review_by, supersedes,
                            status, revision, content_hash, path, commit_id, created_us, updated_us)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?16)
         ON CONFLICT (id) DO UPDATE SET
             scope = excluded.scope, kind = excluded.kind, authority = excluded.authority,
             title = excluded.title, body = excluded.body, tags = excluded.tags, owner = excluded.owner,
             review_by = excluded.review_by, supersedes = excluded.supersedes, status = excluded.status,
             revision = excluded.revision, content_hash = excluded.content_hash, path = excluded.path,
             commit_id = excluded.commit_id, updated_us = excluded.updated_us",
    )?;
    let mut version = c.prepare_cached(
        "INSERT INTO item_versions (item_id, revision, commit_id, content_hash, snapshot, created_us)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
    )?;
    let mut change = c.prepare_cached(
        "INSERT INTO changes (item_id, scope, revision, change, commit_id, at_us)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
    )?;
    for w in writes {
        let r = &w.row;
        item.execute(params![
            r.id,
            r.scope,
            r.kind,
            r.authority,
            r.title,
            r.body,
            json(&r.tags),
            r.owner,
            r.review_by,
            r.supersedes,
            r.status,
            r.revision,
            r.content_hash,
            r.path,
            r.commit_id,
            now
        ])?;
        version.execute(params![
            r.id,
            r.revision,
            r.commit_id,
            r.content_hash,
            json(r),
            now
        ])?;
        change.execute(params![
            r.id,
            r.scope,
            r.revision,
            w.change.as_str(),
            r.commit_id,
            now
        ])?;
    }
    Ok(())
}

fn indexed_commit(c: &Connection) -> Result<Option<String>> {
    Ok(c.prepare_cached("SELECT commit_id FROM index_state")?
        .query_row([], |r| r.get(0))
        .optional()?)
}

fn latest_seq(c: &Connection) -> Result<i64> {
    Ok(
        c.prepare_cached("SELECT coalesce(max(seq), 0) FROM changes")?
            .query_row([], |r| r.get(0))?,
    )
}

/// `ids` 是 JSON 数组。
fn items_by_id(c: &Connection, ids: &str) -> Result<Vec<ItemRow>> {
    all(
        c,
        select_row!("WHERE id IN (SELECT value FROM json_each(?1)) ORDER BY id"),
        [ids],
        item_row,
    )
}

/// 查出全部行。
fn all<T>(
    c: &Connection,
    sql: &str,
    params: impl rusqlite::Params,
    row: impl FnMut(&Row<'_>) -> rusqlite::Result<T>,
) -> Result<Vec<T>> {
    Ok(c.prepare_cached(sql)?
        .query_map(params, row)?
        .collect::<rusqlite::Result<_>>()?)
}

fn item_row(r: &Row<'_>) -> rusqlite::Result<ItemRow> {
    Ok(ItemRow {
        id: r.get(0)?,
        scope: r.get(1)?,
        kind: r.get(2)?,
        authority: r.get(3)?,
        title: r.get(4)?,
        body: r.get(5)?,
        tags: from_json(r, 6)?,
        owner: r.get(7)?,
        review_by: r.get(8)?,
        supersedes: r.get(9)?,
        status: r.get(10)?,
        revision: r.get(11)?,
        content_hash: r.get(12)?,
        path: r.get(13)?,
        commit_id: r.get(14)?,
    })
}

/// 存成 JSON 文字。
fn json<T: Serialize + ?Sized>(v: &T) -> String {
    serde_json::to_string(v).expect("内存里的结构总能序列化")
}

/// 读一列 JSON 文字。
fn from_json<T: DeserializeOwned>(r: &Row<'_>, column: usize) -> rusqlite::Result<T> {
    let text = r.get_ref(column)?.as_str()?;
    serde_json::from_str(text)
        .map_err(|e| rusqlite::Error::FromSqlConversionFailure(column, Type::Text, Box::new(e)))
}

/// 读一列可以为空的 JSON 文字。
fn from_json_opt<T: DeserializeOwned>(r: &Row<'_>, column: usize) -> rusqlite::Result<Option<T>> {
    match r.get_ref(column)? {
        rusqlite::types::ValueRef::Null => Ok(None),
        _ => from_json(r, column).map(Some),
    }
}

pub(crate) struct SqliteListener {
    events: broadcast::Receiver<&'static str>,
    channels: Vec<&'static str>,
    watch: Option<Watch>,
}

/// 看别的进程有没有写过：别的连接提交过以后，`PRAGMA data_version` 会变（自己进程的写也会让它变，多查一次无妨）。
struct Watch {
    conn: Arc<std::sync::Mutex<Connection>>,
    version: i64,
}

fn data_version(conn: &Connection) -> Result<i64> {
    Ok(conn.query_row("PRAGMA data_version", [], |r| r.get(0))?)
}

impl SqliteListener {
    pub(crate) async fn recv(&mut self) -> Result<()> {
        loop {
            tokio::select! {
                event = self.events.recv() => match event {
                    Ok(c) if self.channels.contains(&c) => return Ok(()),
                    Ok(_) => {}
                    // 攒得太多，丢了几个：当作有变化。
                    Err(broadcast::error::RecvError::Lagged(_)) => return Ok(()),
                    Err(broadcast::error::RecvError::Closed) => {
                        return Err(Error::Task("数据库已经关了".to_owned()));
                    }
                },
                changed = watch(&mut self.watch) => return changed,
            }
        }
    }
}

/// 等到别的进程写过。不用看时一直等。
async fn watch(watch: &mut Option<Watch>) -> Result<()> {
    let Some(w) = watch else {
        return std::future::pending().await;
    };
    loop {
        tokio::time::sleep(WATCH).await;
        let conn = w.conn.clone();
        let now =
            blocking(move || data_version(&conn.lock().unwrap_or_else(|e| e.into_inner()))).await?;
        if now != w.version {
            w.version = now;
            return Ok(());
        }
    }
}
