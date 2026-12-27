//! 写（`docs/spec.md` 第 5 节，`docs/architecture.md` 第 3 节）。
//!
//! - [`propose`]：agent 的提议。检查（范围、类型、规则不能提）、脱敏、找相近的条目、挡乱提，存进 PostgreSQL，不动 git。
//! - [`accept`]、[`reject`]：人批准或拒绝。批准时排队（一个 schema 同一时间只处理一条），先把索引带到 HEAD，
//!   条目在提议之后被人改过就停下来要人看过，再改文件、提交、索引。
//! - [`promote`]：晋升，把一条岗位、团队、项目的条目提到更大的范围（一条换了范围的取代提议）。
//! - [`promotion_candidates`]：系统找晋升候选，几个岗位（或团队、项目）都写了的相近条目，建议提到哪里；
//!   [`used_candidates`]：最近用得多的岗位、团队、项目条目。
//! - [`propose_tidy`]：整理提议，一次合并、归档一个范围里的一批 `memory`（人发起）；[`tidy_candidates`]：系统找的
//!   整理候选，同一范围里相近的记忆；[`tidy_preview`]：批准时哪几步会跳过。批准还是走 [`accept`]。
//! - [`proposal_diff`]：给审核的人看批准以后差在哪里；[`held_view`]：提议时 agent 手上的目标条目和相近条目是哪一版。
//! - [`edit_item`]：人在审核页里改单条的纯文本，和批准排在同一个提交队列里。
//! - [`save_file`]：人在编辑器里整页保存一个文件（加条目、归档、排顺序、改几条），也排在这个队里。
//! - [`add_asset`]：人在编辑器里上传图片、附件，放进上下文仓库的 `assets/`，一个文件一个提交，也排在这个队里。
//! - [`sync`]：和上下文仓库的远端同步（拉、索引、推）。批准和改单条配了远端时也会先拉、后推。
//!   拉下来的新条目没有 id 时补上（[`assign_since`]）。
//! - [`import`]、[`undo_import`]：把另一个组织导出的上下文合进来，和退回；[`snapshot`]：读出当前内容，导出用。
//! - [`assign_all`]：`tcms assign-ids`，给整个仓库里没有 id 的条目补 id。

mod accept;
mod asset;
mod candidates;
mod conflicts;
mod edit_item;
mod ids;
mod import_pack;
mod promote;
mod propose;
mod review;
mod save_file;
mod sync;
mod tidy;

pub use accept::{AcceptOptions, Accepted, WriteError, accept, default_path, reject};
pub use asset::{
    ASSET_DIR, AssetAdded, add_asset, asset_path, image_type, is_asset_path, safe_name,
};
pub use candidates::{
    CandidateItem, EXCERPT_CHARS, MIN_USE_DAYS, MIN_USES, PromotionCandidate, TidyCandidates,
    TidyGroup, TidyItem, USE_WINDOW_DAYS, UsedCandidate, promotion_candidates, tidy_candidates,
    used_candidates,
};
pub use conflicts::{Conflict, find_conflicts};
pub use edit_item::{Committer, Edited, ItemEdit, edit_item};
pub use ids::{AssignedId, IdsAssigned, assign_all, assign_since};
pub use import_pack::{
    ImportArgs, ImportItem, ImportReport, ImportSkip, Snapshot, import, preview_import, snapshot,
    undo_import,
};
pub use promote::{promote, promotion_targets, read_teams};
pub use propose::{
    Draft, MAX_OPEN_PER_AGENT, Proposal, ProposeArgs, ProposeError, item_id_of, propose,
    propose_with, reach,
};
pub use review::{
    DiffLine, HeldLine, HeldView, diff, held_ids, held_view, item_text, proposal_diff,
};
pub use save_file::{PageItem, PageSave, PageSaved, save_file};
pub use sync::{RemoteReport, sync};
pub use tidy::{
    ArchiveReason, MAX_TIDY_STEPS, OpItem, StepRef, StepResult, TidyArgs, TidyOp, TidyOutcome,
    TidyProposal, TidyStep, max_archive, propose_tidy, tidy_ops, tidy_preview,
};
