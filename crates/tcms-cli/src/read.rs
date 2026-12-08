//! `tcms get` 和 `tcms search`：和 MCP 的 `context_get`、`context_search` 一样的读法，调试用。
//! `tcms get --seen <文件>` 和 `context_get` 带 `seen` 一样，多给一段更新说明。
//! `tcms get --explain` 看包是怎么编出来的；固定前缀太长时提醒（前缀体检，只给人看，不进包的 `warnings`）。

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use tcms_core::{Kind, TEAMS_FILE, Teams, utc_today, valid_date};
use tcms_git::{ContextRepo, ObjectId};
use tcms_pack::{Request, Seen, check_seen, compile, explain, prefix_check};
use tcms_search::{Corpus, SearchIndex, SearchOptions, Visibility};
use tcms_store::Store;

pub struct Who {
    pub role: String,
    pub team: Option<String>,
    pub project: Option<String>,
}

pub struct GetArgs {
    pub who: Who,
    pub task: String,
    pub budget: usize,
    pub today: Option<String>,
    /// 手上已有的条目（JSON 文件），和 `context_get` 的 `seen` 一样。
    pub seen: Option<PathBuf>,
    pub json: bool,
    pub explain: bool,
}

pub async fn get(repo: &Path, store: &Store, args: GetArgs) -> Result<()> {
    let today = match args.today {
        Some(d) if valid_date(&d) => d,
        Some(d) => bail!("--today 不是一个日期（应为 YYYY-MM-DD）：{d}"),
        None => utc_today(),
    };
    let seen = match &args.seen {
        Some(path) => Some(read_seen(path)?),
        None => None,
    };
    let index = load(store).await?;
    let (visibility, mut notes) = resolve(repo, index.corpus(), &args.who)?;
    let req = Request {
        visibility: &visibility,
        task: &args.task,
        budget_tokens: args.budget,
        today: &today,
        seen: seen.as_deref(),
    };
    let pack = if args.explain {
        let (pack, ex) = explain(&index, &req)?;
        if args.json {
            let out = serde_json::json!({"pack": pack, "explain": ex});
            println!("{}", serde_json::to_string_pretty(&out)?);
            notes.extend(ex.prefix_check.map(|c| c.message));
        } else {
            // 前缀体检写在解释的最后，不再重复。
            print!("{}", ex.text(&pack));
        }
        pack
    } else {
        let pack = compile(&index, &req)?;
        if args.json {
            println!("{}", serde_json::to_string_pretty(&pack)?);
        } else {
            print!("{}", pack.text());
        }
        notes.extend(prefix_check(&index, &req, &pack).map(|c| c.message));
        pack
    };
    if !args.json {
        if let Some(u) = &pack.update {
            if u.text.is_empty() {
                eprintln!("\n—— 手上的条目都没变，没有更新说明");
            } else {
                // 加 --explain 时不打包的全文，更新说明也不打，只报个数。
                if !args.explain {
                    print!("\n{}", u.text);
                }
                eprintln!(
                    "\n—— 更新说明约 {} token：改了 {} 条，被取代 {} 条，没了 {} 条，给了全文 {} 条",
                    u.tokens,
                    u.changed.len(),
                    u.superseded.len(),
                    u.gone.len(),
                    u.full.len()
                );
            }
        }
        notes.extend(pack.warnings.iter().cloned());
        eprintln!(
            "\n—— 前缀约 {} token，按任务挑的部分约 {} token，预算 {}；全文 {} 条，目录 {} 条（带摘要 {} 条），没列出 {} 条；cursor {}",
            pack.prefix_tokens,
            pack.task_tokens,
            pack.budget_tokens,
            pack.included.len(),
            pack.listed.len(),
            pack.summarized.len(),
            pack.omitted,
            pack.cursor
        );
    }
    for n in notes {
        eprintln!("提醒：{n}");
    }
    Ok(())
}

