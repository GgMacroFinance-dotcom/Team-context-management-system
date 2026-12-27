//! 审核页（`docs/spec.md` 6.4，`docs/architecture.md` 第 7 节）：和 `/mcp` 放在同一个 HTTP 服务里。
//!
//! - `/review`：一个网页（HTML、JS、CSS 都编进程序里，不用另外构建）。编辑器的 JS 是 `web/editor` 打包好、
//!   提交进 `assets/editor/` 的（`docs/editor.md` 第 4 节），也编进程序里，打开整个文件时才加载。
//! - `/api/...`：网页用的 JSON 接口，每个请求带 `Authorization: Bearer <审核的人的令牌>`。agent 的令牌在这里不认，
//!   审核的人的令牌在 `/mcp` 也不认，agent 批准不了自己的提议。
//! - 图片、附件（`docs/editor.md` E3）：`POST /api/assets?name=<文件名>` 上传（请求体就是文件），放进上下文仓库的
//!   `assets/`；`GET /api/assets/{名字}` 取回来，也要令牌。
//! - 批准、改单条要写 git：放在一个专门的线程里排队做（[`Writer`]），和命令行的 `tcms accept` 排在同一个提交队列里。
//! - `/collab/{条目 id}`：多人同时改一条（`docs/editor.md` E5），WebSocket，连上以后第一条消息给令牌。
//! - `/hooks/push`：远端推送的 webhook（[`push_hook`]，配了 `TCMS_WEBHOOK_SECRET` 和远端时才有），签名对了马上同步一次。
//! - 按岗位看包（`/api/pack-options`、`/api/pack`）：和 `context_get` 一样编一个包，带解释和前缀体检（`pack.rs`）。
//!
//! 桌面版的内核用 [`local_router`]：一样的网页和接口，登录换成一次性登录码（`local.rs`）。
//!
//! 可以整理的（`GET /api/tidy`）：系统找的同一范围里相近的记忆；`POST /api/tidy` 做成一条整理提议，提议页
//! （`GET /api/proposals/{id}` 的 `tidy`）列出每一步、标出批准时会跳过的，接受时可以带 `skip` 去掉几步。
//!
//! 第一版审核的人能看、能处理所有范围。

mod api;
mod collab;
mod hooks;
mod local;
mod pack;
mod writer;

use std::sync::Arc;

use axum::Router;
use axum::extract::{DefaultBodyLimit, Request, State};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use http::{HeaderValue, StatusCode, header};
use tcms_mcp::{Live, bearer};
use tcms_store::Reviewer;

pub use api::{ApiError, proposal_detail, reject_proposal};
pub use collab::{persist_bench, relay_bench};
pub use hooks::{MIN_SECRET_LEN, push_hook};
pub use local::LocalLogins;
pub use writer::{Contact, RemoteStatus, Writer};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Store(#[from] tcms_store::Error),
    #[error("起写入线程：{0}")]
    Thread(String),
}

/// 审核页的设置。
#[derive(Debug, Clone, Default)]
pub struct ReviewOptions {
    /// 除了本机以外还接受的 `Host`（和 `/mcp` 的一样，防 DNS 重绑定）。
    pub allowed_hosts: Vec<String>,
    /// 审核页里批准、改单条时 git 提交者的邮箱（名字是审核的人的名字）。空的时候是 `tcms@localhost`。
    pub author_email: String,
    /// 编辑器里上传的图片、附件最大多少字节。0 是用默认的 [`DEFAULT_MAX_ASSET_BYTES`]。
    pub max_asset_bytes: usize,
}

/// 上传的图片、附件默认最大 5 MB（`docs/editor.md` E3）。git 里放大文件会让仓库越来越大，大的放网盘、贴链接。
pub const DEFAULT_MAX_ASSET_BYTES: usize = 5 * 1024 * 1024;

#[derive(Clone)]
struct AppState {
    live: Arc<Live>,
    auth: Auth,
    /// 多人同时改一条的房间（`docs/editor.md` E5）。
    collab: Arc<collab::Rooms>,
    writer: Writer,
    author_email: String,
    max_asset_bytes: usize,
}

/// 怎么认审核的人。
#[derive(Clone)]
enum Auth {
    /// 库里的审核令牌（服务端）。
    Tokens,
    /// 一次性登录码换来的会话（桌面版）。库里的令牌在这里不认。
    Local(Arc<LocalLogins>),
}

impl AppState {
    /// `secret` 背后的审核的人，认不出时是 `None`。
    async fn reviewer(&self, secret: &str) -> tcms_store::Result<Option<Reviewer>> {
        match &self.auth {
            Auth::Tokens => self.live.store().identify_reviewer(secret).await,
            Auth::Local(logins) => Ok(logins.identify(secret)),
        }
    }
}

