//! 审核页的接口：连真的 PostgreSQL，配一个临时的 git 仓库，直接把请求交给 axum 的路由（不开端口）。
//!
//! 需要环境变量 `TCMS_TEST_DATABASE_URL`，规则和别的集成测试一样：本地没设就跳过，CI 里没设算失败。

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use http::{Request, StatusCode, header};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tcms_core::ItemId;
use tcms_git::{Author, ContextRepo, FileEdit, Remote};
use tcms_mcp::{HttpOptions, Live};
use tcms_review::{ReviewOptions, Writer, router};
use tcms_store::{HeldFrom, HeldItem, Identity, NewToken, ProposalSeen, Store};
use tcms_write::{ProposeArgs, propose, propose_with};
use tower::ServiceExt;

const RULE: &str = "ctx_01JDX4M6Q8AAAAAAAAAAAAAAAA";
const MACRO: &str = "ctx_01JDX4M6Q8CCCCCCCCCCCCCCCC";
const OLD: &str = "ctx_01JDX4M6Q8DDDDDDDDDDDDDDDD";
const LATER: &str = "ctx_01JDX4M6Q8EEEEEEEEEEEEEEEE";

fn put(path: &str, text: &str) -> FileEdit {
    FileEdit {
        path: path.to_owned(),
        content: Some(text.as_bytes().to_vec()),
    }
}

struct Fixture {
    _dir: tempfile::TempDir,
    writer: Writer,
    path: PathBuf,
    repo: ContextRepo,
    store: Store,
    live: Arc<Live>,
    app: Router,
    agent: Identity,
    agent_secret: String,
    reviewer: String,
}

async fn fixture() -> Option<Fixture> {
    fixture_with(|_| None).await
}

/// `remote` 拿到上下文仓库的路径，给写入线程配一个远端。
async fn fixture_with(remote: impl FnOnce(&Path) -> Option<Remote>) -> Option<Fixture> {
    let Ok(url) = std::env::var("TCMS_TEST_DATABASE_URL") else {
        assert!(
            std::env::var_os("CI").is_none(),
            "CI 里必须设 TCMS_TEST_DATABASE_URL"
        );
        eprintln!("没有设 TCMS_TEST_DATABASE_URL，跳过");
        return None;
    };
    let schema = format!(
        "tcms_test_{}",
        ItemId::generate().as_str()[4..].to_lowercase()
    );
    let store = Store::connect(&url, &schema).await.expect("连接测试数据库");
    let dir = tempfile::tempdir().unwrap();
    let repo = ContextRepo::init(dir.path()).unwrap();
    repo.commit(
        &[
            put("teams.yaml", "teams:\n  research:\n    roles: [macro]\n"),
            put("org/规矩.md", &format!("## 数字要有来源\n<!-- ctx id={RULE} kind=rule -->\n所有数字注明来源。\n")),
            put(
                "role-macro/数据源.md",
                &format!("## 宏观数据从哪里取\n<!-- ctx id={MACRO} kind=fact tags=\"数据, 口径\" -->\nCPI 用国家统计局的数。\n"),
            ),
            put(
                "role-macro/日历.md",
                &format!(
                    "## 旧的发布日历\n<!-- ctx id={OLD} kind=reference review_by=2020-01-01 owner=alice -->\n2019 年的。\n\n\
                     ## 以后的发布日历\n<!-- ctx id={LATER} kind=reference review_by=2999-01-01 -->\n很久以后才要复核。\n"
                ),
            ),
        ],
        "第一版",
        &Author::default(),
    )
    .unwrap();
    tcms_index::reindex(&repo, &store, false).await.unwrap();
    let (_, agent_secret) = store
        .create_token(
            &NewToken {
                name: "I.P. 宏观".to_owned(),
                role: "macro".to_owned(),
                team: Some("research".to_owned()),
                projects: vec![],
                expires_in_days: None,
            },
            "test",
        )
        .await
        .unwrap();
    let agent = store.identify(&agent_secret).await.unwrap().unwrap();
    let (_, reviewer) = store
        .create_reviewer_token("王审核", None, "test")
        .await
        .unwrap();
    let live = Live::load(store.clone()).await.unwrap();
    let writer = Writer::spawn(
        &store,
        dir.path().to_owned(),
        remote(dir.path()),
        std::time::Duration::from_secs(60),
    )
    .unwrap();
    let app = router(
        live.clone(),
        writer.clone(),
        ReviewOptions {
            allowed_hosts: vec!["ctx.example.com".to_owned()],
            author_email: "review@example.com".to_owned(),
            max_asset_bytes: 64 * 1024,
        },
    );
    Some(Fixture {
        path: dir.path().to_owned(),
        _dir: dir,
        writer,
        repo,
        store,
        live,
        app,
        agent,
        agent_secret,
        reviewer,
    })
}

struct Reply {
    status: StatusCode,
    headers: http::HeaderMap,
    body: Vec<u8>,
}

impl Reply {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body)
            .unwrap_or_else(|_| panic!("不是 JSON：{}", String::from_utf8_lossy(&self.body)))
    }
}

async fn send(
    app: &Router,
    method: &str,
    path: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> Reply {
    send_host(app, method, path, token, body, "localhost:7341").await
}

async fn send_host(
    app: &Router,
    method: &str,
    path: &str,
    token: Option<&str>,
    body: Option<Value>,
    host: &str,
) -> Reply {
    let mut req = Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, host);
    if let Some(t) = token {
        req = req.header(header::AUTHORIZATION, format!("Bearer {t}"));
    }
    let req = match body {
        Some(b) => req
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(serde_json::to_vec(&b).unwrap())),
        None => req.body(Body::empty()),
    }
    .unwrap();
    let r = app.clone().oneshot(req).await.unwrap();
    let status = r.status();
    let headers = r.headers().clone();
    let body = r.into_body().collect().await.unwrap().to_bytes().to_vec();
    Reply {
        status,
        headers,
        body,
    }
}

async fn get(f: &Fixture, path: &str) -> Value {
    let r = send(&f.app, "GET", path, Some(&f.reviewer), None).await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    r.json()
}

async fn post(f: &Fixture, path: &str, body: Value) -> Reply {
    send(&f.app, "POST", path, Some(&f.reviewer), Some(body)).await
}

