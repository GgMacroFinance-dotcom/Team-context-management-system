//! 给模型看的文字的评测（`docs/ade-context.md` 4.7、C8）。
//!
//! 包头、`INSTRUCTIONS`、五个工具的描述决定 agent 怎么用本系统。这里用造的条目和题，起真实的
//! `tcms serve --stdio`，用 MCP 客户端接一个 OpenAI 兼容的模型跑，按普通的 Rust 函数判分。
//!
//! - 用例是数据（`evals/cases/*.yaml`，[`case`]），每例写来源、要测什么、是不是对照用例、要服务支持什么。
//! - 跑一例（[`run`]）：建临时上下文仓库、索引进随机 schema、发令牌（照 `tcms bench serve`），起
//!   `tcms serve --stdio`（[`sandbox`]）；系统提示词和工具定义都从服务端取（`INSTRUCTIONS`、`context_get`
//!   的 prefix、`list_tools` 的描述），评测里不抄一份；小的工具调用循环（[`model`]）；判分（[`grade`]）。
//! - 每例跑几次，过半失败算失败；和同一模型的基线比（[`report`]）。
//! - 要花钱，不进 CI。CI 只跑判分、读用例、写汇总的单元测试，和用假模型跑通整个循环的测试。

pub mod case;
pub mod grade;
pub mod model;
pub mod report;
pub mod run;
pub mod sandbox;

pub use case::{Case, load_cases};
pub use grade::{Check, CheckOutcome, Observed, Status, ToolCall, Verdict};
pub use model::{ModelClient, ModelConfig};
pub use report::{Record, Summary};
pub use run::{RunContext, run_case};
pub use sandbox::Sandbox;
