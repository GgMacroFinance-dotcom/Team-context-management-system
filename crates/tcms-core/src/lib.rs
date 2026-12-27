//! 团队上下文系统的核心类型：条目模型和上下文仓库的文件格式。不碰 git，也不碰数据库。

pub mod edit;
pub mod format;
pub mod mention;
pub mod model;
pub mod redact;
pub mod teams;

pub use edit::{Block, Edit, EditError, ItemText, normalize_body, normalize_title};
pub use format::{
    FileDefaults, NOT_AN_ITEM, ParsedFile, ParsedItem, Warning, assign_ids, clean_export_name,
    parse_file, scope_of_path,
};
pub use mention::{MENTION_PREFIX, mentions, mentions_id};
pub use model::{ItemId, Kind, Scope, Status, utc_days_ago, utc_today, valid_date, valid_name};
pub use redact::redact;
pub use teams::{TEAMS_FILE, Teams};
