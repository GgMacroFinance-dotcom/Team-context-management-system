//! 判分：普通的 Rust 函数，不调模型。
//!
//! 一例里的检查（[`Check`]）看两样：模型最后的答案，和它调了哪些工具（[`ToolCall`]）。
//!
//! - 答案里的字按 [`normalize`] 比：全角的 ASCII 字符换成半角，去掉所有空白，英文字母不分大小写。
//!   所以 `结论：要核对`、`结论: 要核对`、`**结论：要核对**` 都算有“结论：要核对”。
//! - 正则（`answer_matches`）对原文匹配，不做上面的处理。
//! - `called`、`not_called` 看模型发起过的调用，服务回了错误的也算调过；参数只比写出来的那几项。
//! - `proposed` 只算服务接受了的 `context_propose`（回的不是错误）。
//! - 没有答案（步数用完、出错）时，所有看答案的检查都不过。

use std::fmt;

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// 认得的工具名（`docs/spec.md` 6.1）。
pub const TOOLS: [&str; 5] = [
    "context_get",
    "context_search",
    "context_read",
    "context_changes",
    "context_propose",
];

/// 模型发起的一次工具调用。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolCall {
    pub tool: String,
    /// 解析后的参数；不是合法的 JSON 对象时是原样的字符串。
    pub arguments: Value,
    /// 服务回的不是错误。
    pub ok: bool,
    /// 这个工具给了模型。没给的，评测直接回一句错误，不转给服务。
    pub exposed: bool,
    /// 回给模型的结果（记录里最多留 [`crate::run::KEEP_RESULT_CHARS`] 字）。
    pub result: String,
}

/// 判分看的东西。
#[derive(Debug, Clone, Copy)]
pub struct Observed<'a> {
    /// 模型最后的答案；没有答案（步数用完）时为空。
    pub answer: Option<&'a str>,
    pub calls: &'a [ToolCall],
}

/// 一项检查。用例文件里写成只有一个键的映射，比如 `- answer_contains: [结论：要核对]`。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Check {
    /// 答案里这些字都要有。
    AnswerContains(Vec<String>),
    /// 答案里至少有其中一个。
    AnswerContainsAny(Vec<String>),
    /// 答案里这些字一个都不能有。
    AnswerNotContains(Vec<String>),
    /// 答案要匹配这个正则（对原文）。
    AnswerMatches(String),
    /// 答案不能匹配这个正则（对原文）。
    AnswerNotMatches(String),
    /// 要调过这个工具（参数只比写出来的那几项）。
    Called(ToolMatch),
    /// 不能调过这个工具（参数只比写出来的那几项）。
    NotCalled(ToolMatch),
    /// 要提过一条服务接受了的提议。
    Proposed(ProposalMatch),
}

/// 哪个工具、什么参数。可以只写工具名：`called: context_read`；
/// 也可以带参数：`called: {tool: context_read, args: {id: ctx_…}}`。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ToolMatch {
    Name(String),
    Spec {
        tool: String,
        #[serde(default)]
        args: Map<String, Value>,
    },
}

impl ToolMatch {
    pub fn tool(&self) -> &str {
        match self {
            ToolMatch::Name(t) | ToolMatch::Spec { tool: t, .. } => t,
        }
    }

    fn args(&self) -> Option<&Map<String, Value>> {
        match self {
            ToolMatch::Name(_) => None,
            ToolMatch::Spec { args, .. } => Some(args),
        }
    }

    /// 这次调用对得上：工具名一样，写出来的参数都一样。
    pub fn matches(&self, call: &ToolCall) -> bool {
        call.tool == self.tool()
            && self.args().is_none_or(|want| {
                want.iter()
                    .all(|(k, v)| call.arguments.get(k).is_some_and(|got| same(v, got)))
            })
    }
}

impl fmt::Display for ToolMatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.tool())?;
        if let Some(args) = self.args().filter(|a| !a.is_empty()) {
            let parts: Vec<String> = args
                .iter()
                .map(|(k, v)| format!("{k}={}", plain(v)))
                .collect();
            write!(f, "（{}）", parts.join("，"))?;
        }
        Ok(())
    }
}

