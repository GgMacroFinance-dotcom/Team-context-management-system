//! 令牌、审计，和按令牌能看的范围读条目、查变更：PostgreSQL 的那一半。
//!
//! agent 的读在只读事务里，开头写上令牌能看的范围，行级安全按它放行（迁移 0005，`docs/architecture.md` 第 5 节）。

use sqlx::postgres::PgListener;
use sqlx::{Postgres, Row, Transaction};

use super::{PgStore, item_row};
use crate::tokens::new_secret;
use crate::{
    Identity, ItemRead, NewToken, Result, Reviewer, TokenRow, VisibleChange, VisibleChanges,
    hash_token,
};

/// 在事务里写上这个令牌能看的范围，只在这个事务里有效（`set_config` 的第三个参数）。
/// 写了以后 `items`、`item_versions`、`changes` 只放行这些范围的行；范围是空数组时什么都看不到。
async fn set_reach(tx: &mut Transaction<'static, Postgres>, who: &Identity) -> Result<()> {
    sqlx::query(
        "SELECT set_config('tcms.scopes', $1::text[]::text, true), \
                set_config('tcms.all_projects', $2, true)",
    )
    .bind(who.scope_strings())
    .bind(if who.all_projects() { "on" } else { "off" })
    .execute(&mut **tx)
    .await?;
    Ok(())
}