const INDEX_HTML: &str = include_str!("../assets/index.html");
const APP_JS: &str = include_str!("../assets/app.js");
const APP_CSS: &str = include_str!("../assets/app.css");
const EDITOR_JS: &str = include_str!("../assets/editor/editor.js");
const EDITOR_LICENSES: &str = include_str!("../assets/editor/LICENSES.txt");

/// 网页只从本服务取脚本、样式和数据；不许嵌进别的页面（以后 I.P. 控制台要嵌时再放开）。
/// 图片多一个 `blob:`：正文里的图片要带令牌取（`<img>` 带不了），取回来变成 `blob:` 地址显示。外面网站的图片不显示。
const CSP: &str = "default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; \
img-src 'self' blob:; base-uri 'none'; form-action 'none'; frame-ancestors 'none'";

/// `/review`（网页）和 `/api/...`（要审核的人的令牌）。`/` 跳到 `/review`。
pub fn router(live: Arc<Live>, writer: Writer, options: ReviewOptions) -> Router {
    let home = Router::new().route("/", get(|| async { Redirect::to("/review") }));
    guarded(home, &options.allowed_hosts).merge(routes(live, writer, options, Auth::Tokens))
}

/// 编进别的程序时的审核页：`/review`、`/api/...`、`/collab/...`，不占 `/`。登录用 `logins` 给的一次性登录码。
pub fn local_router(
    live: Arc<Live>,
    writer: Writer,
    options: ReviewOptions,
    logins: Arc<LocalLogins>,
) -> Router {
    let login = Router::new()
        .route("/api/login", post(api::login))
        .with_state(logins.clone());
    // 外面再包一层，登录接口也只认本机的 `Host`。
    guarded(login, &options.allowed_hosts).merge(routes(live, writer, options, Auth::Local(logins)))
}

/// 每条路由都要过的：只认本机（和写明的）`Host`，回答带安全头。
fn guarded(router: Router, extra_hosts: &[String]) -> Router {
    let hosts = Arc::new(allowed_hosts(extra_hosts));
    router
        .layer(middleware::from_fn(security_headers))
        .layer(middleware::from_fn_with_state(hosts, check_host))
}

fn routes(live: Arc<Live>, writer: Writer, options: ReviewOptions, auth: Auth) -> Router {
    let author_email = match options.author_email.trim() {
        "" => tcms_git::Author::default().email,
        e => e.to_owned(),
    };
    let max_asset_bytes = match options.max_asset_bytes {
        0 => DEFAULT_MAX_ASSET_BYTES,
        n => n,
    };
    let index: Arc<str> = match &auth {
        Auth::Tokens => INDEX_HTML.into(),
        // 网页看这个标记换登录的说法：本机没有令牌可填。
        Auth::Local(_) => INDEX_HTML.replacen("<body>", "<body data-local>", 1).into(),
    };
    let state = AppState {
        live,
        auth,
        collab: Arc::default(),
        writer,
        author_email,
        max_asset_bytes,
    };
    let api = Router::new()
        .route("/api/me", get(api::me))
        .route("/api/proposals", get(api::proposals))
        .route("/api/proposals/{id}", get(api::proposal))
        .route("/api/proposals/{id}/accept", post(api::accept))
        .route("/api/proposals/{id}/reject", post(api::reject))
        .route("/api/due", get(api::due))
        .route("/api/items", get(api::items))
        .route("/api/items/{id}", get(api::item))
        .route("/api/items/{id}/edit", post(api::edit))
        .route("/api/items/{id}/promote", post(api::promote))
        .route("/api/files/{*path}", get(api::file).post(api::save_file))
        // 上传的大小在接口里查（回 JSON 说清楚），这里只是放宽 axum 默认的 2 MB，多留一点免得卡在边上。
        .route(
            "/api/assets",
            post(api::upload_asset).layer(DefaultBodyLimit::max(max_asset_bytes + 1)),
        )
        .route("/api/assets/{name}", get(api::asset))
        .route("/api/promotions", get(api::promotions))
        .route("/api/tidy", get(api::tidy).post(api::propose_tidy))
        .route("/api/remote", get(api::remote))
        .route("/api/pack-options", get(pack::options))
        .route("/api/pack", get(pack::pack))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            require_reviewer,
        ))
        .with_state(state.clone());
    let pages = Router::new()
        .route(
            "/review",
            get(move || {
                let index = index.to_string();
                async { asset(index, "text/html; charset=utf-8") }
            }),
        )
        .route(
            "/review/app.js",
            get(|| async { asset(APP_JS, "text/javascript; charset=utf-8") }),
        )
        .route(
            "/review/app.css",
            get(|| async { asset(APP_CSS, "text/css; charset=utf-8") }),
        )
        .route(
            "/review/editor/editor.js",
            get(|| async { asset(EDITOR_JS, "text/javascript; charset=utf-8") }),
        )
        .route(
            "/review/editor/LICENSES.txt",
            get(|| async { asset(EDITOR_LICENSES, "text/plain; charset=utf-8") }),
        );
    // 多人同时改（WebSocket）：浏览器带不了 Authorization，连上以后第一条消息里给令牌，见 collab.rs。
    let collab = Router::new()
        .route("/collab/{id}", get(collab::socket))
        .with_state(state);
    guarded(pages.merge(api).merge(collab), &options.allowed_hosts)
}

