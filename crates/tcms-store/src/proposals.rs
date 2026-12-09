//! 提议（`docs/spec.md` 第 5 节）：agent 提、人批准或拒绝。批准时写 git 的部分在 `tcms-write`，
//! 这里只管表：建（挡重复、挡太多）、列、读，和批准、拒绝时锁住提交队列。

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use sqlx::postgres::PgRow;
use sqlx::{Postgres, Row, Transaction};

use crate::tokens::audit;
use crate::{Identity, Result, Store};

/// 提议做什么。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Action {
    /// 新建一条。
    Create,
    /// 修改一条（id 不变，版本号加一）。
    Update,
    /// 用新的一条取代旧的（新的写 `supersedes=旧的`，旧的变成 superseded）。
    Supersede,
    /// 归档（从文件里删掉那一条）。
    Archive,
    /// 整理：一个范围里的几步合并、归档，只动 `memory`（步骤在 [`NewProposal::ops`]）。只有人发起，agent 提不了。
    Tidy,
}

impl Action {
    pub const ALL: [Action; 5] = [
        Action::Create,
        Action::Update,
        Action::Supersede,
        Action::Archive,
        Action::Tidy,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Action::Create => "create",
            Action::Update => "update",
            Action::Supersede => "supersede",
            Action::Archive => "archive",
            Action::Tidy => "tidy",
        }
    }

    /// 要不要指定一条已有的。整理的目标在每一步里，提议本身不指定。
    pub fn needs_item(self) -> bool {
        !matches!(self, Action::Create | Action::Tidy)
    }
}

impl FromStr for Action {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        Action::ALL
            .into_iter()
            .find(|a| a.as_str() == s)
            .ok_or_else(|| {
                format!("不认识的 action {s}，可选：create、update、supersede、archive、tidy")
            })
    }
}

impl fmt::Display for Action {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// 提议时 agent 手上的一条是从哪来的。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum HeldFrom {
    /// `context_get` 返回的 `included`（没带 `seen` 时）或 `update.seen_next`（带了时）。
    #[serde(rename = "context_get")]
    Get,
    /// `context_read` 读的（现在这一版或旧版本）。
    #[serde(rename = "context_read")]
    Read,
}

/// 提议时 agent 手上的一条：id、版本号、从哪来的。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeldItem {
    pub id: String,
    pub revision: i32,
    pub from: HeldFrom,
}

/// 提议时 agent 手上有哪些条目（`proposals.seen`）。服务在进程内存里记的，提议时抄进来：
/// 是系统看到的，不是 agent 说的。服务重启以后没有记录时、人发起的晋升、加这一列以前的提议都没有这一块。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProposalSeen {
    /// 调用方在 MCP 请求的 `_meta` 里写的对话 id（`tcms/conversation`）。没写时为空：按令牌记的，
    /// 同一个令牌同时有几个对话时可能不准。
    pub conversation: Option<String>,
    /// 手上的条目，按 id 排。
    pub items: Vec<HeldItem>,
}

/// 要存的一条提议（已经检查、脱敏过）。
#[derive(Debug, Clone)]
pub struct NewProposal {
    pub action: Action,
    pub item_id: Option<String>,
    pub base_revision: Option<i32>,
    pub scope: String,
    pub kind: String,
    pub title: String,
    pub body: String,
    pub tags: Vec<String>,
    pub review_by: Option<String>,
    pub reason: String,
    pub evidence: Vec<String>,
    pub conflicts: serde_json::Value,
    pub content_hash: String,
    pub redacted: i32,
    /// 整理提议的步骤（JSON 数组），别的动作是 `None`。
    pub ops: Option<serde_json::Value>,
    /// 提议时 agent 手上的条目（服务记的）。没有记录时为空。
    pub seen: Option<ProposalSeen>,
}

/// 表里的一条提议。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ProposalRow {
    pub id: String,
    pub action: String,
    pub item_id: Option<String>,
    pub base_revision: Option<i32>,
    pub scope: String,
    pub kind: String,
    pub title: String,
    pub body: String,
    pub tags: Vec<String>,
    pub review_by: Option<String>,
    pub reason: String,
    pub evidence: Vec<String>,
    pub conflicts: serde_json::Value,
    pub content_hash: String,
    pub redacted: i32,
    pub proposer_token: String,
    pub proposer_name: String,
    pub proposer_role: String,
    pub status: String,
    pub created_at: String,
    pub decided_at: Option<String>,
    pub decided_by: Option<String>,
    pub decision_note: Option<String>,
    pub result_item: Option<String>,
    pub result_commit: Option<String>,
    /// 整理提议的步骤，别的动作是 `None`。
    pub ops: Option<serde_json::Value>,
    /// 提议时 agent 手上的条目（服务记的）。没有记录时为空。
    pub seen: Option<ProposalSeen>,
}

