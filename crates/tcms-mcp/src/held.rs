//! agent 手上有哪些条目（`docs/spec.md` 第 5 节“提议时 agent 手上的”，`docs/ade-context.md` C6）。
//!
//! 服务在进程内存里记：`context_get` 带了 `seen` 的，记返回的 `seen_next`（这才是模型手上的：I.P. 按任务挑的部分
//! 一个对话里不换）；没带的，从头记这次的 `included`；之后 `context_read` 读过的也记上（最多 50 条）。
//! `context_propose` 时把这一份抄进提议：是系统看到的，不是 agent 说的。
//!
//! - 只记内存，不写库：stdio 是一个 agent 一个进程，HTTP 是一个服务，取包、读和提议在同一个进程里。重启以后没有记录。
//! - 按对话分开：调用方在 MCP 请求的 `_meta` 里写 `tcms/conversation`（I.P. 每个对话一个）。没写的按令牌记，
//!   一个令牌同时有几个对话时会记混，提议上标出来。键里总带着令牌，别的令牌写同一个对话 id 碰不到这一份。
//! - 有上限：最多记 [`MAX_CONVERSATIONS`] 个对话、一共 [`MAX_ENTRIES`] 项，超了丢最久没用的对话。

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::Mutex;

use tcms_pack::Seen;
use tcms_store::{HeldFrom, HeldItem};

/// MCP 请求 `_meta` 里放对话 id 的键。
pub const META_CONVERSATION: &str = "tcms/conversation";
/// 对话 id 最多留多少字，再长的截掉。
pub const MAX_CONVERSATION_CHARS: usize = 200;
/// 一个对话最多记多少条 `context_read` 读过的。
pub const MAX_READS: usize = 50;
/// 最多记多少个对话。
pub const MAX_CONVERSATIONS: usize = 10_000;
/// 所有对话一共最多记多少项（一项约 60 到 80 字节，满了约 30 到 40 MB）。
pub const MAX_ENTRIES: usize = 500_000;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Key {
    token: String,
    conversation: Option<String>,
}

#[derive(Debug)]
struct Held {
    /// 最近一次 `context_get` 记下的（`included` 或 `seen_next`）。
    pack: Vec<Seen>,
    /// 之后 `context_read` 读过的，先读的在前；同一个 id 只留最后一次。
    reads: VecDeque<Seen>,
    /// 最近一次用到的时刻（越大越近）。
    last: u64,
}

impl Held {
    fn entries(&self) -> usize {
        self.pack.len() + self.reads.len()
    }
}

#[derive(Debug, Default)]
struct Inner {
    map: HashMap<Key, Held>,
    clock: u64,
    entries: usize,
}

impl Inner {
    /// 拿到这个对话的那一份，没有就建一份空的；记下这次用到了。
    fn touch(&mut self, key: Key) -> &mut Held {
        self.clock += 1;
        let now = self.clock;
        let held = self.map.entry(key).or_insert_with(|| Held {
            pack: Vec::new(),
            reads: VecDeque::new(),
            last: 0,
        });
        held.last = now;
        held
    }

    /// 超了上限时丢最久没用的对话（刚用到的那个最新，只剩它时不丢）。
    fn evict(&mut self, max_conversations: usize, max_entries: usize) {
        while self.map.len() > 1
            && (self.map.len() > max_conversations || self.entries > max_entries)
        {
            let Some(oldest) = self
                .map
                .iter()
                .min_by_key(|(_, h)| h.last)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            if let Some(h) = self.map.remove(&oldest) {
                self.entries -= h.entries();
            }
        }
    }
}

/// 所有对话手上的条目。
#[derive(Debug)]
pub struct Holdings {
    inner: Mutex<Inner>,
    max_conversations: usize,
    max_entries: usize,
}

impl Default for Holdings {
    fn default() -> Self {
        Self::with_limits(MAX_CONVERSATIONS, MAX_ENTRIES)
    }
}

impl Holdings {
    /// 最多记 `max_conversations` 个对话、一共 `max_entries` 项（测试用小的上限）。
    pub fn with_limits(max_conversations: usize, max_entries: usize) -> Self {
        Self {
            inner: Mutex::default(),
            max_conversations,
            max_entries,
        }
    }

