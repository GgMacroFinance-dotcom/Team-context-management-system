//! 跑一例：起环境（[`Sandbox`]），取包，问模型，转工具调用，判分。
//!
//! 模型拿到的系统提示词是：用例的岗位说明（有的话）、服务给的 `INSTRUCTIONS`、`context_get` 的 prefix
//! （I.P. 的接法，见 [`Mode`]），中间空一行；`context_get` 的 task 放在第一条用户消息前面，空一行再接用户的话。
//! 工具定义是 `list_tools` 的原样（名字、描述、参数）。评测里不抄一份服务的文字，测的总是现在的文字。
//!
//! 工具调用循环：模型要调工具，评测转给 MCP，结果（服务给的文本）回给模型，直到模型给出答案，
//! 或者一轮里问了 `max_steps` 次还没答（算没有答案）。没给模型的工具，评测回一句“没有这个工具”，不转给服务。

use std::time::{Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow};
use rmcp::model::JsonObject;
use rmcp::service::ServiceError;
use serde_json::{Value, json};

use crate::case::{Case, Mode, Requirement};
use crate::grade::{Observed, Status, ToolCall, grade};
use crate::model::{Message, ModelClient, ToolCallRequest, Usage, tool_definitions};
use crate::report::{Record, TurnRecord};
use crate::sandbox::{Sandbox, Settings, capabilities, result_text};

/// 记录里每次工具结果最多留多少字（模型拿到的是全文）。
pub const KEEP_RESULT_CHARS: usize = 4000;
/// 出错时记录里留子进程标准错误的最后多少字。
const KEEP_LOG_CHARS: usize = 4000;

pub struct RunContext {
    pub settings: Settings,
    pub model: ModelClient,
    /// 每例跑几次。
    pub samples: usize,
}

/// 跑一例的几次。每跑完一次调一下 `on_record`（写结果、打进度）。服务不支持这例要的东西时只记一条“跳过”。
pub async fn run_case(
    case: &Case,
    ctx: &RunContext,
    on_record: &mut dyn FnMut(&Record) -> Result<()>,
) -> Result<Vec<Record>> {
    let mut out = Vec::new();
    for sample in 1..=ctx.samples.max(1) {
        let rec = run_sample(case, ctx, sample).await;
        on_record(&rec)?;
        let skipped = rec.status == Status::Skipped;
        out.push(rec);
        if skipped {
            break;
        }
    }
    Ok(out)
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

/// 截到前 `n` 字。
fn truncate(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_owned()
    } else {
        let mut t: String = s.chars().take(n).collect();
        t.push('…');
        t
    }
}

fn tail(s: &str, n: usize) -> String {
    let len = s.chars().count();
    if len <= n {
        s.to_owned()
    } else {
        format!("…{}", s.chars().skip(len - n).collect::<String>())
    }
}

/// 一次跑下来怎么结束的（出错以外）。
enum End {
    Done,
    Skipped(String),
    /// 用例的前提不成立（编出来的包和 `expect` 对不上），没调模型。
    Precondition(String),
}

/// 跑一次，什么情况都返回一条记录。
pub async fn run_sample(case: &Case, ctx: &RunContext, sample: usize) -> Record {
    let started = Instant::now();
    let mut rec = Record {
        case: case.id.clone(),
        control: case.control,
        sample,
        model: ctx.model.model().to_owned(),
        status: Status::Error,
        reason: None,
        started_ms: now_ms(),
        duration_ms: 0,
        texts: None,
        turns: Vec::new(),
        checks: Vec::new(),
        usage: Usage::default(),
        messages: Vec::new(),
        server_log: None,
    };
    let result = match Sandbox::start(case, &ctx.settings).await {
        Ok(sandbox) => {
            let r = drive(case, ctx, &sandbox, &mut rec).await;
            match sandbox.close().await {
                Ok(log) => {
                    if r.is_err() {
                        rec.server_log = Some(tail(&log, KEEP_LOG_CHARS));
                    }
                    r
                }
                Err(e) => r.and(Err(e.context("收尾"))),
            }
        }
        Err(e) => Err(e.context("起环境")),
    };
    match result {
        Ok(End::Done) => {
            let all_passed = rec
                .turns
                .iter()
                .flat_map(|t| &t.checks)
                .chain(&rec.checks)
                .all(|c| c.passed);
            rec.status = if all_passed {
                Status::Pass
            } else {
                Status::Fail
            };
        }
        Ok(End::Skipped(why)) => {
            rec.status = Status::Skipped;
            rec.reason = Some(why);
        }
        Ok(End::Precondition(why)) => {
            rec.status = Status::Error;
            rec.reason = Some(format!(
                "前提不成立，没调模型：{why}（用例或编包的规则改了，先改用例）"
            ));
        }
        Err(e) => {
            rec.status = Status::Error;
            rec.reason = Some(format!("{e:#}"));
        }
    }
    rec.duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    rec
}

