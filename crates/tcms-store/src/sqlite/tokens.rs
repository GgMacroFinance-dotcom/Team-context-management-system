//! 令牌、审计，和按身份能看的范围读条目、查变更：SQLite 的那一半。
//!
//! SQLite 没有行级安全，所以 agent 的读在这里过两遍范围：SQL 的条件里写一遍（[`visible!`]），取出来以后再查一遍
//! （[`Reach::allows`]）。两遍各写各的，漏了一处另一处还拦得住。测试在 `tests/sqlite_reach.rs`。

use rusqlite::{Connection, OptionalExtension, Transaction, named_params, params};

use super::{SqliteStore, all, from_json, item_row, json, latest_seq, now_us};
use crate::tokens::new_secret;
use crate::{
    Identity, ItemRead, ItemRow, NewToken, Result, Reviewer, TokenRow, VisibleChange,
    VisibleChanges, hash_token,
};

const DAY_US: i64 = 24 * 60 * 60 * 1_000_000;

/// 看得到这个范围的条件。参数 `:scopes` 是能看的范围（JSON 数组），`:all_projects` 是任何项目都能看。
/// 用 GLOB 不用 LIKE：LIKE 不分大小写。
macro_rules! visible {
    ($scope:literal) => {
        concat!(
            "(",
            $scope,
            " IN (SELECT value FROM json_each(:scopes)) OR (:all_projects AND ",
            $scope,
            " GLOB 'project:*'))"
        )
    };
}

/// 一个身份能看的范围。
struct Reach {
    scopes: Vec<String>,
    all_projects: bool,
}

impl Reach {
    fn of(who: &Identity) -> Self {
        Self {
            scopes: who.scope_strings(),
            all_projects: who.all_projects(),
        }
    }

    fn allows(&self, scope: &str) -> bool {
        self.scopes.iter().any(|s| s == scope)
            || (self.all_projects && scope.starts_with("project:"))
    }
}

impl SqliteStore {
    pub(crate) async fn create_token(&self, t: &NewToken, actor: &str) -> Result<(String, String)> {
        let detail = serde_json::json!({
            "name": t.name, "role": t.role, "team": t.team,
            "projects": t.projects, "expires_in_days": t.expires_in_days,
        });
        self.insert_token("agent", t.clone(), actor, detail).await
    }

    pub(crate) async fn create_reviewer_token(
        &self,
        name: &str,
        expires_in_days: Option<i32>,
        actor: &str,
    ) -> Result<(String, String)> {
        let detail = serde_json::json!({"kind": "reviewer", "name": name, "expires_in_days": expires_in_days});
        let t = NewToken {
            name: name.to_owned(),
            role: String::new(),
            team: None,
            projects: Vec::new(),
            expires_in_days,
        };
        self.insert_token("reviewer", t, actor, detail).await
    }

