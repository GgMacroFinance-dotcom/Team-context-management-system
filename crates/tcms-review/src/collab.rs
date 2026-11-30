//! 多人同时改一条（`docs/editor.md` E5）：服务端用 yrs 存一份正在改的状态，转发给同一条上的每个人，
//! 停手几秒以后写成一个提交。
//!
//! - 一条一个“房间”，地址是 `GET /collab/{条目 id}`（WebSocket）。浏览器的 WebSocket 带不了 `Authorization`，
//!   所以连上以后第一条消息（文字）是 `{"type":"hello","token":"<审核的人的令牌>"}`，核对过才进房间。
//!   `Origin` 和 `Host` 对不上的不让连（别的网站的页面连不进来）。
//! - 二进制消息是 Yjs 的同步协议（y-protocols：sync step 1、step 2、update，awareness 用来看别人的光标），
//!   文字消息是 JSON 的控制消息（下面 [`Control`]、[`RoomState`] 的方法里写着）。
//! - 服务端不懂 ProseMirror 的块，也不会把 Yjs 的文档转成 Markdown：
//!   - 房间是空的时候，挑第一个进来的人“播种”：发给他这一条现在的正文，他在浏览器里读成块、写进 Yjs 的文档，
//!     发完说一声 `seeded`。播完以前别人先等着（不同步），免得两个人各播一遍内容重复。
//!   - 要写提交时，问房间里的一个人要 Markdown（`save`），他回 `content`，带上他那份文档的状态向量；
//!     和服务端的一样（他收全了所有改动）才提交，不一样就过一会儿再问。
//!
//!   所以提交的内容是那个人浏览器里转出来的 Markdown；能进房间的人本来就能改这一条，和“改单条”一样。
//! - 写提交走写入线程的“改单条”（[`crate::Writer`]），带房间的版本号。提交者是最后改的那个人。
//! - 房间外面先改了（推送、批准提议、命令行、审核页“改单条”）：定时看索引里这一条的版本号，
//!   - 房间里没有没写进去的：让大家重新连上（原因码 4009），换成现在的版本；
//!   - 有的话先不写，告诉大家（`stale`），等房间里的人决定：`overwrite` 看过现在的版本、用房间里的覆盖，
//!     `discard` 丢掉房间里的、大家重新连上。写的时候才发现版本对不上的也一样。
//! - 房间放在内存里：没人了、也都写进去了才删。有没写进去的改动时，最多每秒把整份 Yjs 文档存进 PostgreSQL
//!   （`collab_rooms`），写进去了就删掉；服务重启以后有人进这一条时从存着的接着改（同一代，不用播种）。
//! - 每份文档有个“代”（`epoch`），在 `joined` 里发给浏览器：断线重连时同一代就接着同步（断线期间打的补上），
//!   换了一代（重新播种了）浏览器就换一份新的，免得内容重复。

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use axum::extract::ws::{Message as Ws, Utf8Bytes, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, State};
use axum::response::{IntoResponse, Response};
use http::{HeaderMap, StatusCode, header};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tcms_store::{CollabRoom, Reviewer};
use tcms_write::ItemEdit;
use tokio::sync::mpsc;
use yrs::encoding::read::Cursor;
use yrs::sync::{Awareness, Message, MessageReader, SyncMessage};
use yrs::updates::decoder::{Decode, DecoderV1};
use yrs::updates::encoder::Encode;
use yrs::{ClientID, Doc, ReadTxn, StateVector, Text, Transact, Update};

use crate::AppState;

/// 停手多久以后写提交。
pub const IDLE: Duration = Duration::from_secs(3);
/// 问了一个人要 Markdown，多久没回就换人再问。
const ASK_TIMEOUT: Duration = Duration::from_secs(10);
/// 连上以后多久不说 hello 就断开。
const HELLO_TIMEOUT: Duration = Duration::from_secs(10);
/// 一条消息最大多少字节（整条正文的 Yjs 状态也在一条消息里）。
const MAX_MESSAGE: usize = 8 * 1024 * 1024;
/// 房间多久看一次要不要写提交。
const TICK: Duration = Duration::from_millis(250);
/// 有没写进去的改动时，最多隔多久存一次进 PostgreSQL（服务重启最多丢这么久的；浏览器手里的重连以后还会补上）。
const PERSIST_EVERY: Duration = Duration::from_secs(1);
/// 让浏览器重新连（换成现在的版本、丢掉房间里改的）时关连接的原因码。
pub(crate) const CLOSE_RELOAD: u16 = 4009;

/// 发给一个人的一条消息。
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Frame {
    Binary(Vec<u8>),
    Text(String),
    /// 关掉连接：原因码、说明。
    Close(u16, String),
}

/// 房间里的一个人（一个连接）。
struct Peer {
    tx: mpsc::UnboundedSender<Frame>,
    who: Reviewer,
    /// 这个连接在 awareness 里用过的 client id，走的时候清掉。
    clients: HashSet<ClientID>,
    /// 同步过了（播完种以后才同步）。
    synced: bool,
}

/// 一条的内容：标题、正文、标签、复核日期（空字符串是不用复核）、类型、负责人（空字符串是没写）。
/// 类型、负责人是后加的：之前存进 PostgreSQL 的房间里没有，读出来是空的。
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub(crate) struct Snapshot {
    pub title: String,
    pub body: String,
    pub tags: Vec<String>,
    pub review_by: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub owner: String,
}

impl Snapshot {
    /// 和 `old` 比，只放改了的字段。
    fn edit_from(&self, old: &Snapshot) -> ItemEdit {
        let changed = |a: &String, b: &String| (a != b).then(|| a.clone());
        ItemEdit {
            title: changed(&self.title, &old.title),
            body: changed(&self.body, &old.body),
            tags: (self.tags != old.tags).then(|| self.tags.clone()),
            review_by: changed(&self.review_by, &old.review_by),
            kind: changed(&self.kind, &old.kind),
            owner: changed(&self.owner, &old.owner),
        }
    }
}

/// 要写一个提交：问到的内容，和写的时候用的版本号、提交者。
#[derive(Debug, Clone)]
pub(crate) struct SaveJob {
    pub base_revision: i32,
    /// 上一次写进去的（只提交改了的字段）。
    pub old: Snapshot,
    pub new: Snapshot,
    pub who: Reviewer,
    /// 问到的那份文档的状态向量（写完以后比一比，期间又改了就还要再写）。
    sv: StateVector,
}

/// 写提交的结果。
#[derive(Debug, Clone)]
pub(crate) enum Saved {
    Ok {
        revision: i32,
        commit: String,
    },
    /// 和写进去的一样，不用提交。
    Unchanged,
    /// 别人在房间外面先改了：现在是第几版。
    Stale {
        current: Option<i32>,
    },
    Failed(String),
}

/// 文字的控制消息（浏览器发来的）。
#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum Control {
    /// 播完种了。
    Seeded,
    /// 回答 `save`：这份文档的 Markdown 和属性。`sv` 是状态向量（十六进制）。没给的属性照旧。
    Content {
        sv: String,
        body: String,
        title: Option<String>,
        tags: Option<Vec<String>>,
        review_by: Option<String>,
        kind: Option<String>,
        owner: Option<String>,
    },
    /// 马上写提交（点了“改完了”），不等停手。
    Flush,
    /// 房间外面先改了以后：看过现在的第 `revision` 版，用房间里的接着写（覆盖它）。
    Overwrite { revision: i32 },
    /// 房间外面先改了以后：丢掉房间里改的，大家重新连上、从现在的版本开始。
    Discard,
}

/// 房间外面先改了这一条。
#[derive(Debug, Clone, PartialEq)]
enum Outside {
    /// 写提交时版本号对不上，索引还没跟上：只知道现在是第几版（不一定知道）。
    Pending(Option<i32>),
    /// 索引里现在是第几版、是什么样。
    Changed { revision: i32, snap: Snapshot },
    /// 这一条不生效了（归档了，或者文件里没了）。
    Gone,
}

impl Outside {
    fn current(&self) -> Option<i32> {
        match self {
            Outside::Pending(c) => *c,
            Outside::Changed { revision, .. } => Some(*revision),
            Outside::Gone => None,
        }
    }

    fn message(&self) -> Value {
        json!({"type": "stale", "current": self.current(), "gone": *self == Outside::Gone})
    }
}

