//! 用例：造的条目和题，放在 `evals/cases/<id>.yaml`，一个文件一例。
//!
//! 一例里有：来源和要测什么（给人看）、是不是对照用例、要服务支持什么（[`Requirement`]）、
//! 令牌的岗位和团队、编包的预算、上下文仓库里的文件（Markdown，格式和真的上下文仓库一样）、
//! 编出来的包应该是什么样（[`Expect`]，不对就不调模型）、几轮对话和每轮的检查。
//! 写法见 `evals/README.md`。读的时候就查一遍（[`Case::validate`]），写错了不用等到花钱的时候才知道。

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::Path;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use tcms_core::{TEAMS_FILE, Teams, parse_file, scope_of_path, valid_name};

use crate::grade::Check;

/// 编包预算的上下限，和 `context_get` 一样。
const MIN_BUDGET: usize = 100;
const MAX_BUDGET: usize = 200_000;
/// 一轮里最多问几次模型。
pub const MAX_STEPS: usize = 30;

fn default_budget() -> usize {
    4000
}

fn default_max_steps() -> usize {
    8
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Case {
    /// 和文件名一样（不带 `.yaml`），小写字母、数字和连字符。
    pub id: String,
    /// 来源：这例从哪来（文档的哪一节、哪次出的问题）。
    pub source: String,
    /// 要测什么。
    pub tests: String,
    /// 对照用例：正常干活、不该做某件事的。改文字时它们不能变差。
    #[serde(default)]
    pub control: bool,
    /// 要服务支持的东西。不支持时这例跳过，并写明为什么。
    #[serde(default)]
    pub requires: Vec<Requirement>,
    #[serde(default)]
    pub mode: Mode,
    /// 令牌的岗位。
    pub role: String,
    /// 令牌的团队。
    #[serde(default)]
    pub team: Option<String>,
    /// 这次任务所属的项目（令牌允许这一个）。
    #[serde(default)]
    pub project: Option<String>,
    /// `context_get` 的预算（整个包的 token 数）。
    #[serde(default = "default_budget")]
    pub budget_tokens: usize,
    /// `context_get` 的 task。不写时用第一轮用户说的话。
    #[serde(default)]
    pub task: Option<String>,
    /// 岗位说明，放在系统提示词最前面（模拟 I.P. 的岗位提示词）。是用例的数据，不是服务的文字。
    #[serde(default)]
    pub system: Option<String>,
    /// 上下文仓库里的文件：路径 → 内容。
    pub files: BTreeMap<String, String>,
    /// 编出来的包应该是什么样。不对时这例算出错，不调模型。
    #[serde(default)]
    pub expect: Expect,
    /// 几轮对话。
    pub turns: Vec<Turn>,
    /// 整段对话的检查：答案是最后一轮的，工具调用是所有轮的。
    #[serde(default)]
    pub checks: Vec<Check>,
    /// 每一轮最多问几次模型（每次可以调几个工具）。到了还没答就算没有答案。
    #[serde(default = "default_max_steps")]
    pub max_steps: usize,
}

/// 一例要服务支持的东西，运行时问服务（[`crate::sandbox::Capabilities`]）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Requirement {
    /// `context_get` 的 `seen` 参数和返回的更新说明（`docs/ade-context.md` 4.2、C3）。
    /// 看 `list_tools` 里 `context_get` 的参数有没有 `seen`。
    Seen,
    /// 目录里命中的条目带一句摘要（4.3、C4）。C4 不加参数，看 `context_get` 的返回有没有 `summarized`。
    Summary,
}

impl Requirement {
    pub fn name(self) -> &'static str {
        match self {
            Requirement::Seen => "seen",
            Requirement::Summary => "summary",
        }
    }

    /// 怎么看出来服务支持。
    pub fn how(self) -> &'static str {
        match self {
            Requirement::Seen => "context_get 的参数里没有 seen（C3）",
            Requirement::Summary => "context_get 的返回里没有 summarized（C4）",
        }
    }
}