    /// `context_get` 以后：`fresh`（没带 `seen`）时从头记，读过的清掉；带了 `seen` 时换掉上次记的包，
    /// 读过的里面这次也有的去掉（`seen_next` 里的版本更新）。
    pub fn record_get(&self, token: &str, conversation: Option<&str>, items: &[Seen], fresh: bool) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let held = inner.touch(key(token, conversation));
        let before = held.entries();
        held.pack = items.to_vec();
        held.pack.sort_by(|a, b| a.id.cmp(&b.id));
        if fresh {
            held.reads.clear();
        } else {
            let pack = &held.pack;
            held.reads
                .retain(|r| pack.binary_search_by(|p| p.id.as_str().cmp(&r.id)).is_err());
        }
        let after = held.entries();
        inner.entries = inner.entries - before + after;
        inner.evict(self.max_conversations, self.max_entries);
    }

    /// `context_read` 读到了 `id` 的第 `revision` 版。
    pub fn record_read(&self, token: &str, conversation: Option<&str>, id: &str, revision: i32) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let held = inner.touch(key(token, conversation));
        let before = held.entries();
        held.reads.retain(|r| r.id != id);
        held.reads.push_back(Seen {
            id: id.to_owned(),
            revision,
        });
        while held.reads.len() > MAX_READS {
            held.reads.pop_front();
        }
        let after = held.entries();
        inner.entries = inner.entries - before + after;
        inner.evict(self.max_conversations, self.max_entries);
    }

    /// 这个对话现在手上的条目，按 id 排；读过的比包里的新。没有记录时是 `None`。
    pub fn snapshot(&self, token: &str, conversation: Option<&str>) -> Option<Vec<HeldItem>> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let held = inner.map.get(&key(token, conversation))?;
        let mut items: BTreeMap<&str, HeldItem> = BTreeMap::new();
        for (list, from) in [
            (held.pack.iter().collect::<Vec<_>>(), HeldFrom::Get),
            (held.reads.iter().collect(), HeldFrom::Read),
        ] {
            for s in list {
                items.insert(
                    &s.id,
                    HeldItem {
                        id: s.id.clone(),
                        revision: s.revision,
                        from,
                    },
                );
            }
        }
        Some(items.into_values().collect())
    }

    /// 记着几个对话、一共几项（测试、排查用）。
    pub fn size(&self) -> (usize, usize) {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        (inner.map.len(), inner.entries)
    }
}

fn key(token: &str, conversation: Option<&str>) -> Key {
    Key {
        token: token.to_owned(),
        conversation: conversation.map(ToOwned::to_owned),
    }
}