    async fn insert_token(
        &self,
        kind: &'static str,
        t: NewToken,
        actor: &str,
        detail: serde_json::Value,
    ) -> Result<(String, String)> {
        let id = format!("tok_{}", ulid::Ulid::generate());
        let secret = new_secret()?;
        let hash = hash_token(&secret);
        let (actor, token_id) = (actor.to_owned(), id.clone());
        self.write(move |tx| {
            let now = now_us();
            tx.execute(
                "INSERT INTO tokens (id, kind, name, token_hash, role, team, projects, created_us, expires_us)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    token_id,
                    kind,
                    t.name,
                    hash,
                    // 审核的人没有岗位。
                    (kind == "agent").then_some(t.role),
                    t.team,
                    json(&t.projects),
                    now,
                    t.expires_in_days
                        .map(|d| now.saturating_add(i64::from(d).saturating_mul(DAY_US))),
                ],
            )?;
            audit(tx, &actor, "token.create", &token_id, &detail)
        })
        .await?;
        Ok((id, secret))
    }

    pub(crate) async fn identify_reviewer(&self, secret: &str) -> Result<Option<Reviewer>> {
        let hash = hash_token(secret);
        self.read(move |c| {
            Ok(c.prepare_cached(
                "SELECT id, name FROM tokens
                 WHERE token_hash = ?1 AND kind = 'reviewer' AND revoked_us IS NULL
                   AND (expires_us IS NULL OR expires_us > ?2)",
            )?
            .query_row(params![hash, now_us()], |r| {
                Ok(Reviewer {
                    token_id: r.get(0)?,
                    name: r.get(1)?,
                })
            })
            .optional()?)
        })
        .await
    }

    pub(crate) async fn identify(&self, secret: &str) -> Result<Option<Identity>> {
        let hash = hash_token(secret);
        self.read(move |c| {
            Ok(c.prepare_cached(
                "SELECT id, name, role, team, projects FROM tokens
                 WHERE token_hash = ?1 AND kind = 'agent' AND revoked_us IS NULL
                   AND (expires_us IS NULL OR expires_us > ?2)",
            )?
            .query_row(params![hash, now_us()], |r| {
                Ok(Identity {
                    token_id: r.get(0)?,
                    name: r.get(1)?,
                    role: r.get(2)?,
                    team: r.get(3)?,
                    projects: from_json(r, 4)?,
                })
            })
            .optional()?)
        })
        .await
    }

    pub(crate) async fn list_tokens(&self) -> Result<Vec<TokenRow>> {
        self.read(|c| {
            all(
                c,
                "SELECT id, kind, name, role, team, projects,
                        strftime('%Y-%m-%d %H:%M', created_us / 1000000, 'unixepoch'),
                        strftime('%Y-%m-%d %H:%M', expires_us / 1000000, 'unixepoch'),
                        strftime('%Y-%m-%d %H:%M', revoked_us / 1000000, 'unixepoch'),
                        coalesce(expires_us <= ?1, 0)
                 FROM tokens ORDER BY created_us, id",
                [now_us()],
                |r| {
                    Ok(TokenRow {
                        id: r.get(0)?,
                        kind: r.get(1)?,
                        name: r.get(2)?,
                        role: r.get(3)?,
                        team: r.get(4)?,
                        projects: from_json(r, 5)?,
                        created_at: r.get(6)?,
                        expires_at: r.get(7)?,
                        revoked_at: r.get(8)?,
                        expired: r.get(9)?,
                    })
                },
            )
        })
        .await
    }

    pub(crate) async fn revoke_token(&self, id: &str, actor: &str) -> Result<bool> {
        let (id, actor) = (id.to_owned(), actor.to_owned());
        self.write(move |tx| {
            let done = tx.execute(
                "UPDATE tokens SET revoked_us = ?2 WHERE id = ?1 AND revoked_us IS NULL",
                params![id, now_us()],
            )? == 1;
            if done {
                audit(tx, &actor, "token.revoke", &id, &serde_json::json!({}))?;
            }
            Ok(done)
        })
        .await
    }

    pub(crate) async fn latest_mark(&self) -> Result<(i64, Option<String>)> {
        self.read(|c| Ok((latest_seq(c)?, super::indexed_commit(c)?)))
            .await
    }

    pub(crate) async fn latest_cursor(&self) -> Result<i64> {
        self.read(latest_seq).await
    }

    pub(crate) async fn visible_changes(
        &self,
        who: &Identity,
        after: i64,
        limit: usize,
    ) -> Result<VisibleChanges> {
        let reach = Reach::of(who);
        let limit = limit.max(1);
        self.read(move |c| {
            // 游标是全部变更里最大的序号：跳过看不到的变更。
            let latest = latest_seq(c)?;
            // 条目现在的范围也要看得到才带标题。
            let rows = all(
                c,
                concat!(
                    "SELECT c.seq, c.item_id, c.scope, c.revision, c.change, c.commit_id, i.title, i.scope
                     FROM changes c LEFT JOIN items i ON i.id = c.item_id AND ",
                    visible!("i.scope"),
                    " WHERE c.seq > :after AND ",
                    visible!("c.scope"),
                    " ORDER BY c.seq LIMIT :limit"
                ),
                named_params! {
                    ":scopes": json(&reach.scopes),
                    ":all_projects": reach.all_projects,
                    ":after": after,
                    ":limit": i64::try_from(limit).unwrap_or(i64::MAX).saturating_add(1),
                },
                |r| {
                    let now: Option<String> = r.get(7)?;
                    let title: Option<String> = r.get(6)?;
                    Ok(VisibleChange {
                        seq: r.get(0)?,
                        id: r.get(1)?,
                        scope: r.get(2)?,
                        revision: r.get(3)?,
                        change: r.get(4)?,
                        commit: r.get(5)?,
                        title: title.filter(|_| now.is_some_and(|s| reach.allows(&s))),
                    })
                },
            )?;
            let more = rows.len() > limit;
            let last = rows.get(limit - 1).map(|r| r.seq);
            let changes = rows
                .into_iter()
                .take(limit)
                .filter(|r| reach.allows(&r.scope))
                .collect();
            Ok(VisibleChanges {
                changes,
                cursor: match last {
                    Some(seq) if more => seq,
                    _ => latest.max(after),
                },
                more,
            })
        })
        .await
    }

    pub(crate) async fn read_as(
        &self,
        who: &Identity,
        id: &str,
        revision: Option<i32>,
    ) -> Result<Option<ItemRead>> {
        let reach = Reach::of(who);
        let id = id.to_owned();
        self.read(move |c| {
            let Some(current) = visible_item(c, &reach, &id)? else {
                return Ok(None);
            };
            let version = match revision {
                Some(r) if r != current.revision => visible_version(c, &reach, &id, r)?,
                _ => Some(current.clone()),
            };
            Ok(Some(ItemRead { current, version }))
        })
        .await
    }
}