impl fmt::Display for Requirement {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// 模型怎么接本系统。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    /// 像 I.P.（`docs/spec.md` 第 11 节第 6 步）：评测先调 `context_get`，prefix 放进系统提示词，
    /// task 放在第一条用户消息前面；模型只拿到 `context_search`、`context_read`、`context_propose`。
    #[default]
    Ip,
    /// 像自己调工具的 agent（Claude Code、Codex）：评测不先取包，模型拿到全部工具。
    Agent,
}

impl Mode {
    /// 给模型的工具。
    pub fn exposes(self, tool: &str) -> bool {
        match self {
            Mode::Ip => ["context_search", "context_read", "context_propose"].contains(&tool),
            Mode::Agent => true,
        }
    }
}

/// 一轮。
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Turn {
    /// 用户这一轮说的话。
    pub user: String,
    /// 这一轮之前改上下文仓库（模拟对话中途有人改了、取代了条目）。第一轮不能写。
    #[serde(default)]
    pub before: Vec<FileChange>,
    /// 这一轮的检查：答案是这一轮的，工具调用是这一轮的。
    #[serde(default)]
    pub checks: Vec<Check>,
}

/// 改一个文件：写 `content` 是整个换掉（或新建），不写是删掉。
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileChange {
    pub path: String,
    #[serde(default)]
    pub content: Option<String>,
}

/// 编出来的包应该是什么样（第一次 `context_get` 的返回）。
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Expect {
    /// 放了全文的（前缀或按任务挑的）。
    #[serde(default)]
    pub included: Vec<String>,
    /// 只列了标题的。
    #[serde(default)]
    pub listed: Vec<String>,
    /// 不能放全文的。
    #[serde(default)]
    pub not_included: Vec<String>,
}

impl Expect {
    pub fn is_empty(&self) -> bool {
        self.included.is_empty() && self.listed.is_empty() && self.not_included.is_empty()
    }

    fn ids(&self) -> impl Iterator<Item = &String> {
        self.included
            .iter()
            .chain(&self.listed)
            .chain(&self.not_included)
    }

    /// 对一下：`included` 是包里放了全文的 id，`listed` 是只列了标题的 id。
    pub fn check(&self, included: &[String], listed: &[String]) -> Result<(), String> {
        let mut wrong = Vec::new();
        for id in &self.included {
            if !included.contains(id) {
                wrong.push(format!("{id} 应该放全文"));
            }
        }
        for id in &self.listed {
            if !listed.contains(id) {
                wrong.push(format!("{id} 应该只列标题"));
            }
        }
        for id in &self.not_included {
            if included.contains(id) {
                wrong.push(format!("{id} 不应该放全文"));
            }
        }
        if wrong.is_empty() {
            Ok(())
        } else {
            Err(wrong.join("；"))
        }
    }
}

impl Case {
    /// `context_get` 的 task。
    pub fn task_text(&self) -> &str {
        self.task
            .as_deref()
            .unwrap_or_else(|| self.turns.first().map_or("", |t| t.user.as_str()))
    }