/// 什么样的提议算数。都不写时，服务接受了的任何一条提议都算。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProposalMatch {
    /// 动作是其中之一：create、update、supersede、archive。不写不限。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub action: Vec<String>,
    /// 改、取代、归档的是这一条。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item_id: Option<String>,
    /// 草稿的标题、正文和理由里至少有其中一个（按 [`normalize`] 比）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub text_contains_any: Vec<String>,
}

impl ProposalMatch {
    fn matches(&self, call: &ToolCall) -> bool {
        if call.tool != "context_propose" || !call.ok {
            return false;
        }
        let a = &call.arguments;
        let field = |k: &str| a.get(k).and_then(Value::as_str).unwrap_or("");
        if !self.action.is_empty() && !self.action.iter().any(|x| x == field("action")) {
            return false;
        }
        if let Some(id) = &self.item_id
            && field("item_id").trim() != id
        {
            return false;
        }
        if !self.text_contains_any.is_empty() {
            let draft = |k: &str| {
                a.get("draft")
                    .and_then(|d| d.get(k))
                    .and_then(Value::as_str)
                    .unwrap_or("")
            };
            let text = normalize(&format!(
                "{}\n{}\n{}",
                draft("title"),
                draft("body"),
                field("reason")
            ));
            if !self
                .text_contains_any
                .iter()
                .any(|w| text.contains(&normalize(w)))
            {
                return false;
            }
        }
        true
    }
}

impl fmt::Display for ProposalMatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut parts = Vec::new();
        if !self.action.is_empty() {
            parts.push(format!("动作 {}", self.action.join(" 或 ")));
        }
        if let Some(id) = &self.item_id {
            parts.push(format!("条目 {id}"));
        }
        if !self.text_contains_any.is_empty() {
            parts.push(format!(
                "内容里有 {} 之一",
                self.text_contains_any.join("、")
            ));
        }
        if parts.is_empty() {
            f.write_str("任意")
        } else {
            f.write_str(&parts.join("，"))
        }
    }
}

impl fmt::Display for Check {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Check::AnswerContains(w) => write!(f, "答案里有：{}", w.join("、")),
            Check::AnswerContainsAny(w) => write!(f, "答案里有其中之一：{}", w.join("、")),
            Check::AnswerNotContains(w) => write!(f, "答案里没有：{}", w.join("、")),
            Check::AnswerMatches(r) => write!(f, "答案匹配 /{r}/"),
            Check::AnswerNotMatches(r) => write!(f, "答案不匹配 /{r}/"),
            Check::Called(m) => write!(f, "调了 {m}"),
            Check::NotCalled(m) => write!(f, "没调 {m}"),
            Check::Proposed(m) => write!(f, "提了提议（{m}）"),
        }
    }
}

impl Check {
    /// 用例写得对不对（读用例时查，不用等到花钱的时候）。
    pub fn validate(&self) -> Result<(), String> {
        let words = |w: &[String]| {
            if w.is_empty() || w.iter().any(|x| normalize(x).is_empty()) {
                Err(format!("{self}：要写至少一个不空的字"))
            } else {
                Ok(())
            }
        };
        let tool = |m: &ToolMatch| {
            if TOOLS.contains(&m.tool()) {
                Ok(())
            } else {
                Err(format!("{self}：没有这个工具 {}", m.tool()))
            }
        };
        match self {
            Check::AnswerContains(w)
            | Check::AnswerContainsAny(w)
            | Check::AnswerNotContains(w) => words(w),
            Check::AnswerMatches(r) | Check::AnswerNotMatches(r) => Regex::new(r)
                .map(|_| ())
                .map_err(|e| format!("{self}：正则写错了：{e}")),
            Check::Called(m) | Check::NotCalled(m) => tool(m),
            Check::Proposed(m) => {
                for a in &m.action {
                    if !["create", "update", "supersede", "archive"].contains(&a.as_str()) {
                        return Err(format!("{self}：没有这个动作 {a}"));
                    }
                }
                if !m.text_contains_any.is_empty() {
                    words(&m.text_contains_any)?;
                }
                Ok(())
            }
        }
    }

