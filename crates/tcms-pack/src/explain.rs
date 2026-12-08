//! 看得到一个包是怎么编出来的（`docs/ade-context.md` 4.8，`docs/spec.md` 6.2 的 `tcms get --explain`、6.4 的
//! “按岗位看包”）：每一条为什么在、在哪一级，每个范围占了多少 token；还有前缀体检。
//!
//! 只给人看，不在 `context_get` 的路上：[`explain`] 先照常 [`compile`]，再在编好的包上重新算一遍分数、切一遍词，
//! 找出每条命中了任务里的哪些词。`compile` 一点不变，也不变慢。
//!
//! 前缀体检（[`prefix_check`]）：固定前缀超过 [`PREFIX_WARN_TOKENS`] 时提醒，列出最长的几条。这个提醒不放进
//! [`Pack::warnings`]，MCP 的 `context_get` 不返回它，agent 用不上；只出现在 `tcms get` 和审核页。

use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;

use serde::Serialize;
use tcms_core::Scope;
use tcms_search::{CorpusItem, Error, MAX_QUERY_TERMS, SearchIndex, distinct_terms, tokenize};

use crate::summary::summary_line;
use crate::{
    Pack, Request, Section, block, compile, estimate_tokens, in_prefix, summary, toc_line,
};

/// 固定前缀超过这么多 token 时提醒（常用预算 8000 的一半）。
pub const PREFIX_WARN_TOKENS: usize = 4000;
/// 前缀体检列出最长的几条。
pub const PREFIX_WARN_LIST: usize = 5;
/// 一条的说明里最多写几个命中的词，多的写“等 N 个”。
const WHY_TERMS: usize = 8;
/// 文字版的解释里“没列出”的最多列几条。
const TEXT_OMITTED: usize = 50;

/// 一条在包里的哪一级。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Placement {
    /// 固定前缀（规则、常驻）。
    Prefix,
    /// 按任务挑中，放了全文。
    Full,
    /// 目录里标题加一句摘要。
    Summary,
    /// 目录里只列标题。
    Title,
    /// 目录也放不下，只算在“还有 N 条没列出”里。
    Omitted,
}

/// 一条的解释。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Entry {
    pub id: String,
    pub revision: i32,
    pub scope: String,
    pub kind: &'static str,
    pub title: String,
    pub placement: Placement,
    /// 和任务的相关度：BM25 分数乘 1000 取整，0 是没命中。固定前缀里的不看任务，是 0。
    pub score: i64,
    /// 任务里的词，这一条的标题、标签或正文里有的，按任务里的顺序。
    pub matched: Vec<String>,
    /// 这一条在包里约占多少 token（全文、目录里的那一行）；没列出的是 0。
    pub tokens: usize,
    /// 一句话：为什么在这里。
    pub why: String,
}

/// 一个范围在包里占了多少。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ScopeUse {
    pub scope: String,
    pub prefix_tokens: usize,
    pub task_tokens: usize,
    pub prefix: usize,
    pub full: usize,
    pub summary: usize,
    pub title: usize,
    pub omitted: usize,
}

/// 前缀体检：固定前缀太长了。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PrefixCheck {
    pub tokens: usize,
    pub limit: usize,
    /// 前缀里最长的几条，长的在前。
    pub longest: Vec<Entry>,
    /// 给人看的一句提醒。
    pub message: String,
}

/// 一个包的解释。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Explain {
    /// 任务切出来的词（打分用的，最多 256 个）。
    pub terms: Vec<String>,
    /// 看得到的每一条：固定前缀、全文、摘要、只列标题按包里的顺序，没列出的按相关度排在最后。
    pub entries: Vec<Entry>,
    /// 每个范围占了多少，范围从宽到窄。
    pub scopes: Vec<ScopeUse>,
    /// 不属于哪一条的：包头、小标题、“还有 N 条没列出”那一行。
    pub other_tokens: usize,
    /// 前缀体检，没超时是 `None`。
    pub prefix_check: Option<PrefixCheck>,
}

