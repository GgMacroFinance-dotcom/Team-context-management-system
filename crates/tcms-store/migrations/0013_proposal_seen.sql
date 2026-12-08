-- 提议时 agent 手上有哪些条目（docs/spec.md 第 5 节，docs/ade-context.md C6）。服务在进程内存里记：
-- context_get 返回的 included（没带 seen 时）或 update.seen_next（带了时），之后 context_read 读过的（最多 50 条）；
-- context_propose 时抄进这一列。是系统看到的，不是 agent 说的，只给审核的人看。
-- 形如 {"conversation": 对话 id 或 null, "items": [{"id": ..., "revision": ..., "from": "context_get" 或 "context_read"}]}。
-- 服务重启以后没有记录的、人发起的晋升、加这一列以前的提议都是空的。
ALTER TABLE proposals ADD COLUMN seen jsonb;
