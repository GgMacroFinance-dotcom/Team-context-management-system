//! 进程内接口（`docs/spec.md` 6.6），真的 SQLite 文件和 git 仓库，不需要环境变量，总会跑。
//!
//! SQLite 没有行级安全，所以每个替 agent 读的接口都要有“低权限的身份读不到范围外的条目”的测试：
//! [`low_privilege_reads_nothing_out_of_scope`]。加了工具要在那里补上，不补测试就不过。

use std::path::Path;

use serde_json::{Map, Value, json};
use tcms_embed::{
    AcceptOptions, Agent, AgentIdentity, ChangesArgs, Draft, Error, Options, PackRequest,
    ProposeArgs, ReadArgs, SearchArgs, Seen, Tcms, tool_list,
};
use tcms_git::{Author, ContextRepo, FileEdit};

const RULE: &str = "ctx_01JDX4M6Q8AAAAAAAAAAAAAAAA";
const MACRO: &str = "ctx_01JDX4M6Q8BBBBBBBBBBBBBBBB";
const LEGAL: &str = "ctx_01JDX4M6Q8CCCCCCCCCCCCCCCC";
const OPS: &str = "ctx_01JDX4M6Q8DDDDDDDDDDDDDDDD";
const Q4: &str = "ctx_01JDX4M6Q8EEEEEEEEEEEEEEEE";
/// 先在全公司，后来挪到 legal 岗位。
const MOVED_AWAY: &str = "ctx_01JDX4M6Q8FFFFFFFFFFFFFFFF";
/// 先在 legal 岗位，后来挪到全公司。
const MOVED_IN: &str = "ctx_01JDX4M6Q8GGGGGGGGGGGGGGGG";
/// 写在每一处 macro 岗位看不到的标题和正文里。
const SECRET: &str = "绝密词";

fn put(path: &str, text: String) -> FileEdit {
    FileEdit {
        path: path.to_owned(),
        content: Some(text.into_bytes()),
    }
}

fn item(id: &str, title: &str, body: &str) -> String {
    format!("## {title}\n<!-- ctx id={id} kind=fact -->\n{body}\n")
}

fn options(dir: &Path) -> Options {
    Options {
        db: dir.join("tcms.db"),
        repo: dir.join("context"),
    }
}

/// 两个提交，第二个把 `MOVED_AWAY`、`MOVED_IN` 换了范围。每个提交各索引一次。
async fn filled(dir: &Path) -> Tcms {
    let tcms = Tcms::open(options(dir)).await.unwrap();
    commit(
        dir,
        &[
            put("teams.yaml", "teams:\n  research:\n    roles: [macro]\n  ops:\n    roles: [legal]\nprojects: [q4]\n".to_owned()),
            put("org/规矩.md", item(RULE, "周报 注明来源", "周报里的数字注明来源。")),
            put("org/搬走.md", item(MOVED_AWAY, "周报 搬走以前", "周报 以前全公司都看得到。")),
            put("role-macro/数据.md", item(MACRO, "周报 数据来源", "周报 CPI 用国家统计局的数。")),
            put("role-legal/合同.md", item(LEGAL, &format!("周报 {SECRET}合同"), &format!("周报 {SECRET}一"))),
            put("role-legal/搬来.md", item(MOVED_IN, &format!("周报 {SECRET}搬来以前"), &format!("周报 {SECRET}二"))),
            put("team-ops/值班.md", item(OPS, &format!("周报 {SECRET}值班"), &format!("周报 {SECRET}三"))),
            put("project-q4/要求.md", item(Q4, &format!("周报 {SECRET}项目"), &format!("周报 {SECRET}四"))),
        ],
    );
    tcms.reindex().await.unwrap();
    commit(
        dir,
        &[
            FileEdit {
                path: "org/搬走.md".to_owned(),
                content: None,
            },
            FileEdit {
                path: "role-legal/搬来.md".to_owned(),
                content: None,
            },
            put(
                "role-legal/搬走.md",
                item(
                    MOVED_AWAY,
                    &format!("周报 {SECRET}搬走以后"),
                    &format!("周报 {SECRET}五"),
                ),
            ),
            put(
                "org/搬来.md",
                item(MOVED_IN, "周报 搬来以后", "周报 现在全公司都看得到。"),
            ),
        ],
    );
    tcms.reindex().await.unwrap();
    tcms
}

