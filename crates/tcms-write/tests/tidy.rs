//! 整理提议（`docs/spec.md` 第 5 节“整理”）：连真的 PostgreSQL，配一个临时的 git 仓库测。
//!
//! 需要环境变量 `TCMS_TEST_DATABASE_URL`，规则和别的集成测试一样：本地没设就跳过，CI 里没设算失败。

use std::path::{Path, PathBuf};
use std::process::Command;
use std::rc::Rc;

use serde_json::json;
use tcms_core::ItemId;
use tcms_git::{Author, ContextRepo, FileEdit};
use tcms_search::Corpus;
use tcms_store::{Identity, NewToken, Store};
use tcms_write::{
    AcceptOptions, Committer, ItemEdit, ProposeArgs, ProposeError, StepRef, TidyArgs, TidyProposal,
    TidyStep, WriteError, accept, edit_item, propose, propose_tidy, reject, tidy_candidates,
    tidy_preview,
};

const RULE: &str = "ctx_01JDX4M6Q8AAAAAAAAAAAAAAAA";
const FACT: &str = "ctx_01JDX4M6Q8BBBBBBBBBBBBBBBB";
const DATA: &str = "ctx_01JDX4M6Q8DDDDDDDDDDDDDDDD";
/// 宏观岗位的记忆一共几条：1 到 14 在 `role-macro/记忆.md`，15 到 20 在 `role-macro/对话.md`。
/// 一次最多归档 20 / 5 = 4 条。
const MEMORIES: usize = 20;
/// 互不相近的标题（每个两个字，切出来的词都不一样）。
const WORDS: [&str; 17] = [
    "春天", "夏日", "秋风", "冬雪", "山川", "河流", "湖泊", "海洋", "森林", "草原", "沙漠", "雪山",
    "峡谷", "瀑布", "岛屿", "平原", "丘陵",
];

/// 第 `n` 条记忆的 id。
fn m(n: usize) -> String {
    format!("ctx_01JDX4M6Q8M{n:015}")
}

/// 第 `n` 条记忆的标题：前三条说的是同一件事（相近），其余互不相近。
fn title(n: usize) -> String {
    match n {
        1 => "统计局的数据怎么取".to_owned(),
        2 => "统计局的数据".to_owned(),
        3 => "统计局数据".to_owned(),
        n => WORDS[n - 4].to_owned(),
    }
}

fn memories(range: std::ops::RangeInclusive<usize>) -> String {
    range
        .map(|n| {
            format!(
                "## {}\n<!-- ctx id={} kind=memory -->\n第 {n} 条记忆。\n\n",
                title(n),
                m(n)
            )
        })
        .collect()
}

fn put(path: &str, text: &str) -> FileEdit {
    FileEdit {
        path: path.to_owned(),
        content: Some(text.as_bytes().to_vec()),
    }
}

struct Fixture {
    _dir: tempfile::TempDir,
    path: PathBuf,
    repo: ContextRepo,
    store: Store,
    url: String,
    schema: String,
}

async fn fixture() -> Option<Fixture> {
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
            put(
                "teams.yaml",
                "teams:\n  research:\n    roles: [macro, data]\n",
            ),
            put(
                "org/规矩.md",
                &format!("## 数字要有来源\n<!-- ctx id={RULE} kind=rule -->\n所有数字注明来源。\n"),
            ),
            put(
                "role-macro/记忆.md",
                &format!("# 记忆\n\n{}", memories(1..=14)),
            ),
            put("role-macro/对话.md", &memories(15..=MEMORIES)),
            put(
                "role-macro/事实.md",
                &format!(
                    "## 统计局的数据从哪里取\n<!-- ctx id={FACT} kind=fact -->\n统计局官网。\n"
                ),
            ),
            put(
                "role-data/记忆.md",
                &format!(
                    "## 统计局的数据怎么取\n<!-- ctx id={DATA} kind=memory -->\n数据岗位的。\n"
                ),
            ),
        ],
        "第一版",
        &Author::default(),
    )
    .unwrap();
    tcms_index::reindex(&repo, &store, false).await.unwrap();
    Some(Fixture {
        path: dir.path().to_owned(),
        _dir: dir,
        repo,
        store,
        url,
        schema,
    })
}

