//! 提议（`docs/spec.md` 第 5 节）：agent 提、人批准或拒绝。批准时写 git 的部分在 `tcms-write`，
//! 这里只管表：建（挡重复、挡太多）、列、读，和批准、拒绝时锁住提交队列。

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::Identity;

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

/// 审计里 agent 的写法。
pub(crate) fn agent_actor(who: &Identity) -> String {
    format!("{}（{}）", who.name, who.token_id)
}