/// 一条提议现在处理到哪了，不带正文（`context_get` 的 `seen_proposals` 用，`docs/spec.md` 4.4）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProposalState {
    pub id: String,
    pub action: String,
    pub title: String,
    /// `open`、`accepted` 或 `rejected`。
    pub status: String,
    /// 批准以后写成了哪一条（改、归档的是目标那条；整理提议没有）。
    pub result_item: Option<String>,
    /// 审核的人写的备注。
    pub decision_note: Option<String>,
}

/// 取整条提议的 SELECT，后面接条件。写成宏是为了拼出来的仍是字面量。
macro_rules! select_proposal {
    ($tail:literal) => {
        concat!(
            "SELECT id, action, item_id, base_revision, scope, kind, title, body, tags, review_by, ",
            "reason, evidence, conflicts, content_hash, redacted, proposer_token, proposer_name, proposer_role, ",
            "status, to_char(created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS'), ",
            "to_char(decided_at AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS'), ",
            "decided_by, decision_note, result_item, result_commit, ops, seen FROM proposals ",
            $tail
        )
    };
}

fn row(r: &PgRow) -> ProposalRow {
    ProposalRow {
        id: r.get(0),
        action: r.get(1),
        item_id: r.get(2),
        base_revision: r.get(3),
        scope: r.get(4),
        kind: r.get(5),
        title: r.get(6),
        body: r.get(7),
        tags: r.get(8),
        review_by: r.get(9),
        reason: r.get(10),
        evidence: r.get(11),
        conflicts: r.get(12),
        content_hash: r.get(13),
        redacted: r.get(14),
        proposer_token: r.get(15),
        proposer_name: r.get(16),
        proposer_role: r.get(17),
        status: r.get(18),
        created_at: r.get(19),
        decided_at: r.get(20),
        decided_by: r.get(21),
        decision_note: r.get(22),
        result_item: r.get(23),
        result_commit: r.get(24),
        ops: r.get(25),
        // 写进去的都是 ProposalSeen；读不懂的当没有记录，不让整条提议读不出来。
        seen: r
            .get::<Option<serde_json::Value>, _>(26)
            .and_then(|v| serde_json::from_value(v).ok()),
    }
}

/// 建提议的结果。
#[derive(Debug, Clone, PartialEq)]
pub enum Proposed {
    New(ProposalRow),
    /// 一样的内容已经有一条没处理的（可能是别的 agent 提的），不再建。
    Duplicate(ProposalRow),
    /// 这个令牌没处理的提议已经到上限。
    TooMany {
        open: i64,
    },
}

