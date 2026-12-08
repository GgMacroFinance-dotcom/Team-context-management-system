-- 整理提议（docs/spec.md 第 5 节“整理”，docs/ade-context.md 4.6）：一条提议管一个范围里的几步操作，
-- 只有合并（merge）和归档（archive），只动 memory 类的条目。步骤放在 ops 里：
-- [{"op": "merge", "keep": {id, revision, title}, "merge": [{id, revision, title}, ...]},
--  {"op": "archive", "id", "revision", "title", "reason": "stale" | "done" | "wrong"}]
-- 别的动作 ops 是空的。整理提议的 item_id、base_revision 是空的，title 是摘要，body 是空串，
-- content_hash 按步骤算，挡重复的唯一索引照用。
ALTER TABLE proposals ADD COLUMN ops jsonb;

ALTER TABLE proposals DROP CONSTRAINT proposals_action_check;
ALTER TABLE proposals ADD CONSTRAINT proposals_action_check
    CHECK (action IN ('create', 'update', 'supersede', 'archive', 'tidy'));

-- 整理提议一定有步骤，别的一定没有。
ALTER TABLE proposals ADD CONSTRAINT proposals_ops_check
    CHECK ((action = 'tidy') = (ops IS NOT NULL));