/// 人发起：岗位空着。
fn human() -> Identity {
    Identity {
        token_id: "cli".to_owned(),
        name: "王审核".to_owned(),
        role: String::new(),
        team: None,
        projects: Vec::new(),
    }
}

async fn agent(store: &Store) -> Identity {
    let (_, secret) = store
        .create_token(
            &NewToken {
                name: "I.P. 宏观".to_owned(),
                role: "macro".to_owned(),
                team: Some("research".to_owned()),
                projects: Vec::new(),
                expires_in_days: None,
            },
            "test",
        )
        .await
        .unwrap();
    store.identify(&secret).await.unwrap().unwrap()
}

async fn corpus(store: &Store) -> Corpus {
    Corpus::load(store).await.unwrap()
}

fn merge(keep: usize, rest: &[usize]) -> TidyStep {
    TidyStep::Merge {
        keep: StepRef::new(m(keep)),
        merge: rest.iter().map(|n| StepRef::new(m(*n))).collect(),
    }
}

fn archive(n: usize, reason: &str) -> TidyStep {
    TidyStep::Archive {
        id: m(n),
        revision: None,
        reason: reason.to_owned(),
    }
}

fn args(steps: Vec<TidyStep>) -> TidyArgs {
    TidyArgs {
        scope: None,
        steps,
        reason: "几条说的是同一件事，留一条".to_owned(),
    }
}

async fn tidy_ok(store: &Store, a: TidyArgs) -> TidyProposal {
    let c = corpus(store).await;
    propose_tidy(store, &c, &a, &human())
        .await
        .expect("整理提议")
}

async fn tidy_err(store: &Store, a: TidyArgs) -> String {
    let c = corpus(store).await;
    match propose_tidy(store, &c, &a, &human()).await {
        Err(ProposeError::Invalid(msg)) => msg,
        other => panic!("应该被挡下：{other:?}"),
    }
}

