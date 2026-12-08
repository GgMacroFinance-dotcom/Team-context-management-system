//! 结果：每跑一次一行 JSON（`results.jsonl`），跑完写一份给人看的汇总（`summary.md`），可以和之前的结果（基线）比。
//!
//! 照 T3 Code `evals/` 的规则：每例跑几次，过半失败算失败；看和同一模型的基线比有没有变差，不看绝对分数。

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::grade::{CheckOutcome, Status, ToolCall, Verdict, verdict};
use crate::model::{Message, Usage};

/// 结果文件名。
pub const RESULTS_FILE: &str = "results.jsonl";
/// 汇总文件名。
pub const SUMMARY_FILE: &str = "summary.md";

/// 跑一次的记录，`results.jsonl` 里的一行。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Record {
    pub case: String,
    /// 是不是对照用例。
    #[serde(default)]
    pub control: bool,
    /// 第几次，从 1 开始。
    pub sample: usize,
    pub model: String,
    pub status: Status,
    /// 跳过、出错的原因。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// 开始的时间（Unix 毫秒）。
    #[serde(default)]
    pub started_ms: u64,
    #[serde(default)]
    pub duration_ms: u64,
    /// 服务端文字的版本。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub texts: Option<Texts>,
    #[serde(default)]
    pub turns: Vec<TurnRecord>,
    /// 整段对话的检查。
    #[serde(default)]
    pub checks: Vec<CheckOutcome>,
    #[serde(default)]
    pub usage: Usage,
    /// 整段对话（系统提示词、用户、模型、工具结果），排查用。
    #[serde(default)]
    pub messages: Vec<Message>,
    /// 出错时 `tcms serve` 的标准错误（最后一段）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_log: Option<String>,
}

/// 服务端文字的版本：改了 `INSTRUCTIONS`、工具描述，哈希会变。包头在每例的系统提示词里（`messages`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Texts {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_version: Option<String>,
    pub instructions_sha256: String,
    pub tools_sha256: String,
}

/// 一轮。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TurnRecord {
    pub user: String,
    /// 这一轮之前追加的更新说明（C3）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update: Option<String>,
    pub answer: Option<String>,
    /// 问了模型几次。
    pub steps: usize,
    pub calls: Vec<ToolCall>,
    pub checks: Vec<CheckOutcome>,
}

impl Record {
    /// 没过的检查：（第几轮，没有时是整段对话的；检查）。
    pub fn failed_checks(&self) -> impl Iterator<Item = (Option<usize>, &CheckOutcome)> {
        self.turns
            .iter()
            .enumerate()
            .flat_map(|(i, t)| t.checks.iter().map(move |c| (Some(i + 1), c)))
            .chain(self.checks.iter().map(|c| (None, c)))
            .filter(|(_, c)| !c.passed)
    }
}

/// 读基线只看这几样，别的字段以后改了也读得了。
#[derive(Debug, Clone, Deserialize)]
pub struct RecordHead {
    pub case: String,
    pub model: String,
    pub status: Status,
}

impl From<&Record> for RecordHead {
    fn from(r: &Record) -> Self {
        Self {
            case: r.case.clone(),
            model: r.model.clone(),
            status: r.status,
        }
    }
}

/// 读之前的结果：给目录时读里面的 `results.jsonl`。
pub fn load_baseline(path: &Path) -> Result<(PathBuf, Vec<RecordHead>)> {
    let file = if path.is_dir() {
        path.join(RESULTS_FILE)
    } else {
        path.to_owned()
    };
    let text =
        std::fs::read_to_string(&file).with_context(|| format!("读基线 {}", file.display()))?;
    let mut out = Vec::new();
    for (i, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        out.push(
            serde_json::from_str(line)
                .with_context(|| format!("{} 第 {} 行读不了", file.display(), i + 1))?,
        );
    }
    Ok((file, out))
}

/// 一例几次合起来。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaseTally {
    pub pass: usize,
    /// 不算跳过的次数。
    pub runs: usize,
    pub verdict: Verdict,
}

/// 按例合起来。
pub fn tally<'a>(records: impl IntoIterator<Item = &'a RecordHead>) -> BTreeMap<String, CaseTally> {
    let mut by_case: BTreeMap<String, Vec<Status>> = BTreeMap::new();
    for r in records {
        by_case.entry(r.case.clone()).or_default().push(r.status);
    }
    by_case
        .into_iter()
        .map(|(case, statuses)| {
            let t = CaseTally {
                pass: statuses.iter().filter(|s| **s == Status::Pass).count(),
                runs: statuses.iter().filter(|s| **s != Status::Skipped).count(),
                verdict: verdict(statuses.iter().copied()),
            };
            (case, t)
        })
        .collect()
}