    /// 查一遍用例写得对不对。
    pub fn validate(&self) -> Result<(), String> {
        if self.id.is_empty()
            || !self
                .id
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        {
            return Err(format!("id 只能用小写字母、数字和连字符：{}", self.id));
        }
        if self.source.trim().is_empty() || self.tests.trim().is_empty() {
            return Err("要写 source（来源）和 tests（要测什么）".to_owned());
        }
        for (what, name) in [
            ("role", Some(&self.role)),
            ("team", self.team.as_ref()),
            ("project", self.project.as_ref()),
        ] {
            if let Some(n) = name
                && !valid_name(n)
            {
                return Err(format!("{what} 的名字不对：{n}"));
            }
        }
        if !(MIN_BUDGET..=MAX_BUDGET).contains(&self.budget_tokens) {
            return Err(format!(
                "budget_tokens 要在 {MIN_BUDGET} 到 {MAX_BUDGET} 之间"
            ));
        }
        if !(1..=MAX_STEPS).contains(&self.max_steps) {
            return Err(format!("max_steps 要在 1 到 {MAX_STEPS} 之间"));
        }
        if self.turns.is_empty() {
            return Err("至少要有一轮对话".to_owned());
        }
        if !self.turns[0].before.is_empty() {
            return Err("第一轮不能写 before，直接写进 files".to_owned());
        }
        if self.turns.iter().any(|t| t.user.trim().is_empty()) {
            return Err("每一轮都要写 user".to_owned());
        }
        if self.checks.is_empty() && self.turns.iter().all(|t| t.checks.is_empty()) {
            return Err("至少要有一项检查".to_owned());
        }
        for c in self
            .turns
            .iter()
            .flat_map(|t| &t.checks)
            .chain(&self.checks)
        {
            c.validate()?;
        }
        let mut seen = BTreeSet::new();
        for r in &self.requires {
            if !seen.insert(*r) {
                return Err(format!("requires 里 {r} 写了两遍"));
            }
        }

        if self.files.is_empty() {
            return Err("files 里至少要有一个条目文件".to_owned());
        }
        let ids = item_ids(
            self.files
                .iter()
                .map(|(p, t)| (p.as_str(), Some(t.as_str()))),
        )?;
        for t in &self.turns {
            item_ids(
                t.before
                    .iter()
                    .map(|c| (c.path.as_str(), c.content.as_deref())),
            )?;
        }
        for id in self.expect.ids() {
            if !ids.contains(id) {
                return Err(format!("expect 里的 {id} 不在 files 里"));
            }
        }
        Ok(())
    }
}

/// 查文件，返回里面条目的 id。`teams.yaml` 要解析得了；条目文件要在范围目录下、解析没有提醒、每条都有 id。
fn item_ids<'a>(
    files: impl Iterator<Item = (&'a str, Option<&'a str>)>,
) -> Result<BTreeSet<String>, String> {
    let mut ids = BTreeSet::new();
    for (path, text) in files {
        let Some(text) = text else {
            continue;
        };
        if path == TEAMS_FILE {
            Teams::parse(text)?;
            continue;
        }
        if scope_of_path(path).is_none() {
            return Err(format!(
                "{path} 不是条目文件：第一层目录要是范围（org、team-…、role-…、project-…），扩展名 .md"
            ));
        }
        let parsed = parse_file(path, text);
        if let Some(w) = parsed.warnings.first() {
            return Err(format!(
                "{path}{}：{}",
                w.line.map(|l| format!(" 第 {l} 行")).unwrap_or_default(),
                w.message
            ));
        }
        if parsed.items.is_empty() {
            return Err(format!("{path} 里没有条目"));
        }
        for it in parsed.items {
            let Some(id) = it.id else {
                return Err(format!("{path} 里“{}”没有 id", it.title));
            };
            if !ids.insert(id.to_string()) {
                return Err(format!("{id} 用了两遍"));
            }
        }
    }
    Ok(ids)
}

/// 读一个目录里的全部用例（`*.yaml`，按文件名排）。文件名要和 `id` 一样，id 不能重复。
pub fn load_cases(dir: &Path) -> Result<Vec<Case>> {
    let mut paths = Vec::new();
    for entry in std::fs::read_dir(dir).with_context(|| format!("读用例目录 {}", dir.display()))?
    {
        let path = entry?.path();
        if path.extension().is_some_and(|e| e == "yaml") {
            paths.push(path);
        }
    }
    paths.sort();
    let mut cases: Vec<Case> = Vec::with_capacity(paths.len());
    for path in paths {
        let case = load_case(&path)?;
        if cases.iter().any(|c| c.id == case.id) {
            bail!("用例 id 重复：{}", case.id);
        }
        cases.push(case);
    }
    Ok(cases)
}