fn commit(dir: &Path, edits: &[FileEdit]) {
    let repo = ContextRepo::open(dir.join("context")).unwrap();
    repo.commit(edits, "测试", &Author::default()).unwrap();
}

fn agent(tcms: &Tcms, role: &str, team: Option<&str>, projects: &[&str]) -> Agent {
    tcms.agent(AgentIdentity {
        name: format!("{role} 员工"),
        role: role.to_owned(),
        team: team.map(str::to_owned),
        projects: projects.iter().map(|p| (*p).to_owned()).collect(),
    })
    .unwrap()
}

fn ids(v: &Value, key: &str) -> Vec<String> {
    v[key]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x["id"].as_str().unwrap().to_owned())
        .collect()
}

fn object(v: Value) -> Map<String, Value> {
    match v {
        Value::Object(m) => m,
        _ => unreachable!(),
    }
}

fn create(title: &str) -> ProposeArgs {
    ProposeArgs {
        action: "create".to_owned(),
        item_id: None,
        draft: Some(Draft {
            title: Some(title.to_owned()),
            body: Some(format!("{title}的正文。")),
            ..Draft::default()
        }),
        reason: "测试".to_owned(),
        evidence: Vec::new(),
    }
}

#[tokio::test]
async fn low_privilege_reads_nothing_out_of_scope() {
    // 加了工具，先在下面补上它的越权读测试，再改这个列表。
    let mut names: Vec<String> = tool_list().iter().map(|t| t.name.to_string()).collect();
    names.sort();
    assert_eq!(
        names,
        [
            "context_changes",
            "context_get",
            "context_propose",
            "context_read",
            "context_search"
        ]
    );

    let dir = tempfile::tempdir().unwrap();
    let tcms = filled(dir.path()).await;
    let low = agent(&tcms, "macro", Some("research"), &[]);
    let legal = agent(&tcms, "legal", Some("ops"), &["q4"]);
    let hidden = [LEGAL, OPS, Q4, MOVED_AWAY];
    let clean = |what: &str, v: &Value| {
        let text = v.to_string();
        assert!(!text.contains(SECRET), "{what} 漏了：{text}");
    };

    // 先确认这些内容 legal 都看得到，不是根本没写进去。
    for id in hidden {
        let v = legal
            .read(
                None,
                ReadArgs {
                    id: id.to_owned(),
                    ..ReadArgs::default()
                },
            )
            .await
            .unwrap();
        assert!(v.to_string().contains(SECRET), "{id}");
    }

    // context_get：任务里直接写上看不到的词，声称手上有看不到的条目，声明没有权限的项目。
    let seen: Vec<Seen> = hidden
        .iter()
        .chain(&[MOVED_IN])
        .map(|id| Seen {
            id: (*id).to_owned(),
            revision: 1,
        })
        .collect();
    for project in [None, Some("q4".to_owned())] {
        for seen in [None, Some(seen.clone())] {
            let v = low
                .get(
                    None,
                    PackRequest {
                        task: "周报 合同 值班 项目".to_owned(),
                        project: project.clone(),
                        seen,
                        ..PackRequest::default()
                    },
                )
                .await
                .unwrap();
            clean("context_get", &v);
            for id in ids(&v, "included") {
                assert!([RULE, MACRO, MOVED_IN].contains(&id.as_str()), "{id}");
            }
        }
    }

    // context_search：搜看不到的条目里才有的词，搜大家都有的词。
    for query in [SECRET, "周报", "合同 值班"] {
        let v = low
            .search(SearchArgs {
                query: query.to_owned(),
                kind: None,
                limit: Some(50),
            })
            .unwrap();
        clean("context_search", &v);
        for id in ids(&v, "hits") {
            assert!([RULE, MACRO, MOVED_IN].contains(&id.as_str()), "{id}");
        }
    }

    // context_read：看不到的和不存在的回答一样，写明版本号也一样。
    let nowhere = "ctx_01JDX4M6Q8ZZZZZZZZZZZZZZZZ";
    for revision in [None, Some(1), Some(2)] {
        for id in hidden.into_iter().chain([nowhere]) {
            let e = low
                .read(
                    None,
                    ReadArgs {
                        id: id.to_owned(),
                        revision,
                        ..ReadArgs::default()
                    },
                )
                .await
                .unwrap_err();
            assert_eq!(e, format!("没有这一条：{id}"));
        }
    }
    // 现在看得到，旧版本当时在 legal 岗位：旧版本不给。
    let read_moved = |revision| {
        low.read(
            None,
            ReadArgs {
                id: MOVED_IN.to_owned(),
                revision,
                ..ReadArgs::default()
            },
        )
    };
    clean("context_read", &read_moved(None).await.unwrap());
    assert!(read_moved(Some(1)).await.is_err());

    // context_changes：从头问。只有看得到的范围，搬走的那条不带现在的标题。
    let v = low
        .changes(ChangesArgs {
            since_cursor: 0,
            limit: None,
        })
        .await
        .unwrap();
    clean("context_changes", &v);
    for c in v["changes"].as_array().unwrap() {
        assert!(!hidden[..3].contains(&c["id"].as_str().unwrap()), "{c}");
    }

    // seen_proposals：别的岗位的提议当作不存在。
    let theirs = legal
        .propose(None, create(&format!("{SECRET}提议")))
        .await
        .unwrap()["proposal_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let ask = |a: &Agent| {
        let (a, id) = (a.clone(), theirs.clone());
        async move {
            a.get(
                None,
                PackRequest {
                    task: "周报".to_owned(),
                    seen_proposals: Some(vec![id]),
                    ..PackRequest::default()
                },
            )
            .await
            .unwrap()
        }
    };
    let v = ask(&low).await;
    clean("seen_proposals", &v);
    assert_eq!(v["update"]["proposals"], json!([]));
    assert_eq!(v["update"]["proposals_next"], json!([]));
    assert_eq!(
        ask(&legal).await["update"]["proposals_next"],
        json!([theirs])
    );

    // context_propose：对看不到的条目提修改、归档，回答里不能带出内容；相近的条目只说看得到的。
    for action in ["update", "supersede", "archive"] {
        for id in hidden {
            let e = low
                .propose(
                    None,
                    ProposeArgs {
                        action: action.to_owned(),
                        item_id: Some(id.to_owned()),
                        draft: (action != "archive").then(|| Draft {
                            title: Some("周报 新标题".to_owned()),
                            body: Some("新正文".to_owned()),
                            ..Draft::default()
                        }),
                        reason: "测试".to_owned(),
                        evidence: Vec::new(),
                    },
                )
                .await
                .unwrap_err();
            assert!(!e.contains(SECRET), "{e}");
        }
    }
    for scope in ["role:legal", "team:ops", "project:q4"] {
        let mut args = create("周报 合同");
        args.draft.as_mut().unwrap().scope = Some(scope.to_owned());
        assert!(low.propose(None, args).await.is_err(), "{scope}");
    }
    let mut args = create("周报 合同");
    args.draft.as_mut().unwrap().kind = Some("fact".to_owned());
    clean("context_propose", &low.propose(None, args).await.unwrap());

    // 模型写的参数里冒充别的岗位：拒绝。
    let e = low
        .call(
            None,
            "context_get",
            object(json!({"role": "legal", "task": "周报"})),
        )
        .await
        .unwrap()
        .unwrap_err();
    assert!(!e.contains(SECRET), "{e}");
}