fn visible_item(c: &Connection, reach: &Reach, id: &str) -> Result<Option<ItemRow>> {
    let row = c
        .prepare_cached(select_row!(concat!(
            "WHERE id = :id AND ",
            visible!("scope")
        )))?
        .query_row(
            named_params! {
                ":id": id,
                ":scopes": json(&reach.scopes),
                ":all_projects": reach.all_projects,
            },
            item_row,
        )
        .optional()?;
    Ok(row.filter(|r| reach.allows(&r.scope)))
}

/// 旧版本按那个版本当时所在的范围。
fn visible_version(
    c: &Connection,
    reach: &Reach,
    id: &str,
    revision: i32,
) -> Result<Option<ItemRow>> {
    let row: Option<ItemRow> = c
        .prepare_cached(concat!(
            "SELECT snapshot FROM item_versions WHERE item_id = :id AND revision = :revision AND ",
            visible!("json_extract(snapshot, '$.scope')")
        ))?
        .query_row(
            named_params! {
                ":id": id,
                ":revision": revision,
                ":scopes": json(&reach.scopes),
                ":all_projects": reach.all_projects,
            },
            |r| from_json(r, 0),
        )
        .optional()?;
    Ok(row.filter(|r| reach.allows(&r.scope)))
}

pub(super) fn audit(
    tx: &Transaction<'_>,
    actor: &str,
    action: &str,
    target: &str,
    detail: &serde_json::Value,
) -> Result<()> {
    tx.execute(
        "INSERT INTO audit (at_us, actor, action, target, detail) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![now_us(), actor, action, target, json(detail)],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 范围，和下面三个身份各自该不该看得到。
    const SCOPES: [&str; 11] = [
        "org",
        "role:macro",
        "role:legal",
        "team:research",
        "team:ops",
        "project:q4",
        "project:q1",
        // 大小写、通配符、前缀相近的都不算。
        "ORG",
        "PROJECT:q4",
        "role:macro2",
        "projects",
    ];

    fn who(team: Option<&str>, projects: &[&str]) -> Identity {
        Identity {
            token_id: "t".to_owned(),
            name: "t".to_owned(),
            role: "macro".to_owned(),
            team: team.map(str::to_owned),
            projects: projects.iter().map(|p| (*p).to_owned()).collect(),
        }
    }

    fn cases() -> [(Identity, Vec<&'static str>); 4] {
        [
            (who(None, &[]), vec!["org", "role:macro"]),
            (
                who(Some("research"), &["q4"]),
                vec!["org", "role:macro", "team:research", "project:q4"],
            ),
            (
                who(None, &["*"]),
                vec!["org", "role:macro", "project:q4", "project:q1"],
            ),
            // 引号、百分号写在名字里也只当普通的字。
            (
                who(Some("%' OR 1=1 --"), &["%", "q*"]),
                vec!["org", "role:macro"],
            ),
        ]
    }

    /// 只看 SQL 的条件这一层。
    #[test]
    fn sql_filter_alone() {
        let c = Connection::open_in_memory().unwrap();
        for (who, expected) in cases() {
            let reach = Reach::of(&who);
            let mut found: Vec<String> = all(
                &c,
                concat!(
                    "SELECT value FROM json_each(:all) WHERE ",
                    visible!("value")
                ),
                named_params! {
                    ":all": json(&SCOPES),
                    ":scopes": json(&reach.scopes),
                    ":all_projects": reach.all_projects,
                },
                |r| r.get(0),
            )
            .unwrap();
            found.sort();
            let mut expected = expected;
            expected.sort_unstable();
            assert_eq!(found, expected, "{who:?}");
        }
    }

    /// 只看取出来以后再查的这一层。
    #[test]
    fn rust_filter_alone() {
        for (who, expected) in cases() {
            let reach = Reach::of(&who);
            let found: Vec<&str> = SCOPES.into_iter().filter(|s| reach.allows(s)).collect();
            assert_eq!(found, expected, "{who:?}");
        }
    }
}