async fn agent_proposes(f: &Fixture, v: Value) -> String {
    let index = f.live.current();
    let args: ProposeArgs = serde_json::from_value(v).unwrap();
    propose(&f.store, &index, &f.agent, args)
        .await
        .unwrap()
        .proposal_id
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .expect("运行 git");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

#[tokio::test]
async fn pages_login_and_hosts() {
    let Some(f) = fixture().await else { return };

    // 网页本身不用登录，带着安全相关的响应头。
    let r = send(&f.app, "GET", "/review", None, None).await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(
        r.headers[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with("text/html")
    );
    let csp = r.headers[header::CONTENT_SECURITY_POLICY].to_str().unwrap();
    assert!(csp.contains("script-src 'self'") && csp.contains("frame-ancestors 'none'"));
    assert_eq!(r.headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
    assert!(String::from_utf8_lossy(&r.body).contains("/review/app.js"));
    let r = send(&f.app, "GET", "/review/app.js", None, None).await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(
        r.headers[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with("text/javascript")
    );
    assert!(!String::from_utf8_lossy(&r.body).contains("innerHTML"));
    let r = send(&f.app, "GET", "/", None, None).await;
    assert!(r.status.is_redirection());

    // 接口要审核的人的令牌：没带、乱写、agent 的令牌都不行。
    for token in [None, Some("tcms_wrong"), Some(f.agent_secret.as_str())] {
        let r = send(&f.app, "GET", "/api/me", token, None).await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{token:?}");
        assert_eq!(r.json()["code"], "login");
    }
    assert_eq!(get(&f, "/api/me").await["name"], "王审核");
    // 远端的情况也要令牌；没配远端时 remote 为空。
    let r = send(&f.app, "GET", "/api/remote", Some(&f.agent_secret), None).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    let st = get(&f, "/api/remote").await;
    assert!(st["remote"].is_null() && st["last"].is_null(), "{st}");
    assert!(st["now_ms"].as_u64().unwrap() > 0, "{st}");
    // agent 的令牌批准不了提议。
    let id = agent_proposes(&f, json!({"action": "create", "draft": {"title": "自己批自己", "body": "不行"}, "reason": "x"})).await;
    let r = send(
        &f.app,
        "POST",
        &format!("/api/proposals/{id}/accept"),
        Some(&f.agent_secret),
        Some(json!({})),
    )
    .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    assert_eq!(
        f.store.get_proposal(&id).await.unwrap().unwrap().status,
        "open"
    );
    // 审核的人的令牌连不了 MCP。
    let mcp = tcms_mcp::router(f.live.clone(), HttpOptions::default());
    let r = send(
        &mcp,
        "POST",
        "/mcp",
        Some(&f.reviewer),
        Some(json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"})),
    )
    .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);

    // Host 不在允许的列表里：拒绝（防 DNS 重绑定）。
    let r = send_host(
        &f.app,
        "GET",
        "/api/me",
        Some(&f.reviewer),
        None,
        "evil.example.net",
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let r = send_host(
        &f.app,
        "GET",
        "/api/me",
        Some(&f.reviewer),
        None,
        "ctx.example.com",
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);

    // 吊销以后马上不认。
    let (rid, secret) = f
        .store
        .create_reviewer_token("临时", Some(1), "test")
        .await
        .unwrap();
    assert_eq!(
        send(&f.app, "GET", "/api/me", Some(&secret), None)
            .await
            .status,
        StatusCode::OK
    );
    assert!(f.store.revoke_token(&rid, "test").await.unwrap());
    assert_eq!(
        send(&f.app, "GET", "/api/me", Some(&secret), None)
            .await
            .status,
        StatusCode::UNAUTHORIZED
    );
    // 令牌列表里分得清两种。
    let kinds: Vec<String> = f
        .store
        .list_tokens()
        .await
        .unwrap()
        .into_iter()
        .map(|t| t.kind)
        .collect();
    assert!(kinds.contains(&"agent".to_owned()) && kinds.contains(&"reviewer".to_owned()));

    f.store.drop_schema().await.unwrap();
}

#[tokio::test]
async fn proposals_accept_and_reject() {
    let Some(f) = fixture().await else { return };
    let create = agent_proposes(&f, json!({"action": "create", "draft": {"title": "PMI 用制造业的", "body": "PMI 默认指制造业 PMI。", "kind": "fact"}, "reason": "周报写错过"})).await;
    let update = agent_proposes(&f, json!({"action": "update", "item_id": MACRO, "draft": {"body": "CPI、PPI 都用国家统计局的数。"}, "reason": "PPI 也是"})).await;
    let near = agent_proposes(&f, json!({"action": "create", "draft": {"title": "宏观数据该从哪里取", "body": "换个说法。", "kind": "fact"}, "reason": "x"})).await;

    let list = get(&f, "/api/proposals").await;
    let ids: Vec<&str> = list["proposals"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, [create.as_str(), update.as_str(), near.as_str()]);
    assert_eq!(list["proposals"][2]["conflicts"], 1);
    assert_eq!(
        send(
            &f.app,
            "GET",
            "/api/proposals?status=nope",
            Some(&f.reviewer),
            None
        )
        .await
        .status,
        StatusCode::BAD_REQUEST
    );

    // 一条：差异、现在的样子、相近的条目带上现在的正文、默认写进哪个文件。
    let d = get(&f, &format!("/api/proposals/{update}")).await;
    assert_eq!(d["stale"], false);
    assert_eq!(d["current"]["revision"], 1);
    let ops: Vec<(&str, &str)> = d["diff"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| (l["op"].as_str().unwrap(), l["line"].as_str().unwrap()))
        .collect();
    assert!(
        ops.contains(&("removed", "CPI 用国家统计局的数。")),
        "{ops:?}"
    );
    assert!(
        ops.contains(&("added", "CPI、PPI 都用国家统计局的数。")),
        "{ops:?}"
    );
    let d = get(&f, &format!("/api/proposals/{near}")).await;
    assert_eq!(d["conflicts"][0]["id"], MACRO);
    assert_eq!(
        d["conflicts"][0]["current"]["body"],
        "CPI 用国家统计局的数。"
    );
    assert_eq!(d["default_file"], "role-macro/事实.md");
    assert_eq!(
        send(
            &f.app,
            "GET",
            "/api/proposals/prop_nope",
            Some(&f.reviewer),
            None
        )
        .await
        .status,
        StatusCode::NOT_FOUND
    );

    // 改了标题再接受：提交者是审核的人，提交信息里写着谁批的。
    let r = post(
        &f,
        &format!("/api/proposals/{create}/accept"),
        json!({"title": "PMI 指制造业 PMI", "note": "标题改清楚"}),
    )
    .await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    let a = r.json();
    assert_eq!(a["path"], "role-macro/事实.md");
    assert_eq!(a["proposal"]["status"], "accepted");
    let item = a["item"].as_str().unwrap().to_owned();
    let log = git(&f.path, &["log", "-1", "--format=%an <%ae>%n%B"]);
    assert!(
        log.starts_with("王审核 <review@example.com>\n新建：PMI 指制造业 PMI"),
        "{log}"
    );
    assert!(log.contains("Accepted-by: 王审核（tok_"), "{log}");
    assert!(f.live.refresh().await.unwrap().is_some());
    let found = get(&f, "/api/items?q=制造业").await;
    assert_eq!(found["items"][0]["id"], item.as_str());

    // 人在提议之后直接改了那一条：要写明看过第几版。
    f.repo
        .commit(
            &[put("role-macro/数据源.md", &format!("## 宏观数据从哪里取\n<!-- ctx id={MACRO} kind=fact tags=\"数据, 口径\" -->\nCPI 用国家统计局的数（月度）。\n"))],
            "人直接改",
            &Author::default(),
        )
        .unwrap();
    let r = post(&f, &format!("/api/proposals/{update}/accept"), json!({})).await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    assert_eq!(
        (r.json()["code"].clone(), r.json()["current"].clone()),
        (json!("stale"), json!(2))
    );
    let d = get(&f, &format!("/api/proposals/{update}")).await;
    assert_eq!(d["stale"], true);
    let r = post(
        &f,
        &format!("/api/proposals/{update}/accept"),
        json!({"over": 2, "body": "CPI、PPI 都用国家统计局的数（月度）。"}),
    )
    .await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    let row = f.store.get_item(MACRO).await.unwrap().unwrap();
    assert_eq!(
        (row.revision, row.body.as_str()),
        (3, "CPI、PPI 都用国家统计局的数（月度）。")
    );

    // 拒绝；处理过的不能再处理；参数不认识的挡下。
    let r = post(
        &f,
        &format!("/api/proposals/{near}/accept"),
        json!({"force": true}),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    let r = post(
        &f,
        &format!("/api/proposals/{near}/reject"),
        json!({"note": "重复了"}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.json()["proposal"]["status"], "rejected");
    assert_eq!(r.json()["proposal"]["decision_note"], "重复了");
    let r = post(&f, &format!("/api/proposals/{near}/reject"), json!({})).await;
    assert_eq!(
        (r.status, r.json()["code"].clone()),
        (StatusCode::CONFLICT, json!("not_open"))
    );
    let r = post(&f, "/api/proposals/prop_nope/accept", json!({})).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    let all = get(&f, "/api/proposals?status=all").await;
    assert_eq!(all["proposals"].as_array().unwrap().len(), 3);
    assert!(
        get(&f, "/api/proposals").await["proposals"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    f.store.drop_schema().await.unwrap();
}

/// 提议页上“提议时 agent 手上的”：目标条目和相近条目当时手上的版本、提议时的版本、现在的版本；
/// 手上没有的、没带对话 id 的、没有记录的都写明。
#[tokio::test]
async fn proposal_shows_what_agent_held() {
    let Some(f) = fixture().await else { return };
    let index = f.live.current();
    let with = |seen: Option<ProposalSeen>, v: Value| {
        let args: ProposeArgs = serde_json::from_value(v).unwrap();
        let (store, index, agent) = (f.store.clone(), index.clone(), f.agent.clone());
        async move {
            propose_with(&store, &index, &agent, args, seen)
                .await
                .unwrap()
                .proposal_id
        }
    };
    let item = |id: &str, revision: i32, from: HeldFrom| HeldItem {
        id: id.to_owned(),
        revision,
        from,
    };

    // 对话 c1 手上有 MACRO 第 1 版（包里的）和读过的 LATER，提议改 MACRO。
    let p1 = with(
        Some(ProposalSeen {
            conversation: Some("c1".to_owned()),
            items: vec![
                item(MACRO, 1, HeldFrom::Get),
                item(LATER, 1, HeldFrom::Read),
            ],
        }),
        json!({"action": "update", "item_id": MACRO, "draft": {"body": "CPI 用国家统计局的数，注明口径。"}, "reason": "补口径"}),
    )
    .await;
    // 之后有人改了 MACRO（第 2 版）。
    let r = post(
        &f,
        &format!("/api/items/{MACRO}/edit"),
        json!({"base_revision": 1, "body": "CPI 用国家统计局的数，周报里注明。"}),
    )
    .await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    f.live.refresh().await.unwrap();
    let d = get(&f, &format!("/api/proposals/{p1}")).await;
    let h = &d["held"];
    assert_eq!(h["recorded"], true, "{d}");
    assert_eq!(h["conversation"], "c1");
    assert_eq!(h["by_token"], false);
    assert_eq!(h["total"], 2);
    assert_eq!(
        h["items"][0],
        json!({"id": MACRO, "role": "target", "title": "宏观数据从哪里取", "held": 1, "from": "context_get",
               "at_proposal": 1, "current": 2, "status": "active"})
    );

    // 没带对话 id：按令牌记的，标出来；相近的条目手上没有。
    let p2 = with(
        Some(ProposalSeen {
            conversation: None,
            items: vec![item(LATER, 1, HeldFrom::Read)],
        }),
        json!({"action": "create", "draft": {"title": "宏观数据从哪里取的口径", "body": "口径写全。", "kind": "fact", "tags": ["数据"]}, "reason": "口径"}),
    )
    .await;
    let h = get(&f, &format!("/api/proposals/{p2}")).await["held"].clone();
    assert_eq!(
        (h["recorded"].clone(), h["by_token"].clone()),
        (json!(true), json!(true))
    );
    assert_eq!(h["items"][0]["id"], MACRO, "{h}");
    assert_eq!(h["items"][0]["role"], "conflict");
    assert_eq!(h["items"][0]["held"], Value::Null);
    assert_eq!(h["items"][0]["current"], 2);

    // 没有记录（服务重启过、提议前什么都没取过）。
    let p3 = agent_proposes(
        &f,
        json!({"action": "archive", "item_id": OLD, "reason": "2019 年的，过时了"}),
    )
    .await;
    let h = get(&f, &format!("/api/proposals/{p3}")).await["held"].clone();
    assert_eq!(h["recorded"], false);
    assert_eq!(h["items"][0]["id"], OLD);
    assert_eq!(h["items"][0]["held"], Value::Null);

    // 页面脚本里有这一块（只用 textContent 写内容）。
    let r = send(&f.app, "GET", "/review/app.js", None, None).await;
    let js = String::from_utf8_lossy(&r.body);
    assert!(
        js.contains("提议时 agent 手上的") && js.contains("可能不准") && js.contains("没有记录")
    );
    f.store.drop_schema().await.unwrap();
}

#[tokio::test]
async fn due_browse_and_edit() {
    let Some(f) = fixture().await else { return };

    // 待复核：过了日期的才列，往后看几天的也能列。
    let due = get(&f, "/api/due").await;
    let ids: Vec<&str> = due["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, [OLD]);
    assert_eq!(due["items"][0]["owner"], "alice");
    assert_eq!(
        get(&f, "/api/due?within=30").await["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    // 浏览：按范围、类型过滤，带每个范围、类型的条数。
    let all = get(&f, "/api/items").await;
    assert_eq!(all["total"], 4);
    assert!(
        all["scopes"]
            .as_array()
            .unwrap()
            .contains(&json!({"scope": "role:macro", "count": 3}))
    );
    let refs = get(&f, "/api/items?scope=role:macro&kind=reference").await;
    let ids: Vec<&str> = refs["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, [LATER, OLD]);
    assert_eq!(
        send(
            &f.app,
            "GET",
            "/api/items?kind=gossip",
            Some(&f.reviewer),
            None
        )
        .await
        .status,
        StatusCode::BAD_REQUEST
    );
    let one = get(&f, &format!("/api/items/{OLD}")).await;
    assert_eq!(one["item"]["review_by"], "2020-01-01");
    assert_eq!(
        send(
            &f.app,
            "GET",
            "/api/items/ctx_nope",
            Some(&f.reviewer),
            None
        )
        .await
        .status,
        StatusCode::NOT_FOUND
    );

    // 复核过了：改复核日期和正文，同文件里的另一条不动。
    let before = std::fs::read_to_string(f.path.join("role-macro/日历.md")).unwrap();
    let r = post(
        &f,
        &format!("/api/items/{OLD}/edit"),
        json!({"base_revision": 1, "review_by": "2999-06-01", "body": "2019 年的，看过了还有用。"}),
    )
    .await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    assert_eq!(r.json()["revision"], 2);
    let after = std::fs::read_to_string(f.path.join("role-macro/日历.md")).unwrap();
    let later_part = |s: &str| s[s.find("## 以后的发布日历").unwrap()..].to_owned();
    assert_eq!(later_part(&before), later_part(&after));
    assert!(after.contains("owner=alice"), "{after}");
    let row = f.store.get_item(OLD).await.unwrap().unwrap();
    assert_eq!(
        (row.review_by.as_deref(), row.body.as_str()),
        (Some("2999-06-01"), "2019 年的，看过了还有用。")
    );
    assert!(
        get(&f, "/api/due").await["items"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let log = git(&f.path, &["log", "-1", "--format=%an%n%B"]);
    assert!(log.starts_with("王审核\n人改：旧的发布日历"), "{log}");
    assert!(
        log.contains(&format!("Item: {OLD}")) && log.contains("Edited-by: 王审核（tok_"),
        "{log}"
    );

    // 版本落后、没有改动、正文里藏二级标题：挡下，不提交。
    let commits = git(&f.path, &["rev-list", "--count", "HEAD"]);
    let r = post(
        &f,
        &format!("/api/items/{OLD}/edit"),
        json!({"base_revision": 1, "title": "别人刚改过"}),
    )
    .await;
    assert_eq!(
        (
            r.status,
            r.json()["code"].clone(),
            r.json()["current"].clone()
        ),
        (StatusCode::CONFLICT, json!("stale"), json!(2))
    );
    let r = post(
        &f,
        &format!("/api/items/{OLD}/edit"),
        json!({"base_revision": 2, "review_by": "2999-06-01"}),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert!(r.json()["error"].as_str().unwrap().contains("没有改动"));
    let r = post(
        &f,
        &format!("/api/items/{OLD}/edit"),
        json!({"base_revision": 2, "body": "正文\n\n## 偷偷多一条\n内容"}),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    let r = post(
        &f,
        &format!("/api/items/{OLD}/edit"),
        json!({"base_revision": 2, "review_by": "明年"}),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert_eq!(git(&f.path, &["rev-list", "--count", "HEAD"]), commits);

    // 人可以改规则（agent 不行）。
    let r = post(
        &f,
        &format!("/api/items/{RULE}/edit"),
        json!({"base_revision": 1, "body": "所有数字注明来源和日期。", "tags": ["来源"]}),
    )
    .await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    let rule = f.store.get_item(RULE).await.unwrap().unwrap();
    assert_eq!(
        (rule.kind.as_str(), rule.tags.clone()),
        ("rule", vec!["来源".to_owned()])
    );

    // 改类型、负责人（2026-11-30）；不认识的类型、负责人里有换行或 `--` 挡下。
    let r = post(
        &f,
        &format!("/api/items/{RULE}/edit"),
        json!({"base_revision": 2, "kind": "decision", "owner": "研究部 张三"}),
    )
    .await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    let rule = f.store.get_item(RULE).await.unwrap().unwrap();
    assert_eq!(
        (rule.kind.as_str(), rule.owner.as_deref(), rule.revision),
        ("decision", Some("研究部 张三"), 3)
    );
    let text = head_text(&f, &rule.path).unwrap();
    assert!(
        text.contains(&format!(
            "<!-- ctx id={RULE} kind=decision tags=来源 owner=\"研究部 张三\""
        )),
        "{text}"
    );
    let commits = git(&f.path, &["rev-list", "--count", "HEAD"]);
    for bad in [
        json!({"base_revision": 3, "kind": "不是类型"}),
        json!({"base_revision": 3, "owner": "甲\n乙"}),
        json!({"base_revision": 3, "owner": "甲--> 乙"}),
    ] {
        let r = post(&f, &format!("/api/items/{RULE}/edit"), bad.clone()).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{bad}");
    }
    assert_eq!(git(&f.path, &["rev-list", "--count", "HEAD"]), commits);
    // 负责人给空的：去掉。
    let r = post(
        &f,
        &format!("/api/items/{RULE}/edit"),
        json!({"base_revision": 3, "owner": ""}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(f.store.get_item(RULE).await.unwrap().unwrap().owner, None);

    f.store.drop_schema().await.unwrap();
}

/// 测试里自己调 git：不签名、不跑钩子，提交者固定，和机器上的全局配置无关。
fn git_as_human(dir: &Path, args: &[&str]) -> std::process::Output {
    Command::new("git")
        .args([
            "-c",
            "commit.gpgSign=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(["-c", "user.name=人", "-c", "user.email=human@example.com"])
        .args(["-c", "init.defaultBranch=main"])
        .args(args)
        .current_dir(dir)
        .output()
        .expect("运行 git")
}

fn human(dir: &Path, args: &[&str]) -> String {
    let out = git_as_human(dir, args);
    assert!(
        out.status.success(),
        "git {args:?}：{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

/// 写入线程配了远端：接受、改单条的回答里带推送的结果；定时同步（Writer::sync）把人推的改动拉进来；
/// 合并不了时接受回 409 needs_merge。
#[tokio::test]
async fn remote_push_and_needs_merge() {
    let remote_dir = tempfile::tempdir().unwrap();
    let bare = remote_dir.path().join("remote.git");
    human(remote_dir.path(), &["init", "-q", "--bare", "remote.git"]);
    let remote = Remote::new(bare.to_str().unwrap(), Some("main"), false).unwrap();
    let Some(f) = fixture_with(|_| Some(remote.clone())).await else {
        return;
    };
    let author = Author {
        name: "tcms".into(),
        email: "tcms@localhost".into(),
    };

    // 还没同步过：审核页知道配了哪个远端、多久同步一次。
    let st = get(&f, "/api/remote").await;
    assert!(
        st["remote"].as_str().unwrap().contains("remote.git"),
        "{st}"
    );
    assert_eq!(st["sync_secs"], 60);
    assert!(
        st["last"].is_null() && st["last_ok_ms"].is_null() && st["needs_merge"].is_null(),
        "{st}"
    );

    // 第一次同步：推上去。
    let r = f.writer.sync(author.clone()).await.unwrap();
    assert!(r.errors.is_empty() && r.pushed_new, "{r:?}");
    let st = get(&f, "/api/remote").await;
    assert_eq!(st["last"]["what"], "sync", "{st}");
    assert_eq!(st["last"]["report"]["pushed_new"], true, "{st}");
    assert_eq!(st["last_ok_ms"], st["last"]["at_ms"], "{st}");
    assert!(
        st["last"]["at_ms"].as_u64().unwrap() <= st["now_ms"].as_u64().unwrap(),
        "{st}"
    );

    // 接受：回答里说推上去了。
    let id = agent_proposes(&f, json!({"action": "create", "draft": {"title": "PMI 用制造业的", "body": "PMI 默认指制造业 PMI。", "kind": "fact"}, "reason": "周报写错过"})).await;
    let r = post(&f, &format!("/api/proposals/{id}/accept"), json!({})).await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    let v = r.json();
    assert_eq!(v["remote"]["pushed_new"], true, "{v}");
    assert_eq!(v["remote"]["errors"], json!([]));
    assert_eq!(
        human(&bare, &["rev-parse", "refs/heads/main"]),
        v["commit"].as_str().unwrap()
    );
    assert_eq!(get(&f, "/api/remote").await["last"]["what"], "accept");

    // 人推了一个改动，定时同步拉进来，索引里有了。
    human(
        remote_dir.path(),
        &["clone", "-q", bare.to_str().unwrap(), "human"],
    );
    let clone = remote_dir.path().join("human");
    std::fs::write(
        clone.join("role-macro/数据源.md"),
        format!("## 宏观数据从哪里取\n<!-- ctx id={MACRO} kind=fact tags=\"数据, 口径\" -->\n人改的：CPI、PPI 都用统计局的。\n"),
    )
    .unwrap();
    human(&clone, &["commit", "-q", "-am", "人改口径"]);
    human(&clone, &["push", "-q", "origin", "main"]);
    let r = f.writer.sync(author.clone()).await.unwrap();
    assert!(r.head_moved && r.errors.is_empty(), "{r:?}");
    let item = get(&f, &format!("/api/items/{MACRO}")).await;
    assert_eq!(
        item["item"]["body"], "人改的：CPI、PPI 都用统计局的。",
        "{item}"
    );

    // 合并不了：服务这边有一个没推上去的提交（模拟），人又改了同一行。
    std::fs::write(
        clone.join("role-macro/数据源.md"),
        format!("## 宏观数据从哪里取\n<!-- ctx id={MACRO} kind=fact -->\n人又改了。\n"),
    )
    .unwrap();
    human(&clone, &["commit", "-q", "-am", "人又改"]);
    human(&clone, &["push", "-q", "origin", "main"]);
    ContextRepo::open(&f.path)
        .unwrap()
        .commit(
            &[put(
                "role-macro/数据源.md",
                &format!(
                    "## 宏观数据从哪里取\n<!-- ctx id={MACRO} kind=fact -->\n服务这边改的。\n"
                ),
            )],
            "离线时的改动",
            &author,
        )
        .unwrap();
    let ok_before = get(&f, "/api/remote").await["last_ok_ms"].clone();
    let id = agent_proposes(&f, json!({"action": "create", "draft": {"title": "M2 用月末值", "body": "M2 取月末值。", "kind": "fact"}, "reason": "常问"})).await;
    let r = post(&f, &format!("/api/proposals/{id}/accept"), json!({})).await;
    assert_eq!(
        r.status,
        StatusCode::CONFLICT,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    let v = r.json();
    assert_eq!(v["code"], "needs_merge", "{v}");
    assert!(
        v["error"]
            .as_str()
            .unwrap()
            .contains("role-macro/数据源.md"),
        "{v}"
    );
    let p = get(&f, &format!("/api/proposals/{id}")).await;
    assert_eq!(p["proposal"]["status"], "open", "{p}");
    // 审核页顶上提示合并不了，写明文件和怎么合并；上次正常的时间还是之前那次。
    let st = get(&f, "/api/remote").await;
    let msg = st["needs_merge"].as_str().unwrap_or_default();
    assert!(
        msg.contains("role-macro/数据源.md") && msg.contains("tcms/main-unmerged"),
        "{st}"
    );
    assert_eq!(st["last"]["what"], "accept", "{st}");
    assert_eq!(st["last_ok_ms"], ok_before, "{st}");
    let r = f.writer.sync(author.clone()).await.unwrap();
    assert!(r.needs_merge, "{r:?}");
    let st = get(&f, "/api/remote").await;
    assert_eq!(st["last"]["what"], "sync", "{st}");
    assert!(
        st["needs_merge"]
            .as_str()
            .unwrap()
            .contains("role-macro/数据源.md")
    );

    // 人在自己的克隆里合并旁支、推回 main：下次同步快进过去，提示没了。
    human(&clone, &["fetch", "-q", "origin", "tcms/main-unmerged"]);
    let merged = git_as_human(&clone, &["merge", "-q", "--no-edit", "FETCH_HEAD"]);
    assert!(!merged.status.success(), "这里应该有冲突");
    std::fs::write(
        clone.join("role-macro/数据源.md"),
        format!("## 宏观数据从哪里取\n<!-- ctx id={MACRO} kind=fact -->\n合并好的。\n"),
    )
    .unwrap();
    human(&clone, &["add", "role-macro/数据源.md"]);
    human(&clone, &["commit", "-q", "--no-edit"]);
    human(&clone, &["push", "-q", "origin", "main"]);
    let r = f.writer.sync(author).await.unwrap();
    assert!(r.head_moved && r.errors.is_empty(), "{r:?}");
    let st = get(&f, "/api/remote").await;
    assert!(st["needs_merge"].is_null(), "{st}");
    assert_eq!(st["last_ok_ms"], st["last"]["at_ms"], "{st}");

    assert!(
        git_as_human(&f.path, &["status", "--porcelain"])
            .stdout
            .is_empty()
    );

    f.store.drop_schema().await.unwrap();
}

/// 远端推送的 webhook：签名对了马上同步一次，人推上去的条目进索引，不用等定时同步（这里定时是 60 秒）。
#[tokio::test]
async fn push_hook_syncs_right_away() {
    use hmac::{Hmac, KeyInit, Mac};
    const SECRET: &str = "test-webhook-secret-0123456789";
    const NEW: &str = "ctx_01JDX4M6Q8GGGGGGGGGGGGGGGG";
    let remote_dir = tempfile::tempdir().unwrap();
    let bare = remote_dir.path().join("remote.git");
    human(remote_dir.path(), &["init", "-q", "--bare", "remote.git"]);
    let remote = Remote::new(bare.to_str().unwrap(), Some("main"), false).unwrap();
    let Some(f) = fixture_with(|_| Some(remote.clone())).await else {
        return;
    };
    let hook = tcms_review::push_hook(f.writer.clone(), SECRET.to_owned());
    let author = Author {
        name: "tcms".into(),
        email: "tcms@localhost".into(),
    };
    let sign = |body: &[u8]| {
        let mut mac = Hmac::<sha2::Sha256>::new_from_slice(SECRET.as_bytes()).unwrap();
        mac.update(body);
        let tag: Vec<u8> = mac.finalize().into_bytes().to_vec();
        tag.iter().map(|b| format!("{b:02x}")).collect::<String>()
    };
    let deliver = |headers: Vec<(&'static str, String)>, body: &'static str| {
        let hook = hook.clone();
        async move {
            let mut req = Request::builder()
                .method("POST")
                .uri("/hooks/push")
                // 不查 Host：推送通知从外面来，Host 是对外的域名。
                .header(header::HOST, "hooks.example.net")
                .header(header::CONTENT_TYPE, "application/json");
            for (k, v) in headers {
                req = req.header(k, v);
            }
            let r = hook
                .oneshot(req.body(Body::from(body)).unwrap())
                .await
                .unwrap();
            let status = r.status();
            let body = r.into_body().collect().await.unwrap().to_bytes();
            (status, serde_json::from_slice::<Value>(&body).unwrap())
        }
    };
    // 等审核页顶上那一行记下的最近一次同步满足条件。
    let wait_for = |pred: fn(&Value) -> bool| {
        let f = &f;
        async move {
            for _ in 0..200 {
                let st = get(f, "/api/remote").await;
                if pred(&st) {
                    return st;
                }
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
            panic!("等不到：{}", get(f, "/api/remote").await);
        }
    };

    let looped = f.writer.spawn_sync_loop(author);
    // 起来马上同步一次：推上去。
    let st = wait_for(|st| st["last"]["what"] == "sync").await;
    assert_eq!(st["last"]["report"]["pushed_new"], true, "{st}");
    assert_eq!(st["webhook"], true, "{st}");
    assert!(st["last_push_ms"].is_null(), "{st}");
    let first_sync = st["last"]["at_ms"].clone();

    // 人推了一条新的。
    human(
        remote_dir.path(),
        &["clone", "-q", bare.to_str().unwrap(), "human"],
    );
    let clone = remote_dir.path().join("human");
    std::fs::write(
        clone.join("role-macro/PMI.md"),
        format!(
            "## PMI 用制造业的\n<!-- ctx id={NEW} kind=fact -->\n周报里的 PMI 默认指制造业 PMI。\n"
        ),
    )
    .unwrap();
    human(&clone, &["add", "."]);
    human(&clone, &["commit", "-q", "-m", "人加了一条"]);
    human(&clone, &["push", "-q", "origin", "main"]);
    let body = r#"{"ref":"refs/heads/main"}"#;

    // 没签名、签错了、密钥不对：401，不同步。
    let (status, v) = deliver(vec![("x-github-event", "push".into())], body).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{v}");
    assert_eq!(v["code"], "bad_signature");
    let wrong = format!("sha256={}", sign(br#"{"ref":"refs/heads/other"}"#));
    let (status, _) = deliver(
        vec![
            ("x-github-event", "push".into()),
            ("x-hub-signature-256", wrong),
        ],
        body,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = deliver(vec![("x-gitlab-token", "not-the-secret".into())], body).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    // GitHub 建 webhook 时的 ping、别的事件：签名对，但不同步。
    let (status, v) = deliver(
        vec![
            ("x-github-event", "ping".into()),
            (
                "x-hub-signature-256",
                format!("sha256={}", sign(body.as_bytes())),
            ),
        ],
        body,
    )
    .await;
    assert_eq!(
        (status, v["event"].as_str()),
        (StatusCode::OK, Some("ping"))
    );
    let (status, v) = deliver(
        vec![
            ("x-github-event", "issues".into()),
            (
                "x-hub-signature-256",
                format!("sha256={}", sign(body.as_bytes())),
            ),
        ],
        body,
    )
    .await;
    assert_eq!(
        (status, v["ignored"].as_str()),
        (StatusCode::OK, Some("issues"))
    );
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let st = get(&f, "/api/remote").await;
    assert_eq!(st["last"]["at_ms"], first_sync, "没有推送不该同步：{st}");
    assert!(st["last_push_ms"].is_null(), "{st}");

    // GitHub 的推送：马上同步，新条目进索引。
    let (status, v) = deliver(
        vec![
            ("x-github-event", "push".into()),
            (
                "x-hub-signature-256",
                format!("sha256={}", sign(body.as_bytes())),
            ),
        ],
        body,
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{v}");
    let st = wait_for(|st| st["last"]["what"] == "push").await;
    assert_eq!(st["last"]["report"]["head_moved"], true, "{st}");
    assert!(st["last_push_ms"].as_u64().is_some(), "{st}");
    let item = get(&f, &format!("/api/items/{NEW}")).await;
    assert_eq!(item["item"]["title"], "PMI 用制造业的", "{item}");

    // Gitea 的签名、GitLab 的令牌也认；没有新提交，同步一次什么都没拉到。
    let pushed_at = st["last"]["at_ms"].as_u64().unwrap();
    let (status, _) = deliver(
        vec![
            ("x-gitea-event", "push".into()),
            ("x-gitea-signature", sign(body.as_bytes())),
        ],
        body,
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let st =
        wait_for(|st| st["last"]["what"] == "push" && st["last"]["report"]["head_moved"] == false)
            .await;
    assert!(st["last"]["at_ms"].as_u64().unwrap() >= pushed_at, "{st}");
    let (status, _) = deliver(
        vec![
            ("x-gitlab-event", "Push Hook".into()),
            ("x-gitlab-token", SECRET.into()),
        ],
        body,
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);

    looped.abort();
    f.store.drop_schema().await.unwrap();
}

/// 晋升：条目页给出能提到的范围；提了以后是一条待审核的提议，标成晋升，批准以后原来那条被取代。
#[tokio::test]
async fn promote_from_item_page() {
    let Some(f) = fixture().await else { return };
    let it = get(&f, &format!("/api/items/{MACRO}")).await;
    assert_eq!(it["promote_to"], json!(["team:research", "org"]), "{it}");
    assert_eq!(
        get(&f, &format!("/api/items/{RULE}")).await["promote_to"],
        json!([])
    );

    // agent 的令牌不能用；范围不对、没写理由时 400。
    let path = format!("/api/items/{MACRO}/promote");
    let r = send(
        &f.app,
        "POST",
        &path,
        Some(&f.agent_secret),
        Some(json!({"to": "org", "reason": "x"})),
    )
    .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    for bad in [
        json!({"to": "team:sales", "reason": "都要用"}),
        json!({"to": "org", "reason": " "}),
        json!({"to": "公司", "reason": "都要用"}),
    ] {
        let r = post(&f, &path, bad.clone()).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{bad}");
        assert_eq!(r.json()["code"], "invalid");
    }

    let r = post(
        &f,
        &path,
        json!({"to": "team:research", "reason": "数据岗位也要用"}),
    )
    .await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    let id = r.json()["proposal_id"].as_str().unwrap().to_owned();
    let d = get(&f, &format!("/api/proposals/{id}")).await;
    assert_eq!(
        d["promotion"],
        json!({"from": "role:macro", "to": "team:research"}),
        "{d}"
    );
    assert_eq!(d["proposal"]["proposer_name"], "王审核");
    assert_eq!(d["proposal"]["proposer_role"], "");
    assert_eq!(d["default_file"], "team-research/事实.md");
    // 人发起的没有“提议时 agent 手上的”。
    assert_eq!(d["held"], Value::Null);

    // 再批准一次才生效。
    let r = post(&f, &format!("/api/proposals/{id}/accept"), json!({})).await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    let v = r.json();
    assert_eq!(v["path"], "team-research/事实.md");
    let new = get(&f, &format!("/api/items/{}", v["item"].as_str().unwrap())).await;
    assert_eq!(new["item"]["scope"], "team:research");
    assert_eq!(new["item"]["supersedes"], MACRO);
    let old = get(&f, &format!("/api/items/{MACRO}")).await;
    assert_eq!(old["item"]["status"], "superseded");
    assert_eq!(old["promote_to"], json!([]));

    f.store.drop_schema().await.unwrap();
}

/// 用得多的条目：最近 30 天用得够多、够多天的岗位条目列出来，建议提到它的团队；全公司的、用得少的不列；
/// 已经是相近的那几组里的不重复列；提了以后标成在等审核。
#[tokio::test]
async fn heavily_used_on_promotions_page() {
    let Some(f) = fixture().await else { return };
    let v = get(&f, "/api/promotions").await;
    assert_eq!(v["used"], json!([]), "{v}");
    assert_eq!(
        (&v["use_window_days"], &v["min_uses"], &v["min_use_days"]),
        (&json!(30), &json!(20), &json!(5))
    );
    // MACRO 最近 5 天每天用 5 次；LATER 用得少；RULE 在全公司；40 天以前的不算。
    for d in 0..5 {
        let day = tcms_core::utc_days_ago(d);
        f.store
            .add_uses(
                &day,
                &[
                    (MACRO.to_owned(), "macro".to_owned(), 5),
                    (LATER.to_owned(), "macro".to_owned(), 1),
                    (RULE.to_owned(), "macro".to_owned(), 30),
                ],
            )
            .await
            .unwrap();
    }
    f.store
        .add_uses(
            &tcms_core::utc_days_ago(40),
            &[(LATER.to_owned(), "macro".to_owned(), 100)],
        )
        .await
        .unwrap();
    let v = get(&f, "/api/promotions").await;
    assert_eq!(v["used_total"], 1, "{v}");
    let u = &v["used"][0];
    assert_eq!(u["item"]["id"], MACRO, "{v}");
    assert_eq!(
        (&u["to"], &u["kind"], &u["uses"], &u["days"], &u["roles"]),
        (
            &json!("team:research"),
            &json!("fact"),
            &json!(25),
            &json!(5),
            &json!(["macro"])
        )
    );
    assert!(u["item"]["pending"].is_null());

    // 提了以后标成在等审核。
    let r = post(
        &f,
        &format!("/api/items/{MACRO}/promote"),
        json!({"to": "team:research", "reason": "用得多"}),
    )
    .await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    let proposal = r.json()["proposal_id"].as_str().unwrap().to_owned();
    let v = get(&f, "/api/promotions").await;
    assert_eq!(v["used"][0]["item"]["pending"], proposal.as_str(), "{v}");

    // 别的岗位也写了相近的、进了相近的那几组以后，这里不再重复列。
    f.repo
        .commit(
            &[
                put("teams.yaml", "teams:\n  research:\n    roles: [macro, data]\n"),
                put(
                    "role-data/来源.md",
                    "## 宏观数据该从哪里取\n<!-- ctx id=ctx_01JDX4M6Q8FFFFFFFFFFFFFFFF kind=fact -->\n统计局。\n",
                ),
            ],
            "数据岗位",
            &Author::default(),
        )
        .unwrap();
    tcms_index::reindex(&f.repo, &f.store, false).await.unwrap();
    assert!(f.live.refresh().await.unwrap().is_some());
    let v = get(&f, "/api/promotions").await;
    assert_eq!(v["total"], 1, "{v}");
    assert_eq!(v["used_total"], 0, "{v}");

    f.store.drop_schema().await.unwrap();
}

/// 系统找的晋升候选：两个岗位都写了相近的条目，建议提到它们的团队；挑一条提了以后标成在等审核；
/// 批准以后团队里有了相近的，不再列。
#[tokio::test]
async fn promotion_candidates_page() {
    let Some(f) = fixture().await else { return };
    // 一开始只有宏观岗位写了：没有候选。
    let v = get(&f, "/api/promotions").await;
    assert_eq!(v["total"], 0, "{v}");
    assert_eq!(v["candidates"], json!([]));

    // 数据岗位也进了研究团队，也写了一条相近的事实。
    let data = "ctx_01JDX4M6Q8FFFFFFFFFFFFFFFF";
    f.repo
        .commit(
            &[
                put(
                    "teams.yaml",
                    "teams:\n  research:\n    roles: [macro, data]\n",
                ),
                put(
                    "role-data/来源.md",
                    &format!("## 宏观数据该从哪里取\n<!-- ctx id={data} kind=fact -->\n统计局。\n"),
                ),
            ],
            "数据岗位",
            &Author::default(),
        )
        .unwrap();
    tcms_index::reindex(&f.repo, &f.store, false).await.unwrap();
    assert!(f.live.refresh().await.unwrap().is_some());

    let v = get(&f, "/api/promotions").await;
    assert_eq!(v["total"], 1, "{v}");
    let c = &v["candidates"][0];
    assert_eq!(c["to"], "team:research");
    assert_eq!(c["kind"], "fact");
    let ids: Vec<&str> = c["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|it| it["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, [data, MACRO]);
    assert!(c["items"][0]["pending"].is_null());

    // agent 的令牌看不了。
    let r = send(
        &f.app,
        "GET",
        "/api/promotions",
        Some(&f.agent_secret),
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);

    // 挑宏观那条提了：标成在等审核。
    let r = post(
        &f,
        &format!("/api/items/{MACRO}/promote"),
        json!({"to": "team:research", "reason": "两个岗位都写了"}),
    )
    .await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    let proposal = r.json()["proposal_id"].as_str().unwrap().to_owned();
    let v = get(&f, "/api/promotions").await;
    let items = v["candidates"][0]["items"].as_array().unwrap();
    assert_eq!(items[1]["id"], MACRO);
    assert_eq!(items[1]["pending"], proposal.as_str());
    assert!(items[0]["pending"].is_null());

    // 批准以后：团队里有了相近的一条，数据岗位那条不再列。
    let r = post(&f, &format!("/api/proposals/{proposal}/accept"), json!({})).await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    // 服务里收到通知以后换新索引；这里直接换。
    assert!(f.live.refresh().await.unwrap().is_some());
    let v = get(&f, "/api/promotions").await;
    assert_eq!(v["total"], 0, "{v}");

    f.store.drop_schema().await.unwrap();
}

/// 可以整理的（`docs/spec.md` 第 5 节“整理”）：同一范围里相近的记忆一组一块；挑好留哪条做成整理提议，组标成在等审核；
/// 提议页列出每一步，被人改过的那步标成会跳过；可以去掉几步再批准，回答里带摘要。
#[tokio::test]
async fn tidy_page_and_proposal() {
    let Some(f) = fixture().await else { return };
    let v = get(&f, "/api/tidy").await;
    assert_eq!((&v["total"], &v["scopes"]), (&json!(0), &json!([])), "{v}");

    // 宏观岗位的 6 条记忆：两组说的是同一件事，一次最多归档 2 条。
    let mem = |n: usize| format!("ctx_01JDX4M6Q8M{n:015}");
    let titles = [
        "海关进出口数据在哪下载",
        "海关进出口数据的下载地址",
        "会议纪要发到群里",
        "会议纪要要发到群里",
        "王经理喜欢先看结论",
        "打印机在三楼东侧",
    ];
    let text: String = titles
        .iter()
        .enumerate()
        .map(|(i, t)| {
            format!(
                "## {t}\n<!-- ctx id={} kind=memory -->\n第 {} 条。\n\n",
                mem(i + 1),
                i + 1
            )
        })
        .collect();
    f.repo
        .commit(
            &[put("role-macro/记忆.md", &text)],
            "记忆",
            &Author::default(),
        )
        .unwrap();
    tcms_index::reindex(&f.repo, &f.store, false).await.unwrap();
    assert!(f.live.refresh().await.unwrap().is_some());

    let v = get(&f, "/api/tidy").await;
    assert_eq!(v["total"], 2, "{v}");
    let s = &v["scopes"][0];
    assert_eq!(
        (&s["scope"], &s["memories"], &s["max_archive"]),
        (&json!("role:macro"), &json!(6), &json!(2))
    );
    let ids = |g: &Value| -> Vec<String> {
        g["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|it| it["id"].as_str().unwrap().to_owned())
            .collect()
    };
    assert_eq!(ids(&s["groups"][0]), [mem(1), mem(2)]);
    assert_eq!(ids(&s["groups"][1]), [mem(3), mem(4)]);
    assert_eq!(s["groups"][0]["keep"], mem(1).as_str());
    assert!(s["groups"][0]["pending"].is_null());
    assert_eq!(s["groups"][0]["items"][1]["title"], titles[1]);
    // agent 的令牌看不了，也提不了。
    let r = send(&f.app, "GET", "/api/tidy", Some(&f.agent_secret), None).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);

    // 人写的条目挡下；版本号和现在的不一样挡下。
    let r = post(
        &f,
        "/api/tidy",
        json!({"reason": "x", "steps": [{"op": "archive", "id": MACRO, "reason": "stale"}]}),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert!(
        r.json()["error"].as_str().unwrap().contains("只能整理记忆"),
        "{}",
        r.json()
    );
    let r = post(
        &f,
        "/api/tidy",
        json!({"reason": "x", "steps": [{"op": "archive", "id": mem(5), "revision": 9, "reason": "stale"}]}),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);

    // 两组都合并：第一组留第 2 条。
    let merge = |keep: usize, other: usize| json!({"op": "merge", "keep": {"id": mem(keep), "revision": 1}, "merge": [{"id": mem(other), "revision": 1}]});
    let r = post(
        &f,
        "/api/tidy",
        json!({"scope": "role:macro", "reason": "说的是同一件事", "steps": [merge(2, 1), merge(3, 4)]}),
    )
    .await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    let p = r.json();
    let id = p["proposal_id"].as_str().unwrap().to_owned();
    assert_eq!(p["title"], "整理 role:macro 的记忆：合并 2 组");
    assert_eq!(
        (&p["archives"], &p["duplicate"]),
        (&json!(2), &json!(false))
    );
    let v = get(&f, "/api/tidy").await;
    assert_eq!(v["scopes"][0]["groups"][0]["pending"], id.as_str(), "{v}");
    assert_eq!(v["scopes"][0]["groups"][1]["pending"], id.as_str(), "{v}");
    let list = get(&f, "/api/proposals").await;
    let row = list["proposals"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["id"] == id.as_str())
        .unwrap()
        .clone();
    assert_eq!(
        (&row["action"], &row["proposer_role"]),
        (&json!("tidy"), &json!(""))
    );

    // 提议页：每一步。人改了第 4 条以后，第 2 步标成会跳过。
    let v = get(&f, &format!("/api/proposals/{id}")).await;
    let steps = v["tidy"]["steps"].as_array().unwrap();
    assert_eq!(steps.len(), 2);
    assert!(
        steps
            .iter()
            .all(|s| s["done"] == true && s["reason"].is_null())
    );
    assert_eq!(steps[0]["op"]["keep"]["id"], mem(2).as_str());
    assert_eq!(v["diff"], json!([]));
    let r = post(
        &f,
        &format!("/api/items/{}/edit", mem(4)),
        json!({"base_revision": 1, "body": "人改过。"}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    let v = get(&f, &format!("/api/proposals/{id}")).await;
    let step = &v["tidy"]["steps"][1];
    assert_eq!(step["done"], false, "{v}");
    assert!(
        step["reason"].as_str().unwrap().contains("现在是第 2 版"),
        "{step}"
    );

    // 去掉不存在的一步：挡下。接受：第 1 步做了，第 2 步跳过。
    let r = post(
        &f,
        &format!("/api/proposals/{id}/accept"),
        json!({"skip": [5]}),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    let r = post(&f, &format!("/api/proposals/{id}/accept"), json!({})).await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    let a = r.json();
    assert_eq!(
        (
            &a["tidy"]["merged"],
            &a["tidy"]["merged_items"],
            &a["tidy"]["skipped"]
        ),
        (&json!(1), &json!(1), &json!(1))
    );
    let summary = a["tidy_summary"].as_str().unwrap();
    assert!(
        summary.starts_with("合并了 1 组（并掉 1 条）；跳过 1 步：第 2 步（"),
        "{summary}"
    );
    assert_eq!(a["proposal"]["status"], "accepted");
    let status = |n: usize| {
        let store = f.store.clone();
        let id = mem(n);
        async move { store.get_item(&id).await.unwrap().unwrap().status }
    };
    assert_eq!(status(1).await, "archived");
    assert_eq!(status(2).await, "active");
    assert_eq!(status(3).await, "active");
    assert_eq!(status(4).await, "active");
    let msg = git(&f.path, &["log", "-1", "--format=%B"]);
    assert!(
        msg.contains(&format!("Proposal: {id}\n")) && msg.contains("Accepted-by: 王审核"),
        "{msg}"
    );
    // 处理过的：只列步骤。
    let v = get(&f, &format!("/api/proposals/{id}")).await;
    assert_eq!(v["proposal"]["status"], "accepted");
    assert_eq!(v["tidy"]["steps"].as_array().unwrap().len(), 2);

    f.store.drop_schema().await.unwrap();
}

/// 网址里的路径：每段照 `encodeURIComponent` 编码（网页就是这么发的）。
fn url_path(path: &str) -> String {
    path.split('/')
        .map(|seg| {
            seg.bytes()
                .map(|b| match b {
                    b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' => {
                        (b as char).to_string()
                    }
                    _ => format!("%{b:02X}"),
                })
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("/")
}

#[tokio::test]
async fn whole_file_for_editor() {
    let Some(f) = fixture().await else { return };

    // 编辑器的 JS 和许可声明编在程序里，不用登录就能取（和 app.js 一样）。
    let r = send(&f.app, "GET", "/review/editor/editor.js", None, None).await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(
        r.headers[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with("text/javascript")
    );
    assert!(String::from_utf8_lossy(&r.body).contains("tcmsEditor"));
    let r = send(&f.app, "GET", "/review/editor/LICENSES.txt", None, None).await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(String::from_utf8_lossy(&r.body).contains("prosemirror-model"));

    // 整个文件：原文、每条的位置和版本号。
    let d = get(
        &f,
        &format!("/api/files/{}", url_path("role-macro/日历.md")),
    )
    .await;
    assert_eq!(d["path"], "role-macro/日历.md");
    assert_eq!(d["scope"], "role:macro");
    assert_eq!(
        d["commit"],
        f.live.current().corpus().commit.clone().unwrap()
    );
    assert!(d["text"].as_str().unwrap().contains("## 旧的发布日历"));
    let items = d["items"].as_array().unwrap();
    assert_eq!(items.len(), 2, "{d}");
    assert_eq!(items[0]["id"], OLD);
    assert_eq!(items[0]["revision"], 1);
    assert_eq!(items[0]["title"], "旧的发布日历");
    assert_eq!(items[0]["body"], "2019 年的。");
    assert_eq!(items[0]["owner"], "alice");
    assert_eq!(items[0]["span"], json!([0, 4]));
    assert_eq!(items[1]["id"], LATER);
    assert_eq!(items[1]["review_by"], "2999-01-01");

    // 改了一条以后，版本号跟着变。
    let r = post(
        &f,
        &format!("/api/items/{OLD}/edit"),
        json!({"base_revision": 1, "body": "2019 年的，作废了。"}),
    )
    .await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    // 服务里是跟着数据库的通知换索引；测试里手动换一次。文件和版本号都取自同一个提交，不会一新一旧。
    f.live.refresh().await.unwrap();
    let d = get(
        &f,
        &format!("/api/files/{}", url_path("role-macro/日历.md")),
    )
    .await;
    assert_eq!(d["items"][0]["revision"], 2, "{d}");
    assert_eq!(d["items"][0]["body"], "2019 年的，作废了。");
    assert_eq!(d["items"][1]["revision"], 1);

    // 不是条目文件、没有的文件、没登录。
    for bad in [
        "teams.yaml",
        "role-macro/../org/规矩.md",
        "role-macro/a.txt",
    ] {
        let r = send(
            &f.app,
            "GET",
            &format!("/api/files/{}", url_path(bad)),
            Some(&f.reviewer),
            None,
        )
        .await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{bad}");
    }
    let r = send(
        &f.app,
        "GET",
        &format!("/api/files/{}", url_path("org/没有.md")),
        Some(&f.reviewer),
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    let r = send(
        &f.app,
        "GET",
        &format!("/api/files/{}", url_path("role-macro/日历.md")),
        Some(&f.agent_secret),
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
}

/// HEAD 里一个文件的内容（没有时为空）。
fn head_text(f: &Fixture, path: &str) -> Option<String> {
    let head = f.repo.head().unwrap()?;
    let blob = *f.repo.files(head).unwrap().get(path)?;
    Some(String::from_utf8(f.repo.read_blob(blob).unwrap()).unwrap())
}

#[tokio::test]
async fn save_whole_file() {
    let Some(f) = fixture().await else { return };
    let path = "role-macro/日历.md";
    let url = format!("/api/files/{}", url_path(path));
    let save = |body: Value| {
        let url = url.clone();
        let f = &f;
        async move { post(f, &url, body).await }
    };
    let ok = |r: &Reply| {
        assert_eq!(
            r.status,
            StatusCode::OK,
            "{}",
            String::from_utf8_lossy(&r.body)
        );
        serde_json::from_slice::<Value>(&r.body).unwrap()
    };

    // 换顺序、加一条（在中间）、改一条：一个提交。
    let r = save(json!({"items": [
        {"id": LATER, "base_revision": 1},
        {"kind": "reference", "title": "新加的日历", "body": "- 一\n- 二", "tags": ["日历"]},
        {"id": OLD, "base_revision": 1, "body": "2019 年的，作废了。"},
    ]}))
    .await;
    let d = ok(&r);
    assert_eq!(d["moved"], true);
    assert_eq!(d["edited"], json!([OLD]));
    let added = d["added"][0].as_str().unwrap().to_owned();
    assert!(added.starts_with("ctx_"));
    assert_eq!(d["items"][0], json!({"id": LATER, "revision": 1}));
    assert_eq!(d["items"][1], json!({"id": added, "revision": 1}));
    assert_eq!(d["items"][2], json!({"id": OLD, "revision": 2}));
    let text = head_text(&f, path).unwrap();
    let later = text.find("## 以后的发布日历").unwrap();
    let new = text.find("## 新加的日历").unwrap();
    let old = text.find("## 旧的发布日历").unwrap();
    assert!(later < new && new < old, "{text}");
    assert!(
        text.contains(&format!(
            "<!-- ctx id={added} kind=reference tags=日历 -->\n\n- 一\n- 二\n"
        )),
        "{text}"
    );
    // 原有的 owner 留着。
    assert!(text.contains("owner=alice"), "{text}");
    let row = f.store.get_item(&added).await.unwrap().unwrap();
    assert_eq!(row.title, "新加的日历");
    assert_eq!(row.tags, ["日历"]);

    // 版本号落后的一条：整页停下，回答里写着是哪一条。
    let r = save(json!({"items": [
        {"id": LATER, "base_revision": 1},
        {"id": added, "base_revision": 1},
        {"id": OLD, "base_revision": 1, "title": "x"},
    ]}))
    .await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    let e: Value = serde_json::from_slice(&r.body).unwrap();
    assert_eq!(e["code"], "stale");
    assert_eq!(e["item"], OLD);
    assert_eq!(e["current"], 2);

    // 漏写了文件里的一条（比如别人刚加的）：不当成归档，停下。
    let r = save(json!({"items": [{"id": LATER, "base_revision": 1}]})).await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    let e: Value = serde_json::from_slice(&r.body).unwrap();
    assert_eq!(e["code"], "file_changed", "{e}");

    // 什么都没改。
    let r = save(json!({"items": [
        {"id": LATER, "base_revision": 1},
        {"id": added, "base_revision": 1},
        {"id": OLD, "base_revision": 2},
    ]}))
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);

    // 归档一条：文件里没有了，索引里是归档。
    let r = save(json!({
        "items": [{"id": added, "base_revision": 1}, {"id": LATER, "base_revision": 1}],
        "archive": [{"id": OLD, "base_revision": 2}],
    }))
    .await;
    let d = ok(&r);
    assert_eq!(d["archived"], json!([OLD]));
    assert!(!head_text(&f, path).unwrap().contains("旧的发布日历"));
    assert_eq!(
        f.store.get_item(OLD).await.unwrap().unwrap().status,
        "archived"
    );

    // 请求本身不对：一条写了两次、原有的给了不认识的类型、只给 id 不给版本号、不是条目文件。
    for bad in [
        json!({"items": [{"id": LATER, "base_revision": 1}], "archive": [{"id": LATER, "base_revision": 1}]}),
        json!({"items": [{"id": LATER, "base_revision": 1, "kind": "不是类型"}]}),
        json!({"items": [{"id": LATER}]}),
        json!({"items": [{"title": "没有类型的新条目"}], "archive": []}),
        json!({"items": [], "extra": 1}),
    ] {
        let r = save(bad.clone()).await;
        assert!(
            r.status == StatusCode::BAD_REQUEST
                || r.status == StatusCode::CONFLICT
                || r.status == StatusCode::UNPROCESSABLE_ENTITY,
            "{bad}: {}",
            r.status
        );
    }
    let r = post(
        &f,
        &format!("/api/files/{}", url_path("teams.yaml")),
        json!({"items": []}),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);

    // 新文件：写一页，再整页归档，文件删掉。
    let fresh = "role-macro/新页.md";
    let furl = format!("/api/files/{}", url_path(fresh));
    let r = post(
        &f,
        &furl,
        json!({"items": [{"kind": "fact", "title": "第一条", "body": "从头写的。"}]}),
    )
    .await;
    let d = ok(&r);
    let first = d["items"][0]["id"].as_str().unwrap().to_owned();
    assert!(head_text(&f, fresh).unwrap().contains("## 第一条"));
    let r = post(
        &f,
        &furl,
        json!({"items": [], "archive": [{"id": first, "base_revision": 1}]}),
    )
    .await;
    ok(&r);
    assert_eq!(head_text(&f, fresh), None);

    // 只挪位置：没有变更序号，索引到的提交变了，服务也跟上（文件页读新的提交）。
    let r = save(
        json!({"items": [{"id": LATER, "base_revision": 1}, {"id": added, "base_revision": 1}]}),
    )
    .await;
    let d = ok(&r);
    assert_eq!(d["moved"], true);
    assert!(f.live.refresh().await.unwrap().is_some());
    let page = get(&f, &url).await;
    assert_eq!(page["commit"], d["commit"]);
    assert_eq!(page["items"][0]["id"], LATER);
    assert_eq!(page["items"][0]["revision"], 1);

    // agent 的令牌不能整页保存。
    let r = send(
        &f.app,
        "POST",
        &url,
        Some(&f.agent_secret),
        Some(json!({"items": []})),
    )
    .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
}

/// 原样发一个请求体（上传附件）。
async fn send_bytes(app: &Router, path: &str, token: Option<&str>, body: Vec<u8>) -> Reply {
    let mut req = Request::builder()
        .method("POST")
        .uri(path)
        .header(header::HOST, "localhost:7341")
        .header(header::CONTENT_TYPE, "application/octet-stream");
    if let Some(t) = token {
        req = req.header(header::AUTHORIZATION, format!("Bearer {t}"));
    }
    let r = app
        .clone()
        .oneshot(req.body(Body::from(body)).unwrap())
        .await
        .unwrap();
    let status = r.status();
    let headers = r.headers().clone();
    let body = r.into_body().collect().await.unwrap().to_bytes().to_vec();
    Reply {
        status,
        headers,
        body,
    }
}

fn commits(f: &Fixture) -> usize {
    git(&f.path, &["rev-list", "--count", "HEAD"])
        .trim()
        .parse()
        .unwrap()
}

#[tokio::test]
async fn upload_and_fetch_assets() {
    let Some(f) = fixture().await else { return };
    let png =
        b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x01\0\0\0\x01\x08\x06\0\0\0\x1f\x15\xc4\x89".to_vec();
    let before = commits(&f);
    let up = |name: &str, body: Vec<u8>| {
        let url = format!("/api/assets?name={}", url_path(name));
        let f = &f;
        async move { send_bytes(&f.app, &url, Some(&f.reviewer), body).await }
    };

    // 传一张图：放进 assets/，一个提交，提交者是审核的人。
    let r = up("走势 (1).PNG", png.clone()).await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    let d = r.json();
    let path = d["path"].as_str().unwrap().to_owned();
    assert!(
        path.starts_with("assets/") && path.ends_with("-走势-1.png"),
        "{path}"
    );
    assert_eq!(d["name"], "走势-1.png");
    assert_eq!(d["image"], true);
    assert_eq!(d["bytes"], png.len());
    assert!(d["commit"].is_string());
    assert_eq!(commits(&f), before + 1);
    assert_eq!(
        git(&f.path, &["log", "-1", "--format=%an <%ae>|%s"]).trim(),
        "王审核 <review@example.com>|人传附件：走势-1.png"
    );
    let head = f.repo.head().unwrap().unwrap();
    assert_eq!(f.repo.read_file(head, &path).unwrap().unwrap(), png);
    // 索引跟到了新的提交，条目没变。
    let page = get(&f, "/api/files/role-macro/%E6%97%A5%E5%8E%86.md").await;
    assert_eq!(page["items"][0]["revision"], 1);

    // 同一个文件再传一次：还是那一个，不提交。
    let r = up("走势 (1).PNG", png.clone()).await;
    assert_eq!(r.json()["path"], path.as_str());
    assert!(r.json()["commit"].is_null());
    assert_eq!(commits(&f), before + 1);

    // 取回来：图片照类型回，可以一直缓存；要令牌。
    let name = path.strip_prefix("assets/").unwrap();
    let url = format!("/api/assets/{}", url_path(name));
    let r = send(&f.app, "GET", &url, Some(&f.reviewer), None).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.body, png);
    assert_eq!(r.headers[header::CONTENT_TYPE], "image/png");
    assert_eq!(r.headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
    assert!(
        r.headers[header::CACHE_CONTROL]
            .to_str()
            .unwrap()
            .contains("immutable")
    );
    assert!(r.headers.get(header::CONTENT_DISPOSITION).is_none());
    let r = send(&f.app, "GET", &url, None, None).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    let r = send(&f.app, "GET", &url, Some(&f.agent_secret), None).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);

    // 附件（svg 也算附件）：当下载，名字去掉哈希。
    let r = up("季度报告.pdf", b"%PDF-1.4 x".to_vec()).await;
    let pdf = r.json()["path"].as_str().unwrap().to_owned();
    assert_eq!(r.json()["image"], false);
    let r = send(
        &f.app,
        "GET",
        &format!("/api/assets/{}", url_path(&pdf[7..])),
        Some(&f.reviewer),
        None,
    )
    .await;
    assert_eq!(r.headers[header::CONTENT_TYPE], "application/octet-stream");
    assert_eq!(
        r.headers[header::CONTENT_DISPOSITION],
        "attachment; filename*=UTF-8''%E5%AD%A3%E5%BA%A6%E6%8A%A5%E5%91%8A.pdf"
    );
    let r = up(
        "图.svg",
        b"<svg xmlns='http://www.w3.org/2000/svg'><script>alert(1)</script></svg>".to_vec(),
    )
    .await;
    assert_eq!(r.json()["image"], false);
    let svg = r.json()["path"].as_str().unwrap().to_owned();
    let r = send(
        &f.app,
        "GET",
        &format!("/api/assets/{}", url_path(&svg[7..])),
        Some(&f.reviewer),
        None,
    )
    .await;
    assert_eq!(r.headers[header::CONTENT_TYPE], "application/octet-stream");
    assert_eq!(commits(&f), before + 3);

    // 不收的：太大、空的、说是图片其实不是、没有名字、agent 的令牌。
    let r = up("大.bin", vec![1; 64 * 1024 + 1]).await;
    assert_eq!(r.status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(r.json()["code"], "too_large");
    let r = up("大.bin", vec![1; 200 * 1024]).await;
    assert_eq!(r.status, StatusCode::PAYLOAD_TOO_LARGE);
    let r = up("空.txt", Vec::new()).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    let r = up("假的.png", b"GIF89a".to_vec()).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert!(r.json()["error"].as_str().unwrap().contains("内容不是"));
    let r = send_bytes(&f.app, "/api/assets", Some(&f.reviewer), b"x".to_vec()).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    let r = send_bytes(
        &f.app,
        "/api/assets?name=a.txt",
        Some(&f.agent_secret),
        b"x".to_vec(),
    )
    .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    assert_eq!(commits(&f), before + 3);
    // 别的路径取不到：不是 assets/ 下面一层的、没有的。
    for bad in ["..%2Forg%2F%E8%A7%84%E7%9F%A9.md", ".git", "%2E%2E"] {
        let r = send(
            &f.app,
            "GET",
            &format!("/api/assets/{bad}"),
            Some(&f.reviewer),
            None,
        )
        .await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{bad}");
    }
    let r = send(
        &f.app,
        "GET",
        "/api/assets/000000000000-no.png",
        Some(&f.reviewer),
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);

    // 审核页的 CSP 放开了 blob: 的图片（取回来的图片这样显示），别的没变。
    let r = send(&f.app, "GET", "/review", None, None).await;
    let csp = r.headers[header::CONTENT_SECURITY_POLICY].to_str().unwrap();
    assert!(
        csp.contains("img-src 'self' blob:;") && csp.contains("default-src 'none'"),
        "{csp}"
    );
}

#[tokio::test]
async fn pack_by_role_with_explanation() {
    let Some(f) = fixture().await else { return };
    // 要审核的人的令牌，agent 的不行。
    for token in [None, Some(f.agent_secret.as_str())] {
        let r = send(&f.app, "GET", "/api/pack?role=macro&task=x", token, None).await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED);
        let r = send(&f.app, "GET", "/api/pack-options", token, None).await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    }

    // 能选的：teams.yaml 里的和条目里出现过的；每个岗位带前缀有多长。
    let o = get(&f, "/api/pack-options").await;
    assert_eq!(o["roles"][0]["role"], "macro", "{o}");
    assert_eq!(o["roles"][0]["team"], "research");
    assert_eq!(o["roles"][0]["over"], false);
    assert!(o["roles"][0]["prefix_tokens"].as_u64().unwrap() > 0);
    assert_eq!(o["roles"].as_array().unwrap().len(), 1);
    assert_eq!(o["teams"], json!(["research"]));
    assert_eq!(o["projects"], json!([]));
    assert_eq!(o["prefix_limit"], 4000);

    // 团队不写时按 teams.yaml；编出来的包和 context_get 的一样。
    let v = get(
        &f,
        "/api/pack?role=macro&task=CPI%20%E6%95%B0%E6%8D%AE&budget=8000",
    )
    .await;
    assert_eq!(v["request"]["team"], "research", "{v}");
    assert_eq!(v["request"]["task"], "CPI 数据");
    let index = f.live.current();
    let visibility = tcms_search::Visibility::agent("macro", Some("research"), None).unwrap();
    let today = tcms_core::utc_today();
    let same = tcms_pack::compile(
        &index,
        &tcms_pack::Request {
            visibility: &visibility,
            task: "CPI 数据",
            budget_tokens: 8000,
            today: &today,
            seen: None,
        },
    )
    .unwrap();
    assert_eq!(v["pack"], serde_json::to_value(&same).unwrap());
    // 每一条为什么在。
    let entries = v["explain"]["entries"].as_array().unwrap();
    let entry = |id: &str| entries.iter().find(|e| e["id"] == id).unwrap().clone();
    assert_eq!(entry(RULE)["placement"], "prefix");
    assert_eq!(entry(RULE)["why"], "规则，总在固定前缀");
    let hit = entry(MACRO);
    assert_eq!(hit["placement"], "full", "{hit}");
    assert_eq!(hit["matched"], json!(["cpi", "数据"]));
    assert!(
        hit["why"].as_str().unwrap().ends_with("，放了全文"),
        "{hit}"
    );
    assert_eq!(entry(OLD)["placement"], "title");
    assert_eq!(entry(OLD)["why"], "没命中任务，只列标题");
    assert_eq!(entries.len(), 4);
    let scopes: Vec<&str> = v["explain"]["scopes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["scope"].as_str().unwrap())
        .collect();
    assert_eq!(scopes, ["org", "role:macro"]);
    assert_eq!(v["explain"]["prefix_check"], Value::Null);
    assert_eq!(v["omitted_total"], 0);
    assert_eq!(v["notes"], json!([]));
    // 审核的人看包不算 agent 用到了条目。
    assert_eq!(f.live.flush_uses().await.unwrap(), 0);

    // 团队写空串是不带团队；项目下没有条目时说一句。
    let v = get(&f, "/api/pack?role=macro&team=&project=q4&task=x").await;
    assert_eq!(v["request"]["team"], Value::Null);
    assert_eq!(v["request"]["project"], "q4");
    assert_eq!(v["request"]["budget"], 8000);
    assert_eq!(v["notes"], json!(["项目 q4 下没有条目"]));
    // teams.yaml 里没有的岗位：只看 org、岗位和项目。
    let v = get(&f, "/api/pack?role=data&task=x").await;
    assert_eq!(v["request"]["team"], Value::Null);
    assert!(
        v["notes"][0]
            .as_str()
            .unwrap()
            .contains("teams.yaml 里没有岗位 data")
    );

    // 参数不对。
    for bad in [
        "/api/pack?task=x",
        "/api/pack?role=a%20b&task=x",
        "/api/pack?role=macro&budget=abc",
        "/api/pack?role=macro&budget=50",
        "/api/pack?role=macro&budget=200001",
    ] {
        let r = send(&f.app, "GET", bad, Some(&f.reviewer), None).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{bad}");
        assert_eq!(r.json()["code"], "invalid", "{bad}");
    }

    // 前缀体检：岗位里加一条很长的常驻条目。
    let big = "ctx_01JDX4M6Q8GGGGGGGGGGGGGGGG";
    f.repo
        .commit(
            &[put(
                "role-macro/常驻.md",
                &format!(
                    "## 很长的背景\n<!-- ctx id={big} kind=fact tags=pinned -->\n{}\n",
                    "背景很长。".repeat(900)
                ),
            )],
            "很长的常驻条目",
            &Author::default(),
        )
        .unwrap();
    tcms_index::reindex(&f.repo, &f.store, false).await.unwrap();
    assert!(f.live.refresh().await.unwrap().is_some());
    let o = get(&f, "/api/pack-options").await;
    assert_eq!(o["roles"][0]["over"], true, "{o}");
    let v = get(&f, "/api/pack?role=macro&task=CPI").await;
    let check = &v["explain"]["prefix_check"];
    assert_eq!(check["longest"][0]["id"], big, "{check}");
    assert_eq!(check["longest"][1]["id"], RULE);
    assert!(check["tokens"].as_u64().unwrap() > 4000);
    // 只给人看：不在返回给 agent 的提醒里。
    assert_eq!(v["pack"]["warnings"], json!([]));
}

#[tokio::test]
async fn item_mentions() {
    let Some(f) = fixture().await else { return };
    // 宏观那条的正文里提到规则那条（编辑器里打 @ 插进来的就是这样的链接），还提到一个不存在的。
    let ghost = "ctx_01JDX4M6Q8ZZZZZZZZZZZZZZZZ";
    let body = format!(
        "CPI 用国家统计局的数，见[数字要有来源](ctx://item/{RULE})。\n\n还有[没了的](ctx://item/{ghost})。"
    );
    let r = post(
        &f,
        &format!("/api/items/{MACRO}/edit"),
        json!({"base_revision": 1, "body": body}),
    )
    .await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    assert!(f.live.refresh().await.unwrap().is_some());

    // 提到了谁：按先后，有标题；不生效的标题为空。
    let d = get(&f, &format!("/api/items/{MACRO}")).await;
    assert_eq!(d["mentions"][0]["id"], RULE);
    assert_eq!(d["mentions"][0]["title"], "数字要有来源");
    assert_eq!(d["mentions"][0]["kind"], "rule");
    assert_eq!(d["mentions"][1]["id"], ghost);
    assert!(d["mentions"][1]["title"].is_null());
    assert_eq!(d["mentioned_by"], json!([]));

    // 被谁提到。
    let d = get(&f, &format!("/api/items/{RULE}")).await;
    assert_eq!(d["mentions"], json!([]));
    assert_eq!(
        d["mentioned_by"],
        json!([{"id": MACRO, "title": "宏观数据从哪里取", "kind": "fact"}])
    );
    // 别的条目没被提到。
    let d = get(&f, &format!("/api/items/{OLD}")).await;
    assert_eq!(d["mentioned_by"], json!([]));
}

#[tokio::test]
async fn proposals_on_file_page() {
    let Some(f) = fixture().await else { return };
    // 新建的事实默认写进 role-macro/事实.md：先有这个文件。
    f.repo
        .commit(
            &[put(
                "role-macro/事实.md",
                "## 已有的事实\n<!-- ctx id=ctx_01JDX4M6Q8FFFFFFFFFFFFFFFF kind=fact -->\n有一条。\n",
            )],
            "加一个文件",
            &Author::default(),
        )
        .unwrap();
    tcms_index::reindex(&f.repo, &f.store, false).await.unwrap();
    f.live.refresh().await.unwrap();

    let update = agent_proposes(&f, json!({"action": "update", "item_id": MACRO, "draft": {"body": "CPI、PPI 都用国家统计局的数。"}, "reason": "PPI 也是"})).await;
    let archive = agent_proposes(
        &f,
        json!({"action": "archive", "item_id": OLD, "reason": "过时了"}),
    )
    .await;
    let create = agent_proposes(&f, json!({"action": "create", "draft": {"title": "PMI 用制造业的", "body": "PMI 默认指制造业 PMI。", "kind": "fact", "tags": ["口径"]}, "reason": "周报写错过"})).await;

    let on = |d: &Value| -> Vec<String> {
        d["proposals"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["id"].as_str().unwrap().to_owned())
            .collect()
    };
    let file = |path: &str| format!("/api/files/{}", url_path(path));

    // 改那一条的提议在那一条所在的文件上，带正文、版本号。
    let d = get(&f, &file("role-macro/数据源.md")).await;
    assert_eq!(on(&d), std::slice::from_ref(&update));
    let p = &d["proposals"][0];
    assert_eq!(p["action"], "update");
    assert_eq!(p["item_id"], MACRO);
    assert_eq!(p["body"], "CPI、PPI 都用国家统计局的数。");
    assert_eq!(p["base_revision"], 1);
    assert_eq!(p["current_revision"], 1);
    assert_eq!(p["stale"], false);
    assert_eq!(p["reason"], "PPI 也是");
    assert!(p["promotion"].is_null());
    // 归档的在日历那页；新建的在默认写进的文件上。
    assert_eq!(
        on(&get(&f, &file("role-macro/日历.md")).await),
        std::slice::from_ref(&archive)
    );
    let d = get(&f, &file("role-macro/事实.md")).await;
    assert_eq!(on(&d), std::slice::from_ref(&create));
    assert!(d["proposals"][0]["item_id"].is_null());
    assert_eq!(d["proposals"][0]["tags"], json!(["口径"]));
    // 别的页上没有。
    assert_eq!(
        on(&get(&f, &file("org/规矩.md")).await),
        Vec::<String>::new()
    );

    // 提议之后那一条被人改了：标出来。
    let r = post(
        &f,
        &format!("/api/items/{MACRO}/edit"),
        json!({"base_revision": 1, "body": "CPI 用国家统计局的数，季调前的。"}),
    )
    .await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    f.live.refresh().await.unwrap();
    let d = get(&f, &file("role-macro/数据源.md")).await;
    assert_eq!(d["proposals"][0]["stale"], true);
    assert_eq!(d["proposals"][0]["current_revision"], 2);

    // 在这一页上接受、拒绝，走的是同一个接口：处理完就不在页上了。
    let r = post(
        &f,
        &format!("/api/proposals/{update}/accept"),
        json!({"over": 2, "body": "CPI、PPI 都用国家统计局的数，季调前的。"}),
    )
    .await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    let r = post(
        &f,
        &format!("/api/proposals/{archive}/reject"),
        json!({"note": "还要用"}),
    )
    .await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    f.live.refresh().await.unwrap();
    let d = get(&f, &file("role-macro/数据源.md")).await;
    assert!(on(&d).is_empty());
    assert_eq!(
        d["items"][0]["body"],
        "CPI、PPI 都用国家统计局的数，季调前的。"
    );
    assert!(on(&get(&f, &file("role-macro/日历.md")).await).is_empty());
    let d = get(&f, &format!("/api/proposals/{update}")).await;
    assert_eq!(d["proposal"]["status"], "accepted");
    assert!(
        d["proposal"]["decided_by"]
            .as_str()
            .unwrap()
            .starts_with("王审核")
    );
    let d = get(&f, &format!("/api/proposals/{archive}")).await;
    assert_eq!(d["proposal"]["status"], "rejected");
    assert_eq!(d["proposal"]["decision_note"], "还要用");
    // 新建的那条还在它的页上。
    assert_eq!(on(&get(&f, &file("role-macro/事实.md")).await), [create]);
}

/// 多人同时改（`docs/editor.md` E5）用的一个连接：自己有一份 Yjs 文档，收服务端的同步消息、回该回的。
struct CollabClient {
    ws: tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
    doc: yrs::Doc,
    texts: Vec<Value>,
}

mod collab_proto {
    pub use yrs::encoding::read::Cursor;
    pub use yrs::sync::{Message, MessageReader, SyncMessage};
    pub use yrs::updates::decoder::{Decode, DecoderV1};
    pub use yrs::updates::encoder::Encode;
    pub use yrs::{GetString, ReadTxn, Text, Transact, Update};
}

impl CollabClient {
    async fn connect(addr: std::net::SocketAddr, item: &str, token: &str) -> Self {
        use futures_util::SinkExt;
        let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/collab/{item}"))
            .await
            .expect("连上");
        ws.send(tokio_tungstenite::tungstenite::Message::text(
            json!({"type": "hello", "token": token}).to_string(),
        ))
        .await
        .unwrap();
        Self {
            ws,
            doc: yrs::Doc::new(),
            texts: vec![],
        }
    }

    async fn send_bin(&mut self, b: Vec<u8>) {
        use futures_util::SinkExt;
        self.ws
            .send(tokio_tungstenite::tungstenite::Message::binary(b))
            .await
            .unwrap();
    }

    async fn send_text(&mut self, v: Value) {
        use futures_util::SinkExt;
        self.ws
            .send(tokio_tungstenite::tungstenite::Message::text(v.to_string()))
            .await
            .unwrap();
    }

    /// 收消息，直到收到一条 `type` 是 `kind` 的文字消息（同步消息照常处理），最多等 `secs` 秒。
    async fn until(&mut self, kind: &str, secs: u64) -> Value {
        use collab_proto::*;
        use futures_util::StreamExt;
        use tokio_tungstenite::tungstenite::Message as M;
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(secs);
        loop {
            let m = tokio::time::timeout_at(deadline, self.ws.next())
                .await
                .unwrap_or_else(|_| panic!("等 {kind} 等超时了：{:?}", self.texts))
                .expect("连接断了")
                .unwrap();
            match m {
                M::Text(t) => {
                    let v: Value = serde_json::from_str(&t).unwrap();
                    self.texts.push(v.clone());
                    if v["type"] == kind {
                        return v;
                    }
                }
                M::Binary(b) => {
                    let mut replies = vec![];
                    {
                        let mut d = DecoderV1::new(Cursor::new(&b));
                        for m in MessageReader::new(&mut d) {
                            match m.unwrap() {
                                Message::Sync(SyncMessage::SyncStep1(sv)) => {
                                    let u = self.doc.transact().encode_state_as_update_v1(&sv);
                                    replies
                                        .push(Message::Sync(SyncMessage::SyncStep2(u)).encode_v1());
                                }
                                Message::Sync(
                                    SyncMessage::SyncStep2(u) | SyncMessage::Update(u),
                                ) => {
                                    self.doc
                                        .transact_mut()
                                        .apply_update(Update::decode_v1(&u).unwrap())
                                        .unwrap();
                                }
                                _ => {}
                            }
                        }
                    }
                    for r in replies {
                        self.send_bin(r).await;
                    }
                }
                M::Close(c) => panic!("连接关了：{c:?}"),
                _ => {}
            }
        }
    }

    /// 接在最后打字，发给服务端。
    async fn type_text(&mut self, s: &str) {
        use collab_proto::*;
        let u = {
            let t = self.doc.get_or_insert_text("t");
            let at = t.get_string(&self.doc.transact()).len() as u32;
            let before = self.doc.transact().state_vector();
            t.insert(&mut self.doc.transact_mut(), at, s);
            self.doc.transact().encode_state_as_update_v1(&before)
        };
        self.send_bin(Message::Sync(SyncMessage::Update(u)).encode_v1())
            .await;
    }

    fn text(&self) -> String {
        use collab_proto::*;
        let t = self.doc.get_or_insert_text("t");
        t.get_string(&self.doc.transact())
    }

    fn sv(&self) -> String {
        use collab_proto::*;
        hex::encode(self.doc.transact().state_vector().encode_v1())
    }

    /// 等连接被关掉，返回关的原因码。
    async fn closed(&mut self) -> u16 {
        use futures_util::StreamExt;
        use tokio_tungstenite::tungstenite::Message as M;
        loop {
            match tokio::time::timeout(std::time::Duration::from_secs(5), self.ws.next())
                .await
                .expect("等关闭等超时了")
            {
                Some(Ok(M::Close(Some(c)))) => return c.code.into(),
                Some(Ok(_)) => continue,
                other => panic!("没有正常关：{other:?}"),
            }
        }
    }
}

#[tokio::test]
async fn collab_two_editors_one_commit() {
    let Some(f) = fixture().await else { return };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = f.app.clone();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    // 令牌不对、agent 的令牌：关掉，4001。没有这一条：4004。
    let mut bad = CollabClient::connect(addr, MACRO, "tcms_nope").await;
    assert_eq!(bad.closed().await, 4001);
    let mut agent = CollabClient::connect(addr, MACRO, &f.agent_secret).await;
    assert_eq!(agent.closed().await, 4001);
    let mut ghost =
        CollabClient::connect(addr, "ctx_01JDX4M6Q8ZZZZZZZZZZZZZZZZ", &f.reviewer).await;
    assert_eq!(ghost.closed().await, 4004);
    // 别的网站的页面连不进来。
    let mut req = tokio_tungstenite::tungstenite::client::IntoClientRequest::into_client_request(
        format!("ws://{addr}/collab/{MACRO}"),
    )
    .unwrap();
    req.headers_mut()
        .insert("Origin", "http://evil.example".parse().unwrap());
    assert!(tokio_tungstenite::connect_async(req).await.is_err());

    let (_, second) = f
        .store
        .create_reviewer_token("李审核", None, "test")
        .await
        .unwrap();
    let before = commits(&f);

    // 甲先进来，播种。
    let mut a = CollabClient::connect(addr, MACRO, &f.reviewer).await;
    let joined = a.until("joined", 5).await;
    assert_eq!(joined["seed"], true);
    assert_eq!(joined["revision"], 1);
    assert_eq!(joined["body"], "CPI 用国家统计局的数。");
    // 乙后进来，等着。
    let mut b = CollabClient::connect(addr, MACRO, &second).await;
    assert_eq!(b.until("joined", 5).await["seed"], false);
    a.type_text("CPI 用国家统计局的数。").await;
    a.send_text(json!({"type": "seeded"})).await;
    b.until("ready", 5).await;
    // 乙收到播的种，接着写；甲收到乙写的。
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    b.type_text("PPI 也是。").await;
    // 停手 3 秒以后，问最后改的人（乙）要 Markdown。
    b.until("save", 10).await;
    assert_eq!(b.text(), "CPI 用国家统计局的数。PPI 也是。");
    let sv = b.sv();
    b.send_text(
        json!({"type": "content", "sv": sv, "body": "CPI 用国家统计局的数。\n\nPPI 也是。"}),
    )
    .await;
    let saved = a.until("saved", 10).await;
    assert_eq!(saved["revision"], 2);
    assert_eq!(saved["by"], "李审核");
    assert_eq!(a.text(), "CPI 用国家统计局的数。PPI 也是。");
    b.until("saved", 5).await;

    // 一个提交，提交者是乙，正文是问到的 Markdown。
    assert_eq!(commits(&f), before + 1);
    let text = head_text(&f, "role-macro/数据源.md").unwrap();
    assert!(
        text.contains("CPI 用国家统计局的数。\n\nPPI 也是。"),
        "{text}"
    );
    let author = git(&f.path, &["log", "-1", "--format=%an"]);
    assert_eq!(author.trim(), "李审核");

    // 房间外面又有人改了这一条：再写的时候停下，告诉房间里的人。
    f.live.refresh().await.unwrap();
    let r = post(
        &f,
        &format!("/api/items/{MACRO}/edit"),
        json!({"base_revision": 2, "body": "外面改的。"}),
    )
    .await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    a.type_text("再加一句。").await;
    a.send_text(json!({"type": "flush"})).await;
    a.until("save", 5).await;
    let sv = a.sv();
    a.send_text(json!({"type": "content", "sv": sv, "body": "再加一句。"}))
        .await;
    let stale = b.until("stale", 10).await;
    assert_eq!(stale["current"], 3);
    assert_eq!(commits(&f), before + 2, "只多了外面那一个提交");
    assert!(
        head_text(&f, "role-macro/数据源.md")
            .unwrap()
            .contains("外面改的。")
    );

    // 索引跟上了，房间知道现在的内容；甲看过第 3 版，用房间里的覆盖：接着写，以第 3 版为底。
    f.live.refresh().await.unwrap();
    assert_eq!(b.until("stale", 5).await["current"], 3);
    a.send_text(json!({"type": "overwrite", "revision": 3}))
        .await;
    assert_eq!(b.until("resumed", 5).await["revision"], 3);
    a.until("save", 5).await;
    let sv = a.sv();
    a.send_text(json!({"type": "content", "sv": sv, "body": "再加一句。"}))
        .await;
    assert_eq!(b.until("saved", 10).await["revision"], 4);
    assert_eq!(commits(&f), before + 3);
    let epoch = a.texts.iter().find(|v| v["type"] == "joined").unwrap()["epoch"].clone();

    // 服务重启：没写进去的每秒存进 PostgreSQL，新起的服务从存着的接着改（不用播种，同一代）。
    a.type_text("重启前打的。").await;
    // 最多隔一秒存一次：等一会儿，存着的就是打完以后的。
    tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
    let stored = f
        .store
        .load_collab_room(MACRO)
        .await
        .unwrap()
        .expect("存进了 PostgreSQL");
    assert_eq!(stored.revision, 4);
    assert_eq!(format!("{:x}", stored.epoch), epoch.as_str().unwrap());
    drop(a);
    drop(b);
    let listener2 = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr2 = listener2.local_addr().unwrap();
    f.live.refresh().await.unwrap();
    let app2 = router(f.live.clone(), f.writer.clone(), ReviewOptions::default());
    tokio::spawn(async move { axum::serve(listener2, app2).await.unwrap() });
    let mut c = CollabClient::connect(addr2, MACRO, &f.reviewer).await;
    let joined = c.until("joined", 5).await;
    assert_eq!(joined["seed"], false);
    assert_eq!(joined["ready"], true);
    assert_eq!(joined["epoch"], epoch);
    // 文件页上标着这一条有没写进去的。
    let page = get(&f, "/api/files/role-macro/%E6%95%B0%E6%8D%AE%E6%BA%90.md").await;
    let item = page["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["id"] == MACRO)
        .unwrap()
        .clone();
    assert_eq!(item["collab"]["pending"], true, "{item}");
    c.until("save", 10).await;
    assert!(c.text().ends_with("再加一句。重启前打的。"), "{}", c.text());
    let sv = c.sv();
    c.send_text(json!({"type": "content", "sv": sv, "body": "再加一句。重启前打的。"}))
        .await;
    assert_eq!(c.until("saved", 10).await["revision"], 5);
    // 写进去了：存着的删掉。
    let mut gone = false;
    for _ in 0..20 {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        if f.store.load_collab_room(MACRO).await.unwrap().is_none() {
            gone = true;
            break;
        }
    }
    assert!(gone, "写进去以后删掉存着的");
}