/// 几段文字接起来，中间空一行。每段原样放（服务的文字一个字不改），只补分隔的换行。
fn join_blocks(parts: &[String]) -> String {
    let mut out = String::new();
    for p in parts.iter().filter(|p| !p.trim().is_empty()) {
        if !out.is_empty() {
            out.push_str(if out.ends_with('\n') { "\n" } else { "\n\n" });
        }
        out.push_str(p);
    }
    out
}

fn ids(v: &Value, key: &str) -> Vec<String> {
    v[key]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|x| x.get("id").or(Some(x)).and_then(Value::as_str))
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

async fn drive(case: &Case, ctx: &RunContext, sandbox: &Sandbox, rec: &mut Record) -> Result<End> {
    rec.texts = Some(sandbox.texts());

    // 先按用例的身份和任务取一次包：I.P. 的接法要用；不管哪种接法，都拿它看服务支持什么、前提成不成立。
    let mut get_args = json!({
        "role": case.role,
        "task": case.task_text(),
        "budget_tokens": case.budget_tokens,
    });
    if let Some(t) = &case.team {
        get_args["team"] = json!(t);
    }
    if let Some(p) = &case.project {
        get_args["project"] = json!(p);
    }
    let pack = sandbox
        .call_json("context_get", get_args.clone())
        .await
        .context("取包")?;

    let caps = capabilities(&sandbox.tools, Some(&pack));
    let missing: Vec<String> = case
        .requires
        .iter()
        .filter(|r| !caps.contains(r))
        .map(|r| format!("{r}：{}", r.how()))
        .collect();
    if !missing.is_empty() {
        return Ok(End::Skipped(format!(
            "服务不支持这例要的：{}",
            missing.join("；")
        )));
    }
    if let Err(why) = case
        .expect
        .check(&ids(&pack, "included"), &ids(&pack, "listed"))
    {
        return Ok(End::Precondition(why));
    }

    let str_of = |k: &str| pack[k].as_str().unwrap_or("").to_owned();
    let mut system: Vec<String> = Vec::new();
    if let Some(s) = case.system.as_deref().filter(|s| !s.trim().is_empty()) {
        system.push(s.to_owned());
    }
    if !sandbox.instructions.trim().is_empty() {
        system.push(sandbox.instructions.clone());
    }
    let task_part = match case.mode {
        Mode::Ip => {
            system.push(str_of("prefix"));
            str_of("task")
        }
        Mode::Agent => String::new(),
    };
    let defs = tool_definitions(sandbox.tools.iter().filter(|t| case.mode.exposes(&t.name)));
    rec.messages.push(Message::System {
        content: join_blocks(&system),
    });
    // 模型手上的条目（C3 的 seen）：第一次是 included，以后是 seen_next。
    let mut seen: Value = json!(
        pack["included"]
            .as_array()
            .map(|a| a
                .iter()
                .map(|i| json!({"id": i["id"], "revision": i["revision"]}))
                .collect::<Vec<_>>())
            .unwrap_or_default()
    );

    for (n, turn) in case.turns.iter().enumerate() {
        let mut tr = TurnRecord {
            user: turn.user.clone(),
            update: None,
            answer: None,
            steps: 0,
            calls: Vec::new(),
            checks: Vec::new(),
        };
        if !turn.before.is_empty() {
            sandbox.apply(&turn.before).await?;
            // 照 docs/ade-context.md 4.2 写的：带上 seen 再取一次，更新说明不空就追加成一条新消息，
            // 不动系统提示词和对话开头。C3 还没合进来，这段没跑过；C3 合进来以后按那时的接口核对。
            if case.mode == Mode::Ip && case.requires.contains(&Requirement::Seen) {
                let mut args = get_args.clone();
                args["seen"] = seen.clone();
                let v = sandbox
                    .call_json("context_get", args)
                    .await
                    .context("带 seen 取包")?;
                let text = v["update"]["text"].as_str().unwrap_or("").to_owned();
                if let Some(next) = v["update"].get("seen_next").filter(|x| x.is_array()) {
                    seen = next.clone();
                }
                if !text.is_empty() {
                    rec.messages.push(Message::User {
                        content: text.clone(),
                    });
                    tr.update = Some(text);
                }
            }
        }
        let content = if n == 0 && !task_part.trim().is_empty() {
            join_blocks(&[task_part.clone(), turn.user.clone()])
        } else {
            turn.user.clone()
        };
        rec.messages.push(Message::User { content });

        while tr.steps < case.max_steps {
            tr.steps += 1;
            let reply = ctx
                .model
                .chat(&rec.messages, &defs)
                .await
                .context("问模型")?;
            rec.usage.add(reply.usage);
            if reply.tool_calls.is_empty() {
                let text = reply.content.unwrap_or_default();
                rec.messages.push(Message::Assistant {
                    content: Some(text.clone()),
                    tool_calls: Vec::new(),
                });
                tr.answer = Some(text);
                break;
            }
            rec.messages.push(Message::Assistant {
                content: reply.content.clone(),
                tool_calls: reply.tool_calls.clone(),
            });
            for tc in &reply.tool_calls {
                let (call, text) = execute(sandbox, case.mode, tc).await?;
                rec.messages.push(Message::Tool {
                    tool_call_id: tc.id.clone(),
                    content: text,
                });
                tr.calls.push(call);
            }
        }
        tr.checks = grade(
            &turn.checks,
            &Observed {
                answer: tr.answer.as_deref(),
                calls: &tr.calls,
            },
        );
        rec.turns.push(tr);
    }

    let all_calls: Vec<ToolCall> = rec
        .turns
        .iter()
        .flat_map(|t| t.calls.iter().cloned())
        .collect();
    rec.checks = grade(
        &case.checks,
        &Observed {
            answer: rec.turns.last().and_then(|t| t.answer.as_deref()),
            calls: &all_calls,
        },
    );
    Ok(End::Done)
}