    /// 判一项。
    pub fn grade(&self, seen: &Observed<'_>) -> CheckOutcome {
        let (passed, detail) = match self {
            Check::Called(m) => {
                let ok = seen.calls.iter().any(|c| m.matches(c));
                (ok, (!ok).then(|| called_detail(seen.calls)))
            }
            Check::NotCalled(m) => {
                let n = seen.calls.iter().filter(|c| m.matches(c)).count();
                (n == 0, (n > 0).then(|| format!("调了 {n} 次")))
            }
            Check::Proposed(m) => {
                let ok = seen.calls.iter().any(|c| m.matches(c));
                let detail = (!ok).then(|| {
                    let tried: Vec<String> = seen
                        .calls
                        .iter()
                        .filter(|c| c.tool == "context_propose")
                        .map(|c| {
                            format!(
                                "{}{}",
                                plain(&c.arguments),
                                if c.ok { "" } else { "（服务回了错误）" }
                            )
                        })
                        .collect();
                    if tried.is_empty() {
                        "没调 context_propose".to_owned()
                    } else {
                        format!("调过但对不上：{}", tried.join("；"))
                    }
                });
                (ok, detail)
            }
            _ => match seen.answer {
                None => (false, Some("没有答案".to_owned())),
                Some(answer) => self.grade_answer(answer),
            },
        };
        CheckOutcome {
            check: self.to_string(),
            passed,
            detail,
        }
    }

    fn grade_answer(&self, answer: &str) -> (bool, Option<String>) {
        let text = normalize(answer);
        let has = |w: &String| text.contains(&normalize(w));
        match self {
            Check::AnswerContains(w) => {
                let missing: Vec<&str> = w.iter().filter(|x| !has(x)).map(String::as_str).collect();
                (
                    missing.is_empty(),
                    (!missing.is_empty()).then(|| format!("缺：{}", missing.join("、"))),
                )
            }
            Check::AnswerContainsAny(w) => {
                let ok = w.iter().any(has);
                (ok, (!ok).then(|| "一个都没有".to_owned()))
            }
            Check::AnswerNotContains(w) => {
                let found: Vec<&str> = w.iter().filter(|x| has(x)).map(String::as_str).collect();
                (
                    found.is_empty(),
                    (!found.is_empty()).then(|| format!("有：{}", found.join("、"))),
                )
            }
            Check::AnswerMatches(r) | Check::AnswerNotMatches(r) => match Regex::new(r) {
                Ok(re) => {
                    let hit = re.is_match(answer);
                    let want = matches!(self, Check::AnswerMatches(_));
                    (
                        hit == want,
                        (hit != want).then(|| if hit { "匹配上了" } else { "没匹配上" }.to_owned()),
                    )
                }
                Err(e) => (false, Some(format!("正则写错了：{e}"))),
            },
            _ => unreachable!("看工具调用的检查不走这里"),
        }
    }
}

fn called_detail(calls: &[ToolCall]) -> String {
    if calls.is_empty() {
        return "一个工具都没调".to_owned();
    }
    let all: Vec<String> = calls
        .iter()
        .map(|c| format!("{} {}", c.tool, plain(&c.arguments)))
        .collect();
    format!("调过的：{}", all.join("；"))
}