/// 读 `--seen` 的文件：`[{"id": ..., "revision": ...}, ...]`，多出来的字段（`included` 里的 `section`）不看。
fn read_seen(path: &Path) -> Result<Vec<Seen>> {
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("读 --seen 的文件 {}", path.display()))?;
    let seen: Vec<Seen> = serde_json::from_str(&text).with_context(|| {
        format!(
            "--seen 的文件 {} 要是 [{{\"id\": ..., \"revision\": ...}}, ...]",
            path.display()
        )
    })?;
    check_seen(&seen).map_err(anyhow::Error::msg)?;
    Ok(seen)
}

pub struct SearchArgs {
    pub query: String,
    pub who: Option<Who>,
    pub kind: Option<Kind>,
    pub limit: usize,
    pub json: bool,
}

pub async fn search(repo: &Path, store: &Store, args: SearchArgs) -> Result<()> {
    let index = load(store).await?;
    let (visibility, notes) = match &args.who {
        Some(who) => resolve(repo, index.corpus(), who)?,
        None => (Visibility::All, Vec::new()),
    };
    let hits = index.search(
        &args.query,
        &visibility,
        &SearchOptions {
            kind: args.kind,
            limit: args.limit,
        },
    )?;
    if args.json {
        println!("{}", serde_json::to_string_pretty(&hits)?);
    } else if hits.is_empty() {
        println!("没有命中。");
    } else {
        for h in &hits {
            println!(
                "{} r{} · {} · {} · 分数 {:.3}\n  {}\n  {}",
                h.id,
                h.revision,
                h.kind,
                h.scope,
                h.score as f64 / 1000.0,
                h.title,
                h.excerpt
            );
        }
    }
    for n in notes {
        eprintln!("提醒：{n}");
    }
    Ok(())
}

pub(crate) async fn load(store: &Store) -> Result<SearchIndex> {
    let corpus = Corpus::load(store).await.context("从 PostgreSQL 取条目")?;
    if corpus.commit.is_none() {
        bail!("索引是空的，先运行 tcms reindex");
    }
    Ok(SearchIndex::build(corpus)?)
}

/// 岗位、团队、项目 → 能看的范围。没写团队时从索引到的那个提交里的 `teams.yaml` 查。
fn resolve(repo: &Path, corpus: &Corpus, who: &Who) -> Result<(Visibility, Vec<String>)> {
    let mut notes = Vec::new();
    let team = match &who.team {
        Some(t) => Some(t.clone()),
        None => {
            let teams = teams_at(repo, corpus.commit.as_deref())?;
            match teams.as_ref().and_then(|t| t.team_of_role(&who.role)) {
                Some(t) => Some(t.to_owned()),
                None => {
                    notes.push(format!(
                        "{TEAMS_FILE} 里没有岗位 {}，这次只看 org、岗位和项目；可以用 --team 指定团队",
                        who.role
                    ));
                    None
                }
            }
        }
    };
    let v = Visibility::agent(&who.role, team.as_deref(), who.project.as_deref())?;
    Ok((v, notes))
}

pub(crate) fn teams_at(repo: &Path, commit: Option<&str>) -> Result<Option<Teams>> {
    let Some(commit) = commit else {
        return Ok(None);
    };
    let repo = ContextRepo::open(repo).with_context(|| {
        format!(
            "打开上下文仓库 {}（查 {TEAMS_FILE}；也可以用 --team 指定团队）",
            repo.display()
        )
    })?;
    let id = ObjectId::from_hex(commit.as_bytes())
        .with_context(|| format!("索引里的提交号不对：{commit}"))?;
    let Some(blob) = repo.files(id)?.get(TEAMS_FILE).copied() else {
        return Ok(None);
    };
    let text = String::from_utf8(repo.read_blob(blob)?).context("teams.yaml 不是 UTF-8")?;
    Ok(Some(Teams::parse(&text).map_err(anyhow::Error::msg)?))
}