/// 存进 PostgreSQL 的一步（定时任务做，不占着房间的锁）。
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Persist {
    Save(CollabRoom),
    /// 都写进提交了：删掉存着的这一代。
    Delete(i64),
}

/// 一个房间（一条）的状态。只算、只往各人的队列里放消息，不碰网络，单元测试直接调。
pub(crate) struct RoomState {
    item: String,
    awareness: Awareness,
    /// 房间里的内容是从第几版开始改的（写了提交以后跟着变）。
    revision: i32,
    /// 最后写进去的内容。
    snap: Snapshot,
    /// 播完种了，可以同步。
    ready: bool,
    seeder: Option<u64>,
    peers: HashMap<u64, Peer>,
    /// 有没写进提交的改动。
    dirty: bool,
    last_change: Instant,
    last_editor: Option<u64>,
    /// 问了谁要 Markdown、什么时候问的。
    asked: Option<(u64, Instant)>,
    saving: bool,
    /// 房间外面先改了，先不写，等房间里的人决定覆盖还是丢掉。
    stale: Option<Outside>,
    /// 这份 Yjs 文档的代：重新播种就换一个。浏览器断线重连时靠它判断手里那份能不能接着同步。
    epoch: u64,
    /// 让大家重新连了（换成现在的版本），这个房间不再用。
    dead: bool,
    /// 要让大家重新连，还没发：先删掉存着的（不然重新连上的人又从存着的接着改），再关连接。
    closing: Option<String>,
    /// 上次存进 PostgreSQL 以后又改了。
    persist_needed: bool,
    /// PostgreSQL 里存着这一代。删掉以前房间不算没事（[`Self::idle`]），不然房间先没了，下一个进来的人从存着的旧内容接着改。
    persisted: bool,
    /// 正在删存着的（定时任务删完了调 [`Self::persist_done`]）。
    deleting: bool,
    last_persist: Option<Instant>,
}

/// 状态向量要解出来比：编码里各个 client 的先后不一定一样，字节不同不等于状态不同。
fn sv_of(doc: &Doc) -> StateVector {
    doc.transact().state_vector()
}

fn encode(m: &Message) -> Vec<u8> {
    m.encode_v1()
}

impl RoomState {
    pub(crate) fn new(item: &str, revision: i32, snap: Snapshot) -> Self {
        Self {
            item: item.to_owned(),
            awareness: Awareness::new(Doc::new()),
            revision,
            snap,
            ready: false,
            seeder: None,
            peers: HashMap::new(),
            dirty: false,
            last_change: Instant::now(),
            last_editor: None,
            asked: None,
            saving: false,
            stale: None,
            // 53 位的随机数（和 Yjs 的 client id 一样），存成 bigint、发成十六进制都不会出界。
            epoch: ClientID::random().get(),
            dead: false,
            closing: None,
            persist_needed: false,
            persisted: false,
            deleting: false,
            last_persist: None,
        }
    }

    /// 从 PostgreSQL 里存着的接着改（服务重启以后）：不用播种，算有没写进去的改动。读不出来时返回 `None`。
    pub(crate) fn restore(item: &str, row: &CollabRoom) -> Option<Self> {
        let snap: Snapshot = serde_json::from_value(row.snapshot.clone()).ok()?;
        let update = Update::decode_v1(&row.state).ok()?;
        let mut room = Self::new(item, row.revision, snap);
        room.awareness
            .doc()
            .transact_mut()
            .apply_update(update)
            .ok()?;
        room.epoch = u64::try_from(row.epoch).ok()?;
        room.ready = true;
        room.dirty = true;
        room.persisted = true;
        room.last_change = Instant::now();
        Some(room)
    }

    pub(crate) fn revision(&self) -> i32 {
        self.revision
    }

    /// 没人了（或者让大家重新连了），也没有要写的，PostgreSQL 里存着的也删掉了，可以删掉。
    pub(crate) fn idle(&self) -> bool {
        (self.peers.is_empty() || self.dead) && !self.dirty && !self.saving && !self.persisted
    }

    fn send(&self, to: u64, f: Frame) {
        if let Some(p) = self.peers.get(&to) {
            // 连接已经断了时发不出去，走的时候会 `leave`。
            let _ = p.tx.send(f);
        }
    }

    fn text(&self, to: u64, v: Value) {
        self.send(to, Frame::Text(v.to_string()));
    }

    /// 发给同步过的人，`except` 除外。
    fn broadcast(&self, f: &Frame, except: Option<u64>) {
        for (id, p) in &self.peers {
            if Some(*id) != except && p.synced {
                let _ = p.tx.send(f.clone());
            }
        }
    }

    fn broadcast_text(&self, v: Value) {
        let f = Frame::Text(v.to_string());
        for p in self.peers.values() {
            let _ = p.tx.send(f.clone());
        }
    }

    fn info(&self, seed: bool) -> Value {
        json!({
            "type": "joined", "item": self.item, "revision": self.revision, "title": self.snap.title,
            "body": self.snap.body, "tags": self.snap.tags, "review_by": self.snap.review_by,
            "kind": self.snap.kind, "owner": self.snap.owner,
            "seed": seed, "ready": self.ready, "epoch": format!("{:x}", self.epoch), "dirty": self.dirty,
            "editors": self.peers.values().map(|p| p.who.name.clone()).collect::<Vec<_>>(),
        })
    }

    /// 开始同步：发服务端的状态向量（对方回缺的）、已有的 awareness。
    fn start_sync(&mut self, id: u64) {
        let sv = self.awareness.doc().transact().state_vector();
        self.send(
            id,
            Frame::Binary(encode(&Message::Sync(SyncMessage::SyncStep1(sv)))),
        );
        // 服务端没有的它也没有，直接把整份发过去，对方不用再问一次。
        let all = self
            .awareness
            .doc()
            .transact()
            .encode_state_as_update_v1(&StateVector::default());
        self.send(
            id,
            Frame::Binary(encode(&Message::Sync(SyncMessage::SyncStep2(all)))),
        );
        if let Ok(u) = self.awareness.update()
            && !u.clients.is_empty()
        {
            self.send(id, Frame::Binary(encode(&Message::Awareness(u))));
        }
        if let Some(p) = self.peers.get_mut(&id) {
            p.synced = true;
        }
    }

    /// 一个人进来。房间还没播种、也没人在播时，让他播。
    pub(crate) fn join(&mut self, id: u64, who: Reviewer, tx: mpsc::UnboundedSender<Frame>) {
        self.peers.insert(
            id,
            Peer {
                tx,
                who,
                clients: HashSet::new(),
                synced: false,
            },
        );
        let seed = !self.ready && self.seeder.is_none();
        if seed {
            self.seeder = Some(id);
        }
        self.text(id, self.info(seed));
        if let Some(o) = &self.stale {
            self.text(id, o.message());
        }
        if self.ready || seed {
            self.start_sync(id);
        }
    }

    /// 一个人走了：清掉他的光标；播种的人没播完就走了，换一个人播。
    pub(crate) fn leave(&mut self, id: u64) {
        let Some(p) = self.peers.remove(&id) else {
            return;
        };
        if !p.clients.is_empty() {
            for c in &p.clients {
                self.awareness.remove_state(*c);
            }
            if let Ok(u) = self
                .awareness
                .update_with_clients(p.clients.iter().copied())
            {
                self.broadcast(&Frame::Binary(encode(&Message::Awareness(u))), None);
            }
        }
        if self.asked.is_some_and(|(a, _)| a == id) {
            self.asked = None;
        }
        if self.last_editor == Some(id) {
            self.last_editor = None;
        }
        if self.seeder == Some(id) {
            self.seeder = None;
            // 播了一半的不要：重新来一份空的文档，换人播。
            self.awareness = Awareness::new(Doc::new());
            for p in self.peers.values_mut() {
                p.synced = false;
            }
            if let Some(&next) = self.peers.keys().min() {
                self.seeder = Some(next);
                self.text(next, self.info(true));
                self.start_sync(next);
            }
        }
    }

