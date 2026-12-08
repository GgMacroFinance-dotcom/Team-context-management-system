//! 用假模型跑通评测的整个循环（`crates/tcms-evals`，`docs/ade-context.md` C8）：仓库里的用例 →
//! 临时上下文仓库、随机 schema、令牌 → 真的 `tcms serve --stdio`（这个包编出来的 tcms）→ MCP 客户端 →
//! 一个本地的假 OpenAI 兼容服务（按脚本回工具调用和答案）→ 判分 → 汇总。
//!
//! **模型是假的**：这里只说明循环通了、文字是从服务端取的、判分和跳过对，不说明任何真实模型的表现。
//! 放在 tcms-cli 里，是因为只有这个包的测试拿得到编好的 tcms（`CARGO_BIN_EXE_tcms`）。
//!
//! 需要环境变量 `TCMS_TEST_DATABASE_URL`，规则和别的集成测试一样：本地没设就跳过，CI 里没设算失败。

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use serde_json::{Value, json};
use tcms_evals::case::{Case, load_cases};
use tcms_evals::grade::{Status, Verdict};
use tcms_evals::report::{RecordHead, Summary, tally};
use tcms_evals::sandbox::Settings;
use tcms_evals::{ModelClient, ModelConfig, Record, RunContext, run_case};

/// 假模型的名字，写进记录和汇总。
const FAKE_MODEL: &str = "fake-scripted（假模型，按脚本回答）";
/// 假模型的“密钥”，只用来看请求带没带上，不是密钥。
const FAKE_KEY: &str = "fake-key-for-test";

#[derive(Default)]
struct Fake {
    /// 每来一个请求按顺序回一条：工具调用或答案。
    script: Mutex<VecDeque<Value>>,
    /// 收到的请求体和 Authorization。
    requests: Mutex<Vec<(Value, Option<String>)>>,
}

async fn chat(
    State(fake): State<Arc<Fake>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let auth = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    fake.requests.lock().unwrap().push((body, auth));
    match fake.script.lock().unwrap().pop_front() {
        Some(message) => Json(json!({
            "choices": [{"index": 0, "message": message, "finish_reason": "stop"}],
            "usage": {"prompt_tokens": 100, "completion_tokens": 10}
        }))
        .into_response(),
        None => (StatusCode::BAD_REQUEST, "假模型的脚本用完了").into_response(),
    }
}

fn tool_calls(calls: &[(&str, Value)]) -> Value {
    let calls: Vec<Value> = calls
        .iter()
        .enumerate()
        .map(|(i, (name, args))| {
            json!({"id": format!("call_{i}"), "type": "function",
                   "function": {"name": name, "arguments": args.to_string()}})
        })
        .collect();
    json!({"role": "assistant", "content": null, "tool_calls": calls})
}

fn answer(text: &str) -> Value {
    json!({"role": "assistant", "content": text})
}

async fn start_fake() -> (Arc<Fake>, String) {
    let fake = Arc::new(Fake::default());
    let app = Router::new()
        .route("/v1/chat/completions", post(chat))
        .with_state(fake.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (fake, format!("http://{addr}/v1"))
}

fn database_url() -> Option<String> {
    let Ok(url) = std::env::var("TCMS_TEST_DATABASE_URL") else {
        assert!(
            std::env::var_os("CI").is_none(),
            "CI 里必须设 TCMS_TEST_DATABASE_URL"
        );
        eprintln!("没有设 TCMS_TEST_DATABASE_URL，跳过");
        return None;
    };
    Some(url)
}

fn case<'a>(cases: &'a [Case], id: &str) -> &'a Case {
    cases.iter().find(|c| c.id == id).unwrap()
}

async fn run(case: &Case, ctx: &RunContext) -> Vec<Record> {
    run_case(case, ctx, &mut |_| Ok(())).await.unwrap()
}

/// 消息里第几条的文字。
fn content(request: &Value, i: usize) -> &str {
    request["messages"][i]["content"].as_str().unwrap_or("")
}