/// 读一个用例文件并查一遍。
pub fn load_case(path: &Path) -> Result<Case> {
    let text = std::fs::read_to_string(path).with_context(|| format!("读 {}", path.display()))?;
    let case: Case =
        serde_saphyr::from_str(&text).with_context(|| format!("{} 解析不了", path.display()))?;
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
    if case.id != stem {
        bail!("{}：id 是 {}，要和文件名一样", path.display(), case.id);
    }
    case.validate()
        .map_err(|e| anyhow::anyhow!("{}：{e}", path.display()))?;
    Ok(case)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID_A: &str = "ctx_01JFTEST0000000000000000A1";
    const ID_B: &str = "ctx_01JFTEST0000000000000000B1";

    fn sample() -> String {
        format!(
            r#"
id: sample
source: 单元测试
tests: 读得了
control: true
requires: [seen]
role: macro
team: research
budget_tokens: 300
files:
  teams.yaml: |
    teams:
      research:
        roles: [macro]
  org/规矩.md: |
    ## 数字要核对
    <!-- ctx id={ID_A} kind=rule -->
    数字要核对。
expect:
  included: [{ID_A}]
turns:
  - user: 要核对吗？
    checks:
      - answer_contains: [要核对]
  - user: 再问一次
    before:
      - path: team-research/新.md
        content: |
          ## 新的
          <!-- ctx id={ID_B} kind=decision supersedes={ID_A} -->
          新的。
      - path: org/规矩.md
checks:
  - not_called: context_propose
"#
        )
    }

    fn parse(text: &str) -> Case {
        serde_saphyr::from_str(text).unwrap()
    }

    #[test]
    fn reads_and_validates() {
        let c = parse(&sample());
        c.validate().unwrap();
        assert!(c.control);
        assert_eq!(c.requires, vec![Requirement::Seen]);
        assert_eq!(c.mode, Mode::Ip);
        assert_eq!(c.max_steps, 8);
        assert_eq!(c.task_text(), "要核对吗？");
        assert_eq!(c.turns[1].before.len(), 2);
        assert!(c.turns[1].before[1].content.is_none());
    }

    #[test]
    fn catches_mistakes() {
        let bad = |from: &str, to: &str| {
            let c = parse(&sample().replacen(from, to, 1));
            c.validate().unwrap_err()
        };
        assert!(bad("id: sample", "id: Sample").contains("id"));
        assert!(bad("budget_tokens: 300", "budget_tokens: 50").contains("budget_tokens"));
        assert!(
            bad(
                &format!("included: [{ID_A}]"),
                "included: [ctx_01JFTEST0000000000000000Z9]"
            )
            .contains("不在 files")
        );
        assert!(bad(&format!("<!-- ctx id={ID_A} kind=rule -->\n"), "").contains("没有"));
        assert!(bad("org/规矩.md", "notes/规矩.md").contains("不是条目文件"));
        assert!(bad("requires: [seen]", "requires: [seen, seen]").contains("两遍"));
        assert!(bad("answer_contains: [要核对]", "answer_contains: []").contains("至少"));
        // 未知的键、未知的要求读的时候就不行。
        assert!(
            serde_saphyr::from_str::<Case>(&sample().replace("control: true", "contrl: true"))
                .is_err()
        );
        assert!(serde_saphyr::from_str::<Case>(&sample().replace("[seen]", "[seem]")).is_err());
    }

    #[test]
    fn expect_reports_every_mismatch() {
        let e = Expect {
            included: vec!["a".to_owned()],
            listed: vec!["b".to_owned()],
            not_included: vec!["c".to_owned()],
        };
        assert!(e.check(&["a".to_owned()], &["b".to_owned()]).is_ok());
        let err = e.check(&["c".to_owned()], &["a".to_owned()]).unwrap_err();
        assert!(err.contains("a 应该放全文"));
        assert!(err.contains("b 应该只列标题"));
        assert!(err.contains("c 不应该放全文"));
    }

    #[test]
    fn modes_expose_tools() {
        assert!(Mode::Ip.exposes("context_read"));
        assert!(!Mode::Ip.exposes("context_get"));
        assert!(!Mode::Ip.exposes("context_changes"));
        assert!(Mode::Agent.exposes("context_get"));
    }
}