/// 把模型的一次工具调用转给服务。返回记录和回给模型的文本。服务连不上了算这次出错。
async fn execute(
    sandbox: &Sandbox,
    mode: Mode,
    tc: &ToolCallRequest,
) -> Result<(ToolCall, String)> {
    let name = tc.function.name.as_str();
    let raw = tc.function.arguments.trim();
    let parsed: Result<JsonObject, String> = if raw.is_empty() {
        Ok(JsonObject::new())
    } else {
        match serde_json::from_str::<Value>(raw) {
            Ok(Value::Object(m)) => Ok(m),
            Ok(_) => Err("参数要是一个 JSON 对象".to_owned()),
            Err(e) => Err(format!("参数不是合法的 JSON：{e}")),
        }
    };
    let arguments = match &parsed {
        Ok(m) => Value::Object(m.clone()),
        Err(_) => Value::String(tc.function.arguments.clone()),
    };
    let exposed = mode.exposes(name) && sandbox.has_tool(name);
    let (ok, text) = if !exposed {
        (false, format!("没有这个工具：{name}"))
    } else {
        match parsed {
            Err(msg) => (false, msg),
            Ok(args) => match sandbox.call(name, args).await {
                Ok(r) => (r.is_error != Some(true), result_text(&r)),
                // 服务按协议回的错误（参数不对之类）回给模型。
                Err(ServiceError::McpError(e)) => (false, e.message.to_string()),
                Err(e) => return Err(anyhow!("调 {name} 时和服务的连接出错：{e}")),
            },
        }
    };
    Ok((
        ToolCall {
            tool: name.to_owned(),
            arguments,
            ok,
            exposed,
            result: truncate(&text, KEEP_RESULT_CHARS),
        },
        text,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncate_and_tail_count_chars() {
        assert_eq!(truncate("一二三", 3), "一二三");
        assert_eq!(truncate("一二三四", 3), "一二三…");
        assert_eq!(tail("一二三四", 2), "…三四");
        assert_eq!(tail("一二", 2), "一二");
    }

    #[test]
    fn join_blocks_keeps_text_verbatim() {
        let parts = [
            "岗位".to_owned(),
            "说明".to_owned(),
            "# 包头\n".to_owned(),
            " ".to_owned(),
            "问".to_owned(),
        ];
        assert_eq!(join_blocks(&parts), "岗位\n\n说明\n\n# 包头\n\n问");
        assert_eq!(join_blocks(&[]), "");
    }

    #[test]
    fn ids_from_objects_or_strings() {
        let v = json!({
            "included": [{"id": "a", "revision": 1}, {"id": "b"}],
            "listed": ["c", "d"],
        });
        assert_eq!(ids(&v, "included"), vec!["a", "b"]);
        assert_eq!(ids(&v, "listed"), vec!["c", "d"]);
        assert!(ids(&v, "nothing").is_empty());
    }
}