/// 编一个包，再解释它。包和 [`compile`] 编出来的逐字节相同。
pub fn explain(index: &SearchIndex, req: &Request) -> Result<(Pack, Explain), Error> {
    let pack = compile(index, req)?;
    let items = index.corpus().items();
    let today = req.today;
    let terms = distinct_terms(req.task, MAX_QUERY_TERMS);
    let mut score = vec![0i64; items.len()];
    for (i, s) in index.score(req.task)? {
        score[i] = s;
    }
    let pos: HashMap<&str, usize> = items
        .iter()
        .enumerate()
        .map(|(i, it)| (it.id.as_str(), i))
        .collect();
    let at = |id: &str| pos.get(id).copied();

    let mut entries = Vec::new();
    let mut placed = HashSet::new();
    for inc in &pack.included {
        let Some(i) = at(&inc.id) else { continue };
        let it = &items[i];
        let tokens = estimate_tokens(&block(it, today));
        let e = match inc.section {
            Section::Prefix => entry(it, Placement::Prefix, 0, Vec::new(), tokens),
            Section::Task => entry(it, Placement::Full, score[i], matched(it, &terms), tokens),
        };
        entries.push(e);
        placed.insert(i);
    }
    let summarized: HashSet<&str> = pack.summarized.iter().map(String::as_str).collect();
    for id in &pack.listed {
        let Some(i) = at(id) else { continue };
        let it = &items[i];
        let (placement, line) = if summarized.contains(id.as_str()) {
            let s = summary(&it.body).unwrap_or_default();
            (Placement::Summary, summary_line(it, today, &s))
        } else {
            (Placement::Title, toc_line(it, today))
        };
        let m = if score[i] > 0 {
            matched(it, &terms)
        } else {
            Vec::new()
        };
        entries.push(entry(it, placement, score[i], m, estimate_tokens(&line)));
        placed.insert(i);
    }
    // 没列出的：看得到、不在前缀里、包里没有的，照编包时的顺序。
    let mut rest: Vec<usize> = (0..items.len())
        .filter(|&i| {
            !placed.contains(&i) && !in_prefix(&items[i]) && req.visibility.allows(&items[i].scope)
        })
        .collect();
    rest.sort_by(|&a, &b| {
        (Reverse(score[a]), items[a].tie_key()).cmp(&(Reverse(score[b]), items[b].tie_key()))
    });
    for i in rest {
        let it = &items[i];
        let m = if score[i] > 0 {
            matched(it, &terms)
        } else {
            Vec::new()
        };
        entries.push(entry(it, Placement::Omitted, score[i], m, 0));
    }

    // 每个范围占了多少。
    let mut by_scope: BTreeMap<Scope, ScopeUse> = BTreeMap::new();
    for (e, it) in entries
        .iter()
        .filter_map(|e| at(&e.id).map(|i| (e, &items[i])))
    {
        let u = by_scope
            .entry(it.scope.clone())
            .or_insert_with(|| ScopeUse {
                scope: it.scope.to_string(),
                prefix_tokens: 0,
                task_tokens: 0,
                prefix: 0,
                full: 0,
                summary: 0,
                title: 0,
                omitted: 0,
            });
        match e.placement {
            Placement::Prefix => {
                u.prefix += 1;
                u.prefix_tokens += e.tokens;
            }
            Placement::Full => u.full += 1,
            Placement::Summary => u.summary += 1,
            Placement::Title => u.title += 1,
            Placement::Omitted => u.omitted += 1,
        }
        if e.placement != Placement::Prefix {
            u.task_tokens += e.tokens;
        }
    }
    let item_tokens: usize = entries.iter().map(|e| e.tokens).sum();
    let other_tokens = (pack.prefix_tokens + pack.task_tokens).saturating_sub(item_tokens);
    let prefix_check = check(&pack, &entries);
    Ok((
        pack,
        Explain {
            terms,
            entries,
            scopes: by_scope.into_values().collect(),
            other_tokens,
            prefix_check,
        },
    ))
}

/// 前缀体检：编好的包的固定前缀超过 [`PREFIX_WARN_TOKENS`] 时，列出前缀里最长的几条。
/// `tcms get` 不加 `--explain` 时用；加了时在 [`Explain::prefix_check`] 里。
pub fn prefix_check(index: &SearchIndex, req: &Request, pack: &Pack) -> Option<PrefixCheck> {
    if pack.prefix_tokens <= PREFIX_WARN_TOKENS {
        return None;
    }
    let corpus = index.corpus();
    let entries: Vec<Entry> = pack
        .included
        .iter()
        .filter(|i| i.section == Section::Prefix)
        .filter_map(|i| corpus.get(&i.id))
        .map(|it| {
            let tokens = estimate_tokens(&block(it, req.today));
            entry(it, Placement::Prefix, 0, Vec::new(), tokens)
        })
        .collect();
    check(pack, &entries)
}

