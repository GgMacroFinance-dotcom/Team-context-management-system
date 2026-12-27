//! 多人同时改一条时还没写进提交的改动（迁移 0011，`docs/editor.md` E5）：服务重启不丢。

/// 存着的一个房间。
#[derive(Debug, Clone, PartialEq)]
pub struct CollabRoom {
    pub item_id: String,
    /// 这份 Yjs 文档的代（重新播种以后换一个）。
    pub epoch: i64,
    /// 房间里的内容是从第几版开始改的。
    pub revision: i32,
    /// 最后写进去的标题、正文、标签、复核日期（JSON）。
    pub snapshot: serde_json::Value,
    /// 整份 Yjs 文档（update v1）。
    pub state: Vec<u8>,
}