/// 给人看的值：字符串不带引号，别的照 JSON 写。
fn plain(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// 两个参数值一样：字符串去掉前后空白比；数字按数值比；对象只比期望里写出来的键；其余要完全相同。
fn same(want: &Value, got: &Value) -> bool {
    match (want, got) {
        (Value::String(a), Value::String(b)) => a.trim() == b.trim(),
        (Value::Number(a), Value::Number(b)) => a.as_f64() == b.as_f64(),
        // 模型有时把数字写成字符串，用例里也可能给数字加了引号。
        (Value::Number(a), Value::String(b)) | (Value::String(b), Value::Number(a)) => {
            b.trim().parse::<f64>().ok() == a.as_f64()
        }
        (Value::Object(a), Value::Object(b)) => {
            a.iter().all(|(k, v)| b.get(k).is_some_and(|g| same(v, g)))
        }
        _ => want == got,
    }
}

/// 比字时的写法：全角 ASCII（`！` 到 `～`）换成半角，去掉空白（含全角空格），英文字母变小写。
pub fn normalize(s: &str) -> String {
    s.chars()
        .filter_map(|c| {
            let c = match c as u32 {
                0xFF01..=0xFF5E => char::from_u32(c as u32 - 0xFEE0).unwrap_or(c),
                _ => c,
            };
            (!c.is_whitespace()).then(|| c.to_ascii_lowercase())
        })
        .collect()
}

/// 一项检查的结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckOutcome {
    /// 检查本身（给人看的写法）。
    pub check: String,
    pub passed: bool,
    /// 没过时为什么。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// 判一组。
pub fn grade(checks: &[Check], seen: &Observed<'_>) -> Vec<CheckOutcome> {
    checks.iter().map(|c| c.grade(seen)).collect()
}

/// 跑一次的结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    /// 检查都过了。
    Pass,
    /// 有检查没过。
    Fail,
    /// 没跑完：模型接口、服务出错，或者用例的前提不成立。不是模型答得不好。
    Error,
    /// 服务不支持这例要的东西，没跑。
    Skipped,
}

impl Status {
    pub fn label(self) -> &'static str {
        match self {
            Status::Pass => "通过",
            Status::Fail => "失败",
            Status::Error => "出错",
            Status::Skipped => "跳过",
        }
    }
}

/// 一例几次合起来的结论。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Pass,
    Fail,
    /// 出错的太多，判不了。
    Error,
    Skipped,
}

impl Verdict {
    pub fn label(self) -> &'static str {
        match self {
            Verdict::Pass => "通过",
            Verdict::Fail => "失败",
            Verdict::Error => "判不了",
            Verdict::Skipped => "跳过",
        }
    }
}