fn check(pack: &Pack, entries: &[Entry]) -> Option<PrefixCheck> {
    if pack.prefix_tokens <= PREFIX_WARN_TOKENS {
        return None;
    }
    let mut longest: Vec<Entry> = entries
        .iter()
        .filter(|e| e.placement == Placement::Prefix)
        .cloned()
        .collect();
    longest.sort_by(|a, b| (Reverse(a.tokens), &a.id).cmp(&(Reverse(b.tokens), &b.id)));
    longest.truncate(PREFIX_WARN_LIST);
    let list = longest
        .iter()
        .map(|e| format!("{}「{}」约 {} token", e.id, e.title, e.tokens))
        .collect::<Vec<_>>()
        .join("、");
    let message = format!(
        "固定前缀约 {} token，超过了 {PREFIX_WARN_TOKENS}（常用预算 8000 的一半）。前缀总是整段给出，比预算还大时按任务挑的部分是空的。\
         最长的几条：{list}。常驻的条目不必每次都带的，去掉 pinned 标签；长的规则写短，或者挪到更窄的范围",
        pack.prefix_tokens
    );
    Some(PrefixCheck {
        tokens: pack.prefix_tokens,
        limit: PREFIX_WARN_TOKENS,
        longest,
        message,
    })
}

/// 任务里的词，这一条的标题、标签或正文里有的，按任务里的顺序。和打分用同一套切词。
fn matched(it: &CorpusItem, terms: &[String]) -> Vec<String> {
    let mut have: HashSet<String> = tokenize(&it.title).into_iter().map(|p| p.text).collect();
    for t in &it.tags {
        have.extend(tokenize(t).into_iter().map(|p| p.text));
    }
    have.extend(tokenize(&it.body).into_iter().map(|p| p.text));
    terms
        .iter()
        .filter(|t| have.contains(*t))
        .cloned()
        .collect()
}

fn entry(
    it: &CorpusItem,
    placement: Placement,
    score: i64,
    matched: Vec<String>,
    tokens: usize,
) -> Entry {
    let why = why(it, placement, score, &matched);
    Entry {
        id: it.id.clone(),
        revision: it.revision,
        scope: it.scope.to_string(),
        kind: it.kind.as_str(),
        title: it.title.clone(),
        placement,
        score,
        matched,
        tokens,
        why,
    }
}

fn why(it: &CorpusItem, placement: Placement, score: i64, matched: &[String]) -> String {
    let hit = || {
        let mut words = matched
            .iter()
            .take(WHY_TERMS)
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join("、");
        if matched.len() > WHY_TERMS {
            let _ = write!(words, " 等 {} 个", matched.len());
        }
        format!(
            "命中任务（分数 {:.3}，命中的词：{words}）",
            score as f64 / 1000.0
        )
    };
    match placement {
        Placement::Prefix if it.kind == tcms_core::Kind::Rule => "规则，总在固定前缀".to_owned(),
        Placement::Prefix => "标了常驻（pinned），总在固定前缀".to_owned(),
        Placement::Full => format!("{}，放了全文", hit()),
        Placement::Summary => format!("{}，全文装不下，给了摘要", hit()),
        Placement::Title if score == 0 => "没命中任务，只列标题".to_owned(),
        Placement::Title if summary(&it.body).is_none() => {
            format!("{}，全文装不下，正文里没有能做摘要的段落，只列标题", hit())
        }
        Placement::Title => format!("{}，全文和摘要都装不下，只列标题", hit()),
        Placement::Omitted if score == 0 => "没命中任务，目录也放不下，没列出".to_owned(),
        Placement::Omitted => format!("{}，目录也放不下，没列出", hit()),
    }
}

