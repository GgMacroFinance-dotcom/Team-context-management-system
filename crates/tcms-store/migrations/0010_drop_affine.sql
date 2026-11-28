-- 2026-11-28 维护者定不再和 AFFiNE 同步（以后自己做编辑器）：删掉 0007 到 0009 建的表。
-- 那三个迁移留着不删，已经跑过它们的库要按顺序接着跑到这里。
DROP TABLE IF EXISTS affine_comments, affine_conflicts, affine_items, affine_docs, affine_scopes CASCADE;