#[tokio::test]
async fn propose_review_and_read_back() {
    let dir = tempfile::tempdir().unwrap();
    let tcms = filled(dir.path()).await;
    let a = agent(&tcms, "macro", Some("research"), &[]);
    let mut events = tcms.listen_proposals().await.unwrap();

    // 对话里取过包，提议时记下手上有什么。
    a.get(
        Some(" 对话一 "),
        PackRequest {
            task: "周报".to_owned(),
            ..PackRequest::default()
        },
    )
    .await
    .unwrap();
    let p = a.propose(Some("对话一"), create("发布日历")).await.unwrap();
    let (id, item) = (
        p["proposal_id"].as_str().unwrap().to_owned(),
        p["result_item_id"].as_str().unwrap().to_owned(),
    );
    events.recv().await.unwrap();

    // agent 的入口里没有批准这回事：换着名字调也没有。
    for name in ["context_accept", "context_review", "accept", "reject"] {
        assert!(
            a.call(None, name, object(json!({"id": id})))
                .await
                .is_none()
        );
    }
    let read = || {
        a.read(
            None,
            ReadArgs {
                id: item.clone(),
                ..ReadArgs::default()
            },
        )
    };
    assert!(read().await.is_err(), "批准以前看不到");

    let human = tcms.reviewer("审核人").unwrap();
    let open = human.open_proposals().await.unwrap();
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].id, id);
    let detail = human.proposal(&id).await.unwrap();
    assert_eq!(detail["proposal"]["title"], "发布日历");
    assert_eq!(detail["proposal"]["seen"]["conversation"], "对话一");

    // 改了正文再批准；返回时 agent 马上看得到。
    human
        .accept(
            &id,
            AcceptOptions {
                body: Some("每月 9 日。".to_owned()),
                // 填了也不看。
                actor: "冒充".to_owned(),
                ..AcceptOptions::default()
            },
        )
        .await
        .unwrap();
    assert!(
        read().await.unwrap()["body"]
            .as_str()
            .unwrap()
            .contains("每月 9 日")
    );
    let hits = a
        .search(SearchArgs {
            query: "发布日历".to_owned(),
            ..SearchArgs::default()
        })
        .unwrap();
    assert_eq!(ids(&hits, "hits")[0], item);
    let detail = human.proposal(&id).await.unwrap();
    assert_eq!(detail["proposal"]["decided_by"], "审核人（本机）");

    // 处理过的不能再处理。
    let e = human
        .accept(&id, AcceptOptions::default())
        .await
        .unwrap_err();
    assert_eq!(e.code(), "not_open", "{e}");
    let e = human.reject(&id, None).await.unwrap_err();
    assert_eq!(e.code(), "not_open", "{e}");

    // 拒绝：理由回得到 agent 那里。
    let p = a.propose(None, create("另一条")).await.unwrap();
    let id = p["proposal_id"].as_str().unwrap().to_owned();
    human.reject(&id, Some("重复了")).await.unwrap();
    let v = a
        .get(
            None,
            PackRequest {
                task: "周报".to_owned(),
                seen_proposals: Some(vec![id]),
                ..PackRequest::default()
            },
        )
        .await
        .unwrap();
    assert!(
        v["update"]["proposals"].to_string().contains("重复了"),
        "{v}"
    );
    tcms.close().await.unwrap();
}

