//! 对外的 [`Store`]：两种后端同样的方法，打开时选一种，这里只管转过去。

use std::path::Path;

#[cfg(feature = "postgres")]
use crate::pg::{PgCommitLock, PgDecision, PgIndexTx, PgStore};
use crate::sqlite::{SqliteCommitLock, SqliteDecision, SqliteIndexTx, SqliteListener, SqliteStore};
use crate::{
    ChangeRow, CollabRoom, Error, Identity, ItemRead, ItemRow, ItemState, ItemUse, ItemWrite,
    NOTIFY_CHANNEL, NewProposal, NewToken, ProposalRow, ProposalState, Proposed, Result, Reviewer,
    Snapshot, TokenRow, VisibleChanges, valid_schema,
};

/// 开着的数据库。克隆的是同一个（同一组连接、同一个提交队列、同一份通知）。
#[derive(Clone)]
pub struct Store {
    backend: Backend,
}

#[derive(Clone)]
enum Backend {
    #[cfg(feature = "postgres")]
    Pg(PgStore),
    Sqlite(SqliteStore),
}

/// 两种后端各做一遍同样的事。
macro_rules! each {
    ($on:expr, $ty:ident, $x:ident => $do:expr) => {
        match $on {
            #[cfg(feature = "postgres")]
            $ty::Pg($x) => $do,
            $ty::Sqlite($x) => $do,
        }
    };
}

impl Store {
    /// 按地址连：`sqlite:<目录>` 打开目录下的 `<schema>.db`（没有就建），别的当 PostgreSQL 连接串
    /// （没有 schema 就建）。都会跑迁移。
    pub async fn connect(url: &str, schema: &str) -> Result<Self> {
        if !valid_schema(schema) {
            return Err(Error::BadSchema(schema.to_owned()));
        }
        if let Some(dir) = url.strip_prefix("sqlite:") {
            let dir = Path::new(dir.strip_prefix("//").unwrap_or(dir));
            // 命令行和服务是两个进程，各开各的：订阅时顺便看别的进程有没有写过。
            let store = SqliteStore::open(&dir.join(format!("{schema}.db")), true).await?;
            return Ok(Self {
                backend: Backend::Sqlite(store),
            });
        }
        #[cfg(feature = "postgres")]
        return Ok(Self {
            backend: Backend::Pg(PgStore::connect(url, schema).await?),
        });
        #[cfg(not(feature = "postgres"))]
        Err(Error::NoPostgres)
    }

    /// 打开一个 SQLite 文件（没有就建，连同上一级目录），跑迁移。桌面版的内核用：一个进程里只开一次，要几份就克隆，
    /// 变更通知只在这些克隆之间传。文件是更新的程序建的时报 [`Error::TooNew`]，不动它。
    pub async fn open_sqlite(file: &Path) -> Result<Self> {
        Ok(Self {
            backend: Backend::Sqlite(SqliteStore::open(file, false).await?),
        })
    }

    /// 是不是 SQLite（没有行级安全，越权读只靠代码里的过滤）。
    pub fn is_sqlite(&self) -> bool {
        matches!(self.backend, Backend::Sqlite(_))
    }

    /// PostgreSQL 的 schema 名；SQLite 是文件名去掉 `.db`。
    pub fn schema(&self) -> &str {
        each!(&self.backend, Backend, s => s.schema())
    }

    /// 给在另一个 tokio 运行时里跑的后台任务用的同一个库。PostgreSQL 的连接绑在建它的那个运行时上，
    /// 所以另开一组（最多 `max_connections` 个，要在那边调用），不再跑迁移；SQLite 的连接不绑运行时，还是原来那一组。
    pub async fn sibling(&self, max_connections: u32) -> Result<Self> {
        let _ = max_connections;
        Ok(Self {
            backend: match &self.backend {
                #[cfg(feature = "postgres")]
                Backend::Pg(s) => Backend::Pg(s.sibling(max_connections).await?),
                Backend::Sqlite(s) => Backend::Sqlite(s.clone()),
            },
        })
    }

