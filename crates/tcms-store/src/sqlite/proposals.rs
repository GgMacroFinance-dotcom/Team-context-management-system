//! 提议：SQLite 的那一半。

use rusqlite::{Connection, OptionalExtension, Row, Transaction, params};

use super::tokens::audit;
use super::{QueueLock, SqliteStore, all, from_json, from_json_opt, json, now_us};
use crate::proposals::agent_actor;
use crate::{
    Identity, NewProposal, PROPOSALS_CHANNEL, ProposalRow, ProposalState, Proposed, Result,
};

/// 取整条提议的 SELECT，后面接条件。
macro_rules! select_proposal {
    ($tail:literal) => {
        concat!(
            "SELECT id, action, item_id, base_revision, scope, kind, title, body, tags, review_by, ",
            "reason, evidence, conflicts, content_hash, redacted, proposer_token, proposer_name, proposer_role, ",
            "status, strftime('%Y-%m-%d %H:%M:%S', created_us / 1000000, 'unixepoch'), ",
            "strftime('%Y-%m-%d %H:%M:%S', decided_us / 1000000, 'unixepoch'), ",
            "decided_by, decision_note, result_item, result_commit, ops, seen FROM proposals ",
            $tail
        )
    };
}

fn row(r: &Row<'_>) -> rusqlite::Result<ProposalRow> {
    Ok(ProposalRow {
        id: r.get(0)?,
        action: r.get(1)?,
        item_id: r.get(2)?,
        base_revision: r.get(3)?,
        scope: r.get(4)?,
        kind: r.get(5)?,
        title: r.get(6)?,
        body: r.get(7)?,
        tags: from_json(r, 8)?,
        review_by: r.get(9)?,
        reason: r.get(10)?,
        evidence: from_json(r, 11)?,
        conflicts: from_json(r, 12)?,
        content_hash: r.get(13)?,
        redacted: r.get(14)?,
        proposer_token: r.get(15)?,
        proposer_name: r.get(16)?,
        proposer_role: r.get(17)?,
        status: r.get(18)?,
        created_at: r.get(19)?,
        decided_at: r.get(20)?,
        decided_by: r.get(21)?,
        decision_note: r.get(22)?,
        result_item: r.get(23)?,
        result_commit: r.get(24)?,
        ops: from_json_opt(r, 25)?,
        // 读不懂的当没有记录，不让整条提议读不出来。
        seen: from_json_opt(r, 26).unwrap_or_default(),
    })
}

fn by_id(c: &Connection, id: &str) -> Result<Option<ProposalRow>> {
    Ok(c.prepare_cached(select_proposal!("WHERE id = ?1"))?
        .query_row([id], row)
        .optional()?)
}

impl SqliteStore {
    /// 写事务一次只有一个，查重复、数条数和写进去之间插不进别的提议。
    pub(crate) async fn create_proposal(
        &self,
        who: &Identity,
        p: &NewProposal,
        max_open: i64,
    ) -> Result<Proposed> {
        let (who, p) = (who.clone(), p.clone());
        let done = self
            .write(move |tx| insert_proposal(tx, &who, &p, max_open))
            .await?;
        if matches!(done, Proposed::New(_)) {
            self.notify(PROPOSALS_CHANNEL);
        }
        Ok(done)
    }

    pub(crate) async fn get_proposal(&self, id: &str) -> Result<Option<ProposalRow>> {
        let id = id.to_owned();
        self.read(move |c| by_id(c, &id)).await
    }

    pub(crate) async fn own_proposals(
        &self,
        token_id: &str,
        ids: &[String],
    ) -> Result<Vec<ProposalState>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let (token, ids) = (token_id.to_owned(), json(ids));
        self.read(move |c| {
            all(
                c,
                "SELECT id, action, title, status, result_item, decision_note FROM proposals
                 WHERE id IN (SELECT value FROM json_each(?1)) AND proposer_token = ?2 ORDER BY id",
                params![ids, token],
                |r| {
                    Ok(ProposalState {
                        id: r.get(0)?,
                        action: r.get(1)?,
                        title: r.get(2)?,
                        status: r.get(3)?,
                        result_item: r.get(4)?,
                        decision_note: r.get(5)?,
                    })
                },
            )
        })
        .await
    }

    pub(crate) async fn list_proposals(&self, status: Option<&str>) -> Result<Vec<ProposalRow>> {
        let status = status.map(str::to_owned);
        self.read(move |c| {
            all(
                c,
                select_proposal!("WHERE ?1 IS NULL OR status = ?1 ORDER BY created_us, id"),
                [status],
                row,
            )
        })
        .await
    }

    pub(crate) async fn begin_decision(&self, id: &str) -> Result<Option<SqliteDecision>> {
        let queue = self.lock_commit_queue().await?;
        Ok(self.get_proposal(id).await?.map(|proposal| SqliteDecision {
            proposal,
            store: self.clone(),
            _queue: queue,
        }))
    }

    pub(crate) async fn begin_commit(&self) -> Result<SqliteCommitLock> {
        Ok(SqliteCommitLock {
            _queue: self.lock_commit_queue().await?,
            store: self.clone(),
        })
    }
}