    /// 二进制消息（Yjs 的同步协议）。消息不对时返回错误，连接断开。
    pub(crate) fn binary(&mut self, id: u64, data: &[u8], now: Instant) -> Result<(), String> {
        let synced = self.peers.get(&id).is_some_and(|p| p.synced);
        if !synced {
            // 还在等播种的人：他发来的先不要。
            return Ok(());
        }
        let mut decoder = DecoderV1::new(Cursor::new(data));
        let reader = MessageReader::new(&mut decoder);
        for m in reader {
            let m = m.map_err(|e| format!("同步消息不对：{e}"))?;
            match m {
                Message::Sync(SyncMessage::SyncStep1(sv)) => {
                    let u = self
                        .awareness
                        .doc()
                        .transact()
                        .encode_state_as_update_v1(&sv);
                    self.send(
                        id,
                        Frame::Binary(encode(&Message::Sync(SyncMessage::SyncStep2(u)))),
                    );
                }
                Message::Sync(SyncMessage::SyncStep2(u) | SyncMessage::Update(u)) => {
                    self.update(id, &u, now)?;
                }
                Message::Awareness(u) => {
                    if let Some(p) = self.peers.get_mut(&id) {
                        p.clients.extend(u.clients.keys().copied());
                    }
                    self.awareness
                        .apply_update(u.clone())
                        .map_err(|e| format!("光标消息不对：{e}"))?;
                    self.broadcast(&Frame::Binary(encode(&Message::Awareness(u))), Some(id));
                }
                Message::AwarenessQuery => {
                    if let Ok(u) = self.awareness.update() {
                        self.send(id, Frame::Binary(encode(&Message::Awareness(u))));
                    }
                }
                Message::Auth(_) | Message::Custom(..) => {}
            }
        }
        Ok(())
    }

    fn update(&mut self, id: u64, u: &[u8], now: Instant) -> Result<(), String> {
        let update = Update::decode_v1(u).map_err(|e| format!("改动不对：{e}"))?;
        let changed = {
            let doc = self.awareness.doc();
            let mut txn = doc.transact_mut();
            txn.apply_update(update)
                .map_err(|e| format!("改动用不上：{e}"))?;
            // 只删了字的改动不动状态向量，要看删了什么。收过的改动再来一遍时两样都是空的。
            !txn.insert_set().is_empty() || !txn.delete_set().is_empty()
        };
        if !changed {
            return Ok(());
        }
        self.broadcast(
            &Frame::Binary(encode(&Message::Sync(SyncMessage::Update(u.to_vec())))),
            Some(id),
        );
        // 播种不算改动。
        if self.seeder != Some(id) {
            self.dirty = true;
            self.persist_needed = true;
            self.last_change = now;
            self.last_editor = Some(id);
        }
        Ok(())
    }

    /// 文字的控制消息。要写提交时返回 [`SaveJob`]。
    pub(crate) fn control(&mut self, id: u64, c: Control, now: Instant) -> Option<SaveJob> {
        match c {
            Control::Seeded => {
                if self.seeder == Some(id) {
                    self.seeder = None;
                    self.ready = true;
                    let waiting: Vec<u64> = self
                        .peers
                        .iter()
                        .filter(|(_, p)| !p.synced)
                        .map(|(k, _)| *k)
                        .collect();
                    for w in waiting {
                        self.start_sync(w);
                    }
                    self.broadcast_text(json!({"type": "ready"}));
                }
                None
            }
            Control::Content {
                sv,
                body,
                title,
                tags,
                review_by,
                kind,
                owner,
            } => {
                if self.asked.map(|(a, _)| a) != Some(id) {
                    return None;
                }
                self.asked = None;
                let now_sv = sv_of(self.awareness.doc());
                let theirs = hex::decode(&sv)
                    .ok()
                    .and_then(|b| StateVector::decode_v1(&b).ok());
                if theirs.as_ref() != Some(&now_sv) || self.saving {
                    // 他还没收全，过一会儿再问。
                    return None;
                }
                let new = Snapshot {
                    title: title.unwrap_or_else(|| self.snap.title.clone()),
                    body,
                    tags: tags.unwrap_or_else(|| self.snap.tags.clone()),
                    review_by: review_by.unwrap_or_else(|| self.snap.review_by.clone()),
                    kind: kind.unwrap_or_else(|| self.snap.kind.clone()),
                    owner: owner.unwrap_or_else(|| self.snap.owner.clone()),
                };
                // 最后改的人走了（改到一半点到别处）时，提交者是这次答话的人。
                let who = self
                    .last_editor
                    .and_then(|e| self.peers.get(&e))
                    .or_else(|| self.peers.get(&id))?
                    .who
                    .clone();
                let job = SaveJob {
                    base_revision: self.revision,
                    old: self.snap.clone(),
                    new,
                    who,
                    sv: now_sv,
                };
                if job.new == job.old {
                    // 改了又改回去了：不用提交。
                    self.saved(&job, Saved::Unchanged, now);
                    return None;
                }
                self.saving = true;
                Some(job)
            }
            Control::Flush => {
                if self.dirty {
                    self.last_change = now.checked_sub(IDLE).unwrap_or(now);
                }
                None
            }
            Control::Overwrite { revision } => {
                if let Some(Outside::Changed { revision: r, snap }) = &self.stale
                    && *r == revision
                {
                    // 以现在的版本为底：提交时和它比，只写改了的字段。
                    self.revision = revision;
                    self.snap = snap.clone();
                    self.stale = None;
                    self.dirty = true;
                    self.persist_needed = true;
                    self.last_change = now.checked_sub(IDLE).unwrap_or(now);
                    self.broadcast_text(json!({"type": "resumed", "revision": revision}));
                }
                None
            }
            Control::Discard => {
                if self.stale.is_some() {
                    self.reload("丢掉了房间里改的，换成现在的版本");
                }
                None
            }
        }
    }

    /// 让大家重新连上（新的一代、从现在的版本播种）。这个房间不再用；定时任务先删掉存着的，再关连接（[`Self::send_closes`]）。
    fn reload(&mut self, why: &str) {
        self.closing = Some(why.to_owned());
        self.dead = true;
        self.dirty = false;
        self.stale = None;
        self.asked = None;
    }

    /// 定时看一下索引里这一条现在是第几版（`current`，没了是 `None`；`snap` 取现在的内容）：
    /// 房间外面改过了，没有没写进去的就换成现在的版本；有的话停下，告诉大家，等他们决定。
    pub(crate) fn observe(
        &mut self,
        current: Option<i32>,
        snap: impl FnOnce() -> Option<Snapshot>,
    ) {
        if self.saving || self.dead {
            return;
        }
        let outside = match current {
            // 写进去以后索引还没跟上时，索引里的比房间的旧，不算。
            Some(rev) if rev <= self.revision => return,
            Some(rev) => match snap() {
                Some(snap) => Outside::Changed {
                    revision: rev,
                    snap,
                },
                None => return,
            },
            None => Outside::Gone,
        };
        if !self.dirty {
            self.reload("这一条在别处改了，换成现在的版本");
            return;
        }
        if self.stale.as_ref() != Some(&outside) {
            self.broadcast_text(outside.message());
            self.stale = Some(outside);
        }
    }

    /// 存着的删掉以后，让大家重新连。
    pub(crate) fn send_closes(&mut self) {
        if let Some(why) = self.closing.take() {
            for p in self.peers.values() {
                let _ = p.tx.send(Frame::Close(CLOSE_RELOAD, why.clone()));
            }
        }
    }

    /// 要不要存进 PostgreSQL：有没写进去的改动、隔了够久就存整份文档；都写进去了就删掉存着的。
    pub(crate) fn persist(&mut self, now: Instant) -> Option<Persist> {
        if self.dirty && !self.dead {
            if !self.persist_needed
                || !self.ready
                || self
                    .last_persist
                    .is_some_and(|t| now.duration_since(t) < PERSIST_EVERY)
            {
                return None;
            }
            self.persist_needed = false;
            self.persisted = true;
            self.last_persist = Some(now);
            let state = self
                .awareness
                .doc()
                .transact()
                .encode_state_as_update_v1(&StateVector::default());
            return Some(Persist::Save(CollabRoom {
                item_id: self.item.clone(),
                epoch: self.epoch as i64,
                revision: self.revision,
                snapshot: serde_json::to_value(&self.snap).unwrap_or_default(),
                state,
            }));
        }
        if self.persisted && !self.saving && !self.deleting {
            self.deleting = true;
            return Some(Persist::Delete(self.epoch as i64));
        }
        None
    }

