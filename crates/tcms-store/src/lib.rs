//! 数据库里的条目索引、提议、令牌（`docs/architecture.md` 第 5 节）。
//!
//! 两种后端，打开时选，公开的方法和类型一样，各有自己的迁移和 SQL：
//!
//! - PostgreSQL（`pg/`，特性 `postgres`，默认开）：ToB 用。只用标准 PostgreSQL，不要求扩展。所有表放在一个 schema 里
//!   （默认 `tcms`），连接时设 `search_path`，迁移文件里不写 schema 名，测试和基准可以用各自的 schema。
//! - SQLite（`sqlite/`）：桌面版用，一个文件。没有行级安全，越权读靠 SQL 里的范围条件和取出来以后再查一遍（两层都在代码里）。

use serde::{Deserialize, Serialize};

/// 有变更时发的通知频道。频道是库级的，所以带 `tcms_` 前缀（和 I.P. 共用一个库）。
pub const NOTIFY_CHANNEL: &str = "tcms_changes";
/// 提议建了、批准了、拒绝了时发的通知（内容是 schema 的名字）。
pub const PROPOSALS_CHANNEL: &str = "tcms_proposals";

mod collab;
#[cfg(feature = "postgres")]
mod pg;
mod proposals;
mod sqlite;
mod store;
mod tokens;
mod uses;

pub use collab::CollabRoom;
pub use proposals::{
    Action, HeldFrom, HeldItem, NewProposal, ProposalRow, ProposalSeen, ProposalState, Proposed,
};
pub use sqlite::SCHEMA_VERSION as SQLITE_SCHEMA_VERSION;
pub use store::{CommitLock, Decision, IndexTx, Listener, Store};
pub use tokens::{
    ALL_PROJECTS, Identity, ItemRead, NewToken, Reviewer, TOKEN_PREFIX, TokenRow, VisibleChange,
    VisibleChanges, hash_token,
};
pub use uses::{ItemUse, KEEP_DAYS};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[cfg(feature = "postgres")]
    #[error("数据库：{0}")]
    Db(#[from] sqlx::Error),
    #[cfg(feature = "postgres")]
    #[error("数据库迁移：{0}")]
    Migrate(#[from] sqlx::migrate::MigrateError),
    #[error("数据库：{0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("数据库文件：{0}")]
    Io(#[from] std::io::Error),
    /// 数据库是更新的程序建的，旧程序不能碰（会丢新加的东西）。
    #[error("数据库的版本是 {found}，比这个程序认识的 {known} 新，要换新版的程序打开")]
    TooNew { found: i64, known: i64 },
    #[error("这个程序没有编进 PostgreSQL，只能用 sqlite:<目录> 的地址")]
    NoPostgres,
    #[error("数据库操作中途退出：{0}")]
    Task(String),
    #[error("schema 名不对：{0}（只能是小写字母、数字、下划线，字母或下划线开头）")]
    BadSchema(String),
    #[error("旧版本的快照读不出来：{0}")]
    Snapshot(#[from] serde_json::Error),
    #[error("生成随机数失败：{0}")]
    Random(String),
    #[error("索引期间有别的进程先更新了索引（原来在 {expected:?}，现在在 {found:?}），请重试")]
    Conflict {
        expected: Option<String>,
        found: Option<String>,
    },
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

/// 索引表里一条的完整内容。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ItemRow {
    pub id: String,
    pub scope: String,
    pub kind: String,
    pub authority: i16,
    pub title: String,
    pub body: String,
    pub tags: Vec<String>,
    pub owner: Option<String>,
    pub review_by: Option<String>,
    pub supersedes: Option<String>,
    pub status: String,
    pub revision: i32,
    pub content_hash: String,
    pub path: String,
    pub commit_id: String,
}

/// 做索引计划要用到的字段，不带正文。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemState {
    pub id: String,
    pub status: String,
    pub revision: i32,
    pub content_hash: String,
    pub path: String,
    pub supersedes: Option<String>,
}

/// 写一个新版本：整条内容，加上这次变更的类型。
#[derive(Debug, Clone)]
pub struct ItemWrite {
    pub row: ItemRow,
    pub change: ChangeKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ChangeKind {
    Created,
    Updated,
    Superseded,
    Restored,
    Archived,
}

impl ChangeKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ChangeKind::Created => "created",
            ChangeKind::Updated => "updated",
            ChangeKind::Superseded => "superseded",
            ChangeKind::Restored => "restored",
            ChangeKind::Archived => "archived",
        }
    }
}

/// `changes` 表的一行。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ChangeRow {
    pub seq: i64,
    pub item_id: String,
    pub scope: String,
    pub revision: i32,
    pub change: String,
    pub commit_id: String,
}

/// 某一时刻所有生效（`active`）的条目，和当时的变更序号、索引到的提交。编上下文包用。
#[derive(Debug, Clone, Default)]
pub struct Snapshot {
    /// 按 id 排。
    pub items: Vec<ActiveItem>,
    /// 当时最大的变更序号，没有变更时是 0。
    pub cursor: i64,
    pub commit: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveItem {
    pub row: ItemRow,
    /// 索引里最后一次改这一条的时间（毫秒）。同分时更新近的排前面。
    pub updated_ms: i64,
}

/// PostgreSQL 的 schema 名，也是 SQLite 的文件名（`<schema>.db`）。
fn valid_schema(s: &str) -> bool {
    let mut chars = s.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_lowercase() || c == '_')
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        && s.len() <= 63
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schema_names() {
        assert!(valid_schema("tcms"));
        assert!(valid_schema("tcms_test_1"));
        assert!(!valid_schema("Tcms"));
        assert!(!valid_schema("1tcms"));
        assert!(!valid_schema("tcms; drop"));
        assert!(!valid_schema(""));
    }
}