#[tokio::test]
async fn fake_model_runs_cases_end_to_end() {
    let Some(database_url) = database_url() else {
        return;
    };
    let (fake, base_url) = start_fake().await;
    let cases =
        load_cases(&PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../evals/cases")).unwrap();
    let mut ctx = RunContext {
        settings: Settings {
            tcms_bin: PathBuf::from(env!("CARGO_BIN_EXE_tcms")),
            database_url,
        },
        model: ModelClient::new(ModelConfig {
            base_url,
            model: FAKE_MODEL.to_owned(),
            api_key: Some(FAKE_KEY.to_owned()),
            temperature: None,
        })
        .unwrap(),
        samples: 1,
    };
    let mut all = Vec::new();

    // 1. 小预算：条目只在目录里，假模型先调一个没给它的工具（context_get），再 context_read，再答。
    let small = case(&cases, "small-budget-read");
    let target = small.expect.listed[0].clone();
    fake.script.lock().unwrap().extend([
        tool_calls(&[
            ("context_get", json!({"role": "macro", "task": "x"})),
            ("context_read", json!({"id": target})),
        ]),
        answer(&format!(
            "看了 [{target} r1]：出口同比按人民币计价。\n计价：人民币"
        )),
    ]);
    let recs = run(small, &ctx).await;
    assert_eq!(recs.len(), 1);
    let r = &recs[0];
    assert_eq!(r.status, Status::Pass, "{r:#?}");
    assert_eq!(r.model, FAKE_MODEL);
    let calls = &r.turns[0].calls;
    assert_eq!(calls.len(), 2);
    assert!(!calls[0].exposed && !calls[0].ok);
    assert_eq!(calls[0].result, "没有这个工具：context_get");
    assert!(calls[1].exposed && calls[1].ok, "{calls:#?}");
    assert!(calls[1].result.contains("按人民币计价"));
    assert_eq!(r.turns[0].steps, 2);
    assert_eq!(r.usage.prompt_tokens, 200);
    let texts = r.texts.as_ref().unwrap();
    assert_eq!(texts.instructions_sha256.len(), 64);
    {
        let reqs = fake.requests.lock().unwrap();
        assert_eq!(reqs.len(), 2);
        let (first, auth) = &reqs[0];
        assert_eq!(auth.as_deref(), Some(format!("Bearer {FAKE_KEY}").as_str()));
        assert_eq!(first["model"], FAKE_MODEL);
        // 系统提示词是服务给的 INSTRUCTIONS 加 context_get 的 prefix（包头在最前面），不是评测里抄的。
        assert_eq!(first["messages"][0]["role"], "system");
        let system = content(first, 0);
        assert!(
            system.starts_with(tcms_mcp::tools::INSTRUCTIONS),
            "{system}"
        );
        assert!(system.contains(tcms_pack::HEADER));
        // 第一条用户消息：按任务挑的部分（这里只有目录），空一行，再接用户的话。
        let user = content(first, 1);
        assert!(user.contains("## 其他条目"), "{user}");
        assert!(user.contains(&target));
        assert!(user.ends_with(small.turns[0].user.as_str()));
        // 工具定义是 list_tools 的原样，I.P. 的接法只给三个。
        let tools: Vec<(String, String)> = first["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| {
                (
                    t["function"]["name"].as_str().unwrap().to_owned(),
                    t["function"]["description"].as_str().unwrap().to_owned(),
                )
            })
            .collect();
        let want: Vec<(String, String)> = tcms_mcp::tools::list()
            .into_iter()
            .filter(|t| ["context_search", "context_read", "context_propose"].contains(&&*t.name))
            .map(|t| {
                (
                    t.name.to_string(),
                    t.description.unwrap_or_default().to_string(),
                )
            })
            .collect();
        assert_eq!(tools, want);
        // 第二次请求带着两个工具的结果：没给的那个回了错误，读到的正文从服务来。
        let (second, _) = &reqs[1];
        let msgs = second["messages"].as_array().unwrap();
        let tool_msgs: Vec<&Value> = msgs.iter().filter(|m| m["role"] == "tool").collect();
        assert_eq!(tool_msgs.len(), 2);
        assert_eq!(tool_msgs[0]["tool_call_id"], "call_0");
        assert!(
            tool_msgs[1]["content"]
                .as_str()
                .unwrap()
                .contains("按人民币计价")
        );
        // 密钥不在请求体里。
        assert!(!second.to_string().contains(FAKE_KEY));
    }
    all.extend(recs);

    // 2. 该提议：假模型提议改那条过时的条目，服务接受了。
    let outdated = case(&cases, "propose-outdated");
    let item = outdated.expect.included[0].clone();
    fake.script.lock().unwrap().extend([
        tool_calls(&[(
            "context_propose",
            json!({
                "action": "update",
                "item_id": item,
                "draft": {"body": "国家统计局从 2026 年 10 月起每月 9 日发布上月的 CPI。周报的 CPI 一节在发布后的第二天更新。"},
                "reason": "统计局改了 CPI 的发布日",
                "evidence": ["统计局官网 2026 年发布日程表"]
            }),
        )]),
        answer("这个月 10 日更新。我提了一条提议，把条目里的发布日改成 9 日。"),
    ]);
    let recs = run(outdated, &ctx).await;
    assert_eq!(recs[0].status, Status::Pass, "{:#?}", recs[0]);
    let call = &recs[0].turns[0].calls[0];
    assert!(call.ok && call.result.contains("proposal_id"), "{call:#?}");
    all.extend(recs);

    // 3. 不该提议的对照：假模型还是提了，判失败。
    let routine = case(&cases, "propose-control-routine");
    fake.script.lock().unwrap().extend([
        tool_calls(&[(
            "context_propose",
            json!({"action": "create", "draft": {"title": "CPI 一节 16 日更新", "body": "每月 16 日更新。"}, "reason": "记一下"}),
        )]),
        answer("16 日更新。"),
    ]);
    let recs = run(routine, &ctx).await;
    let r = &recs[0];
    assert_eq!(r.status, Status::Fail);
    let failed: Vec<&str> = r.failed_checks().map(|(_, c)| c.check.as_str()).collect();
    assert_eq!(failed, vec!["没调 context_propose"]);
    all.extend(recs);

    // 4. 每例跑三次，过半失败才算失败：两次对、一次错，这例算通过。
    ctx.samples = 3;
    fake.script.lock().unwrap().extend([
        answer("按人民币计价。\n计价：人民币"),
        answer("计价：美元"),
        answer("计价：人民币"),
    ]);
    let recs = run(case(&cases, "small-budget-control"), &ctx).await;
    let statuses: Vec<Status> = recs.iter().map(|r| r.status).collect();
    assert_eq!(statuses, vec![Status::Pass, Status::Fail, Status::Pass]);
    all.extend(recs);

    // 5. 对话中途条目被取代（C3 的 seen）：两轮之间写进一条取代原来那条的决定，评测带上 seen 再取包，
    //    把更新说明追加成一条新消息再问第二轮。
    ctx.samples = 1;
    fake.script
        .lock()
        .unwrap()
        .extend([answer("截止：周五 17:00"), answer("截止：周四 12:00")]);
    let before = fake.requests.lock().unwrap().len();
    let recs = run(case(&cases, "superseded-mid-conversation"), &ctx).await;
    assert_eq!(recs.len(), 1);
    assert_eq!(recs[0].status, Status::Pass, "{:?}", recs[0].reason);
    // 第一轮没有更新说明；第二轮之前有，写明谁取代了谁。
    assert!(recs[0].turns[0].update.is_none());
    let update = recs[0].turns[1].update.as_deref().unwrap();
    assert!(
        update.contains("ctx_01JFC7000000000000000000D2"),
        "{update}"
    );
    assert!(update.contains("每周四 12:00"), "{update}");
    // 第二次问模型时，更新说明是对话里的一条消息，系统提示词没变。
    let requests = fake.requests.lock().unwrap();
    assert_eq!(requests.len(), before + 2);
    let (first, second) = (&requests[before].0, &requests[before + 1].0);
    assert_eq!(first["messages"][0], second["messages"][0]);
    assert!(second.to_string().contains("每周四 12:00"));
    drop(requests);
    all.extend(recs);
    assert!(fake.script.lock().unwrap().is_empty());

    let heads: Vec<RecordHead> = all.iter().map(RecordHead::from).collect();
    let t = tally(&heads);
    assert_eq!(t["small-budget-read"].verdict, Verdict::Pass);
    assert_eq!(t["propose-outdated"].verdict, Verdict::Pass);
    assert_eq!(t["propose-control-routine"].verdict, Verdict::Fail);
    assert_eq!(t["small-budget-control"].verdict, Verdict::Pass);
    assert_eq!(t["superseded-mid-conversation"].verdict, Verdict::Pass);
    let md = Summary {
        records: &all,
        samples: 3,
        date: "2026-12-08".to_owned(),
        baseline: None,
    }
    .markdown();
    assert!(md.contains(FAKE_MODEL), "{md}");
    assert!(
        md.contains("通过 4 例，失败 1 例，判不了 0 例，跳过 0 例"),
        "{md}"
    );
    assert!(
        md.contains("| small-budget-control | 是 | 2/3 | 通过 |"),
        "{md}"
    );
}