    /// 存、删做完了（`ok` 是有没有出错）。删成了才算 PostgreSQL 里没有了；出错了下次再存、再删。
    pub(crate) fn persist_done(&mut self, op: &Persist, ok: bool) {
        match op {
            Persist::Save(_) => {
                if !ok {
                    self.persist_needed = true;
                }
            }
            Persist::Delete(_) => {
                self.deleting = false;
                if ok {
                    self.persisted = false;
                }
            }
        }
    }

    /// 定时看一下：停手够久了，问一个人要 Markdown。
    pub(crate) fn tick(&mut self, now: Instant) {
        if let Some((_, at)) = self.asked
            && now.duration_since(at) >= ASK_TIMEOUT
        {
            self.asked = None;
        }
        if !self.dirty
            || !self.ready
            || self.saving
            || self.stale.is_some()
            || self.asked.is_some()
            || now.duration_since(self.last_change) < IDLE
        {
            return;
        }
        let pick = self
            .last_editor
            .filter(|e| self.peers.contains_key(e))
            .or_else(|| self.peers.keys().min().copied());
        if let Some(p) = pick {
            self.asked = Some((p, now));
            self.text(p, json!({"type": "save"}));
        }
    }

    /// 写提交的结果。
    pub(crate) fn saved(&mut self, job: &SaveJob, r: Saved, now: Instant) {
        self.saving = false;
        match r {
            Saved::Ok { revision, commit } => {
                self.revision = revision;
                self.snap = job.new.clone();
                // 写的时候又有人改了：还要再写一次。
                self.dirty = sv_of(self.awareness.doc()) != job.sv;
                self.broadcast_text(json!({
                    "type": "saved", "revision": revision, "commit": commit, "by": job.who.name,
                }));
            }
            Saved::Unchanged => {
                self.snap = job.new.clone();
                self.dirty = sv_of(self.awareness.doc()) != job.sv;
                self.broadcast_text(json!({
                    "type": "saved", "revision": self.revision, "commit": null, "by": job.who.name,
                }));
            }
            Saved::Stale { current } => {
                // 索引跟上以后（`observe`）换成知道现在内容的。
                let o = Outside::Pending(current);
                self.broadcast_text(o.message());
                self.stale = Some(o);
            }
            Saved::Failed(message) => {
                // 过一会儿再试。
                self.last_change = now;
                self.broadcast_text(json!({"type": "error", "message": message}));
            }
        }
    }
}

/// 所有房间。
#[derive(Default)]
pub(crate) struct Rooms {
    rooms: Mutex<HashMap<String, Arc<Mutex<RoomState>>>>,
    next_id: std::sync::atomic::AtomicU64,
}

impl Rooms {
    fn next_id(&self) -> u64 {
        self.next_id
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    }

    /// 内存里还能用的房间。没人、改动都写进去了、版本号却落后了（房间外面改过）的，或者让大家重新连了的，不算。
    fn existing(
        rooms: &HashMap<String, Arc<Mutex<RoomState>>>,
        item: &str,
        revision: i32,
    ) -> Option<Arc<Mutex<RoomState>>> {
        let r = rooms.get(item)?;
        let g = r.lock().unwrap_or_else(|e| e.into_inner());
        (!(g.dead || (g.idle() && g.revision() != revision))).then(|| r.clone())
    }

    /// 取一条的房间。内存里没有时看 PostgreSQL 里有没有存着的（服务重启前没写进去的），没有就建一个空的；
    /// 同时起一个定时任务：要不要写提交、索引里这一条变了没有、要不要存进 PostgreSQL。
    async fn room(
        self: &Arc<Self>,
        state: &AppState,
        item: &str,
        revision: i32,
        snap: Snapshot,
    ) -> Arc<Mutex<RoomState>> {
        {
            let rooms = self.rooms.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(r) = Self::existing(&rooms, item, revision) {
                return r;
            }
        }
        let stored = match state.live.store().load_collab_room(item).await {
            Ok(r) => r,
            Err(e) => {
                eprintln!("取存着的房间（{item}）时出错：{e}");
                None
            }
        };
        let mut rooms = self.rooms.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(r) = Self::existing(&rooms, item, revision) {
            return r;
        }
        let restored = stored.and_then(|row| {
            let r = RoomState::restore(item, &row);
            if r.is_none() {
                eprintln!("存着的房间（{item}）读不出来，不用了");
            }
            r
        });
        let room = Arc::new(Mutex::new(
            restored.unwrap_or_else(|| RoomState::new(item, revision, snap)),
        ));
        rooms.insert(item.to_owned(), room.clone());
        tokio::spawn(ticker(
            state.clone(),
            Arc::downgrade(&room),
            item.to_owned(),
        ));
        room
    }

    /// 文件页上用：这一条的房间里有谁、有没有没写进去的。
    pub(crate) fn status(&self, item: &str) -> Option<(Vec<String>, bool)> {
        let rooms = self.rooms.lock().unwrap_or_else(|e| e.into_inner());
        let g = rooms.get(item)?.lock().unwrap_or_else(|e| e.into_inner());
        if g.dead {
            return None;
        }
        let mut names: Vec<String> = g.peers.values().map(|p| p.who.name.clone()).collect();
        names.sort();
        names.dedup();
        Some((names, g.dirty))
    }

    /// 没人了、也都写进去了的房间删掉。
    fn drop_if_idle(&self, item: &str, room: &Arc<Mutex<RoomState>>) {
        let mut rooms = self.rooms.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(r) = rooms.get(item)
            && Arc::ptr_eq(r, room)
            && r.lock().unwrap_or_else(|e| e.into_inner()).idle()
        {
            rooms.remove(item);
        }
    }
}

async fn ticker(state: AppState, room: Weak<Mutex<RoomState>>, item: String) {
    loop {
        tokio::time::sleep(TICK).await;
        let Some(room) = room.upgrade() else {
            return;
        };
        let now = Instant::now();
        let (op, idle) = {
            let index = state.live.current();
            let c = index.corpus().get(&item);
            let mut g = room.lock().unwrap_or_else(|e| e.into_inner());
            g.tick(now);
            g.observe(c.map(|c| c.revision), || c.map(snapshot_of));
            (g.persist(now), g.idle())
        };
        let store = state.live.store();
        let r = match &op {
            Some(Persist::Save(row)) => store.save_collab_room(row).await,
            Some(Persist::Delete(epoch)) => store.delete_collab_room(&item, *epoch).await,
            None => Ok(()),
        };
        {
            let mut g = room.lock().unwrap_or_else(|e| e.into_inner());
            if let Err(e) = &r {
                eprintln!("房间（{item}）存进 PostgreSQL 时出错：{e}");
            }
            if let Some(op) = &op {
                g.persist_done(op, r.is_ok());
            }
            if !g.persisted {
                g.send_closes();
            }
        }
        if idle {
            state.collab.drop_if_idle(&item, &room);
        }
    }
}

fn snapshot_of(c: &tcms_search::CorpusItem) -> Snapshot {
    Snapshot {
        title: c.title.clone(),
        body: c.body.clone(),
        tags: c.tags.clone(),
        review_by: c.review_by.clone().unwrap_or_default(),
        kind: c.kind.as_str().to_owned(),
        owner: c.owner.clone().unwrap_or_default(),
    }
}

/// 写一个提交（排在写入线程的队里，和“改单条”一样）。
async fn commit(state: &AppState, item: &str, job: &SaveJob) -> Saved {
    let change = job.new.edit_from(&job.old);
    let author = crate::api::author_for(state, &job.who);
    match state
        .writer
        .edit(
            item.to_owned(),
            job.base_revision,
            change,
            job.who.actor(),
            author,
        )
        .await
    {
        Ok(v) => Saved::Ok {
            revision: v["revision"].as_i64().unwrap_or_default() as i32,
            commit: v["commit"].as_str().unwrap_or_default().to_owned(),
        },
        Err(e) if e.code() == "stale" => Saved::Stale {
            current: e.current(),
        },
        // 正文转成 Markdown 时写法变了、内容没变。
        Err(e) if e.message() == "没有改动" => Saved::Unchanged,
        Err(e) => Saved::Failed(e.message().to_owned()),
    }
}