/// 和基线比，这一例变了没有。
pub fn change(now: &CaseTally, base: Option<&CaseTally>) -> &'static str {
    let Some(base) = base else {
        return "基线没有这例";
    };
    use Verdict::*;
    match (base.verdict, now.verdict) {
        (Skipped, _) | (_, Skipped) => "—",
        (Fail, Pass) => "变好",
        (Pass, Fail) => "变差",
        (a, b) if a != b => "判不了",
        _ => {
            // 结论一样时比通过的比例：now.pass / now.runs 对 base.pass / base.runs。
            let (n, b) = (now.pass * base.runs, base.pass * now.runs);
            match n.cmp(&b) {
                std::cmp::Ordering::Greater => "通过的多了",
                std::cmp::Ordering::Less => "通过的少了",
                std::cmp::Ordering::Equal => "不变",
            }
        }
    }
}

/// 汇总要的东西。
pub struct Summary<'a> {
    pub records: &'a [Record],
    pub samples: usize,
    pub date: String,
    pub baseline: Option<(&'a Path, &'a [RecordHead])>,
}

impl Summary<'_> {
    /// 写成 Markdown。
    pub fn markdown(&self) -> String {
        let mut s = String::from("# 评测结果\n\n");
        let models: BTreeSet<&str> = self.records.iter().map(|r| r.model.as_str()).collect();
        let models: Vec<&str> = models.into_iter().collect();
        let _ = writeln!(s, "- 模型：{}", or_none(&models.join("、")));
        let _ = writeln!(
            s,
            "- 日期：{}；每例 {} 次，过半失败算失败",
            self.date, self.samples
        );
        let texts: BTreeSet<String> = self
            .records
            .iter()
            .filter_map(|r| r.texts.as_ref())
            .map(|t| {
                format!(
                    "tcms {}，INSTRUCTIONS {}，工具定义 {}",
                    t.server_version.as_deref().unwrap_or("?"),
                    short(&t.instructions_sha256),
                    short(&t.tools_sha256)
                )
            })
            .collect();
        let _ = writeln!(
            s,
            "- 服务端的文字（SHA-256 前 12 位）：{}",
            or_none(&texts.into_iter().collect::<Vec<_>>().join("；"))
        );
        let mut usage = Usage::default();
        for r in self.records {
            usage.add(r.usage);
        }
        let _ = writeln!(
            s,
            "- token（提供方报的）：输入 {}，输出 {}",
            usage.prompt_tokens, usage.completion_tokens
        );

        let heads: Vec<RecordHead> = self.records.iter().map(RecordHead::from).collect();
        let now = tally(&heads);
        let base = self.baseline.map(|(path, recs)| {
            let base_models: BTreeSet<&str> = recs.iter().map(|r| r.model.as_str()).collect();
            let _ = writeln!(
                s,
                "- 基线：{}（模型 {}）",
                path.display(),
                or_none(&base_models.iter().copied().collect::<Vec<_>>().join("、"))
            );
            let same: BTreeSet<&str> = models.iter().copied().collect();
            if base_models != same {
                let _ = writeln!(
                    s,
                    "\n> 基线和这次的模型不一样。规则是和同一模型的基线比，下面的“变化”只作参考。"
                );
            }
            tally(recs)
        });

        let count = |v: Verdict| now.values().filter(|t| t.verdict == v).count();
        let _ = writeln!(
            s,
            "\n通过 {} 例，失败 {} 例，判不了 {} 例，跳过 {} 例。\n",
            count(Verdict::Pass),
            count(Verdict::Fail),
            count(Verdict::Error),
            count(Verdict::Skipped)
        );

        let controls: BTreeSet<&str> = self
            .records
            .iter()
            .filter(|r| r.control)
            .map(|r| r.case.as_str())
            .collect();
        s.push_str("## 每例\n\n");
        if base.is_some() {
            s.push_str("| 用例 | 对照 | 通过 | 结论 | 基线 | 变化 |\n| --- | --- | --- | --- | --- | --- |\n");
        } else {
            s.push_str("| 用例 | 对照 | 通过 | 结论 |\n| --- | --- | --- | --- |\n");
        }
        for (case, t) in &now {
            let control = if controls.contains(case.as_str()) {
                "是"
            } else {
                ""
            };
            let _ = write!(
                s,
                "| {case} | {control} | {} | {} |",
                fraction(t),
                t.verdict.label()
            );
            if let Some(base) = &base {
                let b = base.get(case);
                let _ = write!(
                    s,
                    " {} | {} |",
                    b.map_or("—".to_owned(), |b| format!(
                        "{} {}",
                        fraction(b),
                        b.verdict.label()
                    )),
                    change(t, b)
                );
            }
            s.push('\n');
        }
        if let Some(base) = &base {
            let gone: Vec<&str> = base
                .keys()
                .filter(|c| !now.contains_key(*c))
                .map(String::as_str)
                .collect();
            if !gone.is_empty() {
                let _ = writeln!(s, "\n基线里有、这次没跑的：{}", gone.join("、"));
            }
        }

        let skipped: Vec<&Record> = self
            .records
            .iter()
            .filter(|r| r.status == Status::Skipped)
            .collect();
        if !skipped.is_empty() {
            s.push_str("\n## 跳过的\n\n");
            for r in skipped {
                let _ = writeln!(s, "- {}：{}", r.case, r.reason.as_deref().unwrap_or(""));
            }
        }
        let errors: Vec<&Record> = self
            .records
            .iter()
            .filter(|r| r.status == Status::Error)
            .collect();
        if !errors.is_empty() {
            s.push_str("\n## 出错的\n\n");
            for r in errors {
                let _ = writeln!(
                    s,
                    "- {} 第 {} 次：{}",
                    r.case,
                    r.sample,
                    one_line(r.reason.as_deref().unwrap_or(""))
                );
            }
        }
        let mut failed = String::new();
        for r in self.records.iter().filter(|r| r.status == Status::Fail) {
            for (turn, c) in r.failed_checks() {
                let at = turn
                    .map(|t| format!("第 {t} 轮"))
                    .unwrap_or_else(|| "整段".to_owned());
                let _ = writeln!(
                    failed,
                    "- {} 第 {} 次，{at}：{}{}",
                    r.case,
                    r.sample,
                    c.check,
                    c.detail
                        .as_deref()
                        .map(|d| format!("（{}）", one_line(d)))
                        .unwrap_or_default()
                );
            }
        }
        if !failed.is_empty() {
            s.push_str("\n## 没过的检查\n\n");
            s.push_str(&failed);
        }
        s
    }
}