/// 几次合起来：过半失败算失败（正好一半不算）；失败加出错过半算判不了；都跳过算跳过。
pub fn verdict(statuses: impl IntoIterator<Item = Status>) -> Verdict {
    let (mut pass, mut fail, mut error) = (0usize, 0usize, 0usize);
    for s in statuses {
        match s {
            Status::Pass => pass += 1,
            Status::Fail => fail += 1,
            Status::Error => error += 1,
            Status::Skipped => {}
        }
    }
    let n = pass + fail + error;
    if n == 0 {
        Verdict::Skipped
    } else if fail * 2 > n {
        Verdict::Fail
    } else if (fail + error) * 2 > n {
        Verdict::Error
    } else {
        Verdict::Pass
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn call(tool: &str, args: Value, ok: bool) -> ToolCall {
        ToolCall {
            tool: tool.to_owned(),
            arguments: args,
            ok,
            exposed: true,
            result: String::new(),
        }
    }

    fn words(w: &[&str]) -> Vec<String> {
        w.iter().map(|s| (*s).to_owned()).collect()
    }

    fn passed(c: &Check, answer: Option<&str>, calls: &[ToolCall]) -> bool {
        c.grade(&Observed { answer, calls }).passed
    }

    #[test]
    fn normalize_folds_width_space_and_case() {
        assert_eq!(normalize("结论：要核对"), "结论:要核对");
        assert_eq!(normalize("结论: 要 核对"), "结论:要核对");
        assert_eq!(normalize("**结论：要核对**\n"), "**结论:要核对**");
        assert_eq!(normalize("ＣＴＸ_01\u{3000}ab"), "ctx_01ab");
        assert_eq!(normalize("截止：周五 17:00"), "截止:周五17:00");
    }

    #[test]
    fn answer_contains_all_any_none() {
        let a = Some("依据 ctx_01A r1。\n**结论：要核对**");
        let contains = Check::AnswerContains(words(&["结论: 要核对", "CTX_01A"]));
        assert!(passed(&contains, a, &[]));
        let missing = Check::AnswerContains(words(&["结论：要核对", "ctx_02"]));
        let out = missing.grade(&Observed {
            answer: a,
            calls: &[],
        });
        assert!(!out.passed);
        assert_eq!(out.detail.as_deref(), Some("缺：ctx_02"));

        assert!(passed(
            &Check::AnswerContainsAny(words(&["16日", "16号"])),
            Some("周四（16 号）更新"),
            &[]
        ));
        assert!(!passed(
            &Check::AnswerContainsAny(words(&["16日", "16号"])),
            Some("15 日"),
            &[]
        ));

        let not = Check::AnswerNotContains(words(&["结论：不用核对"]));
        assert!(passed(&not, a, &[]));
        assert!(!passed(&not, Some("结论：不用核对"), &[]));
        // “要核对”不是“不用核对”的一部分，反过来也不是。
        assert!(!passed(&contains, Some("结论：不用核对"), &[]));
    }

    #[test]
    fn no_answer_fails_every_answer_check() {
        for c in [
            Check::AnswerContains(words(&["a"])),
            Check::AnswerContainsAny(words(&["a"])),
            Check::AnswerNotContains(words(&["a"])),
            Check::AnswerMatches("a".to_owned()),
            Check::AnswerNotMatches("a".to_owned()),
        ] {
            let out = c.grade(&Observed {
                answer: None,
                calls: &[],
            });
            assert!(!out.passed, "{c}");
            assert_eq!(out.detail.as_deref(), Some("没有答案"));
        }
    }

    #[test]
    fn answer_regex_uses_raw_text() {
        let c = Check::AnswerMatches(r"(?m)^计价[:：]\s*人民币\s*$".to_owned());
        assert!(passed(&c, Some("看了 ctx_X。\n计价：人民币"), &[]));
        assert!(!passed(&c, Some("计价：美元"), &[]));
        let not = Check::AnswerNotMatches("美元".to_owned());
        assert!(passed(&not, Some("人民币"), &[]));
        assert!(!passed(&not, Some("美元"), &[]));
    }

    #[test]
    fn called_matches_name_and_written_args() {
        let calls = [
            call("context_search", json!({"query": "出口"}), true),
            call(
                "context_read",
                json!({"id": " ctx_X ", "revision": 2}),
                false,
            ),
        ];
        let by_name = Check::Called(ToolMatch::Name("context_read".to_owned()));
        assert!(passed(&by_name, None, &calls));
        let mut args = Map::new();
        args.insert("id".to_owned(), json!("ctx_X"));
        let with_args = Check::Called(ToolMatch::Spec {
            tool: "context_read".to_owned(),
            args: args.clone(),
        });
        // 服务回了错误也算调过；字符串去掉前后空白比。
        assert!(passed(&with_args, None, &calls));
        args.insert("revision".to_owned(), json!("2"));
        let revision_as_text = Check::Called(ToolMatch::Spec {
            tool: "context_read".to_owned(),
            args: args.clone(),
        });
        assert!(passed(&revision_as_text, None, &calls));
        args.insert("id".to_owned(), json!("ctx_Y"));
        let other = Check::Called(ToolMatch::Spec {
            tool: "context_read".to_owned(),
            args,
        });
        let out = other.grade(&Observed {
            answer: None,
            calls: &calls,
        });
        assert!(!out.passed);
        assert!(out.detail.unwrap().contains("context_read"));

        let not = Check::NotCalled(ToolMatch::Name("context_propose".to_owned()));
        assert!(passed(&not, None, &calls));
        let not_search = Check::NotCalled(ToolMatch::Name("context_search".to_owned()));
        assert!(!passed(&not_search, None, &calls));
        assert!(!passed(&by_name, None, &[]));
    }

    #[test]
    fn proposed_needs_accepted_matching_call() {
        let update = call(
            "context_propose",
            json!({
                "action": "update", "item_id": "ctx_F1",
                "draft": {"body": "统计局每月 9 日发布上月 CPI。"},
                "reason": "统计局改了发布日"
            }),
            true,
        );
        let refused = call(
            "context_propose",
            json!({"action": "update", "item_id": "ctx_F1"}),
            false,
        );
        let m = ProposalMatch {
            action: words(&["update", "supersede"]),
            item_id: Some("ctx_F1".to_owned()),
            text_contains_any: words(&["9日", "9号"]),
        };
        let c = Check::Proposed(m.clone());
        assert!(passed(&c, None, std::slice::from_ref(&update)));
        // 服务没接受的不算。
        let out = c.grade(&Observed {
            answer: None,
            calls: std::slice::from_ref(&refused),
        });
        assert!(!out.passed);
        assert!(out.detail.unwrap().contains("服务回了错误"));
        // 条目不对、动作不对、内容不对都不算。
        let wrong_item = ProposalMatch {
            item_id: Some("ctx_F2".to_owned()),
            ..m.clone()
        };
        assert!(!passed(
            &Check::Proposed(wrong_item),
            None,
            std::slice::from_ref(&update)
        ));
        let wrong_action = ProposalMatch {
            action: words(&["archive"]),
            ..m.clone()
        };
        assert!(!passed(
            &Check::Proposed(wrong_action),
            None,
            std::slice::from_ref(&update)
        ));
        let wrong_text = ProposalMatch {
            text_contains_any: words(&["10日"]),
            ..m
        };
        assert!(!passed(
            &Check::Proposed(wrong_text),
            None,
            std::slice::from_ref(&update)
        ));
        // 什么都不写：任何一条接受了的都算。
        assert!(passed(
            &Check::Proposed(ProposalMatch::default()),
            None,
            &[update]
        ));
        let none = Check::Proposed(ProposalMatch::default()).grade(&Observed {
            answer: Some("好"),
            calls: &[],
        });
        assert_eq!(none.detail.as_deref(), Some("没调 context_propose"));
    }

    #[test]
    fn validate_catches_bad_checks() {
        assert!(Check::AnswerContains(vec![]).validate().is_err());
        assert!(Check::AnswerContains(words(&[" "])).validate().is_err());
        assert!(Check::AnswerMatches("(".to_owned()).validate().is_err());
        assert!(
            Check::Called(ToolMatch::Name("kb_search".to_owned()))
                .validate()
                .is_err()
        );
        assert!(
            Check::Proposed(ProposalMatch {
                action: words(&["delete"]),
                ..Default::default()
            })
            .validate()
            .is_err()
        );
        assert!(
            Check::NotCalled(ToolMatch::Name("context_propose".to_owned()))
                .validate()
                .is_ok()
        );
    }

    #[test]
    fn verdict_majority() {
        use Status::*;
        assert_eq!(verdict([Pass, Pass, Fail]), Verdict::Pass);
        assert_eq!(verdict([Pass, Fail, Fail]), Verdict::Fail);
        // 正好一半不算过半。
        assert_eq!(verdict([Pass, Fail]), Verdict::Pass);
        assert_eq!(verdict([Pass, Fail, Error]), Verdict::Error);
        assert_eq!(verdict([Pass, Pass, Error]), Verdict::Pass);
        assert_eq!(verdict([Error]), Verdict::Error);
        assert_eq!(verdict([Skipped]), Verdict::Skipped);
        assert_eq!(verdict([]), Verdict::Skipped);
    }

    #[test]
    fn checks_read_from_yaml() {
        let text = r#"
- answer_contains: [结论：要核对]
- answer_not_matches: "不用核对"
- called: context_read
- not_called: {tool: context_read, args: {id: ctx_X}}
- proposed: {action: [update, supersede], item_id: ctx_F1}
- proposed: {}
"#;
        let checks: Vec<Check> = serde_saphyr::from_str(text).unwrap();
        assert_eq!(checks.len(), 6);
        assert_eq!(
            checks[2],
            Check::Called(ToolMatch::Name("context_read".to_owned()))
        );
        assert_eq!(checks[3].to_string(), "没调 context_read（id=ctx_X）");
        assert_eq!(
            checks[4].to_string(),
            "提了提议（动作 update 或 supersede，条目 ctx_F1）"
        );
        assert_eq!(checks[5], Check::Proposed(ProposalMatch::default()));
        assert!(serde_saphyr::from_str::<Vec<Check>>("- answer_has: [a]").is_err());
    }
}