impl Explain {
    /// 文字版（`tcms get --explain`）：每一级一段，每条一行；各范围占的 token；前缀体检。
    pub fn text(&self, pack: &Pack) -> String {
        let mut out = format!(
            "固定前缀约 {} token，按任务挑的部分约 {} token，预算 {}。\n",
            pack.prefix_tokens, pack.task_tokens, pack.budget_tokens
        );
        if self.terms.is_empty() {
            out.push_str("任务里没有能检索的词，没有条目命中。\n");
        } else {
            let _ = writeln!(
                out,
                "任务切出的词（{} 个）：{}",
                self.terms.len(),
                self.terms.join("、")
            );
        }
        for (placement, name) in [
            (Placement::Prefix, "固定前缀"),
            (Placement::Full, "按任务挑中，放了全文"),
            (Placement::Summary, "目录里带摘要"),
            (Placement::Title, "目录里只列标题"),
            (Placement::Omitted, "没列出"),
        ] {
            let group: Vec<&Entry> = self
                .entries
                .iter()
                .filter(|e| e.placement == placement)
                .collect();
            if group.is_empty() {
                continue;
            }
            let shown = if placement == Placement::Omitted {
                TEXT_OMITTED
            } else {
                group.len()
            };
            let _ = write!(out, "\n{name}（{} 条", group.len());
            if group.len() > shown {
                let _ = write!(out, "，只列前 {shown} 条，--json 看全部");
            }
            out.push_str("）\n");
            for e in group.iter().take(shown) {
                let _ = write!(
                    out,
                    "  {} r{} · {} · {}「{}」",
                    e.id, e.revision, e.kind, e.scope, e.title
                );
                if e.tokens > 0 {
                    let _ = write!(out, " 约 {} token", e.tokens);
                }
                let _ = writeln!(out, "：{}", e.why);
            }
        }
        out.push_str("\n各范围占的 token：\n");
        for s in &self.scopes {
            let _ = writeln!(
                out,
                "  {}：前缀约 {}，按任务挑的约 {}（前缀 {} 条，全文 {}，摘要 {}，只列标题 {}，没列出 {}）",
                s.scope,
                s.prefix_tokens,
                s.task_tokens,
                s.prefix,
                s.full,
                s.summary,
                s.title,
                s.omitted
            );
        }
        let _ = writeln!(out, "  包头、小标题、最后一行：约 {}", self.other_tokens);
        if let Some(c) = &self.prefix_check {
            let _ = write!(out, "\n提醒：{}\n", c.message);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tcms_core::Kind;
    use tcms_search::{Corpus, Visibility};

    fn item(id: &str, scope: &str, kind: Kind, title: &str, body: &str) -> CorpusItem {
        CorpusItem {
            id: id.to_owned(),
            scope: scope.parse().unwrap(),
            kind,
            authority: kind.authority(),
            title: title.to_owned(),
            body: body.to_owned(),
            tags: Vec::new(),
            owner: None,
            review_by: None,
            supersedes: None,
            revision: 1,
            path: "x.md".to_owned(),
            updated_ms: 0,
        }
    }

    fn corpus(pinned_body: &str) -> Corpus {
        let mut pinned = item(
            "ctx_02",
            "team:research",
            Kind::Fact,
            "团队成员",
            pinned_body,
        );
        pinned.tags = vec!["pinned".into()];
        Corpus::new(
            vec![
                item(
                    "ctx_01",
                    "org",
                    Kind::Rule,
                    "不编数字",
                    "所有数字都要有来源。",
                ),
                pinned,
                item(
                    "ctx_03",
                    "role:macro",
                    Kind::Procedure,
                    "周报怎么写",
                    &format!("周报用表格，日期写全。\n\n{}", "细节很长。".repeat(80)),
                ),
                item(
                    "ctx_04",
                    "role:macro",
                    Kind::Fact,
                    "周报的口径",
                    "国内数据。",
                ),
                item(
                    "ctx_05",
                    "org",
                    Kind::Reference,
                    "公司简介",
                    "我们做宏观研究。",
                ),
                item("ctx_06", "role:data", Kind::Fact, "别人的周报", "看不到。"),
                item(
                    "ctx_07",
                    "team:research",
                    Kind::Fact,
                    "周报模板",
                    &"| 栏目 | 写什么 |\n".repeat(60),
                ),
            ],
            9,
            None,
        )
    }

    fn req<'a>(v: &'a Visibility, task: &'a str, budget: usize) -> Request<'a> {
        Request {
            visibility: v,
            task,
            budget_tokens: budget,
            today: "2026-11-23",
            seen: None,
        }
    }

    fn vis() -> Visibility {
        Visibility::agent("macro", Some("research"), None).unwrap()
    }

    fn find<'a>(ex: &'a Explain, id: &str) -> &'a Entry {
        ex.entries.iter().find(|e| e.id == id).unwrap()
    }

