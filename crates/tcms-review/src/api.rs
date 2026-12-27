//! 审核页用的 JSON 接口。出错时回 `{"error": "一句话", "code": "...", "current": 版本号?}`。

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use axum::Json;
use axum::body::Bytes;
use axum::extract::rejection::{BytesRejection, JsonRejection};
use axum::extract::{Extension, Path, Query, State};
use axum::response::{IntoResponse, Response};
use http::{HeaderValue, StatusCode, header};
use serde::Deserialize;
use serde_json::{Value, json};
use tcms_core::{Kind, Scope, Teams, utc_today};
use tcms_git::{Author, ContextRepo};
use tcms_search::{SearchOptions, Visibility};
use tcms_store::{Identity, ItemRow, ProposalRow, Reviewer, Store};
use tcms_write::{
    AcceptOptions, Conflict, ItemEdit, MIN_USE_DAYS, MIN_USES, PageItem, PageSave, ProposeError,
    StepResult, TidyArgs, USE_WINDOW_DAYS, default_path, promotion_candidates, promotion_targets,
    proposal_diff, read_teams, tidy_candidates, tidy_ops, tidy_preview, used_candidates,
};

use crate::writer::write_error;
use crate::{AppState, LocalLogins};

/// 浏览时一次最多列几条。
const MAX_LIST: usize = 500;
/// 晋升候选一次最多列几组。
const MAX_CANDIDATES: usize = 50;
/// 整理候选一次最多列几组（所有范围加起来）。
const MAX_TIDY_GROUPS: usize = 50;

/// 出错了：一句给人看的话，加上网页、调用方认的代码。
#[derive(Debug)]
pub struct ApiError {
    status: StatusCode,
    code: &'static str,
    message: String,
    current: Option<i32>,
    /// 停在哪一条上（`stale`、`target_gone`；整页保存时网页靠它标出是哪一条）。
    item: Option<String>,
}

impl ApiError {
    pub(crate) fn new(status: StatusCode, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            code,
            message: message.into(),
            current: None,
            item: None,
        }
    }

    pub(crate) fn internal(message: impl Into<String>) -> Self {
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, "internal", message)
    }

    /// 给的内容不对。进程内接口（`tcms-embed`）也用。
    pub fn invalid(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, "invalid", message)
    }

    pub(crate) fn message(&self) -> &str {
        &self.message
    }

    /// 哪一种错：`not_found`、`not_open`、`stale`、`target_gone`、`invalid`、`repo_busy`、`internal` 等。
    pub fn code(&self) -> &'static str {
        self.code
    }

    /// `stale` 时条目现在是第几版（看过以后在 `over_revision` 里写上它再批准）。
    pub fn current(&self) -> Option<i32> {
        self.current
    }

    pub(crate) fn with_current(mut self, current: i32) -> Self {
        self.current = Some(current);
        self
    }

    pub(crate) fn with_item(mut self, item: impl Into<String>) -> Self {
        self.item = Some(item.into());
        self
    }
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ApiError {}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let mut body = json!({"error": self.message, "code": self.code});
        if let Some(c) = self.current {
            body["current"] = json!(c);
        }
        if let Some(i) = self.item {
            body["item"] = json!(i);
        }
        (self.status, Json(body)).into_response()
    }
}

pub(crate) fn error(status: StatusCode, code: &'static str, message: &str) -> Response {
    ApiError::new(status, code, message).into_response()
}

pub(crate) type ApiResult = Result<Json<Value>, ApiError>;

pub(crate) fn store_error(e: tcms_store::Error) -> ApiError {
    eprintln!("审核页查数据库出错：{e}");
    ApiError::internal(format!("查数据库出错：{e}"))
}

pub(crate) fn not_found(what: &str, id: &str) -> ApiError {
    ApiError::new(
        StatusCode::NOT_FOUND,
        "not_found",
        format!("没有这{what}：{id}"),
    )
}

pub(crate) fn body<T>(payload: Result<Json<T>, JsonRejection>) -> Result<T, ApiError> {
    payload
        .map(|Json(b)| b)
        .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, "invalid", format!("请求不对：{e}")))
}

/// 空字符串当作没写。
fn given(s: Option<String>) -> Option<String> {
    s.filter(|v| !v.trim().is_empty())
}

pub(crate) fn author_for(state: &AppState, who: &Reviewer) -> Author {
    Author {
        name: who.name.clone(),
        email: state.author_email.clone(),
    }
}

#[derive(Deserialize)]
pub(crate) struct Login {
    code: String,
}

/// 用一次性登录码换会话（只有桌面版的审核页有，`local.rs`）。
pub(crate) async fn login(
    State(logins): State<Arc<LocalLogins>>,
    payload: Result<Json<Login>, JsonRejection>,
) -> ApiResult {
    let Login { code } = body(payload)?;
    match logins.redeem(&code).map_err(ApiError::internal)? {
        Some(token) => Ok(Json(json!({ "token": token }))),
        None => Err(ApiError::new(
            StatusCode::UNAUTHORIZED,
            "login",
            "这个链接已经用过或者过期了",
        )),
    }
}

