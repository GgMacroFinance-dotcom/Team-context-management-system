-- SQLite 上的全部表（docs/architecture.md 5.1）。内容和 PostgreSQL 的迁移 0001 到 0013 走完以后一样，写法不同：
--   时间是 UTC 的 Unix 微秒（*_us）；日期是 YYYY-MM-DD 的文字；数组和 jsonb 是 JSON 文字。
--   没有行级安全：agent 的读在 src/sqlite/tokens.rs 里按范围过滤。
-- 以后改表加新的文件（0002_...），不改这个；版本号记在 PRAGMA user_version。

-- 条目索引。真相在上下文仓库（git）里，这里是从 git 建出来的。
CREATE TABLE items (
    id           TEXT PRIMARY KEY,
    scope        TEXT NOT NULL,
    kind         TEXT NOT NULL,
    authority    INTEGER NOT NULL,
    title        TEXT NOT NULL,
    body         TEXT NOT NULL,
    tags         TEXT NOT NULL DEFAULT '[]' CHECK (json_valid(tags)),
    owner        TEXT,
    review_by    TEXT,
    supersedes   TEXT,
    status       TEXT NOT NULL CHECK (status IN ('active', 'superseded', 'archived')),
    revision     INTEGER NOT NULL CHECK (revision >= 1),
    content_hash TEXT NOT NULL,
    path         TEXT NOT NULL,
    commit_id    TEXT NOT NULL,
    created_us   INTEGER NOT NULL,
    updated_us   INTEGER NOT NULL
) STRICT;
CREATE INDEX items_review_by ON items (review_by) WHERE review_by IS NOT NULL AND status = 'active';

-- 每个版本一行，snapshot 是当时整条的样子。
CREATE TABLE item_versions (
    item_id      TEXT NOT NULL,
    revision     INTEGER NOT NULL,
    commit_id    TEXT NOT NULL,
    content_hash TEXT NOT NULL,
    snapshot     TEXT NOT NULL CHECK (json_valid(snapshot)),
    created_us   INTEGER NOT NULL,
    PRIMARY KEY (item_id, revision)
) STRICT;

-- 变更序号。AUTOINCREMENT：删了最后一行也不会重用序号。
CREATE TABLE changes (
    seq       INTEGER PRIMARY KEY AUTOINCREMENT,
    item_id   TEXT NOT NULL,
    scope     TEXT NOT NULL,
    revision  INTEGER NOT NULL,
    change    TEXT NOT NULL CHECK (change IN ('created', 'updated', 'superseded', 'restored', 'archived')),
    commit_id TEXT NOT NULL,
    at_us     INTEGER NOT NULL
) STRICT;

-- 索引到了哪个提交。只有一行。
CREATE TABLE index_state (
    singleton  INTEGER PRIMARY KEY CHECK (singleton = 1),
    commit_id  TEXT NOT NULL,
    indexed_us INTEGER NOT NULL
) STRICT;

-- 令牌。只存哈希。进程内调用不用令牌，审核页（浏览器）还要。
CREATE TABLE tokens (
    id         TEXT PRIMARY KEY,
    kind       TEXT NOT NULL DEFAULT 'agent' CHECK (kind IN ('agent', 'reviewer')),
    name       TEXT NOT NULL,
    token_hash TEXT NOT NULL UNIQUE,
    role       TEXT,
    team       TEXT,
    projects   TEXT NOT NULL DEFAULT '[]' CHECK (json_valid(projects)),
    created_us INTEGER NOT NULL,
    expires_us INTEGER,
    revoked_us INTEGER,
    CHECK ((kind = 'agent') = (role IS NOT NULL))
) STRICT;

CREATE TABLE audit (
    seq    INTEGER PRIMARY KEY AUTOINCREMENT,
    at_us  INTEGER NOT NULL,
    actor  TEXT NOT NULL,
    action TEXT NOT NULL,
    target TEXT,
    detail TEXT NOT NULL DEFAULT '{}' CHECK (json_valid(detail))
) STRICT;

CREATE TABLE proposals (
    id             TEXT PRIMARY KEY,
    action         TEXT NOT NULL CHECK (action IN ('create', 'update', 'supersede', 'archive', 'tidy')),
    item_id        TEXT,
    base_revision  INTEGER,
    scope          TEXT NOT NULL,
    kind           TEXT NOT NULL,
    title          TEXT NOT NULL,
    body           TEXT NOT NULL,
    tags           TEXT NOT NULL DEFAULT '[]' CHECK (json_valid(tags)),
    review_by      TEXT,
    reason         TEXT NOT NULL,
    evidence       TEXT NOT NULL DEFAULT '[]' CHECK (json_valid(evidence)),
    conflicts      TEXT NOT NULL DEFAULT '[]' CHECK (json_valid(conflicts)),
    content_hash   TEXT NOT NULL,
    redacted       INTEGER NOT NULL DEFAULT 0,
    proposer_token TEXT NOT NULL,
    proposer_name  TEXT NOT NULL,
    proposer_role  TEXT NOT NULL,
    status         TEXT NOT NULL DEFAULT 'open' CHECK (status IN ('open', 'accepted', 'rejected')),
    created_us     INTEGER NOT NULL,
    decided_us     INTEGER,
    decided_by     TEXT,
    decision_note  TEXT,
    result_item    TEXT,
    result_commit  TEXT,
    ops            TEXT CHECK (ops IS NULL OR json_valid(ops)),
    seen           TEXT CHECK (seen IS NULL OR json_valid(seen)),
    CHECK ((action = 'tidy') = (ops IS NOT NULL))
) STRICT;
CREATE UNIQUE INDEX proposals_open_content ON proposals (content_hash) WHERE status = 'open';
CREATE INDEX proposals_open_by_token ON proposals (proposer_token) WHERE status = 'open';
CREATE INDEX proposals_by_status ON proposals (status, created_us);

-- 条目用了多少次，按天（UTC）、按岗位合计。只留最近 90 天。
CREATE TABLE item_uses (
    item_id TEXT NOT NULL,
    day     TEXT NOT NULL,
    role    TEXT NOT NULL,
    uses    INTEGER NOT NULL CHECK (uses > 0),
    PRIMARY KEY (item_id, day, role)
) STRICT;
CREATE INDEX item_uses_day ON item_uses (day);

-- 多人同时改一条时还没写进提交的改动。
CREATE TABLE collab_rooms (
    item_id    TEXT PRIMARY KEY,
    epoch      INTEGER NOT NULL,
    revision   INTEGER NOT NULL,
    snapshot   TEXT NOT NULL CHECK (json_valid(snapshot)),
    state      BLOB NOT NULL,
    updated_us INTEGER NOT NULL
) STRICT;