    /// 最小的预算：ctx_03 给了摘要，没命中的 ctx_05 也列出来了。
    fn summary_budget(index: &SearchIndex, v: &Visibility) -> usize {
        let prefix = compile(index, &req(v, "", 8000)).unwrap().prefix_tokens;
        (prefix..prefix + 1000)
            .find(|&b| {
                let p = compile(index, &req(v, "周报怎么写", b)).unwrap();
                p.summarized == ["ctx_03"] && p.listed.iter().any(|id| id == "ctx_05")
            })
            .unwrap()
    }

    #[test]
    fn every_visible_item_has_a_reason() {
        let index = SearchIndex::build(corpus("宏观、数据两个岗位。")).unwrap();
        let v = vis();
        // 预算只够 ctx_04 放全文、ctx_03 给摘要。
        let budget = summary_budget(&index, &v);
        let (pack, ex) = explain(&index, &req(&v, "周报怎么写", budget)).unwrap();
        assert_eq!(
            pack,
            compile(&index, &req(&v, "周报怎么写", budget)).unwrap()
        );
        assert_eq!(ex.terms, ["周报", "报怎", "怎么", "么写"]);
        // 看得到的都在，看不到的不在；顺序是前缀、全文、目录、没列出。
        let ids: Vec<&str> = ex.entries.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids.len(), 6, "{ids:?}");
        assert!(!ids.contains(&"ctx_06"));
        let places: Vec<Placement> = ex.entries.iter().map(|e| e.placement).collect();
        let mut sorted = places.clone();
        sorted.sort_by_key(|p| *p as u8);
        assert_eq!(places, sorted, "{ids:?}");

        let rule = find(&ex, "ctx_01");
        assert_eq!(rule.placement, Placement::Prefix);
        assert_eq!(rule.why, "规则，总在固定前缀");
        assert_eq!(find(&ex, "ctx_02").why, "标了常驻（pinned），总在固定前缀");
        let full = find(&ex, "ctx_04");
        assert_eq!(full.placement, Placement::Full, "{:#?}", ex.entries);
        assert_eq!(full.matched, ["周报"]);
        assert!(full.why.starts_with("命中任务（分数 "), "{}", full.why);
        assert!(
            full.why.ends_with("命中的词：周报），放了全文"),
            "{}",
            full.why
        );
        let sum = find(&ex, "ctx_03");
        assert_eq!(sum.placement, Placement::Summary);
        assert_eq!(sum.matched, ["周报", "报怎", "怎么", "么写"]);
        assert!(sum.why.ends_with("，全文装不下，给了摘要"), "{}", sum.why);
        assert!(sum.score > full.score);
        // 命中了、正文只有表格：没有摘要可给。
        let table = find(&ex, "ctx_07");
        assert_eq!(table.placement, Placement::Title);
        assert!(
            table.why.ends_with("正文里没有能做摘要的段落，只列标题"),
            "{}",
            table.why
        );
        let miss = find(&ex, "ctx_05");
        assert_eq!(miss.placement, Placement::Title);
        assert_eq!(miss.why, "没命中任务，只列标题");
        assert_eq!(miss.score, 0);
        assert!(miss.matched.is_empty());