/// 登录的是谁。
pub(crate) async fn me(Extension(who): Extension<Reviewer>) -> ApiResult {
    Ok(Json(json!({"name": who.name, "token_id": who.token_id})))
}

/// 和远端同步的情况：配的哪个远端、最近一次的结果、合并不了时怎么合并。`now_ms` 是服务器现在的时间，
/// 网页拿它算“几分钟前”，不受浏览器时钟的影响。
pub(crate) async fn remote(State(state): State<AppState>) -> ApiResult {
    let mut v = serde_json::to_value(state.writer.remote_status())
        .map_err(|e| ApiError::internal(e.to_string()))?;
    v["now_ms"] = json!(crate::writer::now_ms());
    Ok(Json(v))
}

#[derive(Deserialize)]
pub(crate) struct ListQuery {
    status: Option<String>,
}

fn summary(p: &ProposalRow) -> Value {
    json!({
        "id": p.id,
        "status": p.status,
        "action": p.action,
        "item_id": p.item_id,
        "scope": p.scope,
        "kind": p.kind,
        "title": p.title,
        "proposer_name": p.proposer_name,
        "proposer_token": p.proposer_token,
        "proposer_role": p.proposer_role,
        "created_at": p.created_at,
        "decided_at": p.decided_at,
        "decided_by": p.decided_by,
        "conflicts": p.conflicts.as_array().map_or(0, Vec::len),
        "redacted": p.redacted,
    })
}

pub(crate) async fn proposals(
    State(state): State<AppState>,
    Query(q): Query<ListQuery>,
) -> ApiResult {
    let filter = match q.status.as_deref().unwrap_or("open") {
        "all" => None,
        s @ ("open" | "accepted" | "rejected") => Some(s),
        other => {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "invalid",
                format!("status 只能是 open、accepted、rejected、all：{other}"),
            ));
        }
    };
    let rows = state
        .live
        .store()
        .list_proposals(filter)
        .await
        .map_err(store_error)?;
    Ok(Json(
        json!({"proposals": rows.iter().map(summary).collect::<Vec<_>>()}),
    ))
}

fn item_brief(r: &ItemRow) -> Value {
    json!({
        "id": r.id,
        "revision": r.revision,
        "status": r.status,
        "scope": r.scope,
        "kind": r.kind,
        "title": r.title,
        "body": r.body,
        "tags": r.tags,
        "review_by": r.review_by,
        "path": r.path,
    })
}

pub(crate) async fn proposal(State(state): State<AppState>, Path(id): Path<String>) -> ApiResult {
    proposal_detail(state.live.store(), &id).await.map(Json)
}