fn asset(body: impl IntoResponse, content_type: &'static str) -> Response {
    let mut r = body.into_response();
    let h = r.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    r
}

async fn security_headers(req: Request, next: Next) -> Response {
    let mut r = next.run(req).await;
    let h = r.headers_mut();
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(CSP),
    );
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    if !h.contains_key(header::CACHE_CONTROL) {
        h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    r
}

async fn require_reviewer(State(state): State<AppState>, mut req: Request, next: Next) -> Response {
    let Some(secret) = bearer(req.headers()) else {
        return api::error(
            StatusCode::UNAUTHORIZED,
            "login",
            "要先登录（审核的人的令牌）",
        );
    };
    match state.reviewer(secret).await {
        Ok(Some(who)) => {
            req.extensions_mut().insert(who);
            next.run(req).await
        }
        Ok(None) => api::error(
            StatusCode::UNAUTHORIZED,
            "login",
            match state.auth {
                Auth::Tokens => {
                    "令牌无效、已吊销、已过期，或者不是审核的人的令牌（tcms token add --reviewer 发的）"
                }
                Auth::Local(_) => "登录已经失效",
            },
        ),
        Err(e) => {
            eprintln!("核对令牌时出错：{e}");
            api::error(
                StatusCode::SERVICE_UNAVAILABLE,
                "internal",
                "暂时核对不了令牌",
            )
        }
    }
}

/// 一个允许的 `Host`：主机名（小写，IPv6 不带方括号），和可选的端口。
#[derive(Debug, Clone, PartialEq, Eq)]
struct HostRule {
    host: String,
    port: Option<u16>,
}

fn parse_host(value: &str) -> Option<HostRule> {
    let value = value.trim().to_ascii_lowercase();
    if value.is_empty() {
        return None;
    }
    // 不带方括号的 IPv6（比如 ::1）：整个是主机名。
    if value.matches(':').count() > 1 && !value.starts_with('[') {
        return Some(HostRule {
            host: value,
            port: None,
        });
    }
    let authority: http::uri::Authority = value.parse().ok()?;
    Some(HostRule {
        host: authority
            .host()
            .trim_start_matches('[')
            .trim_end_matches(']')
            .to_owned(),
        port: authority.port_u16(),
    })
}

fn allowed_hosts(extra: &[String]) -> Vec<HostRule> {
    ["localhost", "127.0.0.1", "::1"]
        .iter()
        .map(|h| (*h).to_owned())
        .chain(extra.iter().cloned())
        .filter_map(|h| parse_host(&h))
        .collect()
}

fn host_allowed(host: &str, rules: &[HostRule]) -> bool {
    let Some(h) = parse_host(host) else {
        return false;
    };
    rules
        .iter()
        .any(|r| r.host == h.host && r.port.is_none_or(|p| h.port == Some(p)))
}

async fn check_host(State(rules): State<Arc<Vec<HostRule>>>, req: Request, next: Next) -> Response {
    let ok = req
        .headers()
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|h| host_allowed(h, &rules));
    if ok {
        next.run(req).await
    } else {
        (
            StatusCode::FORBIDDEN,
            "Host 不在允许的列表里（对外提供时用 --allowed-host 写上域名）",
        )
            .into_response()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts() {
        let rules = allowed_hosts(&["ctx.example.com".into(), "10.0.0.5:8080".into()]);
        for ok in [
            "localhost:7341",
            "LOCALHOST",
            "127.0.0.1:7341",
            "[::1]:7341",
            "ctx.example.com",
            "ctx.example.com:443",
            "10.0.0.5:8080",
        ] {
            assert!(host_allowed(ok, &rules), "{ok}");
        }
        for bad in [
            "evil.com",
            "10.0.0.5:9090",
            "10.0.0.5",
            "ctx.example.com.evil.com",
            "",
        ] {
            assert!(!host_allowed(bad, &rules), "{bad}");
        }
    }
}