    /// 删掉整个 schema（SQLite 是删掉文件）。测试和基准收尾用。
    pub async fn drop_schema(self) -> Result<()> {
        each!(self.backend, Backend, s => s.drop_schema().await)
    }

    /// 索引到了哪个提交。
    pub async fn indexed_commit(&self) -> Result<Option<String>> {
        each!(&self.backend, Backend, s => s.indexed_commit().await)
    }

    /// 开始一次索引：开事务，拿到索引锁，确认索引还停在 `expected_base`。
    pub async fn begin_index(&self, expected_base: Option<&str>) -> Result<IndexTx> {
        Ok(IndexTx(match &self.backend {
            #[cfg(feature = "postgres")]
            Backend::Pg(s) => IndexInner::Pg(s.begin_index(expected_base).await?),
            Backend::Sqlite(s) => IndexInner::Sqlite(s.begin_index(expected_base).await?),
        }))
    }

    pub async fn get_item(&self, id: &str) -> Result<Option<ItemRow>> {
        each!(&self.backend, Backend, s => s.get_item(id).await)
    }

    /// 一次取几条（不管状态），按 id 排。没有的不在结果里。
    pub async fn get_items(&self, ids: &[String]) -> Result<Vec<ItemRow>> {
        each!(&self.backend, Backend, s => s.get_items(ids).await)
    }

    /// 待复核的生效条目：复核日期在 `today`（YYYY-MM-DD）往后 `within_days` 天当天或之前（0 是今天以前到期的），日期早的在前。
    pub async fn items_due(&self, today: &str, within_days: i32) -> Result<Vec<ItemRow>> {
        each!(&self.backend, Backend, s => s.items_due(today, within_days).await)
    }

    /// 按 id 排序的全部条目（测试和调试用）。
    pub async fn all_items(&self) -> Result<Vec<ItemRow>> {
        each!(&self.backend, Backend, s => s.all_items().await)
    }

    /// 生效条目、变更序号和索引提交，在同一个只读事务里取，三样对得上。
    pub async fn snapshot(&self) -> Result<Snapshot> {
        each!(&self.backend, Backend, s => s.snapshot().await)
    }

    /// 序号大于 `after` 的变更，按序号排。
    pub async fn changes_since(&self, after: i64) -> Result<Vec<ChangeRow>> {
        each!(&self.backend, Backend, s => s.changes_since(after).await)
    }

    /// 某个版本的快照。
    pub async fn version_snapshot(
        &self,
        id: &str,
        revision: i32,
    ) -> Result<Option<serde_json::Value>> {
        each!(&self.backend, Backend, s => s.version_snapshot(id, revision).await)
    }

    /// 记下 `day`（`YYYY-MM-DD`，UTC）这一天每条被哪个岗位用了几次（加到已有的次数上），
    /// 顺便删掉 [`crate::KEEP_DAYS`] 天以前的。`uses` 是（条目 id，岗位，次数）。
    pub async fn add_uses(&self, day: &str, uses: &[(String, String, i32)]) -> Result<()> {
        each!(&self.backend, Backend, s => s.add_uses(day, uses).await)
    }

    /// 到 `today`（`YYYY-MM-DD`，UTC）为止的最近 `days` 天（含今天）每条用了多少次，用得多的在前。
    pub async fn recent_uses(&self, today: &str, days: i32) -> Result<Vec<ItemUse>> {
        each!(&self.backend, Backend, s => s.recent_uses(today, days).await)
    }

    /// 存一个多人同时改的房间（有就换掉）。
    pub async fn save_collab_room(&self, room: &CollabRoom) -> Result<()> {
        each!(&self.backend, Backend, s => s.save_collab_room(room).await)
    }

    pub async fn load_collab_room(&self, item_id: &str) -> Result<Option<CollabRoom>> {
        each!(&self.backend, Backend, s => s.load_collab_room(item_id).await)
    }