/// `Origin` 的主机和 `Host` 一样（没有 `Origin` 的不是网页发起的，照常放行；令牌照样要对）。
fn same_origin(headers: &HeaderMap) -> bool {
    let Some(origin) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) else {
        return true;
    };
    let Some(host) = headers.get(header::HOST).and_then(|v| v.to_str().ok()) else {
        return false;
    };
    let rest = origin
        .strip_prefix("https://")
        .or_else(|| origin.strip_prefix("http://"));
    rest.is_some_and(|r| r.eq_ignore_ascii_case(host))
}

pub(crate) async fn socket(
    State(state): State<AppState>,
    Path(item): Path<String>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    if !same_origin(&headers) {
        return (StatusCode::FORBIDDEN, "Origin 和 Host 对不上").into_response();
    }
    ws.max_message_size(MAX_MESSAGE)
        .on_upgrade(move |s| run(state, item, s))
}

/// 关掉连接，带一句为什么（浏览器在 close 事件的 reason 里看得到，最长 123 个字节）。
async fn close(mut s: WebSocket, code: u16, why: &str) {
    let mut reason = String::new();
    for c in why.chars() {
        if reason.len() + c.len_utf8() > 120 {
            break;
        }
        reason.push(c);
    }
    let _ = s
        .send(Ws::Close(Some(axum::extract::ws::CloseFrame {
            code,
            reason: Utf8Bytes::from(reason),
        })))
        .await;
}

#[derive(Deserialize)]
struct Hello {
    #[serde(rename = "type")]
    kind: String,
    token: String,
}

/// 关掉的原因码：4001 没登录，4004 没有这一条，1008 消息不对。
async fn run(state: AppState, item: String, mut s: WebSocket) {
    // 先说 hello。
    let hello = match tokio::time::timeout(HELLO_TIMEOUT, s.recv()).await {
        Ok(Some(Ok(Ws::Text(t)))) => serde_json::from_str::<Hello>(&t).ok(),
        _ => None,
    };
    let Some(hello) = hello.filter(|h| h.kind == "hello") else {
        return close(s, 4001, "先发 hello（带审核的人的令牌）").await;
    };
    let who = match state.live.store().identify_reviewer(&hello.token).await {
        Ok(Some(w)) => w,
        Ok(None) => {
            return close(s, 4001, "令牌无效、已吊销、已过期，或者不是审核的人的令牌").await;
        }
        Err(e) => {
            eprintln!("核对令牌时出错：{e}");
            return close(s, 1011, "暂时核对不了令牌").await;
        }
    };
    let (revision, snap) = {
        let index = state.live.current();
        match index.corpus().get(&item) {
            Some(c) => (c.revision, snapshot_of(c)),
            None => return close(s, 4004, "没有这一条（或者不是生效的）").await,
        }
    };
    let room = state.collab.room(&state, &item, revision, snap).await;
    let id = state.collab.next_id();
    let (tx, mut rx) = mpsc::unbounded_channel();
    room.lock()
        .unwrap_or_else(|e| e.into_inner())
        .join(id, who, tx);

    let mut closing = None;
    loop {
        tokio::select! {
            msg = s.recv() => {
                let msg = match msg {
                    Some(Ok(m)) => m,
                    _ => break,
                };
                match msg {
                    Ws::Binary(b) => {
                        let r = room.lock().unwrap_or_else(|e| e.into_inner()).binary(id, &b, Instant::now());
                        if let Err(e) = r {
                            room.lock().unwrap_or_else(|e| e.into_inner()).leave(id);
                            state.collab.drop_if_idle(&item, &room);
                            return close(s, 1008, &e).await;
                        }
                    }
                    Ws::Text(t) => {
                        let Ok(c) = serde_json::from_str::<Control>(&t) else {
                            continue;
                        };
                        let job = room.lock().unwrap_or_else(|e| e.into_inner()).control(id, c, Instant::now());
                        if let Some(job) = job {
                            // 写提交不占着连接：放到别的任务里，写完了告诉房间里的人。
                            let state = state.clone();
                            let room = room.clone();
                            let item = item.clone();
                            tokio::spawn(async move {
                                let r = commit(&state, &item, &job).await;
                                room.lock().unwrap_or_else(|e| e.into_inner()).saved(&job, r, Instant::now());
                            });
                        }
                    }
                    Ws::Close(_) => break,
                    Ws::Ping(_) | Ws::Pong(_) => {}
                }
            }
            frame = rx.recv() => {
                let Some(frame) = frame else { break };
                let m = match frame {
                    Frame::Binary(b) => Ws::Binary(b.into()),
                    Frame::Text(t) => Ws::Text(t.into()),
                    Frame::Close(code, why) => {
                        closing = Some((code, why));
                        break;
                    }
                };
                if s.send(m).await.is_err() {
                    break;
                }
            }
        }
    }
    room.lock().unwrap_or_else(|e| e.into_inner()).leave(id);
    state.collab.drop_if_idle(&item, &room);
    if let Some((code, why)) = closing {
        close(s, code, &why).await;
    }
}

/// 基准用（`tcms bench serve`）：一个房间里 `peers` 个人，其中一个人接着一段 1 万字的正文一个字一个字地打 `updates` 次，
/// 量服务端收到一个改动、用到自己的文档上、转发给别的人要多久。
pub fn relay_bench(peers: usize, updates: usize) -> Vec<Duration> {
    let mut room = RoomState::new("ctx_bench", 1, Snapshot::default());
    let mut keep = Vec::with_capacity(peers);
    for id in 0..peers as u64 {
        let (tx, rx) = mpsc::unbounded_channel();
        keep.push(rx);
        room.join(
            id,
            Reviewer {
                token_id: format!("tok_{id}"),
                name: format!("人{id}"),
            },
            tx,
        );
    }
    let now = Instant::now();
    room.control(0, Control::Seeded, now);
    let doc = Doc::new();
    let text = doc.get_or_insert_text("t");
    let send = |room: &mut RoomState, u: Vec<u8>| {
        let m = encode(&Message::Sync(SyncMessage::Update(u)));
        let t = Instant::now();
        room.binary(0, &m, now).expect("改动用得上");
        t.elapsed()
    };
    {
        let before = doc.transact().state_vector();
        text.insert(&mut doc.transact_mut(), 0, &"字".repeat(10_000));
        let u = doc.transact().encode_state_as_update_v1(&before);
        send(&mut room, u);
    }
    let mut out = Vec::with_capacity(updates);
    for i in 0..updates {
        let before = doc.transact().state_vector();
        let len = text.len(&doc.transact());
        text.insert(
            &mut doc.transact_mut(),
            len,
            if i % 2 == 0 { "a" } else { "b" },
        );
        let u = doc.transact().encode_state_as_update_v1(&before);
        out.push(send(&mut room, u));
        for rx in &mut keep {
            while rx.try_recv().is_ok() {}
        }
    }
    out
}

