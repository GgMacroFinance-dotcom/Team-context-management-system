//! 令牌、审计，和按令牌能看的范围读条目、查变更（MCP 服务端用）。
//!
//! 令牌有两种：给 agent 的（连 MCP，绑定岗位、团队、项目），和给审核的人的（登录审核页）。两种互不通用。
//!
//! agent 的读在只读事务里，开头写上令牌能看的范围，数据库的行级安全按它放行（迁移 0005，
//! `docs/architecture.md` 第 5 节）。这里的 SQL 和调用的地方也按范围过滤，行级安全是兜底。

use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::{Error, ItemRow, Result};

/// 令牌明文的前缀，方便认出来（比如在日志、密钥扫描里）。
pub const TOKEN_PREFIX: &str = "tcms_";
/// 能声明任何项目。
pub const ALL_PROJECTS: &str = "*";

/// 令牌明文的 SHA-256（十六进制）。令牌本身是 32 字节随机数，不需要加盐。
pub fn hash_token(secret: &str) -> String {
    let digest = Sha256::digest(secret.as_bytes());
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

pub(crate) fn new_secret() -> Result<String> {
    let mut buf = [0u8; 32];
    getrandom::fill(&mut buf).map_err(|e| Error::Random(e.to_string()))?;
    let hex: String = buf.iter().map(|b| format!("{b:02x}")).collect();
    Ok(format!("{TOKEN_PREFIX}{hex}"))
}

/// 新建一个令牌要填的。
#[derive(Debug, Clone)]
pub struct NewToken {
    /// 谁在用（agent 的名字），只给人看。
    pub name: String,
    pub role: String,
    pub team: Option<String>,
    /// 能声明的项目；含 `*` 表示全部。
    pub projects: Vec<String>,
    /// 多少天后过期；`None` 表示不过期。
    pub expires_in_days: Option<i32>,
}

/// 令牌背后的身份。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Identity {
    pub token_id: String,
    pub name: String,
    pub role: String,
    pub team: Option<String>,
    pub projects: Vec<String>,
}

impl Identity {
    pub fn all_projects(&self) -> bool {
        self.projects.iter().any(|p| p == ALL_PROJECTS)
    }

    /// 能不能声明这个项目。
    pub fn may_use_project(&self, project: &str) -> bool {
        self.all_projects() || self.projects.iter().any(|p| p == project)
    }

    /// 能看的范围（`org`、团队、岗位、允许的项目），存库时的写法。`*` 不在里面，看 [`Identity::all_projects`]。
    pub fn scope_strings(&self) -> Vec<String> {
        let mut s = vec!["org".to_owned(), format!("role:{}", self.role)];
        if let Some(t) = &self.team {
            s.push(format!("team:{t}"));
        }
        s.extend(
            self.projects
                .iter()
                .filter(|p| p.as_str() != ALL_PROJECTS)
                .map(|p| format!("project:{p}")),
        );
        s
    }
}

/// [`Store::read_as`] 读到的一条。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemRead {
    /// 现在的这一版。
    pub current: ItemRow,
    /// 要的那个版本：没要旧版本时就是现在这一版；那个版本没有（或者看不到）时是 `None`。
    pub version: Option<ItemRow>,
}

/// 审核的人（审核页的令牌背后的人）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Reviewer {
    pub token_id: String,
    pub name: String,
}

impl Reviewer {
    /// 审计、提交信息里的写法。
    pub fn actor(&self) -> String {
        format!("{}（{}）", self.name, self.token_id)
    }
}

/// `tcms token list` 的一行。
#[derive(Debug, Clone, Serialize)]
pub struct TokenRow {
    pub id: String,
    /// `agent` 或 `reviewer`。
    pub kind: String,
    pub name: String,
    /// 审核的人的令牌没有岗位。
    pub role: Option<String>,
    pub team: Option<String>,
    pub projects: Vec<String>,
    pub created_at: String,
    pub expires_at: Option<String>,
    pub revoked_at: Option<String>,
    /// 过了过期时间。
    pub expired: bool,
}

/// 调用者看得到的一条变更。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct VisibleChange {
    pub seq: i64,
    pub id: String,
    pub scope: String,
    pub revision: i32,
    pub change: String,
    pub commit: String,
    /// 这一条现在的标题（条目还在索引里时）。
    pub title: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct VisibleChanges {
    pub changes: Vec<VisibleChange>,
    /// 下次从这里接着问。没有更多时是当时最大的变更序号（看不到的变更也跳过去）。
    pub cursor: i64,
    /// 还有没返回的变更。
    pub more: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_and_hashes() {
        let a = new_secret().unwrap();
        let b = new_secret().unwrap();
        assert!(a.starts_with(TOKEN_PREFIX) && a.len() == TOKEN_PREFIX.len() + 64);
        assert_ne!(a, b);
        assert_eq!(hash_token(&a), hash_token(&a));
        assert_ne!(hash_token(&a), hash_token(&b));
        assert_eq!(
            hash_token("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn identity_scopes() {
        let mut id = Identity {
            token_id: "tok_x".into(),
            name: "宏观研究员".into(),
            role: "macro".into(),
            team: Some("research".into()),
            projects: vec!["q4".into()],
        };
        assert_eq!(
            id.scope_strings(),
            ["org", "role:macro", "team:research", "project:q4"]
        );
        assert!(id.may_use_project("q4") && !id.may_use_project("q1"));
        id.projects = vec![ALL_PROJECTS.into()];
        assert!(id.all_projects() && id.may_use_project("q1"));
        assert_eq!(id.scope_strings(), ["org", "role:macro", "team:research"]);
    }
}