    /// 删掉一个房间：只删这一代的（别的服务进程刚存了新的一代就留着）。
    pub async fn delete_collab_room(&self, item_id: &str, epoch: i64) -> Result<()> {
        each!(&self.backend, Backend, s => s.delete_collab_room(item_id, epoch).await)
    }

    /// 存着没写进去的改动的条目 id。
    pub async fn collab_room_items(&self) -> Result<Vec<String>> {
        each!(&self.backend, Backend, s => s.collab_room_items().await)
    }

    /// 建一个令牌，返回 `(id, 明文)`。明文只有这一次能看到。
    pub async fn create_token(&self, t: &NewToken, actor: &str) -> Result<(String, String)> {
        each!(&self.backend, Backend, s => s.create_token(t, actor).await)
    }

    /// 给审核的人发一个令牌（登录审核页用），返回 `(id, 明文)`。
    pub async fn create_reviewer_token(
        &self,
        name: &str,
        expires_in_days: Option<i32>,
        actor: &str,
    ) -> Result<(String, String)> {
        each!(&self.backend, Backend, s => s.create_reviewer_token(name, expires_in_days, actor).await)
    }

    /// 审核页的令牌 → 审核的人。不存在、已吊销、已过期、是 agent 的令牌，都返回 `None`。
    pub async fn identify_reviewer(&self, secret: &str) -> Result<Option<Reviewer>> {
        each!(&self.backend, Backend, s => s.identify_reviewer(secret).await)
    }

    /// agent 的令牌 → 身份。不存在、已吊销、已过期、是审核的人的令牌，都返回 `None`。
    pub async fn identify(&self, secret: &str) -> Result<Option<Identity>> {
        each!(&self.backend, Backend, s => s.identify(secret).await)
    }

    pub async fn list_tokens(&self) -> Result<Vec<TokenRow>> {
        each!(&self.backend, Backend, s => s.list_tokens().await)
    }

    /// 吊销一个令牌。返回有没有吊销（不存在或早已吊销时是 `false`）。
    pub async fn revoke_token(&self, id: &str, actor: &str) -> Result<bool> {
        each!(&self.backend, Backend, s => s.revoke_token(id, actor).await)
    }

    /// 最新的变更序号和索引到的提交，一次查出来。服务看这两样有没有变来决定要不要重建检索索引：
    /// 只挪了位置、只改了条目以外的内容的提交，没有新的变更序号，提交却变了（整页保存时文件要跟着这个提交读）。
    pub async fn latest_mark(&self) -> Result<(i64, Option<String>)> {
        each!(&self.backend, Backend, s => s.latest_mark().await)
    }

    /// 当前最大的变更序号，没有变更时是 0。
    pub async fn latest_cursor(&self) -> Result<i64> {
        each!(&self.backend, Backend, s => s.latest_cursor().await)
    }

    /// `context_changes`：序号大于 `after`、这个身份能看的范围里的变更，最多 `limit` 条。
    /// 标题是条目现在的标题，条目现在的范围看不到时没有标题。
    pub async fn visible_changes(
        &self,
        who: &Identity,
        after: i64,
        limit: usize,
    ) -> Result<VisibleChanges> {
        each!(&self.backend, Backend, s => s.visible_changes(who, after, limit).await)
    }

    /// `context_read`：按这个身份能看的范围读一条，现在的这一版和要的那个版本（`revision` 不写、或者就是现在的版本号时不再查）。
    /// 看不到的和不存在的一样是 `None`。PostgreSQL 靠行级安全拦，账号是超级用户或带 BYPASSRLS 时不起作用；
    /// SQLite 在 SQL 里按范围取。调用的地方都还要自己查一遍两个版本的范围。
    pub async fn read_as(
        &self,
        who: &Identity,
        id: &str,
        revision: Option<i32>,
    ) -> Result<Option<ItemRead>> {
        each!(&self.backend, Backend, s => s.read_as(who, id, revision).await)
    }