fn opts() -> AcceptOptions {
    AcceptOptions {
        actor: "审核人".to_owned(),
        author: Author::default(),
        ..Default::default()
    }
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "core.quotePath=false"])
        .args([
            "-c",
            "commit.gpgSign=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(["-c", "user.name=人", "-c", "user.email=human@example.com"])
        .args(args)
        .output()
        .expect("运行 git");
    assert!(
        out.status.success(),
        "git {args:?}：{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

fn commit_count(dir: &Path) -> usize {
    git(dir, &["rev-list", "--count", "HEAD"])
        .trim()
        .parse()
        .unwrap()
}

async fn status(store: &Store, id: &str) -> String {
    store.get_item(id).await.unwrap().unwrap().status
}

/// 发起时的检查：只动这个范围里生效的记忆，五分之一的上限，最多 50 步，理由、步骤要写对；agent 提不了。
#[tokio::test]
async fn propose_checks() {
    let Some(f) = fixture().await else { return };
    let s = &f.store;

    let mut a = args(vec![merge(1, &[2])]);
    a.reason = "  ".to_owned();
    assert!(tidy_err(s, a).await.contains("为什么"));
    assert!(tidy_err(s, args(Vec::new())).await.contains("至少要有一步"));
    // 超过 50 步：先挡下，不管条目在不在。
    let many: Vec<TidyStep> = (1..=51).map(|n| archive(n, "stale")).collect();
    let msg = tidy_err(s, args(many)).await;
    assert!(msg.contains("最多 50 步") && msg.contains("51"), "{msg}");
    // 只有一条的合并、同一条写两次。
    assert!(
        tidy_err(s, args(vec![merge(1, &[])]))
            .await
            .contains("至少一条")
    );
    let msg = tidy_err(s, args(vec![merge(1, &[2]), archive(2, "stale")])).await;
    assert!(msg.contains("不止一次"), "{msg}");
    // 人写的条目（事实、规则）动不了。
    let mut a = args(vec![TidyStep::Archive {
        id: FACT.to_owned(),
        revision: None,
        reason: "stale".to_owned(),
    }]);
    let msg = tidy_err(s, a.clone()).await;
    assert!(
        msg.contains("只能整理记忆") && msg.contains("fact"),
        "{msg}"
    );
    a.steps = vec![TidyStep::Archive {
        id: RULE.to_owned(),
        revision: None,
        reason: "stale".to_owned(),
    }];
    assert!(tidy_err(s, a).await.contains("只能整理记忆"));
    // 别的范围的：一条只管一个范围。
    let a = args(vec![TidyStep::Merge {
        keep: StepRef::new(m(1)),
        merge: vec![StepRef::new(DATA)],
    }]);
    let msg = tidy_err(s, a).await;
    assert!(
        msg.contains("role:data") && msg.contains("一个范围"),
        "{msg}"
    );
    let mut a = args(vec![archive(1, "stale")]);
    a.scope = Some("role:data".to_owned());
    assert!(tidy_err(s, a).await.contains("一个范围"));
    // 没有的、理由不对的、版本号和现在的不一样的。
    let a = args(vec![TidyStep::Archive {
        id: "ctx_01JDX4M6Q8ZZZZZZZZZZZZZZZZ".to_owned(),
        revision: None,
        reason: "stale".to_owned(),
    }]);
    assert!(tidy_err(s, a).await.contains("没有这一条"));
    assert!(
        tidy_err(s, args(vec![archive(1, "later")]))
            .await
            .contains("stale")
    );
    let a = args(vec![TidyStep::Archive {
        id: m(1),
        revision: Some(7),
        reason: "stale".to_owned(),
    }]);
    assert!(tidy_err(s, a).await.contains("刷新"));
    // 五分之一：20 条记忆最多归档 4 条（合并时并掉的也算）。
    let msg = tidy_err(
        s,
        args(vec![
            merge(1, &[2, 3]),
            archive(4, "stale"),
            archive(5, "done"),
            archive(6, "wrong"),
        ]),
    )
    .await;
    assert!(
        msg.contains("五分之一") && msg.contains("最多归档 4 条") && msg.contains("要归档 5 条"),
        "{msg}"
    );

    // 正好 4 条：做成一条提议。
    let p = tidy_ok(
        s,
        args(vec![
            merge(1, &[2, 3]),
            archive(4, "stale"),
            archive(15, "done"),
        ]),
    )
    .await;
    assert!(!p.duplicate);
    assert_eq!(p.scope, "role:macro");
    assert_eq!(p.title, "整理 role:macro 的记忆：合并 1 组、归档 2 条");
    assert_eq!((p.archives, p.max_archive), (4, 4));
    let row = s.get_proposal(&p.proposal_id).await.unwrap().unwrap();
    assert_eq!(
        (row.action.as_str(), row.kind.as_str(), row.body.as_str()),
        ("tidy", "memory", "")
    );
    assert_eq!((row.item_id.clone(), row.base_revision), (None, None));
    assert_eq!(
        (row.proposer_token.as_str(), row.proposer_role.as_str()),
        ("cli", "")
    );
    let ops = row.ops.clone().unwrap();
    assert_eq!(ops[0]["op"], "merge");
    assert_eq!(
        ops[0]["keep"],
        json!({"id": m(1), "revision": 1, "title": title(1)})
    );
    assert_eq!(
        ops[1],
        json!({"op": "archive", "id": m(4), "revision": 1, "title": title(4), "reason": "stale"})
    );
    // 一样的整理再提一次（理由不同也算）：返回原来那条。
    let mut again = args(vec![
        merge(1, &[2, 3]),
        archive(4, "stale"),
        archive(15, "done"),
    ]);
    again.reason = "换个说法".to_owned();
    let dup = tidy_ok(s, again).await;
    assert!(dup.duplicate && dup.proposal_id == p.proposal_id, "{dup:?}");

    // agent 用 context_propose 提不了整理。
    let who = agent(s).await;
    let index = tcms_search::SearchIndex::build(corpus(s).await).unwrap();
    let a: ProposeArgs = serde_json::from_value(json!({"action": "tidy", "reason": "x"})).unwrap();
    match propose(s, &index, &who, a).await {
        Err(ProposeError::Invalid(m)) => assert!(m.contains("只能人"), "{m}"),
        other => panic!("应该被挡下：{other:?}"),
    }

    // 系统找的候选：宏观岗位那三条相近的是一组，事实和数据岗位的不算。
    let c = tidy_candidates(&corpus(s).await);
    assert_eq!(c.len(), 1, "{c:?}");
    assert_eq!(
        (c[0].scope.as_str(), c[0].memories, c[0].max_archive),
        ("role:macro", 20, 4)
    );
    let ids: Vec<&str> = c[0].groups[0].items.iter().map(|i| i.id.as_str()).collect();
    assert_eq!(ids, [m(1), m(2), m(3)]);

    f.store.drop_schema().await.unwrap();
}

/// 批准：版本号对不上的那步跳过、写明原因，其余照做，一个提交，提交信息一步一行；
/// revert 那个提交以后条目回来，索引按“恢复”记。
#[tokio::test]
async fn accept_skips_stale_step_and_revert_restores() {
    let Some(f) = fixture().await else { return };
    let (s, dir) = (&f.store, f.path.as_path());
    let p = tidy_ok(
        s,
        args(vec![
            merge(1, &[2, 3]),
            archive(4, "stale"),
            archive(15, "done"),
        ]),
    )
    .await;
    // 提议之后人改了第 4 条：第 2 步会跳过。
    let by = Committer {
        actor: "王审核".to_owned(),
        ..Default::default()
    };
    let change = ItemEdit {
        body: Some("人刚改过。".to_owned()),
        ..Default::default()
    };
    edit_item(&f.repo, s, &m(4), 1, &change, &by).await.unwrap();
    let row = s.get_proposal(&p.proposal_id).await.unwrap().unwrap();
    let preview = tidy_preview(s, &row).await.unwrap();
    let skip: Vec<(usize, bool)> = preview.iter().map(|r| (r.step, r.done)).collect();
    assert_eq!(skip, [(1, true), (2, false), (3, true)]);
    let why = preview[1].reason.as_deref().unwrap();
    assert!(why.contains("第 1 版") && why.contains("第 2 版"), "{why}");

    let before = commit_count(dir);
    let a = accept(&f.repo, s, &p.proposal_id, &opts()).await.unwrap();
    assert!(!a.already_applied);
    assert_eq!(commit_count(dir), before + 1);
    let t = a.tidy.clone().unwrap();
    assert_eq!(
        (t.merged, t.merged_items, t.archived, t.skipped),
        (1, 2, 1, 1)
    );
    assert_eq!(t.files, ["role-macro/记忆.md", "role-macro/对话.md"]);
    assert!(
        t.summary()
            .starts_with("合并了 1 组（并掉 2 条）、归档了 1 条；跳过 1 步：第 2 步（")
    );
    for n in [2, 3, 15] {
        assert_eq!(status(s, &m(n)).await, "archived", "第 {n} 条");
    }
    for n in [1, 4, 5, 16] {
        assert_eq!(status(s, &m(n)).await, "active", "第 {n} 条");
    }
    let text = std::fs::read_to_string(dir.join("role-macro/记忆.md")).unwrap();
    assert!(!text.contains(&m(2)) && !text.contains(&m(3)) && text.contains(&m(1)));
    assert!(
        text.starts_with("# 记忆\n\n## 统计局的数据怎么取\n"),
        "{text}"
    );
    // 提交信息：实际做了什么，一步一行，跳过的写明原因，和别的批准一样的几行。
    let msg = git(dir, &["log", "-1", "--format=%B"]);
    assert!(
        msg.starts_with("整理 role:macro 的记忆：合并 1 组、归档 1 条\n\n几条说的是同一件事"),
        "{msg}"
    );
    assert!(
        msg.contains(&format!(
            "合并：{}「统计局的数据」、{}「统计局数据」并进 {}「统计局的数据怎么取」\n",
            m(2),
            m(3),
            m(1)
        )),
        "{msg}"
    );
    assert!(
        msg.contains(&format!(
            "跳过第 2 步（归档（过时）：{}「{}」）：",
            m(4),
            title(4)
        )),
        "{msg}"
    );
    assert!(
        msg.contains(&format!("归档（做完了）：{}「{}」\n", m(15), title(15))),
        "{msg}"
    );
    assert!(
        msg.contains(&format!(
            "Proposal: {}\nProposed-by: 王审核 (cli)\nAccepted-by: 审核人\n",
            p.proposal_id
        )),
        "{msg}"
    );
    let row = s.get_proposal(&p.proposal_id).await.unwrap().unwrap();
    assert_eq!(row.status, "accepted");
    assert_eq!(row.result_commit.as_deref(), Some(a.commit.as_str()));
    assert_eq!(row.result_item, None);
    // 处理过了不能再批。
    assert!(matches!(
        accept(&f.repo, s, &p.proposal_id, &opts()).await,
        Err(WriteError::NotOpen { .. })
    ));

    // 撤销：revert 这个提交，索引带到 HEAD，三条回来，按“恢复”记。
    let cursor = s.latest_cursor().await.unwrap();
    git(dir, &["revert", "--no-edit", &a.commit]);
    tcms_index::reindex(&f.repo, s, false).await.unwrap();
    for n in [2, 3, 15] {
        assert_eq!(status(s, &m(n)).await, "active", "第 {n} 条");
    }
    let mut restored: Vec<(String, String)> = s
        .changes_since(cursor)
        .await
        .unwrap()
        .into_iter()
        .map(|c| (c.item_id, c.change))
        .collect();
    restored.sort();
    assert_eq!(
        restored,
        [
            (m(2), "restored".to_owned()),
            (m(3), "restored".to_owned()),
            (m(15), "restored".to_owned())
        ]
    );

    f.store.drop_schema().await.unwrap();
}

/// 人去掉几步再批准；每一步都做不了时停下来（提议还是待审核，只能拒绝）；`--skip` 只用于整理提议。
#[tokio::test]
async fn skip_steps_and_nothing_left() {
    let Some(f) = fixture().await else { return };
    let (s, dir) = (&f.store, f.path.as_path());
    let p = tidy_ok(s, args(vec![merge(1, &[2]), archive(5, "wrong")])).await;

    let mut o = opts();
    o.skip = vec![3];
    let e = accept(&f.repo, s, &p.proposal_id, &o).await.unwrap_err();
    assert!(e.to_string().contains("没有第 3 步"), "{e}");
    let mut o = opts();
    o.title = Some("改个标题".to_owned());
    let e = accept(&f.repo, s, &p.proposal_id, &o).await.unwrap_err();
    assert!(e.to_string().contains("--skip"), "{e}");

    let mut o = opts();
    o.skip = vec![1];
    let a = accept(&f.repo, s, &p.proposal_id, &o).await.unwrap();
    let t = a.tidy.unwrap();
    assert_eq!((t.merged, t.archived, t.skipped), (0, 1, 1));
    assert_eq!(t.steps[0].reason.as_deref(), Some("审核的人去掉了这一步"));
    assert_eq!(status(s, &m(2)).await, "active");
    assert_eq!(status(s, &m(5)).await, "archived");
    assert!(
        git(dir, &["log", "-1", "--format=%s"]).starts_with("整理 role:macro 的记忆：归档 1 条")
    );

    // 每一步的条目都被人改过：做不了，停下来，提议还是待审核，拒绝。
    let p = tidy_ok(s, args(vec![archive(6, "stale")])).await;
    let by = Committer {
        actor: "王审核".to_owned(),
        ..Default::default()
    };
    let change = ItemEdit {
        body: Some("改过。".to_owned()),
        ..Default::default()
    };
    edit_item(&f.repo, s, &m(6), 1, &change, &by).await.unwrap();
    let before = commit_count(dir);
    let e = accept(&f.repo, s, &p.proposal_id, &opts())
        .await
        .unwrap_err();
    assert!(e.to_string().contains("每一步都做不了"), "{e}");
    assert_eq!(commit_count(dir), before);
    assert_eq!(
        s.get_proposal(&p.proposal_id)
            .await
            .unwrap()
            .unwrap()
            .status,
        "open"
    );
    reject(s, &p.proposal_id, "审核人", Some("改过了"))
        .await
        .unwrap();

    // 别的提议不能写 --skip。
    let who = agent(s).await;
    let index = tcms_search::SearchIndex::build(corpus(s).await).unwrap();
    let a: ProposeArgs =
        serde_json::from_value(json!({"action": "archive", "item_id": m(7), "reason": "x"}))
            .unwrap();
    let single = propose(s, &index, &who, a).await.unwrap();
    let mut o = opts();
    o.skip = vec![1];
    let e = accept(&f.repo, s, &single.proposal_id, &o)
        .await
        .unwrap_err();
    assert!(e.to_string().contains("只用于整理提议"), "{e}");

    f.store.drop_schema().await.unwrap();
}

/// 做到一半断了（提交了，没记下接受）再批准：认出来，只记下，不写第二遍。
/// 别人先归档了其中一条（提交信息里没有这条提议）：那一步跳过，其余照做。
#[tokio::test]
async fn retry_after_half_finished_tidy() {
    let Some(f) = fixture().await else { return };
    let (s, dir) = (&f.store, f.path.as_path());
    let p = tidy_ok(s, args(vec![merge(1, &[2]), archive(15, "done")])).await;
    // 手工做出那次提交：删掉第 2、15 条，提交信息和批准时写的一样带 Proposal: 那一行。
    let drop = |path: &str, n: usize| {
        let text = std::fs::read_to_string(dir.join(path)).unwrap();
        let block = format!(
            "## {}\n<!-- ctx id={} kind=memory -->\n第 {n} 条记忆。\n\n",
            title(n),
            m(n)
        );
        assert!(text.contains(&block));
        put(path, &text.replace(&block, ""))
    };
    f.repo
        .commit(
            &[drop("role-macro/记忆.md", 2), drop("role-macro/对话.md", 15)],
            &format!(
                "整理 role:macro 的记忆：合并 1 组、归档 1 条\n\n理由\n\nProposal: {}\nProposed-by: 王审核 (cli)\nAccepted-by: 审核人\n",
                p.proposal_id
            ),
            &Author::default(),
        )
        .unwrap();
    let crashed = git(dir, &["rev-parse", "HEAD"]).trim().to_owned();
    // 之后又有人提交了别的（服务没来得及索引）。
    f.repo
        .commit(
            &[put(
                "org/别的.md",
                "## 别的\n<!-- ctx id=ctx_01JDX4M6Q8CCCCCCCCCCCCCCCC kind=fact -->\n别的。\n",
            )],
            "人加了一条",
            &Author::default(),
        )
        .unwrap();
    let before = commit_count(dir);
    let a = accept(&f.repo, s, &p.proposal_id, &opts()).await.unwrap();
    assert!(a.already_applied);
    assert_eq!(a.commit, crashed);
    assert_eq!(commit_count(dir), before);
    let t = a.tidy.unwrap();
    assert_eq!((t.merged, t.archived, t.skipped), (1, 1, 0));
    assert_eq!(
        s.get_proposal(&p.proposal_id)
            .await
            .unwrap()
            .unwrap()
            .status,
        "accepted"
    );

    // 别人先归档了第 16 条（提交信息里没有这条提议）：那一步跳过，第 17 条照样归档。
    let p = tidy_ok(s, args(vec![archive(16, "stale"), archive(17, "stale")])).await;
    f.repo
        .commit(
            &[drop("role-macro/对话.md", 16)],
            "人删了一条",
            &Author::default(),
        )
        .unwrap();
    let before = commit_count(dir);
    let a = accept(&f.repo, s, &p.proposal_id, &opts()).await.unwrap();
    assert!(!a.already_applied);
    assert_eq!(commit_count(dir), before + 1);
    let t = a.tidy.unwrap();
    assert_eq!((t.archived, t.skipped), (1, 1));
    assert_eq!(
        t.steps[0].reason.clone().unwrap(),
        format!("{} 已经归档了", m(16))
    );
    assert_eq!(status(s, &m(17)).await, "archived");

    f.store.drop_schema().await.unwrap();
}

/// 好几个进程同时批准：整理提议和别的批准排在同一个提交队列里，一个提交都不丢。
#[tokio::test]
async fn concurrent_with_other_accepts() {
    let Some(f) = fixture().await else { return };
    let who = agent(&f.store).await;
    let index = tcms_search::SearchIndex::build(corpus(&f.store).await).unwrap();
    let mut ids = Vec::new();
    for i in 0..5 {
        let a: ProposeArgs = serde_json::from_value(json!({
            "action": "create",
            "draft": {"title": format!("并发的第 {i} 条"), "body": format!("内容 {i}")},
            "reason": "并发",
        }))
        .unwrap();
        ids.push(
            propose(&f.store, &index, &who, a)
                .await
                .unwrap()
                .proposal_id,
        );
    }
    // 整理提议和新建的写进同一个文件（role-macro/记忆.md），最容易丢改动。
    let tidy = tidy_ok(&f.store, args(vec![merge(1, &[2, 3]), archive(5, "stale")])).await;
    ids.insert(2, tidy.proposal_id.clone());
    let before = commit_count(&f.path);

    let results: Vec<Vec<Result<String, String>>> = std::thread::scope(|scope| {
        let handles: Vec<_> = ids
            .chunks(2)
            .map(|chunk| {
                let (url, schema, path) = (&f.url, &f.schema, &f.path);
                scope.spawn(move || {
                    let rt = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .unwrap();
                    rt.block_on(async {
                        let store = Store::connect(url, schema).await.unwrap();
                        let repo = Rc::new(ContextRepo::open(path).unwrap());
                        let local = tokio::task::LocalSet::new();
                        let tasks: Vec<_> = chunk
                            .iter()
                            .map(|id| {
                                let (store, repo, id) = (store.clone(), repo.clone(), id.clone());
                                local.spawn_local(async move {
                                    accept(&repo, &store, &id, &opts())
                                        .await
                                        .map(|a| a.commit)
                                        .map_err(|e| e.to_string())
                                })
                            })
                            .collect();
                        local
                            .run_until(async {
                                let mut out = Vec::new();
                                for t in tasks {
                                    out.push(t.await.unwrap());
                                }
                                out
                            })
                            .await
                    })
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });
    let commits: Vec<String> = results
        .into_iter()
        .flatten()
        .map(|r| r.expect("每一条都批准成功"))
        .collect();
    let distinct: std::collections::HashSet<&String> = commits.iter().collect();
    assert_eq!(distinct.len(), ids.len());
    assert_eq!(commit_count(&f.path), before + ids.len());
    let history = git(&f.path, &["rev-list", "HEAD"]);
    for c in &commits {
        assert!(history.contains(c.as_str()), "{c} 不在历史上");
    }
    for id in &ids {
        assert_eq!(
            f.store.get_proposal(id).await.unwrap().unwrap().status,
            "accepted"
        );
    }
    let text = std::fs::read_to_string(f.path.join("role-macro/记忆.md")).unwrap();
    for i in 0..5 {
        assert!(text.contains(&format!("并发的第 {i} 条")), "{text}");
    }
    for n in [2, 3, 5] {
        assert!(!text.contains(&m(n)));
        assert_eq!(status(&f.store, &m(n)).await, "archived");
    }
    assert!(
        git(&f.path, &["status", "--porcelain"]).is_empty(),
        "工作区要是干净的"
    );

    f.store.drop_schema().await.unwrap();
}