#[tokio::test]
async fn starts_empty_and_reopens() {
    let dir = tempfile::tempdir().unwrap();
    let id = {
        let tcms = Tcms::open(options(dir.path())).await.unwrap();
        let a = agent(&tcms, "macro", None, &["*"]);
        let v = a
            .get(
                None,
                PackRequest {
                    task: "随便".to_owned(),
                    ..PackRequest::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(v["included"], json!([]));
        let p = a.propose(None, create("第一条")).await.unwrap();
        tcms.reviewer("我")
            .unwrap()
            .accept(p["proposal_id"].as_str().unwrap(), AcceptOptions::default())
            .await
            .unwrap();
        tcms.close().await.unwrap();
        p["result_item_id"].as_str().unwrap().to_owned()
    };
    let tcms = Tcms::open(options(dir.path())).await.unwrap();
    let a = agent(&tcms, "macro", None, &[]);
    let v = a
        .read(
            None,
            ReadArgs {
                id,
                ..ReadArgs::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(v["title"], "第一条");
}

#[tokio::test]
async fn names_are_checked() {
    let dir = tempfile::tempdir().unwrap();
    let tcms = Tcms::open(options(dir.path())).await.unwrap();
    let who = |role: &str, team: Option<&str>, project: &str, name: &str| AgentIdentity {
        name: name.to_owned(),
        role: role.to_owned(),
        team: team.map(str::to_owned),
        projects: vec![project.to_owned()],
    };
    for bad in [
        who("", None, "q4", "员工"),
        who("a/b", None, "q4", "员工"),
        who("macro", Some("x y"), "q4", "员工"),
        who("macro", None, "q:4", "员工"),
        who("macro", None, "q4", "两\n行"),
        who("macro", None, "q4", " "),
    ] {
        assert!(matches!(tcms.agent(bad), Err(Error::Invalid(_))));
    }
    assert!(tcms.reviewer("甲 <a@b>").is_err());
    assert!(tcms.reviewer("甲").is_ok());
}

/// 桌面版的审核页：一次性登录码换会话，拿会话批准，岗位看得到；没有会话、用过的码、别的 `Host` 都进不去。
#[tokio::test(flavor = "multi_thread")]
async fn review_page_opens_with_a_one_time_code() {
    use axum::body::Body;
    use http::{Request, StatusCode, header};
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    let dir = tempfile::tempdir().unwrap();
    let tcms = filled(dir.path()).await;
    assert_eq!(tcms.team_of("macro").as_deref(), Some("research"));
    assert_eq!(tcms.team_of("nobody"), None);
    let proposed = agent(&tcms, "macro", None, &[])
        .propose(None, create("从提议来的"))
        .await
        .unwrap();
    let id = proposed["proposal_id"].as_str().unwrap().to_owned();

    let page = tcms.review_page("我").unwrap();
    let send = async |method: &str, path: &str, session: &str, host: &str, body: Value| {
        let req = Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, host)
            .header(header::AUTHORIZATION, format!("Bearer {session}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let r = page.router.clone().oneshot(req).await.unwrap();
        let status = r.status();
        let bytes = r.into_body().collect().await.unwrap().to_bytes();
        (status, String::from_utf8(bytes.to_vec()).unwrap())
    };
    let here = "127.0.0.1:5123";

    let (status, html) = send("GET", "/review", "", here, json!({})).await;
    assert_eq!(status, StatusCode::OK);
    assert!(html.contains("<body data-local>"));
    // `/` 留给内核自己的网页。
    let (status, _) = send("GET", "/", "", here, json!({})).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let link = page.logins.link().unwrap();
    let code = link.strip_prefix("/review#login=").unwrap();
    for secret in ["", code] {
        let (status, _) = send("GET", "/api/proposals", secret, here, json!({})).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "登录码本身不能当会话用");
    }
    let login = json!({"code": code});
    let (status, _) = send("POST", "/api/login", "", "evil.example.com", login.clone()).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, body) = send("POST", "/api/login", "", here, login.clone()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let session = serde_json::from_str::<Value>(&body).unwrap()["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let (status, _) = send("POST", "/api/login", "", here, login).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "只能用一次");

    let (status, body) = send("GET", "/api/me", &session, here, json!({})).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("我"), "{body}");
    let path = format!("/api/proposals/{id}/accept");
    let (status, body) = send("POST", &path, &session, here, json!({})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // 网页批准以后靠后台换上新索引，不像 `Reviewer::accept` 那样等换好了才返回。
    let macro_agent = agent(&tcms, "macro", None, &[]);
    let seen = async {
        loop {
            let found = macro_agent.search(SearchArgs {
                query: "从提议来的".to_owned(),
                ..SearchArgs::default()
            });
            if ids(&found.unwrap(), "hits").len() == 1 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(10), seen)
        .await
        .expect("批准以后岗位看不到");
    tcms.close().await.unwrap();
}