impl PgStore {
    /// 建一个令牌，返回 `(id, 明文)`。明文只有这一次能看到。
    pub async fn create_token(&self, t: &NewToken, actor: &str) -> Result<(String, String)> {
        let id = format!("tok_{}", ulid::Ulid::generate());
        let secret = new_secret()?;
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "INSERT INTO tokens (id, name, token_hash, role, team, projects, expires_at)
             VALUES ($1, $2, $3, $4, $5, $6, CASE WHEN $7::int4 IS NULL THEN NULL ELSE now() + make_interval(days => $7) END)",
        )
        .bind(&id)
        .bind(&t.name)
        .bind(hash_token(&secret))
        .bind(&t.role)
        .bind(&t.team)
        .bind(&t.projects)
        .bind(t.expires_in_days)
        .execute(&mut *tx)
        .await?;
        let detail = serde_json::json!({
            "name": t.name, "role": t.role, "team": t.team,
            "projects": t.projects, "expires_in_days": t.expires_in_days,
        });
        audit(&mut tx, actor, "token.create", &id, detail).await?;
        tx.commit().await?;
        Ok((id, secret))
    }

    /// 给审核的人发一个令牌（登录审核页用），返回 `(id, 明文)`。
    pub async fn create_reviewer_token(
        &self,
        name: &str,
        expires_in_days: Option<i32>,
        actor: &str,
    ) -> Result<(String, String)> {
        let id = format!("tok_{}", ulid::Ulid::generate());
        let secret = new_secret()?;
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "INSERT INTO tokens (id, kind, name, token_hash, expires_at)
             VALUES ($1, 'reviewer', $2, $3, CASE WHEN $4::int4 IS NULL THEN NULL ELSE now() + make_interval(days => $4) END)",
        )
        .bind(&id)
        .bind(name)
        .bind(hash_token(&secret))
        .bind(expires_in_days)
        .execute(&mut *tx)
        .await?;
        let detail = serde_json::json!({"kind": "reviewer", "name": name, "expires_in_days": expires_in_days});
        audit(&mut tx, actor, "token.create", &id, detail).await?;
        tx.commit().await?;
        Ok((id, secret))
    }

    /// 审核页的令牌 → 审核的人。不存在、已吊销、已过期、是 agent 的令牌，都返回 `None`。
    pub async fn identify_reviewer(&self, secret: &str) -> Result<Option<Reviewer>> {
        let row = sqlx::query(
            "SELECT id, name FROM tokens
             WHERE token_hash = $1 AND kind = 'reviewer' AND revoked_at IS NULL
               AND (expires_at IS NULL OR expires_at > now())",
        )
        .bind(hash_token(secret))
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|r| Reviewer {
            token_id: r.get(0),
            name: r.get(1),
        }))
    }

    /// agent 的令牌 → 身份。不存在、已吊销、已过期、是审核的人的令牌，都返回 `None`。
    pub async fn identify(&self, secret: &str) -> Result<Option<Identity>> {
        let row = sqlx::query(
            "SELECT id, name, role, team, projects FROM tokens
             WHERE token_hash = $1 AND kind = 'agent' AND revoked_at IS NULL
               AND (expires_at IS NULL OR expires_at > now())",
        )
        .bind(hash_token(secret))
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|r| Identity {
            token_id: r.get(0),
            name: r.get(1),
            role: r.get(2),
            team: r.get(3),
            projects: r.get(4),
        }))
    }

    pub async fn list_tokens(&self) -> Result<Vec<TokenRow>> {
        let rows = sqlx::query(
            "SELECT id, kind, name, role, team, projects,
                    to_char(created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI'),
                    to_char(expires_at AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI'),
                    to_char(revoked_at AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI'),
                    coalesce(expires_at <= now(), false)
             FROM tokens ORDER BY created_at, id",
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .iter()
            .map(|r| TokenRow {
                id: r.get(0),
                kind: r.get(1),
                name: r.get(2),
                role: r.get(3),
                team: r.get(4),
                projects: r.get(5),
                created_at: r.get(6),
                expires_at: r.get(7),
                revoked_at: r.get(8),
                expired: r.get(9),
            })
            .collect())
    }

    /// 吊销一个令牌。返回有没有吊销（不存在或早已吊销时是 `false`）。
    pub async fn revoke_token(&self, id: &str, actor: &str) -> Result<bool> {
        let mut tx = self.pool.begin().await?;
        let done = sqlx::query(
            "UPDATE tokens SET revoked_at = now() WHERE id = $1 AND revoked_at IS NULL",
        )
        .bind(id)
        .execute(&mut *tx)
        .await?
        .rows_affected()
            == 1;
        if done {
            audit(&mut tx, actor, "token.revoke", id, serde_json::json!({})).await?;
        }
        tx.commit().await?;
        Ok(done)
    }

    /// 当前最大的变更序号，没有变更时是 0。
    /// 最新的变更序号和索引到的提交，一次查出来。服务看这两样有没有变来决定要不要重建检索索引：
    /// 只挪了位置、只改了条目以外的内容的提交，没有新的变更序号，提交却变了（整页保存时文件要跟着这个提交读）。
    pub async fn latest_mark(&self) -> Result<(i64, Option<String>)> {
        let row = sqlx::query(
            "SELECT (SELECT coalesce(max(seq), 0)::int8 FROM changes), (SELECT commit_id FROM index_state)",
        )
        .fetch_one(&self.pool)
        .await?;
        Ok((row.get(0), row.get(1)))
    }

    pub async fn latest_cursor(&self) -> Result<i64> {
        Ok(
            sqlx::query("SELECT coalesce(max(seq), 0)::int8 FROM changes")
                .fetch_one(&self.pool)
                .await?
                .get(0),
        )
    }

    /// `context_changes`：序号大于 `after`、这个令牌能看的范围里的变更，最多 `limit` 条。
    /// 标题是条目现在的标题，条目现在的范围看不到时没有标题。
    pub async fn visible_changes(
        &self,
        who: &Identity,
        after: i64,
        limit: usize,
    ) -> Result<VisibleChanges> {
        let limit = limit.max(1);
        let mut tx = self.begin_read().await?;
        // 最大序号在写上范围之前取：cursor 跳过看不到的变更，和账号受不受行级安全管无关。
        // 可重复读，后面的查询和它是同一个快照。
        let latest: i64 = sqlx::query("SELECT coalesce(max(seq), 0)::int8 FROM changes")
            .fetch_one(&mut *tx)
            .await?
            .get(0);
        set_reach(&mut tx, who).await?;
        let rows = sqlx::query(
            "SELECT c.seq, c.item_id, c.scope, c.revision, c.change, c.commit_id, i.title
             FROM changes c LEFT JOIN items i ON i.id = c.item_id
             WHERE c.seq > $1 AND (c.scope = ANY($2) OR ($3 AND c.scope LIKE 'project:%'))
             ORDER BY c.seq LIMIT $4",
        )
        .bind(after)
        .bind(who.scope_strings())
        .bind(who.all_projects())
        .bind(limit as i64 + 1)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        let more = rows.len() > limit;
        let changes: Vec<VisibleChange> = rows
            .iter()
            .take(limit)
            .map(|r| VisibleChange {
                seq: r.get(0),
                id: r.get(1),
                scope: r.get(2),
                revision: r.get(3),
                change: r.get(4),
                commit: r.get(5),
                title: r.get(6),
            })
            .collect();
        let cursor = if more {
            changes.last().map_or(after, |c| c.seq)
        } else {
            latest.max(after)
        };
        Ok(VisibleChanges {
            changes,
            cursor,
            more,
        })
    }

    /// `context_read`：按这个令牌能看的范围读一条，现在的这一版和要的那个版本（`revision` 不写、或者就是现在的版本号时不再查）。
    /// 看不到的和不存在的一样是 `None`。行级安全在账号是超级用户或带 BYPASSRLS 时不起作用，
    /// 所以调用的地方还要自己查一遍两个版本的范围。
    pub async fn read_as(
        &self,
        who: &Identity,
        id: &str,
        revision: Option<i32>,
    ) -> Result<Option<ItemRead>> {
        let mut tx = self.begin_read().await?;
        set_reach(&mut tx, who).await?;
        let current = sqlx::query(select_row!("WHERE id = $1"))
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?
            .map(|r| item_row(&r));
        let Some(current) = current else {
            tx.commit().await?;
            return Ok(None);
        };
        let version = match revision {
            None => Some(current.clone()),
            Some(r) if r == current.revision => Some(current.clone()),
            Some(r) => {
                let snapshot: Option<serde_json::Value> = sqlx::query_scalar(
                    "SELECT snapshot FROM item_versions WHERE item_id = $1 AND revision = $2",
                )
                .bind(id)
                .bind(r)
                .fetch_optional(&mut *tx)
                .await?;
                snapshot.map(serde_json::from_value).transpose()?
            }
        };
        tx.commit().await?;
        Ok(Some(ItemRead { current, version }))
    }

    /// 连数据库用的账号是不是超级用户或带 BYPASSRLS。是的话行级安全对它不起作用，只剩服务本身的过滤。
    pub async fn bypasses_row_security(&self) -> Result<bool> {
        Ok(sqlx::query_scalar(
            "SELECT rolsuper OR rolbypassrls FROM pg_roles WHERE rolname = current_user",
        )
        .fetch_one(&self.pool)
        .await?)
    }

    /// agent 读用的事务：只读、可重复读，几次查询看到的是同一个快照。
    async fn begin_read(&self) -> Result<Transaction<'static, Postgres>> {
        Ok(self
            .pool
            .begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
            .await?)
    }

    /// 订阅几个通知（`LISTEN`）。
    pub async fn listen_to(&self, channels: &[&str]) -> Result<PgListener> {
        let mut l = PgListener::connect_with(&self.pool).await?;
        l.listen_all(channels.iter().copied()).await?;
        Ok(l)
    }
}

pub(crate) async fn audit(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    actor: &str,
    action: &str,
    target: &str,
    detail: serde_json::Value,
) -> Result<()> {
    sqlx::query("INSERT INTO audit (actor, action, target, detail) VALUES ($1, $2, $3, $4)")
        .bind(actor)
        .bind(action)
        .bind(target)
        .bind(detail)
        .execute(&mut **tx)
        .await?;
    Ok(())
}