        // 每个范围占了多少：范围从宽到窄，加上包头等等于两段的总数。
        let scopes: Vec<&str> = ex.scopes.iter().map(|s| s.scope.as_str()).collect();
        assert_eq!(scopes, ["org", "team:research", "role:macro"]);
        let org = &ex.scopes[0];
        assert_eq!((org.prefix, org.title), (1, 1));
        assert_eq!(org.prefix_tokens, rule.tokens);
        let sum_tokens: usize = ex
            .scopes
            .iter()
            .map(|s| s.prefix_tokens + s.task_tokens)
            .sum();
        assert_eq!(
            sum_tokens + ex.other_tokens,
            pack.prefix_tokens + pack.task_tokens
        );
        assert!(ex.prefix_check.is_none());
    }

    #[test]
    fn omitted_items_and_their_reasons() {
        let index = SearchIndex::build(corpus("宏观、数据两个岗位。")).unwrap();
        let v = vis();
        let prefix = compile(&index, &req(&v, "", 8000)).unwrap().prefix_tokens;
        // 只够目录的标题和最后一行：都没列出。
        let (pack, ex) = explain(&index, &req(&v, "周报怎么写", prefix + 50)).unwrap();
        assert_eq!(pack.omitted, 4, "{}", pack.task);
        let omitted: Vec<&Entry> = ex
            .entries
            .iter()
            .filter(|e| e.placement == Placement::Omitted)
            .collect();
        assert_eq!(omitted.len(), 4);
        // 按相关度排：命中的在前。
        assert_eq!(omitted[0].id, "ctx_03");
        assert!(omitted[0].why.ends_with("，目录也放不下，没列出"));
        assert_eq!(omitted[3].why, "没命中任务，目录也放不下，没列出");
        assert!(omitted.iter().all(|e| e.tokens == 0));
    }

    #[test]
    fn prefix_check_only_for_people() {
        let index = SearchIndex::build(corpus(&"团队成员很多。".repeat(700))).unwrap();
        let v = vis();
        let r = req(&v, "周报怎么写", 8000);
        let (pack, ex) = explain(&index, &r).unwrap();
        assert!(pack.prefix_tokens > PREFIX_WARN_TOKENS);
        let c = ex.prefix_check.as_ref().unwrap();
        assert_eq!(c.tokens, pack.prefix_tokens);
        assert_eq!(c.longest[0].id, "ctx_02");
        assert_eq!(c.longest[1].id, "ctx_01");
        assert!(c.message.contains("ctx_02「团队成员」约 "), "{}", c.message);
        // 不放进返回给 agent 的提醒。
        assert!(pack.warnings.is_empty(), "{:?}", pack.warnings);
        assert_eq!(prefix_check(&index, &r, &pack).as_ref(), Some(c));
        // 前缀不长时没有。
        let small = SearchIndex::build(corpus("两个岗位。")).unwrap();
        let p = compile(&small, &r).unwrap();
        assert_eq!(prefix_check(&small, &r, &p), None);
    }

    #[test]
    fn text_for_the_command_line() {
        let index = SearchIndex::build(corpus("宏观、数据两个岗位。")).unwrap();
        let v = vis();
        let budget = summary_budget(&index, &v);
        let (pack, ex) = explain(&index, &req(&v, "周报怎么写", budget)).unwrap();
        let text = ex.text(&pack);
        let rule = find(&ex, "ctx_01");
        for want in [
            format!(
                "固定前缀约 {} token，按任务挑的部分约 {} token，预算 {}。\n",
                pack.prefix_tokens, pack.task_tokens, budget
            ),
            "任务切出的词（4 个）：周报、报怎、怎么、么写\n".to_owned(),
            format!(
                "\n固定前缀（2 条）\n  ctx_01 r1 · rule · org「不编数字」 约 {} token：规则，总在固定前缀\n",
                rule.tokens
            ),
            "\n目录里带摘要（1 条）\n  ctx_03 r1 · procedure · role:macro「周报怎么写」 约 "
                .to_owned(),
            "  ctx_05 r1 · reference · org「公司简介」 约 ".to_owned(),
            "：没命中任务，只列标题\n".to_owned(),
            "\n各范围占的 token：\n  org：前缀约 ".to_owned(),
            format!("  包头、小标题、最后一行：约 {}\n", ex.other_tokens),
        ] {
            assert!(text.contains(&want), "缺：{want}\n{text}");
        }
        assert!(!text.contains("提醒："));
        assert!(!text.contains("没列出（"));

        // 没列出的很多时只列前 50 条。
        let mut items: Vec<CorpusItem> = (0..80)
            .map(|i| {
                item(
                    &format!("ctx_{i:03}"),
                    "org",
                    Kind::Fact,
                    "很长很长的标题",
                    "正文",
                )
            })
            .collect();
        items.push(item(
            "ctx_999",
            "org",
            Kind::Rule,
            "规则",
            &"长".repeat(4100),
        ));
        let index = SearchIndex::build(Corpus::new(items, 0, None)).unwrap();
        let v = Visibility::agent("x", None, None).unwrap();
        let (pack, ex) = explain(&index, &req(&v, "", 4300)).unwrap();
        assert_eq!(pack.omitted, 80);
        let text = ex.text(&pack);
        assert!(
            text.contains("\n没列出（80 条，只列前 50 条，--json 看全部）\n"),
            "{text}"
        );
        assert_eq!(
            text.matches("：没命中任务，目录也放不下，没列出\n").count(),
            50
        );
        assert!(text.contains("任务里没有能检索的词，没有条目命中。\n"));
        assert!(text.contains("\n提醒：固定前缀约 "), "{text}");
    }
}