fn insert_proposal(
    tx: &Transaction<'_>,
    who: &Identity,
    p: &NewProposal,
    max_open: i64,
) -> Result<Proposed> {
    let dup = tx
        .prepare_cached(select_proposal!(
            "WHERE content_hash = ?1 AND status = 'open'"
        ))?
        .query_row([&p.content_hash], row)
        .optional()?;
    if let Some(dup) = dup {
        return Ok(Proposed::Duplicate(dup));
    }
    let open: i64 = tx.query_row(
        "SELECT count(*) FROM proposals WHERE proposer_token = ?1 AND status = 'open'",
        [&who.token_id],
        |r| r.get(0),
    )?;
    if open >= max_open {
        return Ok(Proposed::TooMany { open });
    }
    let id = format!("prop_{}", ulid::Ulid::generate());
    tx.execute(
        "INSERT INTO proposals (id, action, item_id, base_revision, scope, kind, title, body, tags,
            review_by, reason, evidence, conflicts, content_hash, redacted,
            proposer_token, proposer_name, proposer_role, ops, seen, created_us)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21)",
        params![
            id,
            p.action.as_str(),
            p.item_id,
            p.base_revision,
            p.scope,
            p.kind,
            p.title,
            p.body,
            json(&p.tags),
            p.review_by,
            p.reason,
            json(&p.evidence),
            json(&p.conflicts),
            p.content_hash,
            p.redacted,
            who.token_id,
            who.name,
            who.role,
            p.ops.as_ref().map(json),
            p.seen.as_ref().map(json),
            now_us(),
        ],
    )?;
    let detail = serde_json::json!({
        "action": p.action.as_str(), "item_id": p.item_id, "scope": p.scope,
        "title": p.title, "token": who.token_id, "redacted": p.redacted,
    });
    audit(tx, &agent_actor(who), "proposal.create", &id, &detail)?;
    let created = tx.query_row(select_proposal!("WHERE id = ?1"), [&id], row)?;
    Ok(Proposed::New(created))
}

pub(crate) struct SqliteCommitLock {
    _queue: QueueLock,
    store: SqliteStore,
}

impl SqliteCommitLock {
    pub(crate) async fn finish(
        self,
        actor: &str,
        action: &str,
        target: &str,
        detail: serde_json::Value,
    ) -> Result<()> {
        let (actor, action, target) = (actor.to_owned(), action.to_owned(), target.to_owned());
        self.store
            .write(move |tx| audit(tx, &actor, &action, &target, &detail))
            .await
    }
}

/// 处理提议要跨写 git 和索引，索引自己要开写事务，所以这里只拿着提交队列的锁，最后记结果时才写库。
/// 改提议状态的都要先拿这把锁，读出来以后不会被别人改。
pub(crate) struct SqliteDecision {
    pub(crate) proposal: ProposalRow,
    store: SqliteStore,
    _queue: QueueLock,
}

impl SqliteDecision {
    pub(crate) async fn accept(
        self,
        actor: &str,
        note: Option<&str>,
        item: &str,
        commit: &str,
    ) -> Result<ProposalRow> {
        let detail = serde_json::json!({"item": item, "commit": commit, "note": note});
        self.decide("accepted", actor, note, Some(item), Some(commit), detail)
            .await
    }

    pub(crate) async fn accept_tidy(
        self,
        actor: &str,
        note: Option<&str>,
        commit: &str,
        summary: serde_json::Value,
    ) -> Result<ProposalRow> {
        let detail = serde_json::json!({"commit": commit, "note": note, "tidy": summary});
        self.decide("accepted", actor, note, None, Some(commit), detail)
            .await
    }

    pub(crate) async fn reject(self, actor: &str, note: Option<&str>) -> Result<()> {
        let detail = serde_json::json!({"note": note});
        self.decide("rejected", actor, note, None, None, detail)
            .await?;
        Ok(())
    }

    async fn decide(
        self,
        status: &'static str,
        actor: &str,
        note: Option<&str>,
        item: Option<&str>,
        commit: Option<&str>,
        detail: serde_json::Value,
    ) -> Result<ProposalRow> {
        let id = self.proposal.id.clone();
        let (actor, note) = (actor.to_owned(), note.map(str::to_owned));
        let (item, commit) = (item.map(str::to_owned), commit.map(str::to_owned));
        let row = self
            .store
            .write(move |tx| {
                tx.execute(
                    "UPDATE proposals SET status = ?2, decided_us = ?3, decided_by = ?4,
                        decision_note = ?5, result_item = ?6, result_commit = ?7 WHERE id = ?1",
                    params![id, status, now_us(), actor, note, item, commit],
                )?;
                let action = match status {
                    "accepted" => "proposal.accept",
                    _ => "proposal.reject",
                };
                audit(tx, &actor, action, &id, &detail)?;
                Ok(tx.query_row(select_proposal!("WHERE id = ?1"), [&id], row)?)
            })
            .await?;
        self.store.notify(PROPOSALS_CHANNEL);
        Ok(row)
    }
}