    /// 数据库的行级安全是不是不起作用：PostgreSQL 的账号是超级用户或带 BYPASSRLS，或者是 SQLite（没有这个功能）。
    /// 是的话只剩代码里的过滤。
    pub async fn bypasses_row_security(&self) -> Result<bool> {
        match &self.backend {
            #[cfg(feature = "postgres")]
            Backend::Pg(s) => s.bypasses_row_security().await,
            Backend::Sqlite(_) => Ok(true),
        }
    }

    /// 订阅条目变更的通知（[`NOTIFY_CHANNEL`]）。
    pub async fn listen(&self) -> Result<Listener> {
        self.listen_to(&[NOTIFY_CHANNEL]).await
    }

    /// 订阅几种通知（[`NOTIFY_CHANNEL`]、[`crate::PROPOSALS_CHANNEL`]）。
    pub async fn listen_to(&self, channels: &[&'static str]) -> Result<Listener> {
        Ok(Listener(match &self.backend {
            #[cfg(feature = "postgres")]
            Backend::Pg(s) => ListenerInner::Pg(s.listen_to(channels).await?),
            Backend::Sqlite(s) => ListenerInner::Sqlite(s.listen_to(channels).await?),
        }))
    }

    /// 建一条提议。同一个身份的提议排队建，重复的、超过 `max_open` 条的不建。
    pub async fn create_proposal(
        &self,
        who: &Identity,
        p: &NewProposal,
        max_open: i64,
    ) -> Result<Proposed> {
        each!(&self.backend, Backend, s => s.create_proposal(who, p, max_open).await)
    }

    pub async fn get_proposal(&self, id: &str) -> Result<Option<ProposalRow>> {
        each!(&self.backend, Backend, s => s.get_proposal(id).await)
    }

    /// 这个身份自己提的、id 在 `ids` 里的提议现在处理到哪了，按 id 排。按主键查，不带正文；
    /// 别人提的、不存在的不返回（调用方把它们当作不存在，回答一样）。
    pub async fn own_proposals(
        &self,
        token_id: &str,
        ids: &[String],
    ) -> Result<Vec<ProposalState>> {
        each!(&self.backend, Backend, s => s.own_proposals(token_id, ids).await)
    }

    /// 按状态列（`None` 是全部），先提的在前。
    pub async fn list_proposals(&self, status: Option<&str>) -> Result<Vec<ProposalRow>> {
        each!(&self.backend, Backend, s => s.list_proposals(status).await)
    }

    /// 开始处理一条提议：拿到提交队列的锁（一个库同一时间只处理一条）。
    /// 没有这条提议时返回 `None`。拿到的 [`Decision`] 放掉（没有 accept/reject）就是什么都没做。
    pub async fn begin_decision(&self, id: &str) -> Result<Option<Decision>> {
        let inner = match &self.backend {
            #[cfg(feature = "postgres")]
            Backend::Pg(s) => s.begin_decision(id).await?.map(DecisionInner::from),
            Backend::Sqlite(s) => s.begin_decision(id).await?.map(DecisionInner::from),
        };
        Ok(inner.map(|inner| Decision {
            proposal: each!(&inner, DecisionInner, d => d.proposal.clone()),
            inner,
        }))
    }

    /// 人直接改一条（审核页里改单条）之前排进提交队列，和批准提议排在同一个队里。
    pub async fn begin_commit(&self) -> Result<CommitLock> {
        Ok(CommitLock(match &self.backend {
            #[cfg(feature = "postgres")]
            Backend::Pg(s) => CommitInner::Pg(s.begin_commit().await?),
            Backend::Sqlite(s) => CommitInner::Sqlite(s.begin_commit().await?),
        }))
    }
}

/// 一次索引的事务。`finish` 才提交；中途出错丢掉就会回滚。
pub struct IndexTx(IndexInner);

enum IndexInner {
    #[cfg(feature = "postgres")]
    Pg(PgIndexTx),
    Sqlite(SqliteIndexTx),
}

impl IndexTx {
    /// 所有条目的状态（不带正文）。
    pub async fn states(&mut self) -> Result<Vec<ItemState>> {
        each!(&mut self.0, IndexInner, t => t.states().await)
    }

