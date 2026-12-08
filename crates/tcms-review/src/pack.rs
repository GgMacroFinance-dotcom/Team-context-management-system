//! 审核页“按岗位看包”（`docs/spec.md` 6.4，`docs/ade-context.md` 4.8）：选岗位、团队、项目，写任务和预算，
//! 看编出来的包和解释（每一条为什么在、每个范围占了多少 token），还有前缀体检。
//!
//! 和 `tcms get --explain` 一样用 [`tcms_pack::explain`]，编包用的是服务手上那一份条目（`Live`），和 agent 调
//! `context_get` 时一样；审核的人看包不算 agent 用到了条目（不记 `item_uses`）。

use std::collections::BTreeSet;

use axum::Json;
use axum::extract::{Query, State};
use http::StatusCode;
use serde::Deserialize;
use serde_json::json;
use tcms_core::{Scope, utc_today};
use tcms_pack::{PREFIX_WARN_TOKENS, Placement, Request, compile, explain};
use tcms_search::Visibility;

use crate::AppState;
use crate::api::{ApiError, ApiResult, teams};

/// 预算的默认值和上下限，和 `context_get` 一样。
const DEFAULT_BUDGET: usize = 8000;
const MIN_BUDGET: usize = 100;
const MAX_BUDGET: usize = 200_000;
/// 任务描述最多多少字，和 `context_get` 一样。
const MAX_TASK_CHARS: usize = 20_000;
/// 解释里“没列出”的最多给几条（条目多时可能上千条）。
const MAX_OMITTED: usize = 200;

/// 能选的岗位、团队、项目：`teams.yaml` 里写了的和条目里出现过的。每个岗位带上前缀体检：
/// 带 `teams.yaml` 里的团队、不带项目时，固定前缀有多长。
pub(crate) async fn options(State(state): State<AppState>) -> ApiResult {
    let index = state.live.current();
    let corpus = index.corpus();
    let teams_file = teams(&state, corpus.commit.as_deref());
    let mut roles = BTreeSet::new();
    let mut team_names = BTreeSet::new();
    let mut projects = BTreeSet::new();
    if let Some(t) = &teams_file {
        for (name, def) in &t.teams {
            team_names.insert(name.clone());
            roles.extend(def.roles.iter().cloned());
        }
        projects.extend(t.projects.iter().cloned());
    }
    for it in corpus.items() {
        match &it.scope {
            Scope::Org => {}
            Scope::Team(t) => {
                team_names.insert(t.clone());
            }
            Scope::Role(r) => {
                roles.insert(r.clone());
            }
            Scope::Project(p) => {
                projects.insert(p.clone());
            }
        }
    }
    let today = utc_today();
    let roles: Vec<_> = roles
        .iter()
        .map(|role| {
            let team = teams_file
                .as_ref()
                .and_then(|t| t.team_of_role(role))
                .map(str::to_owned);
            let prefix = Visibility::agent(role, team.as_deref(), None)
                .ok()
                .and_then(|v| {
                    compile(
                        &index,
                        &Request {
                            visibility: &v,
                            task: "",
                            budget_tokens: MIN_BUDGET,
                            today: &today,
                            seen: None,
                        },
                    )
                    .ok()
                })
                .map(|p| p.prefix_tokens);
            json!({
                "role": role,
                "team": team,
                "prefix_tokens": prefix,
                "over": prefix.is_some_and(|n| n > PREFIX_WARN_TOKENS),
            })
        })
        .collect();
    Ok(Json(json!({
        "roles": roles,
        "teams": team_names,
        "projects": projects,
        "prefix_limit": PREFIX_WARN_TOKENS,
        "budget": {"default": DEFAULT_BUDGET, "min": MIN_BUDGET, "max": MAX_BUDGET},
        "commit": corpus.commit,
    })))
}

#[derive(Deserialize)]
pub(crate) struct PackQuery {
    role: Option<String>,
    /// 不写时从 `teams.yaml` 查这个岗位属于哪个团队；写了空串是不带团队。
    team: Option<String>,
    project: Option<String>,
    task: Option<String>,
    budget: Option<String>,
}

/// 编一个包，带解释。
pub(crate) async fn pack(State(state): State<AppState>, Query(q): Query<PackQuery>) -> ApiResult {
    let bad = |m: String| ApiError::new(StatusCode::BAD_REQUEST, "invalid", m);
    let trimmed = |s: Option<String>| s.map(|v| v.trim().to_owned());
    let role = trimmed(q.role)
        .filter(|r| !r.is_empty())
        .ok_or_else(|| bad("要选一个岗位".to_owned()))?;
    let task = q.task.unwrap_or_default();
    if task.chars().count() > MAX_TASK_CHARS {
        return Err(bad(format!("任务太长了，最多 {MAX_TASK_CHARS} 字")));
    }
    let budget = match trimmed(q.budget).filter(|b| !b.is_empty()) {
        None => DEFAULT_BUDGET,
        Some(b) => b
            .parse::<usize>()
            .ok()
            .filter(|n| (MIN_BUDGET..=MAX_BUDGET).contains(n))
            .ok_or_else(|| bad(format!("预算要是 {MIN_BUDGET} 到 {MAX_BUDGET} 之间的整数")))?,
    };
    let index = state.live.current();
    let corpus = index.corpus();
    let mut notes = Vec::new();
    let team = match trimmed(q.team) {
        Some(t) if t.is_empty() => None,
        Some(t) => Some(t),
        None => {
            let found = teams(&state, corpus.commit.as_deref())
                .and_then(|t| t.team_of_role(&role).map(str::to_owned));
            if found.is_none() {
                notes.push(format!(
                    "teams.yaml 里没有岗位 {role}，这次只看 org、岗位和项目"
                ));
            }
            found
        }
    };
    let project = trimmed(q.project).filter(|p| !p.is_empty());
    let visibility = Visibility::agent(&role, team.as_deref(), project.as_deref())
        .map_err(|e| bad(e.to_string()))?;
    if let Some(p) = &project {
        let scope = Scope::Project(p.clone());
        if !corpus.items().iter().any(|it| it.scope == scope) {
            notes.push(format!("项目 {p} 下没有条目"));
        }
    }
    let today = utc_today();
    let (pack, mut explained) = explain(
        &index,
        &Request {
            visibility: &visibility,
            task: &task,
            budget_tokens: budget,
            // 审核页看包不带 seen：看的是一个新对话开头的包，不算更新说明。
            today: &today,
            seen: None,
        },
    )
    .map_err(|e| ApiError::internal(e.to_string()))?;
    // 没列出的可能上千条，只给前面一些（按相关度排的）。
    let omitted_total = explained
        .entries
        .iter()
        .filter(|e| e.placement == Placement::Omitted)
        .count();
    let mut kept = 0;
    explained.entries.retain(|e| {
        if e.placement != Placement::Omitted {
            return true;
        }
        kept += 1;
        kept <= MAX_OMITTED
    });
    Ok(Json(json!({
        "request": {
            "role": role, "team": team, "project": project, "task": task,
            "budget": budget, "today": today,
        },
        "notes": notes,
        "pack": pack,
        "explain": explained,
        "omitted_total": omitted_total,
        "omitted_limit": MAX_OMITTED,
    })))
}