impl Store {
    /// 建一条提议。同一个令牌的提议排队建（锁令牌那一行），重复的、超过 `max_open` 条的不建。
    pub async fn create_proposal(
        &self,
        who: &Identity,
        p: &NewProposal,
        max_open: i64,
    ) -> Result<Proposed> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("SELECT 1 FROM tokens WHERE id = $1 FOR UPDATE")
            .bind(&who.token_id)
            .execute(&mut *tx)
            .await?;
        if let Some(dup) = open_with_hash(&mut tx, &p.content_hash).await? {
            return Ok(Proposed::Duplicate(dup));
        }
        let open: i64 = sqlx::query(
            "SELECT count(*) FROM proposals WHERE proposer_token = $1 AND status = 'open'",
        )
        .bind(&who.token_id)
        .fetch_one(&mut *tx)
        .await?
        .get(0);
        if open >= max_open {
            return Ok(Proposed::TooMany { open });
        }
        let id = format!("prop_{}", ulid::Ulid::generate());
        let inserted = sqlx::query(
            "INSERT INTO proposals (id, action, item_id, base_revision, scope, kind, title, body, tags,
                review_by, reason, evidence, conflicts, content_hash, redacted,
                proposer_token, proposer_name, proposer_role, ops, seen)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18, $19, $20)
             ON CONFLICT (content_hash) WHERE status = 'open' DO NOTHING",
        )
        .bind(&id)
        .bind(p.action.as_str())
        .bind(&p.item_id)
        .bind(p.base_revision)
        .bind(&p.scope)
        .bind(&p.kind)
        .bind(&p.title)
        .bind(&p.body)
        .bind(&p.tags)
        .bind(&p.review_by)
        .bind(&p.reason)
        .bind(&p.evidence)
        .bind(&p.conflicts)
        .bind(&p.content_hash)
        .bind(p.redacted)
        .bind(&who.token_id)
        .bind(&who.name)
        .bind(&who.role)
        .bind(&p.ops)
        .bind(
            p.seen
                .as_ref()
                .map(|s| serde_json::to_value(s).expect("序列化内存里的结构不会失败")),
        )
        .execute(&mut *tx)
        .await?
        .rows_affected()
            == 1;
        if !inserted {
            // 别的令牌同时提了一样的。
            let dup = open_with_hash(&mut tx, &p.content_hash).await?;
            tx.rollback().await?;
            return Ok(match dup {
                Some(d) => Proposed::Duplicate(d),
                None => Proposed::TooMany { open },
            });
        }
        let detail = serde_json::json!({
            "action": p.action.as_str(), "item_id": p.item_id, "scope": p.scope,
            "title": p.title, "token": who.token_id, "redacted": p.redacted,
        });
        audit(&mut tx, &agent_actor(who), "proposal.create", &id, detail).await?;
        notify_proposals(&mut tx).await?;
        let created = sqlx::query(select_proposal!("WHERE id = $1"))
            .bind(&id)
            .fetch_one(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(Proposed::New(row(&created)))
    }

    pub async fn get_proposal(&self, id: &str) -> Result<Option<ProposalRow>> {
        Ok(sqlx::query(select_proposal!("WHERE id = $1"))
            .bind(id)
            .fetch_optional(&self.pool)
            .await?
            .as_ref()
            .map(row))
    }

    /// 这个令牌自己提的、id 在 `ids` 里的提议现在处理到哪了，按 id 排。按主键查，不带正文；
    /// 别的令牌提的、不存在的不返回（调用方把它们当作不存在，回答一样）。
    pub async fn own_proposals(
        &self,
        token_id: &str,
        ids: &[String],
    ) -> Result<Vec<ProposalState>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let rows = sqlx::query(
            "SELECT id, action, title, status, result_item, decision_note FROM proposals
             WHERE id = ANY($1) AND proposer_token = $2 ORDER BY id",
        )
        .bind(ids)
        .bind(token_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .iter()
            .map(|r| ProposalState {
                id: r.get(0),
                action: r.get(1),
                title: r.get(2),
                status: r.get(3),
                result_item: r.get(4),
                decision_note: r.get(5),
            })
            .collect())
    }

    /// 按状态列（`None` 是全部），先提的在前。
    pub async fn list_proposals(&self, status: Option<&str>) -> Result<Vec<ProposalRow>> {
        let rows = sqlx::query(select_proposal!(
            "WHERE $1::text IS NULL OR status = $1 ORDER BY created_at, id"
        ))
        .bind(status)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.iter().map(row).collect())
    }

    /// 开始处理一条提议：拿到提交队列的锁（一个 schema 同一时间只处理一条），锁住这一行。
    /// 没有这条提议时返回 `None`。拿到的 [`Decision`] 放掉（没有 accept/reject）就是什么都没做。
    pub async fn begin_decision(&self, id: &str) -> Result<Option<Decision>> {
        let (queue, mut tx) = self.lock_commit_queue().await?;
        let found = sqlx::query(select_proposal!("WHERE id = $1 FOR UPDATE"))
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?;
        Ok(found.map(|r| Decision {
            tx,
            _queue: queue,
            proposal: row(&r),
        }))
    }

    /// 排进提交队列：先拿进程里的锁（没拿到之前不占数据库连接），再开事务拿 PostgreSQL 的锁（别的进程也排在这里）。
    async fn lock_commit_queue(
        &self,
    ) -> Result<(
        tokio::sync::OwnedMutexGuard<()>,
        Transaction<'static, Postgres>,
    )> {
        let queue = self.commit_queue.clone().lock_owned().await;
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "SELECT pg_advisory_xact_lock(hashtextextended('tcms_commit:' || current_schema(), 0))",
        )
        .execute(&mut *tx)
        .await?;
        Ok((queue, tx))
    }

    /// 人直接改一条（审核页里改单条）之前排进提交队列，和批准提议排在同一个队里。
    pub async fn begin_commit(&self) -> Result<CommitLock> {
        let (queue, tx) = self.lock_commit_queue().await?;
        Ok(CommitLock { tx, _queue: queue })
    }
}

/// 拿着提交队列的锁。放掉（没有 finish）就是什么都没做。
pub struct CommitLock {
    tx: Transaction<'static, Postgres>,
    _queue: tokio::sync::OwnedMutexGuard<()>,
}