    /// 取几条的完整内容。
    pub async fn rows(&mut self, ids: &[String]) -> Result<Vec<ItemRow>> {
        each!(&mut self.0, IndexInner, t => t.rows(ids).await)
    }

    /// 写入一批新版本：更新 `items`，记 `item_versions` 和 `changes`。按给定顺序记变更序号。
    pub async fn write(&mut self, writes: &[ItemWrite]) -> Result<()> {
        each!(&mut self.0, IndexInner, t => t.write(writes).await)
    }

    /// 记下索引到的提交，提交事务，发通知。没有变更（只挪了位置、只改了条目以外的内容）也发：
    /// 服务要跟着新的提交读文件（`GET /api/files`）。
    pub async fn finish(self, commit: &str) -> Result<()> {
        each!(self.0, IndexInner, t => t.finish(commit).await)
    }
}

/// 拿着提交队列的锁。放掉（没有 finish）就是什么都没做。
pub struct CommitLock(CommitInner);

enum CommitInner {
    #[cfg(feature = "postgres")]
    Pg(PgCommitLock),
    Sqlite(SqliteCommitLock),
}

impl CommitLock {
    /// 记进审计，放掉锁。
    pub async fn finish(
        self,
        actor: &str,
        action: &str,
        target: &str,
        detail: serde_json::Value,
    ) -> Result<()> {
        each!(self.0, CommitInner, l => l.finish(actor, action, target, detail).await)
    }
}

/// 正在处理的一条提议，拿着提交队列的锁。
pub struct Decision {
    pub proposal: ProposalRow,
    inner: DecisionInner,
}

enum DecisionInner {
    #[cfg(feature = "postgres")]
    Pg(PgDecision),
    Sqlite(SqliteDecision),
}

#[cfg(feature = "postgres")]
impl From<PgDecision> for DecisionInner {
    fn from(d: PgDecision) -> Self {
        Self::Pg(d)
    }
}

impl From<SqliteDecision> for DecisionInner {
    fn from(d: SqliteDecision) -> Self {
        Self::Sqlite(d)
    }
}

impl Decision {
    /// 记下接受了：写成了 `item`，提交 `commit`。
    pub async fn accept(
        self,
        actor: &str,
        note: Option<&str>,
        item: &str,
        commit: &str,
    ) -> Result<ProposalRow> {
        each!(self.inner, DecisionInner, d => d.accept(actor, note, item, commit).await)
    }

    /// 记下整理提议接受了：提交 `commit`，`summary` 是做了哪几步、跳过哪几步和为什么（记进审计）。
    /// 整理不写成某一条，`result_item` 空着。
    pub async fn accept_tidy(
        self,
        actor: &str,
        note: Option<&str>,
        commit: &str,
        summary: serde_json::Value,
    ) -> Result<ProposalRow> {
        each!(self.inner, DecisionInner, d => d.accept_tidy(actor, note, commit, summary).await)
    }

    /// 记下拒绝了。
    pub async fn reject(self, actor: &str, note: Option<&str>) -> Result<()> {
        each!(self.inner, DecisionInner, d => d.reject(actor, note).await)
    }
}

/// 订阅着的通知。只说“变了”，变了什么自己查。
pub struct Listener(ListenerInner);

enum ListenerInner {
    #[cfg(feature = "postgres")]
    Pg(sqlx::postgres::PgListener),
    Sqlite(SqliteListener),
}

impl Listener {
    /// 等下一次通知。中途放掉（比如在 `select!` 里）不会丢通知。
    pub async fn recv(&mut self) -> Result<()> {
        match &mut self.0 {
            #[cfg(feature = "postgres")]
            ListenerInner::Pg(l) => {
                l.recv().await?;
                Ok(())
            }
            ListenerInner::Sqlite(l) => l.recv().await,
        }
    }
}
