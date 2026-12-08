//! 仓库里的用例（`evals/cases`）都读得了、写得对，并且现在的编包规则下 `expect` 成立。
//! 不调模型，不连数据库：条目在内存里建检索索引、编包（和 `context_get` 同一个 `tcms_pack::compile`）。
//! 改了编包的规则或者用例，这里先报出来，不用等到花钱跑评测的时候。

use std::collections::HashSet;
use std::path::PathBuf;

use tcms_core::{TEAMS_FILE, parse_file};
use tcms_evals::case::{Case, load_cases};
use tcms_pack::{Request, compile};
use tcms_search::{Corpus, CorpusItem, SearchIndex, Visibility};

fn cases_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../evals/cases")
}

/// 用例的条目在内存里编一个包，返回（放了全文的 id，只列了标题的 id）。
fn pack(case: &Case) -> (Vec<String>, Vec<String>) {
    let mut parsed = Vec::new();
    for (path, text) in &case.files {
        if path != TEAMS_FILE {
            parsed.extend(parse_file(path, text).items);
        }
    }
    // 被取代的不生效（docs/architecture.md 第 2 节）。
    let superseded: HashSet<String> = parsed
        .iter()
        .filter_map(|it| it.supersedes.as_ref().map(ToString::to_string))
        .collect();
    let items: Vec<CorpusItem> = parsed
        .into_iter()
        .filter_map(|it| {
            let id = it.id?.to_string();
            (!superseded.contains(&id)).then(|| CorpusItem {
                id,
                scope: it.scope,
                kind: it.kind,
                authority: it.kind.authority(),
                title: it.title,
                body: it.body,
                tags: it.tags,
                owner: it.owner,
                review_by: it.review_by,
                supersedes: it.supersedes.map(|s| s.to_string()),
                revision: 1,
                path: it.path,
                updated_ms: 0,
            })
        })
        .collect();
    let index = SearchIndex::build(Corpus::new(items, 1, None)).unwrap();
    let visibility =
        Visibility::agent(&case.role, case.team.as_deref(), case.project.as_deref()).unwrap();
    let p = compile(
        &index,
        &Request {
            visibility: &visibility,
            task: case.task_text(),
            budget_tokens: case.budget_tokens,
            today: "2026-12-08",
            seen: None,
        },
    )
    .unwrap();
    assert!(p.warnings.is_empty(), "{}：{:?}", case.id, p.warnings);
    let included = p.included.iter().map(|i| i.id.clone()).collect();
    (included, p.listed)
}

#[test]
fn every_case_loads_and_its_expectation_holds() {
    let cases = load_cases(&cases_dir()).unwrap();
    assert!(cases.len() >= 8, "用例太少了：{}", cases.len());
    for case in &cases {
        let (included, listed) = pack(case);
        case.expect
            .check(&included, &listed)
            .unwrap_or_else(|e| panic!("{}：{e}", case.id));
    }
}

#[test]
fn there_are_controls_and_gated_cases() {
    let cases = load_cases(&cases_dir()).unwrap();
    // 规则（evals/README.md）：要有对照用例。
    assert!(cases.iter().filter(|c| c.control).count() >= 2);
    // 要 C3、C4 的用例写好了，运行时看服务支不支持。
    let gated: Vec<&str> = cases
        .iter()
        .filter(|c| !c.requires.is_empty())
        .map(|c| c.id.as_str())
        .collect();
    assert!(gated.contains(&"superseded-mid-conversation"));
    assert!(gated.contains(&"summary-small-budget"));
}