/// 从 `_meta` 里的值取对话 id：要是非空的字符串，前后空白去掉，最多 [`MAX_CONVERSATION_CHARS`] 字。
pub fn conversation_id(v: Option<&serde_json::Value>) -> Option<String> {
    let s = v?.as_str()?.trim();
    (!s.is_empty()).then(|| s.chars().take(MAX_CONVERSATION_CHARS).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seen(id: &str, revision: i32) -> Seen {
        Seen {
            id: id.to_owned(),
            revision,
        }
    }

    fn brief(items: &[HeldItem]) -> Vec<(&str, i32, HeldFrom)> {
        items
            .iter()
            .map(|h| (h.id.as_str(), h.revision, h.from))
            .collect()
    }

    #[test]
    fn get_then_read() {
        let h = Holdings::default();
        assert!(h.snapshot("tok_1", None).is_none());
        h.record_get("tok_1", Some("c1"), &[seen("b", 1), seen("a", 2)], true);
        h.record_read("tok_1", Some("c1"), "c", 3);
        // 读了旧版本：读的比包里的新（后发生的算数）。
        h.record_read("tok_1", Some("c1"), "a", 1);
        let s = h.snapshot("tok_1", Some("c1")).unwrap();
        assert_eq!(
            brief(&s),
            [
                ("a", 1, HeldFrom::Read),
                ("b", 1, HeldFrom::Get),
                ("c", 3, HeldFrom::Read)
            ]
        );
        // 带了 seen 的：换掉包，读过的里面包里也有的去掉，别的留着。
        h.record_get("tok_1", Some("c1"), &[seen("a", 2), seen("d", 1)], false);
        let s = h.snapshot("tok_1", Some("c1")).unwrap();
        assert_eq!(
            brief(&s),
            [
                ("a", 2, HeldFrom::Get),
                ("c", 3, HeldFrom::Read),
                ("d", 1, HeldFrom::Get)
            ]
        );
        assert_eq!(h.size(), (1, 3));
        // 没带 seen 的：从头记，读过的清掉。
        h.record_get("tok_1", Some("c1"), &[seen("e", 1)], true);
        assert_eq!(
            brief(&h.snapshot("tok_1", Some("c1")).unwrap()),
            [("e", 1, HeldFrom::Get)]
        );
        assert_eq!(h.size(), (1, 1));
    }

    #[test]
    fn conversations_and_tokens_are_separate() {
        let h = Holdings::default();
        h.record_get("tok_1", Some("c1"), &[seen("a", 1)], true);
        h.record_get("tok_1", Some("c2"), &[seen("b", 1)], true);
        h.record_read("tok_1", None, "c", 1);
        // 别的令牌写同一个对话 id 碰不到。
        h.record_get("tok_2", Some("c1"), &[seen("z", 9)], true);
        let ids = |t: &str, c: Option<&str>| -> Vec<String> {
            h.snapshot(t, c)
                .unwrap()
                .into_iter()
                .map(|i| i.id)
                .collect()
        };
        assert_eq!(ids("tok_1", Some("c1")), ["a"]);
        assert_eq!(ids("tok_1", Some("c2")), ["b"]);
        assert_eq!(ids("tok_1", None), ["c"]);
        assert_eq!(ids("tok_2", Some("c1")), ["z"]);
        assert!(h.snapshot("tok_2", None).is_none());
    }

    #[test]
    fn reads_are_capped() {
        let h = Holdings::default();
        for i in 0..MAX_READS + 5 {
            h.record_read("tok_1", None, &format!("r{i:03}"), 1);
        }
        // 再读一次最早还留着的那条：挪到最后，不会先被挤掉。
        h.record_read("tok_1", None, "r005", 2);
        h.record_read("tok_1", None, "new", 1);
        let s = h.snapshot("tok_1", None).unwrap();
        assert_eq!(s.len(), MAX_READS);
        let has = |id: &str| s.iter().any(|x| x.id == id);
        assert!(s.iter().any(|x| x.id == "r005" && x.revision == 2));
        assert!(has("new") && !has("r006") && !has("r000"));
        assert_eq!(h.size(), (1, MAX_READS));
    }

    #[test]
    fn oldest_conversations_are_dropped() {
        let h = Holdings::with_limits(3, 10);
        for c in ["c1", "c2", "c3"] {
            h.record_get("tok_1", Some(c), &[seen("a", 1)], true);
        }
        // c1 又用到了：最久没用的是 c2。
        h.record_read("tok_1", Some("c1"), "b", 1);
        h.record_get("tok_1", Some("c4"), &[seen("a", 1)], true);
        assert_eq!(h.size(), (3, 4));
        assert!(h.snapshot("tok_1", Some("c2")).is_none());
        assert!(h.snapshot("tok_1", Some("c1")).is_some());
        // 项数超了也丢最旧的：c3（1 项）、c1（2 项）丢掉以后 c4 和 c5 一共 1 + 9 项。
        let many: Vec<Seen> = (0..9).map(|i| seen(&format!("x{i}"), 1)).collect();
        h.record_get("tok_1", Some("c5"), &many, true);
        assert_eq!(h.size(), (2, 10));
        assert!(h.snapshot("tok_1", Some("c3")).is_none());
        assert!(h.snapshot("tok_1", Some("c1")).is_none());
        assert!(h.snapshot("tok_1", Some("c4")).is_some());
        // 只剩一个对话时，它自己超了也不丢。
        let h = Holdings::with_limits(1, 2);
        h.record_get("tok_1", None, &many, true);
        assert_eq!(h.size(), (1, 9));
    }

    #[test]
    fn conversation_from_meta() {
        use serde_json::json;
        assert_eq!(conversation_id(None), None);
        assert_eq!(conversation_id(Some(&json!(42))), None);
        assert_eq!(conversation_id(Some(&json!("  "))), None);
        assert_eq!(
            conversation_id(Some(&json!(" conv-1 "))).as_deref(),
            Some("conv-1")
        );
        let long = "对".repeat(MAX_CONVERSATION_CHARS + 10);
        assert_eq!(
            conversation_id(Some(&json!(long))).map(|c| c.chars().count()),
            Some(MAX_CONVERSATION_CHARS)
        );
    }
}