/// 基准用（`tcms bench serve`）：一个房间里接着一段 1 万字的正文打字，每打一个字存一次（编码整份文档、准备好存进
/// PostgreSQL 的一行，不含写库），量 `times` 次。实际有改动时每秒最多存一次。
pub fn persist_bench(times: usize) -> Vec<Duration> {
    let mut room = RoomState::new("ctx_bench", 1, Snapshot::default());
    let (tx, _rx) = mpsc::unbounded_channel();
    room.join(
        0,
        Reviewer {
            token_id: "tok_0".into(),
            name: "人0".into(),
        },
        tx,
    );
    let t0 = Instant::now();
    room.control(0, Control::Seeded, t0);
    let doc = Doc::new();
    let text = doc.get_or_insert_text("t");
    let mut out = Vec::with_capacity(times);
    for i in 0..=times {
        let before = doc.transact().state_vector();
        let len = text.len(&doc.transact());
        let s = if i == 0 {
            "字".repeat(10_000)
        } else {
            "a".to_owned()
        };
        text.insert(&mut doc.transact_mut(), len, &s);
        let u = doc.transact().encode_state_as_update_v1(&before);
        room.binary(0, &encode(&Message::Sync(SyncMessage::Update(u))), t0)
            .expect("改动用得上");
        // 每次都隔够了。
        let now = t0 + PERSIST_EVERY * (i as u32 + 1);
        let t = Instant::now();
        let op = room.persist(now);
        let took = t.elapsed();
        assert!(matches!(op, Some(Persist::Save(_))));
        if i > 0 {
            out.push(took);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use yrs::updates::decoder::Decode;
    use yrs::{GetString, Text};

    fn snap(title: &str, body: &str) -> Snapshot {
        Snapshot {
            title: title.into(),
            body: body.into(),
            ..Snapshot::default()
        }
    }

    fn reviewer(name: &str) -> Reviewer {
        Reviewer {
            token_id: format!("tok_{name}"),
            name: name.to_owned(),
        }
    }

    /// 测试里的一个人：一份自己的 Yjs 文档，收房间发来的消息。
    struct Client {
        id: u64,
        doc: Doc,
        rx: mpsc::UnboundedReceiver<Frame>,
        texts: Vec<Value>,
    }

    impl Client {
        fn join(room: &mut RoomState, id: u64, name: &str) -> Self {
            let (tx, rx) = mpsc::unbounded_channel();
            room.join(id, reviewer(name), tx);
            let mut c = Self {
                id,
                doc: Doc::new(),
                rx,
                texts: vec![],
            };
            c.pump(room);
            c
        }

        /// 收消息：同步的用在自己的文档上，要回的回给房间；文字的记下来。
        fn pump(&mut self, room: &mut RoomState) {
            while let Ok(f) = self.rx.try_recv() {
                match f {
                    Frame::Text(t) => self.texts.push(serde_json::from_str(&t).unwrap()),
                    Frame::Close(code, _) => {
                        self.texts.push(json!({"type": "close", "code": code}))
                    }
                    Frame::Binary(b) => {
                        let mut decoder = DecoderV1::new(Cursor::new(&b));
                        for m in MessageReader::new(&mut decoder) {
                            match m.unwrap() {
                                Message::Sync(SyncMessage::SyncStep1(sv)) => {
                                    let u = self.doc.transact().encode_state_as_update_v1(&sv);
                                    let reply = encode(&Message::Sync(SyncMessage::SyncStep2(u)));
                                    room.binary(self.id, &reply, Instant::now()).unwrap();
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
                }
            }
        }

        fn last(&self, kind: &str) -> Option<&Value> {
            self.texts.iter().rev().find(|v| v["type"] == kind)
        }

        fn text(&self) -> String {
            let t = self.doc.get_or_insert_text("t");
            t.get_string(&self.doc.transact())
        }

        /// 在自己的文档里打字，把改动发给房间。
        fn type_at(&mut self, room: &mut RoomState, s: &str, now: Instant) {
            // 接在最后（yrs 的位置默认按字节算）。
            let t = self.doc.get_or_insert_text("t");
            let at = self.text().len() as u32;
            let before = self.doc.transact().state_vector();
            t.insert(&mut self.doc.transact_mut(), at, s);
            let u = self.doc.transact().encode_state_as_update_v1(&before);
            room.binary(
                self.id,
                &encode(&Message::Sync(SyncMessage::Update(u))),
                now,
            )
            .unwrap();
        }

        fn sv(&self) -> String {
            hex::encode(self.doc.transact().state_vector().encode_v1())
        }
    }

    #[test]
    fn seed_sync_save() {
        let t0 = Instant::now();
        let mut room = RoomState::new("ctx_x", 1, snap("标题", "原来的正文"));
        // 第一个人播种，第二个人等着。
        let mut a = Client::join(&mut room, 1, "甲");
        assert_eq!(a.last("joined").unwrap()["seed"], true);
        assert_eq!(a.last("joined").unwrap()["body"], "原来的正文");
        let mut b = Client::join(&mut room, 2, "乙");
        assert_eq!(b.last("joined").unwrap()["seed"], false);
        a.type_at(&mut room, "原来的正文", t0);
        b.pump(&mut room);
        assert_eq!(b.text(), "", "播完以前不同步给别人");
        room.control(1, Control::Seeded, t0);
        b.pump(&mut room);
        a.pump(&mut room);
        assert_eq!(b.text(), "原来的正文");
        assert!(b.last("ready").is_some());
        // 播种不算改动，不用写提交。
        room.tick(t0 + IDLE * 2);
        assert!(a.last("save").is_none() && !room.dirty);

        // 乙改了，甲收到；停手不够久不写。
        b.type_at(&mut room, "，改过", t0);
        a.pump(&mut room);
        assert_eq!(a.text(), "原来的正文，改过");
        room.tick(t0 + IDLE / 2);
        assert!(b.last("save").is_none());
        // 够久了，问最后改的那个人要 Markdown。
        room.tick(t0 + IDLE);
        b.pump(&mut room);
        assert!(b.last("save").is_some());
        assert!(a.last("save").is_none());
        // 没问的人回的不算；状态向量对不上的不算。
        assert!(
            room.control(
                1,
                Control::Content {
                    sv: a.sv(),
                    body: "x".into(),
                    title: None,
                    tags: None,
                    review_by: None,
                    kind: None,
                    owner: None,
                },
                t0
            )
            .is_none()
        );
        let job = room
            .control(
                2,
                Control::Content {
                    sv: b.sv(),
                    body: "原来的正文，改过".into(),
                    title: None,
                    tags: None,
                    review_by: None,
                    kind: None,
                    owner: None,
                },
                t0,
            )
            .expect("要写提交");
        assert_eq!(job.base_revision, 1);
        assert_eq!(job.who.name, "乙");
        room.saved(
            &job,
            Saved::Ok {
                revision: 2,
                commit: "abc".into(),
            },
            t0,
        );
        a.pump(&mut room);
        assert_eq!(a.last("saved").unwrap()["revision"], 2);
        assert_eq!(a.last("saved").unwrap()["by"], "乙");
        assert!(!room.dirty);
        assert_eq!(room.revision(), 2);
    }

    #[test]
    fn stale_sv_and_changes_while_saving() {
        let t0 = Instant::now();
        let mut room = RoomState::new("ctx_x", 3, snap("t", ""));
        let mut a = Client::join(&mut room, 1, "甲");
        room.control(1, Control::Seeded, t0);
        let mut b = Client::join(&mut room, 2, "乙");
        a.type_at(&mut room, "一", t0);
        room.tick(t0 + IDLE);
        a.pump(&mut room);
        assert!(a.last("save").is_some());
        // 回答以前乙又改了：甲的状态向量落后了，不写，过一会儿再问。
        b.pump(&mut room);
        b.type_at(&mut room, "二", t0 + IDLE);
        assert!(
            room.control(
                1,
                Control::Content {
                    sv: a.sv(),
                    body: "一".into(),
                    title: None,
                    tags: None,
                    review_by: None,
                    kind: None,
                    owner: None,
                },
                t0
            )
            .is_none()
        );
        room.tick(t0 + IDLE * 2);
        b.pump(&mut room);
        assert!(b.last("save").is_some());
        let job = room
            .control(
                2,
                Control::Content {
                    sv: b.sv(),
                    body: "一二".into(),
                    title: Some("新标题".into()),
                    tags: None,
                    review_by: None,
                    kind: None,
                    owner: None,
                },
                t0,
            )
            .unwrap();
        // 写的时候又改了：写完还是有没写进去的。
        b.type_at(&mut room, "三", t0 + IDLE * 2);
        room.saved(
            &job,
            Saved::Ok {
                revision: 4,
                commit: "c".into(),
            },
            t0,
        );
        assert!(room.dirty);
        // 房间外面先改了：停下，告诉大家，不再自动写。
        room.tick(t0 + IDLE * 4);
        b.pump(&mut room);
        let job = room
            .control(
                2,
                Control::Content {
                    sv: b.sv(),
                    body: "一二三".into(),
                    title: None,
                    tags: None,
                    review_by: None,
                    kind: None,
                    owner: None,
                },
                t0,
            )
            .unwrap();
        assert_eq!(job.base_revision, 4);
        room.saved(&job, Saved::Stale { current: Some(5) }, t0);
        a.pump(&mut room);
        assert_eq!(a.last("stale").unwrap()["current"], 5);
        a.texts.clear();
        room.tick(t0 + IDLE * 10);
        a.pump(&mut room);
        b.pump(&mut room);
        assert!(a.last("save").is_none());
        // 后进来的人也知道。
        let c = Client::join(&mut room, 3, "丙");
        assert_eq!(c.last("stale").unwrap()["current"], 5);
    }

    #[test]
    fn seeder_leaves_and_flush() {
        let t0 = Instant::now();
        let mut room = RoomState::new("ctx_x", 1, snap("t", "正文"));
        let mut a = Client::join(&mut room, 1, "甲");
        let mut b = Client::join(&mut room, 2, "乙");
        a.type_at(&mut room, "播了一半", t0);
        // 甲没播完就走了：换乙播，播了一半的不要。
        room.leave(1);
        drop(a);
        b.pump(&mut room);
        assert_eq!(b.last("joined").unwrap()["seed"], true);
        assert_eq!(b.text(), "");
        b.type_at(&mut room, "正文", t0);
        room.control(2, Control::Seeded, t0);
        b.type_at(&mut room, "！", t0);
        // 点了“改完了”：马上问。
        room.control(2, Control::Flush, t0);
        room.tick(t0);
        b.pump(&mut room);
        assert!(b.last("save").is_some());
        // 问的人走了，没回：房间留着（有没写进去的），过一会儿再问别人。
        room.leave(2);
        assert!(room.peers.is_empty() && !room.idle());
        let mut c = Client::join(&mut room, 3, "丙");
        assert_eq!(c.last("joined").unwrap()["seed"], false);
        assert_eq!(
            c.last("joined").unwrap()["dirty"],
            true,
            "进来就知道有没写进去的"
        );
        assert_eq!(c.text(), "正文！", "接着上一个人没写进去的改");
        room.tick(t0 + ASK_TIMEOUT);
        c.pump(&mut room);
        assert!(c.last("save").is_some());
        // 最后改的人走了：提交者是答话的人。
        let job = room
            .control(
                3,
                Control::Content {
                    sv: c.sv(),
                    body: "正文！".into(),
                    title: None,
                    tags: None,
                    review_by: None,
                    kind: None,
                    owner: None,
                },
                t0 + ASK_TIMEOUT,
            )
            .expect("要写提交");
        assert_eq!(job.who.name, "丙");
    }

    #[test]
    fn unchanged_and_meta() {
        let t0 = Instant::now();
        let mut room = RoomState::new(
            "ctx_x",
            1,
            Snapshot {
                title: "t".into(),
                body: "正文".into(),
                tags: vec!["a".into()],
                review_by: String::new(),
                ..Default::default()
            },
        );
        let mut a = Client::join(&mut room, 1, "甲");
        let joined = a.last("joined").unwrap().clone();
        assert_eq!(joined["tags"], json!(["a"]));
        assert_eq!(joined["review_by"], "");
        room.control(1, Control::Seeded, t0);
        // 改了又改回去：不提交，告诉大家写好了（没有提交号），不再问。
        a.type_at(&mut room, "x", t0);
        room.tick(t0 + IDLE);
        a.pump(&mut room);
        assert!(a.last("save").is_some());
        let content = |a: &Client, tags: Option<Vec<String>>| Control::Content {
            sv: a.sv(),
            body: "正文".into(),
            title: None,
            tags,
            review_by: None,
            kind: None,
            owner: None,
        };
        assert!(room.control(1, content(&a, None), t0).is_none());
        a.pump(&mut room);
        assert_eq!(a.last("saved").unwrap()["commit"], Value::Null);
        assert!(!room.dirty);
        // 只改了标签：提交里只有标签。
        a.texts.clear();
        a.type_at(&mut room, "y", t0);
        room.tick(t0 + IDLE * 2);
        a.pump(&mut room);
        assert!(a.last("save").is_some());
        let job = room
            .control(1, content(&a, Some(vec!["a".into(), "b".into()])), t0)
            .expect("要写提交");
        let edit = job.new.edit_from(&job.old);
        assert_eq!(edit.tags, Some(vec!["a".into(), "b".into()]));
        assert!(edit.title.is_none() && edit.body.is_none() && edit.review_by.is_none());
        assert!(edit.kind.is_none() && edit.owner.is_none());
        // 类型、负责人也只写改了的；之前存的房间里没有（空的）时，回答里不带就照旧。
        let mut k = job.old.clone();
        k.kind = "rule".into();
        k.owner = "研究部".into();
        let e = k.edit_from(&job.old);
        assert_eq!(
            (e.kind.as_deref(), e.owner.as_deref()),
            (Some("rule"), Some("研究部"))
        );
        assert!(e.title.is_none() && e.tags.is_none());
        // 写的人说没有改动（写法变了）：也算写好了。
        room.saved(&job, Saved::Unchanged, t0);
        assert!(!room.dirty && room.revision() == 1);
        assert_eq!(room.snap.tags, vec!["a".to_owned(), "b".to_owned()]);
    }

    #[test]
    fn deletes_are_relayed() {
        let t0 = Instant::now();
        let mut room = RoomState::new("ctx_x", 1, snap("t", ""));
        let mut a = Client::join(&mut room, 1, "甲");
        room.control(1, Control::Seeded, t0);
        let mut b = Client::join(&mut room, 2, "乙");
        a.type_at(&mut room, "一二", t0);
        b.pump(&mut room);
        room.dirty = false;
        // 甲删掉一个字：状态向量不变，照样转给乙、算改动。
        let t = a.doc.get_or_insert_text("t");
        let before = a.doc.transact().state_vector();
        t.remove_range(&mut a.doc.transact_mut(), 0, "一".len() as u32);
        let u = a.doc.transact().encode_state_as_update_v1(&before);
        room.binary(
            1,
            &encode(&Message::Sync(SyncMessage::Update(u.clone()))),
            t0,
        )
        .unwrap();
        b.pump(&mut room);
        assert_eq!(b.text(), "二");
        assert!(room.dirty);
        // 同一个改动再来一遍：不转发。
        room.binary(1, &encode(&Message::Sync(SyncMessage::Update(u))), t0)
            .unwrap();
        assert!(b.rx.try_recv().is_err());
    }

    #[test]
    fn state_vector_in_any_order() {
        use yrs::encoding::write::Write;
        let t0 = Instant::now();
        let mut room = RoomState::new("ctx_x", 1, snap("t", ""));
        let mut a = Client::join(&mut room, 1, "甲");
        room.control(1, Control::Seeded, t0);
        let mut b = Client::join(&mut room, 2, "乙");
        a.type_at(&mut room, "一", t0);
        b.pump(&mut room);
        b.type_at(&mut room, "二", t0);
        room.tick(t0 + IDLE);
        b.pump(&mut room);
        assert!(b.last("save").is_some());
        // 两个 client 倒过来编码：字节不一样，状态一样，照样要写。
        let sv = b.doc.transact().state_vector();
        let mut pairs: Vec<(ClientID, u32)> = sv.iter().map(|(c, k)| (*c, *k)).collect();
        assert_eq!(pairs.len(), 2);
        let natural = sv.encode_v1();
        let encode_pairs = |pairs: &[(ClientID, u32)]| {
            let mut buf = Vec::new();
            buf.write_var(pairs.len() as u32);
            for (c, k) in pairs {
                buf.write_var(c.get());
                buf.write_var(*k);
            }
            buf
        };
        if encode_pairs(&pairs) == natural {
            pairs.reverse();
        }
        let reordered = encode_pairs(&pairs);
        assert_ne!(reordered, natural);
        let job = room.control(
            2,
            Control::Content {
                sv: hex::encode(reordered),
                body: "一二".into(),
                title: None,
                tags: None,
                review_by: None,
                kind: None,
                owner: None,
            },
            t0,
        );
        assert!(job.is_some());
    }

    /// 一个房间：甲播了种，乙也在；甲打了 `typed`（算改动）。
    fn room_with_two(typed: &str) -> (RoomState, Client, Client, Instant) {
        let t0 = Instant::now();
        let mut room = RoomState::new("ctx_x", 1, snap("t", "正文"));
        let mut a = Client::join(&mut room, 1, "甲");
        a.type_at(&mut room, "正文", t0);
        room.control(1, Control::Seeded, t0);
        let mut b = Client::join(&mut room, 2, "乙");
        if !typed.is_empty() {
            a.type_at(&mut room, typed, t0);
        }
        a.pump(&mut room);
        b.pump(&mut room);
        (room, a, b, t0)
    }

    #[test]
    fn outside_change_without_pending_reloads() {
        let (mut room, mut a, mut b, _) = room_with_two("");
        // 索引还停在旧的：不算。
        room.observe(Some(1), || Some(snap("t", "正文")));
        assert!(!room.dead);
        // 房间外面改成了第 2 版，房间里没有没写进去的：让大家重新连上。
        room.observe(Some(2), || Some(snap("t", "外面改的")));
        a.pump(&mut room);
        assert!(a.last("close").is_none(), "先删存着的，再关");
        room.send_closes();
        a.pump(&mut room);
        b.pump(&mut room);
        assert_eq!(a.last("close").unwrap()["code"], CLOSE_RELOAD);
        assert_eq!(b.last("close").unwrap()["code"], CLOSE_RELOAD);
        assert!(room.dead && room.idle());
    }

    #[test]
    fn outside_change_with_pending_stops_then_overwrite_or_discard() {
        let (mut room, mut a, mut b, t0) = room_with_two("，房间里改的");
        assert!(room.dirty);
        room.observe(Some(2), || Some(snap("外面的标题", "外面改的")));
        a.pump(&mut room);
        assert_eq!(a.last("stale").unwrap()["current"], 2);
        assert!(!room.dead);
        // 停下了：不问人要 Markdown。
        room.tick(t0 + IDLE * 2);
        a.pump(&mut room);
        assert!(a.last("save").is_none());
        // 同样的再看一遍不再发。
        a.texts.clear();
        room.observe(Some(2), || Some(snap("外面的标题", "外面改的")));
        a.pump(&mut room);
        assert!(a.last("stale").is_none());
        // 覆盖的不是现在的版本：不算。
        room.control(2, Control::Overwrite { revision: 1 }, t0);
        assert!(room.stale.is_some());
        // 看过第 2 版，用房间里的覆盖：马上问要 Markdown，以第 2 版为底。
        room.control(2, Control::Overwrite { revision: 2 }, t0);
        b.pump(&mut room);
        assert_eq!(b.last("resumed").unwrap()["revision"], 2);
        room.tick(t0);
        a.pump(&mut room);
        assert!(a.last("save").is_some());
        let job = room
            .control(
                1,
                Control::Content {
                    sv: a.sv(),
                    body: "正文，房间里改的".into(),
                    title: Some("t".into()),
                    tags: None,
                    review_by: None,
                    kind: None,
                    owner: None,
                },
                t0,
            )
            .expect("要写提交");
        assert_eq!(job.base_revision, 2);
        let edit = job.new.edit_from(&job.old);
        assert_eq!(edit.title.as_deref(), Some("t"), "标题按外面的比，改回来了");
        assert_eq!(edit.body.as_deref(), Some("正文，房间里改的"));
        room.saved(&job, Saved::Stale { current: Some(3) }, t0);
        a.pump(&mut room);
        assert_eq!(a.last("stale").unwrap()["current"], 3);
        // 又被改了，这次丢掉房间里的：大家重新连上。
        room.observe(Some(3), || Some(snap("t", "又改了")));
        room.control(1, Control::Discard, t0);
        assert_eq!(room.persist(t0), None);
        room.send_closes();
        b.pump(&mut room);
        assert_eq!(b.last("close").unwrap()["code"], CLOSE_RELOAD);
        assert!(room.dead && room.idle());
    }

    #[test]
    fn gone_and_discard_only_when_stale() {
        let (mut room, mut a, _b, t0) = room_with_two("x");
        // 没停下时丢不掉。
        room.control(1, Control::Discard, t0);
        assert!(!room.dead);
        room.observe(None, || None);
        a.pump(&mut room);
        let m = a.last("stale").unwrap();
        assert_eq!(m["current"], Value::Null);
        assert_eq!(m["gone"], true);
    }

    #[test]
    fn persist_and_restore() {
        let (mut room, mut a, _b, t0) = room_with_two("，改了");
        let Some(Persist::Save(row)) = room.persist(t0) else {
            panic!("有改动要存");
        };
        assert_eq!(row.revision, 1);
        // 隔得太近不存；没再改也不存。
        a.type_at(&mut room, "！", t0);
        assert!(room.persist(t0 + PERSIST_EVERY / 2).is_none());
        let Some(Persist::Save(row)) = room.persist(t0 + PERSIST_EVERY) else {
            panic!("又改了，隔够了要存");
        };
        assert!(room.persist(t0 + PERSIST_EVERY * 3).is_none());
        // 服务重启：从存着的接着改，不用播种，同一代，算没写进去。
        let mut back = RoomState::restore("ctx_x", &row).expect("读得出来");
        assert!(back.ready && back.dirty && back.persisted);
        assert_eq!(back.epoch, room.epoch);
        let c = Client::join(&mut back, 9, "丙");
        let joined = c.last("joined").unwrap();
        assert_eq!(joined["seed"], false);
        assert_eq!(joined["epoch"], format!("{:x}", room.epoch));
        assert_eq!(c.text(), "正文，改了！");
        // 写进去了：删掉存着的这一代。
        room.tick(t0 + IDLE * 2);
        a.pump(&mut room);
        let job = room
            .control(
                1,
                Control::Content {
                    sv: a.sv(),
                    body: "正文，改了！".into(),
                    title: None,
                    tags: None,
                    review_by: None,
                    kind: None,
                    owner: None,
                },
                t0,
            )
            .unwrap();
        room.saved(
            &job,
            Saved::Ok {
                revision: 2,
                commit: "c".into(),
            },
            t0,
        );
        // 人都走了：存着的删掉以前房间还不能扔（不然下一个进来的人从存着的旧内容接着改）。
        room.leave(1);
        room.leave(2);
        assert!(!room.idle());
        let del = room.persist(t0 + IDLE * 3).unwrap();
        assert_eq!(del, Persist::Delete(room.epoch as i64));
        assert!(
            room.persist(t0 + IDLE * 3).is_none(),
            "删着的时候不再删一遍"
        );
        assert!(!room.idle());
        // 删的时候出错了：下次再删。
        room.persist_done(&del, false);
        assert!(!room.idle());
        let del = room.persist(t0 + IDLE * 4).unwrap();
        room.persist_done(&del, true);
        assert!(room.idle());
        assert!(room.persist(t0 + IDLE * 5).is_none());
        // 读不出来的不用。
        let bad = CollabRoom {
            state: vec![1, 2, 3],
            ..row
        };
        assert!(RoomState::restore("ctx_x", &bad).is_none());
    }

    #[test]
    fn awareness_cleared_on_leave() {
        let t0 = Instant::now();
        let mut room = RoomState::new("ctx_x", 1, snap("t", ""));
        let a = Client::join(&mut room, 1, "甲");
        room.control(1, Control::Seeded, t0);
        let mut b = Client::join(&mut room, 2, "乙");
        let mut aw = Awareness::new(a.doc.clone());
        aw.set_local_state(json!({"user": {"name": "甲"}})).unwrap();
        let u = aw.update().unwrap();
        room.binary(1, &encode(&Message::Awareness(u)), t0).unwrap();
        // 乙收到甲的光标。
        let mut got = None;
        while let Ok(f) = b.rx.try_recv() {
            if let Frame::Binary(bytes) = f {
                let mut d = DecoderV1::new(Cursor::new(&bytes));
                for m in MessageReader::new(&mut d) {
                    if let Ok(Message::Awareness(u)) = m {
                        got = Some(u);
                    }
                }
            }
        }
        let got = got.expect("收到光标");
        assert!(got.clients.values().any(|e| e.json.contains("甲")));
        // 甲走了：乙收到清掉的。
        room.leave(1);
        let mut cleared = false;
        while let Ok(f) = b.rx.try_recv() {
            if let Frame::Binary(bytes) = f {
                let mut d = DecoderV1::new(Cursor::new(&bytes));
                for m in MessageReader::new(&mut d) {
                    if let Ok(Message::Awareness(u)) = m {
                        cleared |= u.clients.values().any(|e| &*e.json == "null");
                    }
                }
            }
        }
        assert!(cleared);
    }

    #[test]
    fn origin() {
        let h = |o: Option<&str>, host: &str| {
            let mut m = HeaderMap::new();
            m.insert(header::HOST, host.parse().unwrap());
            if let Some(o) = o {
                m.insert(header::ORIGIN, o.parse().unwrap());
            }
            same_origin(&m)
        };
        assert!(h(None, "a:1"));
        assert!(h(Some("http://a:1"), "a:1"));
        assert!(h(Some("https://ctx.example.com"), "ctx.example.com"));
        assert!(!h(Some("http://evil.example"), "a:1"));
        assert!(!h(Some("http://a:2"), "a:1"));
        assert!(!h(Some("null"), "a:1"));
    }
}