fn fraction(t: &CaseTally) -> String {
    if t.runs == 0 {
        "—".to_owned()
    } else {
        format!("{}/{}", t.pass, t.runs)
    }
}

fn short(hash: &str) -> &str {
    hash.get(..12).unwrap_or(hash)
}

fn or_none(s: &str) -> &str {
    if s.is_empty() { "无" } else { s }
}

/// 换行换成空格，截到 300 字（汇总里一条一行）。
fn one_line(s: &str) -> String {
    let flat: String = s
        .chars()
        .map(|c| if c == '\n' || c == '\r' { ' ' } else { c })
        .collect();
    if flat.chars().count() > 300 {
        format!("{}…", flat.chars().take(300).collect::<String>())
    } else {
        flat
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(case: &str, sample: usize, status: Status) -> Record {
        Record {
            case: case.to_owned(),
            control: case.contains("control"),
            sample,
            model: "m1".to_owned(),
            status,
            reason: match status {
                Status::Skipped => Some("服务不支持这例要的：seen".to_owned()),
                Status::Error => Some("问模型\n连不上".to_owned()),
                _ => None,
            },
            started_ms: 0,
            duration_ms: 0,
            texts: Some(Texts {
                server_version: Some("0.1.0".to_owned()),
                instructions_sha256: "a".repeat(64),
                tools_sha256: "b".repeat(64),
            }),
            turns: vec![TurnRecord {
                user: "问".to_owned(),
                update: None,
                answer: Some("答".to_owned()),
                steps: 1,
                calls: vec![],
                checks: vec![CheckOutcome {
                    check: "答案里有：要核对".to_owned(),
                    passed: status != Status::Fail,
                    detail: (status == Status::Fail).then(|| "缺：要核对".to_owned()),
                }],
            }],
            checks: vec![],
            usage: Usage {
                prompt_tokens: 100,
                completion_tokens: 10,
            },
            messages: vec![],
            server_log: None,
        }
    }

    #[test]
    fn record_round_trips_and_baseline_reads_old_lines() {
        let r = rec("a", 1, Status::Fail);
        let line = serde_json::to_string(&r).unwrap();
        let back: Record = serde_json::from_str(&line).unwrap();
        assert_eq!(back.status, Status::Fail);
        assert_eq!(back.failed_checks().count(), 1);
        // 基线只要这几个字段。
        let head: RecordHead =
            serde_json::from_str(r#"{"case":"a","model":"m","status":"pass","new_field":1}"#)
                .unwrap();
        assert_eq!(head.status, Status::Pass);

        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(RESULTS_FILE),
            format!(
                "{line}\n\n{}\n",
                serde_json::to_string(&rec("b", 1, Status::Pass)).unwrap()
            ),
        )
        .unwrap();
        let (file, heads) = load_baseline(dir.path()).unwrap();
        assert!(file.ends_with(RESULTS_FILE));
        assert_eq!(heads.len(), 2);
        std::fs::write(dir.path().join("bad.jsonl"), "{}\n").unwrap();
        assert!(load_baseline(&dir.path().join("bad.jsonl")).is_err());
    }

    #[test]
    fn tally_and_change() {
        let heads: Vec<RecordHead> = [
            rec("a", 1, Status::Pass),
            rec("a", 2, Status::Fail),
            rec("a", 3, Status::Pass),
            rec("b", 1, Status::Skipped),
        ]
        .iter()
        .map(RecordHead::from)
        .collect();
        let t = tally(&heads);
        assert_eq!(
            t["a"],
            CaseTally {
                pass: 2,
                runs: 3,
                verdict: Verdict::Pass
            }
        );
        assert_eq!(t["b"].verdict, Verdict::Skipped);
        let pass = |pass, runs| CaseTally {
            pass,
            runs,
            verdict: verdict(
                std::iter::repeat_n(Status::Pass, pass)
                    .chain(std::iter::repeat_n(Status::Fail, runs - pass)),
            ),
        };
        assert_eq!(change(&pass(3, 3), None), "基线没有这例");
        assert_eq!(change(&pass(3, 3), Some(&pass(0, 3))), "变好");
        assert_eq!(change(&pass(0, 3), Some(&pass(3, 3))), "变差");
        assert_eq!(change(&pass(3, 3), Some(&pass(2, 3))), "通过的多了");
        assert_eq!(change(&pass(4, 6), Some(&pass(2, 3))), "不变");
        assert_eq!(change(&pass(2, 3), Some(&pass(3, 3))), "通过的少了");
        assert_eq!(change(&t["b"], Some(&pass(3, 3))), "—");
    }

    #[test]
    fn summary_lists_everything() {
        let records = vec![
            rec("a", 1, Status::Pass),
            rec("a", 2, Status::Fail),
            rec("a", 3, Status::Pass),
            rec("b-control", 1, Status::Fail),
            rec("c", 1, Status::Skipped),
            rec("d", 1, Status::Error),
        ];
        let md = Summary {
            records: &records,
            samples: 3,
            date: "2026-12-08".to_owned(),
            baseline: None,
        }
        .markdown();
        assert!(md.contains("- 模型：m1"), "{md}");
        assert!(md.contains("每例 3 次，过半失败算失败"));
        assert!(md.contains("INSTRUCTIONS aaaaaaaaaaaa"));
        assert!(md.contains("输入 600，输出 60"));
        assert!(md.contains("通过 1 例，失败 1 例，判不了 1 例，跳过 1 例"));
        assert!(md.contains("| a |  | 2/3 | 通过 |"));
        assert!(md.contains("| b-control | 是 | 0/1 | 失败 |"));
        assert!(md.contains("- c：服务不支持这例要的：seen"));
        assert!(md.contains("- d 第 1 次：问模型 连不上"));
        assert!(md.contains("- a 第 2 次，第 1 轮：答案里有：要核对（缺：要核对）"));

        let mut base: Vec<RecordHead> = vec![
            RecordHead {
                case: "a".to_owned(),
                model: "m2".to_owned(),
                status: Status::Fail,
            },
            RecordHead {
                case: "gone".to_owned(),
                model: "m2".to_owned(),
                status: Status::Pass,
            },
        ];
        let path = PathBuf::from("old/results.jsonl");
        let md = Summary {
            records: &records,
            samples: 3,
            date: "2026-12-08".to_owned(),
            baseline: Some((&path, &base)),
        }
        .markdown();
        assert!(md.contains("基线和这次的模型不一样"));
        assert!(
            md.contains("| a |  | 2/3 | 通过 | 0/1 失败 | 变好 |"),
            "{md}"
        );
        assert!(md.contains("| b-control | 是 | 0/1 | 失败 | — | 基线没有这例 |"));
        assert!(md.contains("基线里有、这次没跑的：gone"));
        for b in &mut base {
            b.model = "m1".to_owned();
        }
        let md = Summary {
            records: &records,
            samples: 3,
            date: "2026-12-08".to_owned(),
            baseline: Some((&path, &base)),
        }
        .markdown();
        assert!(!md.contains("模型不一样"));
    }
}