impl CommitLock {
    /// 记进审计，放掉锁。
    pub async fn finish(
        mut self,
        actor: &str,
        action: &str,
        target: &str,
        detail: serde_json::Value,
    ) -> Result<()> {
        audit(&mut self.tx, actor, action, target, detail).await?;
        self.tx.commit().await?;
        Ok(())
    }
}

/// 告诉订阅的一方提议变了（随事务提交才发出去）。内容是 schema 的名字，同一个库里别的 schema 的不用管。
async fn notify_proposals(tx: &mut Transaction<'_, Postgres>) -> Result<()> {
    sqlx::query("SELECT pg_notify($1, current_schema())")
        .bind(crate::PROPOSALS_CHANNEL)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// 审计里 agent 的写法。
fn agent_actor(who: &Identity) -> String {
    format!("{}（{}）", who.name, who.token_id)
}

async fn open_with_hash(
    tx: &mut Transaction<'_, Postgres>,
    hash: &str,
) -> Result<Option<ProposalRow>> {
    Ok(sqlx::query(select_proposal!(
        "WHERE content_hash = $1 AND status = 'open'"
    ))
    .bind(hash)
    .fetch_optional(&mut **tx)
    .await?
    .as_ref()
    .map(row))
}

/// 正在处理的一条提议，拿着提交队列的锁。
pub struct Decision {
    tx: Transaction<'static, Postgres>,
    _queue: tokio::sync::OwnedMutexGuard<()>,
    pub proposal: ProposalRow,
}

impl Decision {
    /// 记下接受了：写成了 `item`，提交 `commit`。
    pub async fn accept(
        mut self,
        actor: &str,
        note: Option<&str>,
        item: &str,
        commit: &str,
    ) -> Result<ProposalRow> {
        sqlx::query(
            "UPDATE proposals SET status = 'accepted', decided_at = now(), decided_by = $2,
                decision_note = $3, result_item = $4, result_commit = $5 WHERE id = $1",
        )
        .bind(&self.proposal.id)
        .bind(actor)
        .bind(note)
        .bind(item)
        .bind(commit)
        .execute(&mut *self.tx)
        .await?;
        let detail = serde_json::json!({"item": item, "commit": commit, "note": note});
        audit(
            &mut self.tx,
            actor,
            "proposal.accept",
            &self.proposal.id,
            detail,
        )
        .await?;
        notify_proposals(&mut self.tx).await?;
        let r = sqlx::query(select_proposal!("WHERE id = $1"))
            .bind(&self.proposal.id)
            .fetch_one(&mut *self.tx)
            .await?;
        self.tx.commit().await?;
        Ok(row(&r))
    }

    /// 记下整理提议接受了：提交 `commit`，`summary` 是做了哪几步、跳过哪几步和为什么（记进审计）。
    /// 整理不写成某一条，`result_item` 空着。
    pub async fn accept_tidy(
        mut self,
        actor: &str,
        note: Option<&str>,
        commit: &str,
        summary: serde_json::Value,
    ) -> Result<ProposalRow> {
        sqlx::query(
            "UPDATE proposals SET status = 'accepted', decided_at = now(), decided_by = $2,
                decision_note = $3, result_commit = $4 WHERE id = $1",
        )
        .bind(&self.proposal.id)
        .bind(actor)
        .bind(note)
        .bind(commit)
        .execute(&mut *self.tx)
        .await?;
        let detail = serde_json::json!({"commit": commit, "note": note, "tidy": summary});
        audit(
            &mut self.tx,
            actor,
            "proposal.accept",
            &self.proposal.id,
            detail,
        )
        .await?;
        notify_proposals(&mut self.tx).await?;
        let r = sqlx::query(select_proposal!("WHERE id = $1"))
            .bind(&self.proposal.id)
            .fetch_one(&mut *self.tx)
            .await?;
        self.tx.commit().await?;
        Ok(row(&r))
    }

    /// 记下拒绝了。
    pub async fn reject(mut self, actor: &str, note: Option<&str>) -> Result<()> {
        sqlx::query(
            "UPDATE proposals SET status = 'rejected', decided_at = now(), decided_by = $2,
                decision_note = $3 WHERE id = $1",
        )
        .bind(&self.proposal.id)
        .bind(actor)
        .bind(note)
        .execute(&mut *self.tx)
        .await?;
        let detail = serde_json::json!({"note": note});
        audit(
            &mut self.tx,
            actor,
            "proposal.reject",
            &self.proposal.id,
            detail,
        )
        .await?;
        notify_proposals(&mut self.tx).await?;
        self.tx.commit().await?;
        Ok(())
    }
}