/// 一条提议给审核的人看的全部内容：提议本身、目标条目现在的样子、差异、相近的条目、提议时 agent 手上的。
pub async fn proposal_detail(store: &Store, id: &str) -> Result<Value, ApiError> {
    let Some(p) = store.get_proposal(id).await.map_err(store_error)? else {
        return Err(not_found("条提议", id));
    };
    if p.action == "tidy" {
        return tidy_proposal(store, p).await;
    }
    let current: Option<ItemRow> = match &p.item_id {
        Some(item) => store.get_item(item).await.map_err(store_error)?,
        None => None,
    };
    let stale = match (&current, p.base_revision) {
        (Some(c), Some(base)) => c.revision != base,
        _ => false,
    };
    let diff = proposal_diff(&p, current.as_ref());
    // 相近的条目：带上它现在的样子，好对照着看。
    let found: Vec<Conflict> = serde_json::from_value(p.conflicts.clone()).unwrap_or_default();
    let mut conflicts = Vec::with_capacity(found.len());
    // 目标和相近的条目现在的样子，给“提议时 agent 手上的”用。
    let mut rows: Vec<ItemRow> = current.iter().cloned().collect();
    for c in &found {
        let now = store.get_item(&c.id).await.map_err(store_error)?;
        rows.extend(now.iter().cloned());
        conflicts.push(json!({
            "id": c.id,
            "revision": c.revision,
            "scope": c.scope,
            "kind": c.kind,
            "title": c.title,
            "similarity": c.similarity,
            "current": now.as_ref().map(item_brief),
        }));
    }
    let default_file = match (
        p.action.as_str(),
        p.scope.parse::<Scope>(),
        p.kind.parse::<Kind>(),
    ) {
        ("supersede", _, _) if current.as_ref().is_some_and(|c| c.scope == p.scope) => {
            current.as_ref().map(|c| c.path.clone())
        }
        ("create" | "supersede", Ok(scope), Ok(kind)) => Some(default_path(&scope, kind)),
        _ => None,
    };
    // 换了范围的取代就是晋升：写明从哪里到哪里。
    let promotion = match (p.action.as_str(), &current) {
        ("supersede", Some(c)) if c.scope != p.scope => {
            Some(json!({"from": c.scope, "to": p.scope}))
        }
        _ => None,
    };
    // 提议时 agent 手上的（服务记的）：人发起的提议没有这一块（null）。
    let held = tcms_write::held_view(&p, &rows);
    Ok(json!({
        "proposal": p,
        "promotion": promotion,
        "current": current.as_ref().map(item_brief),
        "stale": stale,
        "diff": diff,
        "conflicts": conflicts,
        "default_file": default_file,
        "held": held,
    }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AcceptBody {
    title: Option<String>,
    body: Option<String>,
    file: Option<String>,
    /// 看过的是现在的第几版（条目在提议之后被人改过时）。
    over: Option<i32>,
    note: Option<String>,
    /// 整理提议：去掉这几步再批准（从 1 数）。
    #[serde(default)]
    skip: Vec<usize>,
}

pub(crate) async fn accept(
    State(state): State<AppState>,
    Extension(who): Extension<Reviewer>,
    Path(id): Path<String>,
    payload: Result<Json<AcceptBody>, JsonRejection>,
) -> ApiResult {
    let b = body(payload)?;
    let opts = AcceptOptions {
        actor: who.actor(),
        author: author_for(&state, &who),
        title: b.title,
        body: b.body,
        file: given(b.file),
        over_revision: b.over,
        note: given(b.note),
        // 远端由写入线程填。
        remote: None,
        skip: b.skip,
    };
    state.writer.accept(id, opts).await.map(Json)
}

/// 一条整理提议（`docs/spec.md` 第 5 节“整理”）：每一步。待审核时照索引里现在的样子算好批准时哪几步会跳过、为什么
/// （`done` 为假的那几步，`reason` 是原因）；处理过的只列步骤，做了哪几步写在提交信息里。
async fn tidy_proposal(store: &Store, p: ProposalRow) -> Result<Value, ApiError> {
    let steps: Vec<StepResult> = if p.status == "open" {
        tidy_preview(store, &p).await.map_err(write_error)?
    } else {
        tidy_ops(&p)
            .map_err(ApiError::internal)?
            .into_iter()
            .enumerate()
            .map(|(i, op)| StepResult {
                step: i + 1,
                op,
                done: true,
                reason: None,
            })
            .collect()
    };
    Ok(json!({
        "proposal": p,
        "tidy": {"steps": steps},
        "promotion": null,
        "current": null,
        "stale": false,
        "diff": [],
        "conflicts": [],
        "default_file": null,
    }))
}

/// 系统找的整理候选（`docs/spec.md` 第 5 节“整理”）：同一个范围里相近的记忆，每组建议留哪条，写明这个范围一次最多归档几条。
/// 组里有条目已经在一条待审核的整理提议里时，带上那条提议的 id（`pending`），网页上不再给选。
pub(crate) async fn tidy(State(state): State<AppState>) -> ApiResult {
    let index = state.live.current();
    let corpus = index.corpus();
    let all = tidy_candidates(corpus);
    let open = state
        .live
        .store()
        .list_proposals(Some("open"))
        .await
        .map_err(store_error)?;
    let mut waiting: HashMap<String, &str> = HashMap::new();
    for p in open.iter().filter(|p| p.action == "tidy") {
        for op in tidy_ops(p).unwrap_or_default() {
            for it in op.items() {
                waiting.entry(it.id.clone()).or_insert(&p.id);
            }
        }
    }
    let total: usize = all.iter().map(|s| s.groups.len()).sum();
    let mut left = MAX_TIDY_GROUPS;
    let mut scopes = Vec::new();
    for s in &all {
        if left == 0 {
            break;
        }
        let groups: Vec<Value> = s
            .groups
            .iter()
            .take(left)
            .map(|g| {
                let pending = g.items.iter().find_map(|it| waiting.get(&it.id));
                json!({"keep": g.keep, "items": g.items, "pending": pending})
            })
            .collect();
        left -= groups.len();
        scopes.push(json!({
            "scope": s.scope, "memories": s.memories, "max_archive": s.max_archive, "groups": groups,
        }));
    }
    Ok(Json(json!({
        "total": total,
        "limit": MAX_TIDY_GROUPS,
        "commit": corpus.commit,
        "scopes": scopes,
    })))
}

/// 人发起一条整理提议：提议人是审核的人（岗位空着），进待审核的列表，要再批准一次才生效。
/// 请求体和 `tcms_write::TidyArgs` 一样：`{scope, reason, steps: [{op: "merge", keep: {id, revision}, merge: [...]},
/// {op: "archive", id, revision, reason}]}`。版本号是人看到的，和现在的不一样就挡下。
pub(crate) async fn propose_tidy(
    State(state): State<AppState>,
    Extension(who): Extension<Reviewer>,
    payload: Result<Json<TidyArgs>, JsonRejection>,
) -> ApiResult {
    let args = body(payload)?;
    let index = state.live.current();
    let by = Identity {
        token_id: who.token_id.clone(),
        name: who.name.clone(),
        // 岗位空着：是人提的，不是哪个岗位的 agent。
        role: String::new(),
        team: None,
        projects: Vec::new(),
    };
    match tcms_write::propose_tidy(state.live.store(), index.corpus(), &args, &by).await {
        Ok(p) => Ok(Json(json!(p))),
        Err(ProposeError::Invalid(m)) => Err(ApiError::new(StatusCode::BAD_REQUEST, "invalid", m)),
        Err(ProposeError::Store(e)) => Err(store_error(e)),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RejectBody {
    note: Option<String>,
}

pub(crate) async fn reject(
    State(state): State<AppState>,
    Extension(who): Extension<Reviewer>,
    Path(id): Path<String>,
    payload: Result<Json<RejectBody>, JsonRejection>,
) -> ApiResult {
    let b = body(payload)?;
    let note = given(b.note);
    reject_proposal(state.live.store(), &id, &who.actor(), note.as_deref())
        .await
        .map(Json)
}

/// 拒绝一条提议，返回它现在的样子。
pub async fn reject_proposal(
    store: &Store,
    id: &str,
    actor: &str,
    note: Option<&str>,
) -> Result<Value, ApiError> {
    tcms_write::reject(store, id, actor, note)
        .await
        .map_err(write_error)?;
    let p = store.get_proposal(id).await.map_err(store_error)?;
    Ok(json!({"proposal": p}))
}

#[derive(Deserialize)]
pub(crate) struct DueQuery {
    /// 往后多少天以内到期的也列出来，默认 0（今天以前到期的）。
    within: Option<i32>,
}

pub(crate) async fn due(State(state): State<AppState>, Query(q): Query<DueQuery>) -> ApiResult {
    let today = utc_today();
    let within = q.within.unwrap_or(0).clamp(0, 366);
    let rows = state
        .live
        .store()
        .items_due(&today, within)
        .await
        .map_err(store_error)?;
    let items: Vec<Value> = rows
        .iter()
        .map(|r| {
            json!({
                "id": r.id, "revision": r.revision, "scope": r.scope, "kind": r.kind,
                "title": r.title, "review_by": r.review_by, "owner": r.owner, "path": r.path,
            })
        })
        .collect();
    Ok(Json(
        json!({"today": today, "within": within, "items": items}),
    ))
}

#[derive(Deserialize)]
pub(crate) struct ItemsQuery {
    scope: Option<String>,
    kind: Option<String>,
    q: Option<String>,
}

pub(crate) async fn items(State(state): State<AppState>, Query(q): Query<ItemsQuery>) -> ApiResult {
    let bad = |m: String| ApiError::new(StatusCode::BAD_REQUEST, "invalid", m);
    let scope = match given(q.scope) {
        Some(s) => Some(s.parse::<Scope>().map_err(bad)?),
        None => None,
    };
    let kind = match given(q.kind) {
        Some(k) => Some(k.parse::<Kind>().map_err(bad)?),
        None => None,
    };
    let index = state.live.current();
    let corpus = index.corpus();
    let mut scopes = std::collections::BTreeMap::<String, usize>::new();
    let mut kinds = std::collections::BTreeMap::<&'static str, usize>::new();
    for it in corpus.items() {
        *scopes.entry(it.scope.to_string()).or_default() += 1;
        *kinds.entry(it.kind.as_str()).or_default() += 1;
    }
    let keep = |it: &&tcms_search::CorpusItem| {
        scope.as_ref().is_none_or(|s| &it.scope == s) && kind.is_none_or(|k| it.kind == k)
    };
    let picked: Vec<&tcms_search::CorpusItem> = match given(q.q) {
        Some(text) => {
            let hits = index
                .search(
                    &text,
                    &Visibility::All,
                    &SearchOptions {
                        kind,
                        limit: tcms_search::MAX_LIMIT,
                    },
                )
                .map_err(|e| bad(e.to_string()))?;
            hits.iter()
                .filter_map(|h| corpus.get(&h.id))
                .filter(keep)
                .collect()
        }
        None => {
            let mut v: Vec<_> = corpus.items().iter().filter(keep).collect();
            v.sort_by(|a, b| {
                (
                    a.scope.to_string(),
                    a.kind.as_str(),
                    &a.path,
                    &a.title,
                    &a.id,
                )
                    .cmp(&(
                        b.scope.to_string(),
                        b.kind.as_str(),
                        &b.path,
                        &b.title,
                        &b.id,
                    ))
            });
            v
        }
    };
    let total = picked.len();
    let items: Vec<Value> = picked
        .iter()
        .take(MAX_LIST)
        .map(|it| {
            json!({
                "id": it.id, "revision": it.revision, "scope": it.scope.to_string(),
                "kind": it.kind.as_str(), "title": it.title, "tags": it.tags,
                "review_by": it.review_by, "path": it.path,
            })
        })
        .collect();
    Ok(Json(json!({
        "items": items,
        "total": total,
        "limit": MAX_LIST,
        "scopes": scopes.iter().map(|(s, n)| json!({"scope": s, "count": n})).collect::<Vec<_>>(),
        "kinds": kinds.iter().map(|(k, n)| json!({"kind": k, "count": n})).collect::<Vec<_>>(),
        "commit": corpus.commit,
    })))
}

pub(crate) async fn item(State(state): State<AppState>, Path(id): Path<String>) -> ApiResult {
    let Some(row) = state
        .live
        .store()
        .get_item(&id)
        .await
        .map_err(store_error)?
    else {
        return Err(not_found("一条", &id));
    };
    let index = state.live.current();
    let superseded_by: Vec<&str> = index
        .corpus()
        .items()
        .iter()
        .filter(|it| it.supersedes.as_deref() == Some(id.as_str()))
        .map(|it| it.id.as_str())
        .collect();
    // 生效的条目能提到哪些更大的范围（晋升）。
    let promote_to: Vec<String> = match (row.status.as_str(), row.scope.parse::<Scope>()) {
        ("active", Ok(scope)) => {
            let teams = teams(&state, index.corpus().commit.as_deref());
            promotion_targets(&scope, teams.as_ref())
                .iter()
                .map(ToString::to_string)
                .collect()
        }
        _ => Vec::new(),
    };
    // 提到别的条目（`docs/editor.md` E3）：这一条正文里提到的，和正文里提到这一条的（生效的条目里找）。
    // 提到的那条不生效了（归档、被取代）时 `title` 为空。
    let corpus = index.corpus();
    let mentions: Vec<Value> = tcms_core::mentions(&row.body)
        .iter()
        .map(|m| {
            let it = corpus.get(m.as_str());
            json!({"id": m.as_str(), "title": it.map(|c| &c.title), "kind": it.map(|c| c.kind.as_str())})
        })
        .collect();
    let mentioned_by: Vec<Value> = corpus
        .items()
        .iter()
        .filter(|it| it.id != id && tcms_core::mentions_id(&it.body, &id))
        .map(|it| json!({"id": it.id, "title": it.title, "kind": it.kind.as_str()}))
        .collect();
    Ok(Json(json!({
        "item": row,
        "superseded_by": superseded_by,
        "promote_to": promote_to,
        "mentions": mentions,
        "mentioned_by": mentioned_by,
    })))
}

/// 索引到的那个提交里的 `teams.yaml`。读不了时当没有（岗位只能提到全公司），写一行日志。
pub(crate) fn teams(state: &AppState, commit: Option<&str>) -> Option<Teams> {
    let commit = commit?;
    let read = ContextRepo::open(state.writer.repo())
        .map_err(|e| e.to_string())
        .and_then(|repo| read_teams(&repo, commit));
    match read {
        Ok(t) => t,
        Err(e) => {
            eprintln!("读 teams.yaml 出错（岗位的条目这次只能提到全公司）：{e}");
            None
        }
    }
}

/// 系统找的晋升候选：几个岗位（或团队、项目）都写了的相近条目，建议提到哪里（`docs/spec.md` 第 5 节）。
/// 哪条已经有晋升提议在等审核，带上那条提议的 id（`pending`）。
pub(crate) async fn promotions(State(state): State<AppState>) -> ApiResult {
    let index = state.live.current();
    let corpus = index.corpus();
    let teams = teams(&state, corpus.commit.as_deref());
    let all = promotion_candidates(corpus, teams.as_ref());
    let open = state
        .live
        .store()
        .list_proposals(Some("open"))
        .await
        .map_err(store_error)?;
    // 等审核的晋升：换了范围的取代。
    let pending = |id: &str, scope: &str| -> Option<String> {
        open.iter()
            .find(|p| {
                p.action == "supersede" && p.item_id.as_deref() == Some(id) && p.scope != scope
            })
            .map(|p| p.id.clone())
    };
    // 用得多的：已经在上面几组里的不再列。
    let recent = state
        .live
        .store()
        .recent_uses(&utc_today(), USE_WINDOW_DAYS as i32)
        .await
        .map_err(store_error)?;
    let grouped: HashSet<&str> = all
        .iter()
        .flat_map(|c| c.items.iter().map(|it| it.id.as_str()))
        .collect();
    let used_all = used_candidates(corpus, teams.as_ref(), &recent, &grouped);
    let used: Vec<Value> = used_all
        .iter()
        .take(MAX_CANDIDATES)
        .map(|c| {
            let it = &c.item;
            json!({
                "to": c.to, "kind": c.kind, "uses": c.uses, "days": c.days, "roles": c.roles,
                "item": {
                    "id": it.id, "scope": it.scope, "title": it.title, "revision": it.revision,
                    "pending": pending(&it.id, &it.scope),
                },
            })
        })
        .collect();
    let candidates: Vec<Value> = all
        .iter()
        .take(MAX_CANDIDATES)
        .map(|c| {
            let items: Vec<Value> = c
                .items
                .iter()
                .map(|it| {
                    json!({
                        "id": it.id, "scope": it.scope, "title": it.title, "revision": it.revision,
                        "pending": pending(&it.id, &it.scope),
                    })
                })
                .collect();
            json!({"to": c.to, "kind": c.kind, "items": items})
        })
        .collect();
    Ok(Json(json!({
        "total": all.len(),
        "limit": MAX_CANDIDATES,
        "commit": corpus.commit,
        "candidates": candidates,
        "used_total": used_all.len(),
        "used": used,
        "use_window_days": USE_WINDOW_DAYS,
        "min_uses": MIN_USES,
        "min_use_days": MIN_USE_DAYS,
    })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PromoteBody {
    /// 提到哪个范围：`team:<团队>` 或 `org`。
    to: String,
    reason: String,
}

/// 晋升：做成一条换了范围的取代提议，提议人是审核的人，进待审核的列表，要再批准一次。
pub(crate) async fn promote(
    State(state): State<AppState>,
    Extension(who): Extension<Reviewer>,
    Path(id): Path<String>,
    payload: Result<Json<PromoteBody>, JsonRejection>,
) -> ApiResult {
    let b = body(payload)?;
    let to: Scope =
        b.to.parse()
            .map_err(|e: String| ApiError::new(StatusCode::BAD_REQUEST, "invalid", e))?;
    let index = state.live.current();
    let teams = teams(&state, index.corpus().commit.as_deref());
    let by = Identity {
        token_id: who.token_id.clone(),
        name: who.name.clone(),
        // 岗位空着：是人提的，不是哪个岗位的 agent。
        role: String::new(),
        team: None,
        projects: Vec::new(),
    };
    match tcms_write::promote(
        state.live.store(),
        &index,
        &id,
        &to,
        &b.reason,
        teams.as_ref(),
        &by,
    )
    .await
    {
        Ok(p) => Ok(Json(json!(p))),
        Err(ProposeError::Invalid(m)) => Err(ApiError::new(StatusCode::BAD_REQUEST, "invalid", m)),
        Err(ProposeError::Store(e)) => Err(store_error(e)),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct EditBody {
    /// 改的人看到的版本号。
    base_revision: i32,
    title: Option<String>,
    body: Option<String>,
    tags: Option<Vec<String>>,
    review_by: Option<String>,
    kind: Option<String>,
    owner: Option<String>,
}

pub(crate) async fn edit(
    State(state): State<AppState>,
    Extension(who): Extension<Reviewer>,
    Path(id): Path<String>,
    payload: Result<Json<EditBody>, JsonRejection>,
) -> ApiResult {
    let b = body(payload)?;
    let change = ItemEdit {
        title: b.title,
        body: b.body,
        tags: b.tags,
        review_by: b.review_by,
        kind: b.kind,
        owner: b.owner,
    };
    let author = author_for(&state, &who);
    state
        .writer
        .edit(id, b.base_revision, change, who.actor(), author)
        .await
        .map(Json)
}

/// 整个条目文件（编辑器打开一页，`docs/editor.md` 第 4 节）：索引到的那个提交里的原文，加上每条的位置、
/// 属性和版本号。版本号和 `/api/items` 的一样，以后保存时拿它检查别人有没有先改。
/// 还没分配 id 的条目 `id`、`revision` 是空的。
pub(crate) async fn file(State(state): State<AppState>, Path(path): Path<String>) -> ApiResult {
    check_file_path(&path)?;
    let index = state.live.current();
    let corpus = index.corpus();
    let Some(commit) = corpus.commit.clone() else {
        return Err(not_found("个文件", &path));
    };
    let Some(text) = read_file(&state, &commit, &path)? else {
        return Err(not_found("个文件", &path));
    };
    let parsed = tcms_core::parse_file(&path, &text);
    // 一起改的（`docs/editor.md` E5）：房间里有谁、有没有没写进去的（服务重启前存进 PostgreSQL 的也算）。
    let stored: HashSet<String> = state
        .live
        .store()
        .collab_room_items()
        .await
        .map_err(store_error)?
        .into_iter()
        .collect();
    let collab = |id: Option<&str>| {
        let id = id?;
        let (editors, pending) = state.collab.status(id).unwrap_or_default();
        let pending = pending || stored.contains(id);
        (pending || !editors.is_empty()).then(|| json!({"editors": editors, "pending": pending}))
    };
    let items: Vec<Value> = parsed
        .items
        .iter()
        .map(|it| {
            let id = it.id.as_ref().map(|i| i.as_str().to_owned());
            let revision = id
                .as_deref()
                .and_then(|i| corpus.get(i))
                .map(|c| c.revision);
            json!({
                "id": id, "revision": revision, "kind": it.kind.as_str(), "title": it.title,
                "body": it.body, "tags": it.tags, "owner": it.owner, "review_by": it.review_by,
                "supersedes": it.supersedes.as_ref().map(|s| s.as_str()), "line": it.line,
                "span": [it.span.0, it.span.1], "collab": collab(id.as_deref()),
            })
        })
        .collect();
    let scope = tcms_core::scope_of_path(&path).map(|s| s.to_string());
    let proposals = file_proposals(&state, &path, scope.as_deref(), &parsed.items, corpus).await?;
    let d = &parsed.defaults;
    Ok(Json(json!({
        "path": path,
        "scope": scope,
        "commit": commit,
        "text": text,
        "defaults": {"kind": d.kind, "tags": d.tags, "owner": d.owner, "review_by": d.review_by},
        "items": items,
        "warnings": parsed.warnings,
        "proposals": proposals,
    })))
}

/// 这一页上待审核的提议（`docs/editor.md` E4）：要改、取代、归档这个文件里某一条的，和新建时默认写进这个文件的。
/// 编辑器在那一条上标出差异，接受、拒绝还是走 `/api/proposals/{id}/accept`、`reject`，结果和审计和审核页一样。
async fn file_proposals(
    state: &AppState,
    path: &str,
    scope: Option<&str>,
    items: &[tcms_core::ParsedItem],
    corpus: &tcms_search::Corpus,
) -> Result<Vec<Value>, ApiError> {
    let ids: HashSet<&str> = items
        .iter()
        .filter_map(|it| it.id.as_ref().map(|i| i.as_str()))
        .collect();
    let open = state
        .live
        .store()
        .list_proposals(Some("open"))
        .await
        .map_err(store_error)?;
    let here = |p: &ProposalRow| match p.item_id.as_deref() {
        Some(id) => ids.contains(id),
        None => {
            p.action == "create"
                && matches!(
                    (p.scope.parse::<Scope>(), p.kind.parse::<Kind>()),
                    (Ok(s), Ok(k)) if default_path(&s, k) == path
                )
        }
    };
    Ok(open
        .iter()
        .filter(|p| here(p))
        .map(|p| {
            let current = p.item_id.as_deref().and_then(|id| corpus.get(id));
            let stale = match (current, p.base_revision) {
                (Some(c), Some(base)) => c.revision != base,
                _ => false,
            };
            // 换了范围的取代是晋升：批准以后写进别的文件，这里的这条变成被取代。
            let promotion = (p.action == "supersede" && scope.is_some_and(|s| s != p.scope))
                .then(|| json!({"from": scope, "to": p.scope}));
            let mut v = summary(p);
            v["base_revision"] = json!(p.base_revision);
            v["body"] = json!(p.body);
            v["tags"] = json!(p.tags);
            v["review_by"] = json!(p.review_by);
            v["reason"] = json!(p.reason);
            v["stale"] = json!(stale);
            v["current_revision"] = json!(current.map(|c| c.revision));
            v["promotion"] = json!(promotion);
            v
        })
        .collect())
}

/// 整页保存时文件里的一条。有 `id` 的是原有的（要带 `base_revision`），没有的是新加的。
/// 改的字段和 `/api/items/{id}/edit` 一样，不给的不动；新加的没给 `kind` 时用文件开头的默认值。
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PageItemBody {
    id: Option<String>,
    base_revision: Option<i32>,
    kind: Option<String>,
    title: Option<String>,
    body: Option<String>,
    tags: Option<Vec<String>>,
    review_by: Option<String>,
    owner: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ArchiveBody {
    id: String,
    base_revision: i32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SaveFileBody {
    /// 保存后文件里的条目，按先后排。文件里现在的每一条都要在这里或 `archive` 里。
    items: Vec<PageItemBody>,
    #[serde(default)]
    archive: Vec<ArchiveBody>,
}

/// 整页保存（`docs/editor.md` E2）：加条目、归档、排顺序、改几条，写成一个提交，提交者是审核的人。
pub(crate) async fn save_file(
    State(state): State<AppState>,
    Extension(who): Extension<Reviewer>,
    Path(path): Path<String>,
    payload: Result<Json<SaveFileBody>, JsonRejection>,
) -> ApiResult {
    check_file_path(&path)?;
    let b = body(payload)?;
    let invalid = |m: String| ApiError::new(StatusCode::BAD_REQUEST, "invalid", m);
    let mut items = Vec::with_capacity(b.items.len());
    for (n, it) in b.items.into_iter().enumerate() {
        let mut change = ItemEdit {
            title: it.title,
            body: it.body,
            tags: it.tags,
            review_by: it.review_by,
            kind: None,
            owner: it.owner,
        };
        items.push(match (it.id, it.base_revision) {
            (Some(id), Some(base_revision)) => {
                change.kind = it.kind;
                PageItem::Existing {
                    id,
                    base_revision,
                    change,
                }
            }
            (None, None) => PageItem::New {
                kind: it.kind,
                text: change,
            },
            _ => {
                return Err(invalid(format!(
                    "第 {} 条：原有条目要同时给 id 和 base_revision，新加的两个都不给",
                    n + 1
                )));
            }
        });
    }
    let save = PageSave {
        items,
        archive: b
            .archive
            .into_iter()
            .map(|a| (a.id, a.base_revision))
            .collect(),
    };
    let author = author_for(&state, &who);
    state
        .writer
        .save_file(path, save, who.actor(), author)
        .await
        .map(Json)
}

#[derive(Deserialize)]
pub(crate) struct AssetQuery {
    /// 原来的文件名（服务端整理过再用，见 `tcms_write::safe_name`）。
    name: String,
}

/// 上传一个图片或附件（`docs/editor.md` E3）：请求体就是文件，放进上下文仓库的 `assets/`，一个提交，提交者是审核的人。
/// 回 `{path, name, bytes, image, commit}`；一样的文件已经有了时 `commit` 是空的。
pub(crate) async fn upload_asset(
    State(state): State<AppState>,
    Extension(who): Extension<Reviewer>,
    Query(q): Query<AssetQuery>,
    payload: Result<Bytes, BytesRejection>,
) -> ApiResult {
    let max = state.max_asset_bytes;
    let too_large = || {
        ApiError::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "too_large",
            format!(
                "文件太大，上限是 {} MB（tcms serve --max-asset-mb）；大文件放网盘、贴链接",
                max / (1024 * 1024)
            ),
        )
    };
    let bytes = match payload {
        Ok(b) => b,
        Err(e) if e.status() == StatusCode::PAYLOAD_TOO_LARGE => return Err(too_large()),
        Err(e) => {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "invalid",
                format!("读不了上传的文件：{e}"),
            ));
        }
    };
    if bytes.len() > max {
        return Err(too_large());
    }
    let author = author_for(&state, &who);
    state
        .writer
        .add_asset(q.name, bytes.to_vec(), max, who.actor(), author)
        .await
        .map(Json)
}

/// 取一个图片或附件（上下文仓库 HEAD 里的 `assets/<名字>`）。图片照类型回，网页里显示；别的都当下载。
/// 名字里有内容的哈希，同一个名字内容不变，浏览器可以一直缓存。
pub(crate) async fn asset(State(state): State<AppState>, Path(name): Path<String>) -> Response {
    let path = format!("{}/{name}", tcms_write::ASSET_DIR);
    if !tcms_write::is_asset_path(&path) {
        return ApiError::new(
            StatusCode::BAD_REQUEST,
            "invalid",
            format!("不是附件的路径：{path}"),
        )
        .into_response();
    }
    let read = || -> Result<Option<Vec<u8>>, String> {
        let repo = ContextRepo::open(state.writer.repo()).map_err(|e| e.to_string())?;
        let Some(head) = repo.head().map_err(|e| e.to_string())? else {
            return Ok(None);
        };
        repo.read_file(head, &path).map_err(|e| e.to_string())
    };
    let bytes = match read() {
        Ok(Some(b)) => b,
        Ok(None) => return not_found("个附件", &path).into_response(),
        Err(e) => {
            eprintln!("读 {path} 出错：{e}");
            return ApiError::internal(format!("读附件出错：{e}")).into_response();
        }
    };
    let mut r = bytes.into_response();
    let h = r.headers_mut();
    match tcms_write::image_type(&path) {
        Some(mime) => {
            h.insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
        }
        None => {
            h.insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/octet-stream"),
            );
            let file = name.split_once('-').map_or(name.as_str(), |(_, n)| n);
            if let Ok(v) = HeaderValue::from_str(&format!(
                "attachment; filename*=UTF-8''{}",
                pct_encode(file)
            )) {
                h.insert(header::CONTENT_DISPOSITION, v);
            }
        }
    }
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=31536000, immutable"),
    );
    r
}

/// RFC 5987 的百分号编码（`filename*=`）。
fn pct_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn check_file_path(path: &str) -> Result<(), ApiError> {
    if tcms_core::scope_of_path(path).is_none()
        || path
            .split('/')
            .any(|p| p.is_empty() || p == "." || p == "..")
    {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "invalid",
            format!("不是条目文件的路径：{path}（第一层目录是范围，扩展名是 .md）"),
        ));
    }
    Ok(())
}

/// 读索引到的那个提交里的一个文件。没有这个文件时是 `None`。
fn read_file(state: &AppState, commit: &str, path: &str) -> Result<Option<String>, ApiError> {
    let read = || -> Result<Option<String>, String> {
        let repo = ContextRepo::open(state.writer.repo()).map_err(|e| e.to_string())?;
        let id = tcms_git::ObjectId::from_hex(commit.as_bytes()).map_err(|e| e.to_string())?;
        let Some(bytes) = repo.read_file(id, path).map_err(|e| e.to_string())? else {
            return Ok(None);
        };
        String::from_utf8(bytes)
            .map(Some)
            .map_err(|_| format!("{path} 不是 UTF-8"))
    };
    read().map_err(|e| {
        eprintln!("读 {path} 出错：{e}");
        ApiError::internal(format!("读文件出错：{e}"))
    })
}
