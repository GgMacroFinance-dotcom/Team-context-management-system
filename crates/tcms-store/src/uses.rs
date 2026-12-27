//! 条目用了多少次（迁移 0006，`docs/spec.md` 第 5 节“晋升”）：找晋升候选时看哪些岗位、团队、项目的条目用得多。

use serde::Serialize;

/// 只留最近多少天。
pub const KEEP_DAYS: i32 = 90;

/// 一条最近用了多少次。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ItemUse {
    pub item_id: String,
    /// 一共用了几次。
    pub uses: i64,
    /// 在几天里用过。
    pub days: i64,
    /// 哪些岗位用过，按名字排。
    pub roles: Vec<String>,
}
