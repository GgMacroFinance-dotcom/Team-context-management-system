# 技术路线

> 2026-11-22 写，按维护者当天定的路线。状态：第 1 步（索引）、第 2 步（检索、上下文包）、第 3 步（MCP 服务端）、第 4 步（提议和批准）有代码，后面几步只有设计。
> 讲“怎么做”；“做什么”（条目、范围、上下文包、提议、接口）见 [`spec.md`](spec.md)。

## 0. 已定的事（2026-11-22，维护者）

| 事 | 决定 |
| --- | --- |
| 真相放在哪里 | 以“git 里的 Markdown”为底（路线 B），拿数据库（路线 A）和 CRDT（路线 C）的长处补它的短处 |
| 语言 | Rust |
| 数据库 | 服务端（ToB）只用 PostgreSQL，兼容 Supabase，但不整套搬 Supabase。2026-12-26 维护者定：I.P. 的桌面版用 SQLite，一个文件，不另起数据库（5.1） |
| 和 I.P. 的关系 | 智能岗位服务器上，I.P. 和本系统共用同一个 PostgreSQL，各用各的 schema。I.P. 那边的改动在 I.P. 仓库做 |
| 部署 | 装在打包卖出的智能岗位云服务器上；客户的团队也可以自己改造、换部署方式 |
| 参考仓库 | `reference/` 里的 AFFiNE、Notion 等只看设计，代码重写 |

## 1. 总体

```text
              人                              agent（I.P. 员工、Claude Code、Codex……）
              │ 编辑器 / git push / 审核页            │ MCP（stdio、Streamable HTTP）
              ▼                                        ▼
        ┌──────────────────────── tcms 服务（一个 Rust 二进制）────────────────────────┐
        │  索引器：git 变了 → 解析改动的文件 → 更新索引                                 │
        │  编译器：身份 + 任务 + 预算 → 上下文包                                        │
        │  提交队列：人批准的提议 → 改文件 → 提交（唯一的写入方）                        │
        │  MCP 服务端、HTTP 接口、命令行                                                │
        └───────┬──────────────────────┬─────────────────────────────┬────────────────┘
                ▼                      ▼                             ▼
        上下文仓库（git）        PostgreSQL（schema tcms）        tantivy 索引目录
        定下来的条目，真相        提议、令牌和范围、变更序号、     全文检索，可随时从
                                  使用次数、审计、条目索引          git 重建
```

三样东西各管各的：

| | 放什么 | 坏了怎么办 |
| --- | --- | --- |
| 上下文仓库 | 人写的和人批准过的条目。历史、diff、回滚、blame 都靠它 | 它就是真相，要备份（推到客户自己的 git 远端） |
| PostgreSQL | git 不适合放的：待处理的提议、令牌、使用次数、变更序号、审计；外加从 git 建出来的条目索引 | 提议和审计要备份；条目索引可以从 git 重建 |
| tantivy | 全文检索索引 | 删掉，`tcms reindex` 重建 |

三条路线的长处各从哪里来：

| 长处 | 来自 | 在这里怎么拿到 |
| --- | --- | --- |
| 历史、审核、diff、agent 直接读文件 | B | 上下文仓库 |
| 并发、权限、查询、高频写入 | A | PostgreSQL：提议先进数据库，不是一条提议一个提交；权限用行级安全 |
| 实时推送变化 | A | PostgreSQL 的 LISTEN/NOTIFY，转成 MCP 的资源更新通知 |
| 多端实时协作 | C | 以后自己做编辑器时再定（第 8 节）；CRDT 不当真相 |

## 2. 上下文仓库的格式

```text
context/                    ← 一个普通的 git 仓库
├── teams.yaml              ← 团队、岗位、项目的定义，岗位属于哪个团队
├── org/                    ← 全公司
│   ├── 公司简介.md
│   └── 风格指南.md
├── team-research/          ← 团队
├── role-macro/             ← 岗位
├── project-q4-report/      ← 项目
└── assets/                 ← 编辑器里上传的图片、附件（不是范围，不进索引，第 3 节）
```

- 第一层目录就是范围：`org`、`team-<名字>`、`role-<名字>`、`project-<名字>`。
- 文件开头的 YAML 写这个文件里条目的默认值：`kind`、`tags`、`owner`、`review_by`。
- 每个二级标题（`## `）是一条。标题下面第一行是一个注释，写 id 和这一条自己的属性：

  ```markdown
  ## 大客户周报用什么格式
  <!-- ctx id=ctx_01JDX4M6Q8 kind=procedure review_by=2027-03-31 -->

  正文……
  ```

- 文件里没有二级标题时，整个文件是一条，标题取一级标题，没有一级标题就用文件名。
- 注释里的值有空格时加双引号：`tags="周报, 客户"`。注释里的属性覆盖文件开头的默认值。都没写 `kind` 的按 `reference`（资料）处理，并提醒。
- 代码块、引用、列表里的 `## ` 不算标题（用 comrak 解析）。不在任何二级标题下面的内容不进索引，会提醒。
- 人新写的标题没有 id。推到远端的，服务拉下来时补上（下面第 3 节“远端”）；在服务器上直接提交的、没配远端的，`tcms assign-ids` 给整个仓库里没有 id 的分配一个，做成一个“补 id”的提交。只插入 id，文件其余部分逐字节不变。没有 id 的条目不进索引，会提醒。人改标题不影响 id。
- 两个地方用了同一个 id 时，先进索引的那条留着，另一条不进索引，并提醒。
- `teams.yaml` 里没定义的范围目录照样索引，但会提醒。
- 解析出问题时只跳过那个文件或那一条，不让整次索引失败。
- 删掉一个标题等于归档那一条。取代用 `supersedes=ctx_xxx`。
- 版本号（`revision`）由索引器维护：一条的内容哈希变了就加一，同时记下是哪个提交，所以 `context_read(id, revision)` 能取回旧版本。

## 3. 写入

**agent 提议**：`context_propose` → PostgreSQL 的 `proposals` 表，状态 `open`。不动 git。提议 id 是 `prop_` 加 ULID。检查、脱敏、找矛盾、挡乱提见 `spec.md` 第 5 节（`crates/tcms-write/src/propose.rs`）。每个令牌没处理的提议数在一个事务里数（先锁住那个令牌的行），重复的内容靠 `content_hash` 上只管 `open` 的唯一索引挡。

**提议时 agent 手上的**（`crates/tcms-mcp/src/held.rs`，2026-12-08，规则见 `spec.md` 第 5 节）：服务在内存里按（令牌，对话 id）记一份：最近一次 `context_get` 记下的（没带 `seen` 的 `included`，带了的 `seen_next`）和之后 `context_read` 读过的（最多 50 条）。对话 id 从请求的 `_meta` 里取（rmcp 把参数里的 `_meta` 挪到 `RequestContext.meta`，stdio 和 HTTP 都一样；HTTP 每个请求一个新的处理者，这一份放在共用的 `Live` 里）。一个互斥锁里改一个 `HashMap`，每次 `context_get` 多一次按包的大小复制；最多 1 万个对话、一共 50 万项（满了约 30 到 40 MB），超了丢最久没用的对话（找最旧的要扫一遍，只在满了以后新来对话时做）。`context_propose` 时取一份快照，和提议一起写进 `proposals.seen`；审核页和 `tcms proposals <id>` 按目标条目和相近条目取现在的版本对照（`tcms_write::held_view`）。不写库，重启以后没有。

**人批准**：审核页或 `tcms accept <id>` → 进提交队列 → 先从远端拉（配了远端的话）→ 改文件、提交 → 推送（配了远端的话，见下面“远端”）。提交信息带上：

```text
修改：宏观数据从哪里取

<提议的理由>

Proposal: prop_01JDX5...
Proposed-by: I.P. 宏观 (tok_01JDX4...)
Accepted-by: <审核的人>
```

批准一条的步骤（`crates/tcms-write/src/accept.rs`）：

1. 排队：先拿进程里的锁（没拿到之前不占数据库连接），再在一个事务里拿 `pg_advisory_xact_lock`（键是 `tcms_commit:` 加 schema 名，别的进程也排在这里），锁住这条提议的行，确认还是 `open`。配了远端时接着从远端拉（快进或合并）；合并不了就停在这里。
2. 把索引带到 HEAD（人可能直接改过仓库），后面的比对都照着 HEAD。
3. 认一认是不是已经写进去了（做到一半断过）：新建、取代看提议 id 对应的条目在不在；修改看条目是不是已经是提议的样子；归档看是不是已经归档。是的话只记下接受。
4. 目标要还是生效的；版本号比 `base_revision` 新时停下来（`spec.md` 第 5 节），除非写明看过现在的版本。
5. 改文件（`crates/tcms-core/src/edit.rs`）：替换、插在某条后面、追加到文件末尾、删掉一条。只动那一条的文字，文件里别的字节原样不动（保留 BOM 和 CRLF）；改完重新解析一遍，核对别的条目没变、改的那条读回来和要写的一样，不一样就不写。文件里只剩前言、一级标题和空行时整个文件删掉。
6. 提交：要求 HEAD 还是第 2 步看到的那个、工作区是干净的（`ContextRepo::commit_on`），不然不提交、报错。
7. 增量索引（服务收到通知后换上），记下接受、写成的条目和提交，记进审计，事务提交，放掉锁。
8. 配了远端时推上去。推不上去只记在结果里，接受已经记下了。

任何一步出错，事务回滚，提议还是 `open`。拒绝也走同一个队列，只改状态、记审计，不动 git。

审核页上的接受、改单条交给服务里一个专门的写入线程（`crates/tcms-review/src/writer.rs`）：gix 的仓库对象不能跨线程共享，批准的那段异步代码不能放进 axum 的多线程运行时，所以这个线程自己跑一个单线程运行时，一件一件做，每件重新打开上下文仓库；用的数据库连接池另开（最多 3 个连接），和读的请求分开。拒绝只动数据库，直接在请求里做。

**晋升**（`crates/tcms-write/src/promote.rs`，规则见 `spec.md` 第 5 节）：人在审核页或 `tcms promote` 发起，做成一条 `supersede` 提议，范围换成更大的那个，标题、正文、类型、标签、复核日期照抄当时的条目，`base_revision` 记当时的版本号，相近的条目按新范围找；存提议、查重复、挡乱提和 agent 的提议走同一段代码（`propose::save`）。提议人是发起的人，`proposer_role` 空着；审核页上发起时 `proposer_token` 是审核的人的令牌 id，命令行是 `cli`。岗位属于哪个团队从索引到的那个提交里的 `teams.yaml` 查（审核页每次打开条目时只读地打开上下文仓库读一次）。批准走的是普通的取代：新条目写进新范围的默认文件，原来那条变成被取代。

**系统找晋升候选**（`crates/tcms-write/src/candidates.rs`，2026-11-24）：在内存里那份条目（`Corpus`）上算，不查数据库。岗位和岗位比，团队、项目和团队、项目比；同一类型，相近的算法和找相近的条目一样（`conflicts.rs` 的 `score`：标题共有的词数 / 词少的那边的词数，和标签的交集 / 并集，取大的，到 50 算相近）。两两比 1 万条要比约 5 千万对，所以先按（类型，标题的词或标签）建倒排，对每一条只走它的词和标签的倒排，边走边数和别的条目共有几个词、几个标签，只算至少有一个相同的。相近的用并查集连成一组，至少跨两个范围才算。要提到的范围：都是岗位、又都在 `teams.yaml` 的同一个团队里时是那个团队，别的都是全公司；那个范围里已经有和组里某一条相近的条目时不建议。结果按跨几个范围、几条排，同样的条目结果一样。审核页每次打开“可以晋升的”算一次（1 万条约 55 到 65 毫秒，第 10 节），不缓存。

**用得多的晋升候选**（同一个文件的 `used_candidates`，2026-11-24）：`context_get` 按任务挑中、放了全文的条目（固定前缀里的不算）、更新说明里给了全文的条目（2026-12-08），和 `context_read` 读的条目，按（条目 id，岗位）在服务内存里加一（`Live::record_uses`，一个互斥锁里改一个 `HashMap`）。跟着变更的那个循环每次醒来（收到变更通知或者每 30 秒）把攒着的写进 `item_uses`（`Store::add_uses`：一条 `INSERT ... SELECT FROM unnest` 按今天加上去，同一个事务里删掉 90 天以前的），`tcms serve` 退出时再写一次；写不进去时放回内存，下次再写。服务被强行杀掉时丢最多约 30 秒的计数，只影响建议。找候选时按最近 30 天汇总（`Store::recent_uses`：次数、几天、哪些岗位），用了 20 次以上、在 5 天以上用过的，去掉全公司的、已经不生效的、已经在相近的组里的，要提到的范围用同一个 `target` 算，那里已经有相近的条目（`find_conflicts`）时不列。用得多的在前。

**整理提议**（`crates/tcms-write/src/tidy.rs`，规则见 `spec.md` 第 5 节“整理”，2026-12-08）：一条提议管一个范围里几步合并、归档，只动 `memory`。步骤存在 `proposals.ops`（JSON 数组，迁移 `0012_tidy.sql`）：`{"op": "merge", "keep": {id, revision, title}, "merge": [...]}`、`{"op": "archive", "id", "revision", "title", "reason": "stale"|"done"|"wrong"}`。发起（`propose_tidy`）在内存里那份条目（`Corpus`）上查：每一条要是生效的 `memory`、在这个范围里、只出现一次，归档的条数不超过这个范围记忆数的五分之一（向上取整，至少 1），最多 50 步；存提议、查重复、挡乱提走 `propose::save_row`，和晋升一样提议人是人（`proposer_role` 空着，命令行 `cli`、审核页是审核的人的令牌 id）。`content_hash` 按（`tidy`，范围，步骤）算，挡重复的唯一索引照用。找候选（`candidates.rs` 的 `tidy_candidates`）只拿 `memory`，倒排的键多一个范围，只在同一个范围里比，相近的算法（`score`、`similar`）和并查集和找晋升候选一样；每组建议留 `updated_ms` 最大的那条。

批准一条整理提议（`accept` 拿到锁、确认还是 `open` 以后交给 `tidy::accept_tidy`）：

1. 排队、配了远端时先拉、把索引带到 HEAD，和批准一条一样（同一把进程锁、同一个 advisory lock）。整理提议不收 `--title`、`--body-file`、`--file`、`--over`；`--skip` 的步数要在范围里。
2. 一次查出步骤里所有条目现在的样子（`Store::get_items`，`id = ANY($1)`）。
3. 认一认是不是做过了：要归档的条目里有不生效的，就从 HEAD 往回找提交信息里有 `\nProposal: <这条提议的 id>\n` 的提交（`ContextRepo::find_message`，最多看 1000 个）。找到了就是做到一半断过：不写，记下接受（提交是找到的那个），每步按要归档的条目是不是都已经归档算做没做。
4. 逐步查：人去掉的跳过；每一条要还在、是生效的、版本号和提议时一样、还在这个范围、还是 `memory`，前面做了的步骤没写到它；第一条对不上的就是这一步跳过的原因。一步都做不了时停下（`Invalid`），提议还是 `open`。
5. 能做的步骤按文件分开，同一个文件里按步骤的先后连着 `Edit::Remove`（每删一条都重新解析核对，和批准一条一样；最后一条删完文件就删掉）。
6. 一次提交（`commit_on`，HEAD 要没变、工作区要干净），提交信息：

   ```text
   整理 role:macro 的记忆：合并 1 组、归档 1 条

   <提议的理由>

   合并：ctx_B「…」、ctx_C「…」并进 ctx_A「…」
   跳过第 2 步（归档（过时）：ctx_D「…」）：ctx_D 提议时是第 1 版，现在是第 2 版（提议之后被人改过）
   归档（做完了）：ctx_E「…」

   Proposal: prop_01JDX5...
   Proposed-by: 王审核 (cli)
   Accepted-by: <审核的人>
   ```

   第一行写实际做了什么（跳过的不算）。
7. 增量索引；记下接受（`Decision::accept_tidy`：`result_commit` 是这个提交，`result_item` 空着），审计 `proposal.accept` 的详情里带摘要（每一步做没做、为什么跳过、改了哪些文件）；事务提交，放掉锁；配了远端时推。

撤销就是 `git revert` 那个提交：被删的标题回来，索引器看到库里是 `archived` 的条目又出现了，记 `restored`，版本号加一。

`tcms proposals <id>` 和审核页的整理提议页照现在的索引把第 4 步算一遍（`tidy_preview`，不排队、不拉远端），打开时就标出哪几步会跳过；真正批准时以排进队以后、带到 HEAD 的那一刻为准。

**人在审核页改单条**（`crates/tcms-write/src/edit_item.rs`）：和批准排同一个队（同一把进程锁和 advisory lock），索引带到 HEAD，条目要还是生效的、版本号要和打开页面时一样，然后像批准“修改”一样只替换那一条的文字（元数据里没改的字段原样保留，比如 `owner`），提交，增量索引，记审计 `item.edit`。提交信息：

```text
人改：PMI 的口径

Item: ctx_01JDX4M6Q8...
Edited-by: 王审核（tok_01JDX4...）
```

**人在编辑器里整页保存**（`crates/tcms-write/src/save_file.rs`，`docs/editor.md` E2）：一次请求给出保存后文件里的全部条目（按先后排）和要归档的条目。和改单条一样排队、带到 HEAD；每一条都要带打开时的版本号，有一条落后了就整页停下（`stale`，回答里带 `item`）；文件里现在的每一条都要写到，多出打开时没有的条目（别人刚加的）也停下（`file_changed`），不会因为没写到就当成归档。文件用 `tcms_core::edit::rewrite` 重写：第一条之前的东西和没改的条目逐字节不动、只挪位置，改了的和新加的照规范写法写；文件里有没 id 的条目、条目之间有不属于任何一条的内容时不写。新加的条目在这里拿到 id，类型不给时用文件开头的默认值。只挪位置不算改内容，版本号不变。记审计 `file.edit`（目标是文件路径）。提交信息：

```text
人改整页：role-macro/口径.md（加 1 条，归档 1 条，排顺序）

Added: ctx_01JDX4M6Q8...
Archived: ctx_01JDX4M6Q8...
File: role-macro/口径.md
Edited-by: 王审核（tok_01JDX4...）
```

**人在编辑器里传图片、附件**（`crates/tcms-write/src/asset.rs`，`docs/editor.md` E3）：`POST /api/assets?name=<文件名>`，请求体就是文件。放进上下文仓库根目录的 `assets/`，名字是内容 SHA-256 的前 12 位加整理过的原名（字母、中文、数字、`.`、`-`、`_` 留着，别的换成 `-`，最多 80 个字），比如 `assets/3f2a9c01b7de-季度报告.pdf`，放进 Markdown 链接不用转义。同样的内容、同样的名字已经有了就不提交，直接回那个路径。大小上限默认 5 MB（`tcms serve --max-asset-mb`，环境变量 `TCMS_MAX_ASSET_MB`，1 到 100），超了回 413；空文件不要。扩展名是 png、jpg、jpeg、gif、webp 的要真是这种图片（看开头几个字节），不然回 400；别的文件（包括 svg）都算附件。和改单条排同一个队：配了远端时先拉，提交，索引跟到新提交（条目没变），推。记审计 `asset.add`（目标是路径）。提交信息：

```text
人传附件：季度报告.pdf

Asset: assets/3f2a9c01b7de-季度报告.pdf
Bytes: 182044
Uploaded-by: 王审核（tok_01JDX4...）
```

上传只是把文件放进仓库，正文里引用它要等人保存那一条（正文里写相对条目文件的路径，`../assets/…`，在 GitHub 上看 Markdown 也找得到）。没人引用的附件不会自动删。`GET /api/assets/{名字}` 从 HEAD 里顺着路径读出来（`ContextRepo::read_file`，不走整棵树），也要审核的人的令牌：图片照类型回，别的回 `application/octet-stream` 加 `Content-Disposition: attachment`（名字去掉哈希）；名字里有内容的哈希，同一个名字内容不变，`Cache-Control: private, max-age=31536000, immutable`。只认 `assets/` 下面一层的名字，`..`、点开头的不认。`assets/` 不是范围，索引器、检索、MCP 都不读这里；agent 看到的正文里只有链接。

索引到新提交时都发变更通知，没有变更（只挪了位置）也发；服务看变更序号和索引到的提交，有一样变了就重建，这样 `files/{path}` 读的总是最新的提交。

**人直接改**：在服务器上改、或者推到远端。推到远端的，服务定时、或者收到远端的推送通知（webhook）时拉下来（下面“远端”），新标题补上 id，重建改动部分的索引；在服务器上直接改的，提交以后运行 `tcms reindex` 或重启服务。本地文件监听（notify）还没做。

**只有一个写入方**：一个 schema 同一时间只处理一条提议（上面第 1 步），所以命令行和服务同时批准也不会丢提交（测试里 4 个进程、每个进程同时批准 3 条，12 个提交都在 HEAD 的历史上；去掉锁时测试会失败；整理提议和 5 条新建分在 3 个进程里同时批准，6 个提交也都在，`crates/tcms-write/tests/tidy.rs`）。提交前先拉远端；git 合并不了时，这条提议还是待审核，等人合并，不强推。

**远端**（`crates/tcms-git/src/remote.rs`、`crates/tcms-write/src/sync.rs`，规则见 `spec.md` 6.5）：

- 调 git 命令行，不用 gix：gix 0.90 没有推送，三方合并也要自己拼。只有配了 `TCMS_REMOTE` 时才用到 git 命令行，容器镜像里有 git 和 ssh 客户端。
- 拉：`git fetch <远端> +refs/heads/<分支>`，取到 `FETCH_HEAD`。取不到时用 `git ls-remote --exit-code` 分辨“远端还没有这个分支”（退出码 2，第一次推之前）和别的错，不靠 git 输出的语言。然后比较本地 HEAD 和远端：一样、本地领先（远端是本地的祖先）就不动；本地落后或还没有提交就 `git merge --ff-only`；两边都有新提交就 `git merge --no-ff`，提交者用这次写入的人，有冲突就记下冲突的文件、`git merge --abort`，把本地 HEAD 强推到远端的旁支 `tcms/<分支>-unmerged`（只有 tcms 写它；主分支从不强推），返回“合并不了”。容器里没有编辑器、人也不一定能上服务器，所以让人在自己的克隆里合并这个旁支，推回主分支，服务器下次拉的时候就是快进。被跟踪的文件有没提交的改动时不拉。
- 推：`git push --porcelain <远端> <提交>:refs/heads/<分支>`，推具体的提交而不是 `HEAD`，从 `--porcelain` 的输出分辨推上去了、本来就是最新的、被拒（`[rejected]`）和别的错（比如受保护的分支）。
- 凭据：设了 `TCMS_GIT_TOKEN` 时，每条命令前面加 `-c credential.helper=`（清掉别处配的）和一个 shell 写的凭据助手，git 运行它时才从环境变量展开令牌，所以令牌不在 tcms 传给 git 的参数里，也不写进仓库配置。ssh 远端没设 `GIT_SSH_COMMAND` 时用 `ssh -o BatchMode=yes`，等不到密钥或主机确认就失败。
- 每条命令都带 `-c safe.directory=<仓库>`、`-c core.hooksPath=/dev/null`、`-c commit.gpgSign=false`、`-c protocol.ext.allow=never`，环境里设 `GIT_TERMINAL_PROMPT=0`、去掉 `GIT_DIR` 这类变量。网络命令 120 秒、本地命令 60 秒没做完就停下（进程跟着结束）。
- 补 id（`crates/tcms-write/src/ids.rs`）：拉完 HEAD 变了（快进或合并），先记下拉之前的 HEAD，看从它到新 HEAD 新增、改过哪些文件，只给这些文件里没有 id 的条目补 id，照着新 HEAD 做成一个提交（`补 id：远端新来的 N 条`，提交者和这次合并一样），再往下走：同步时接着更新索引、推；批准、改单条时接着照常改、提交，两个提交一起推上去。只扫拉下来的文件，不每次扫整个仓库：一次同步多花的只是比较两个提交的文件列表（拉下来新提交时才做）。补不成（比如工作区不干净）只记在结果的错里，这些条目留给 `tcms assign-ids`。人的克隆里要 `git pull` 一下才有这些 id；拉之前人又改了同一个标题下面那一行，就是一次普通的合并冲突（上面“合并不了”）。
- 拉完 HEAD 变了也不用重开仓库：gix 每次从磁盘读引用，找不到的对象会重新扫一遍包目录（测试里拉之前打开的仓库对象，拉完照样能读、能提交）。
- 服务里的定时同步交给审核页的那个写入线程（上面），和批准、改单条排同一个队；只在拉到新提交、推上去了、或者出错的情况变了时写日志。
- 推送通知（`crates/tcms-review/src/hooks.rs`，2026-11-24）：`POST /hooks/push` 核对签名（HMAC-SHA256 用 `hmac`、`sha2`，比较是常数时间的；GitLab 的令牌比两边的 SHA-256），对了就叫醒同步循环（`Writer::spawn_sync_loop`，一个 `tokio::sync::Notify`），马上回 202。同步循环等定时的那一下或者推送通知，哪个先到做哪个；同步做的时候又来的通知只留一个，所以连着推几次最多再同步一次。不解析请求体，签名对了就同步：同步只管配好的那个分支，多同步一次只是多一次 `git fetch`。请求体最多 8 MB（GitHub 的推送通知最多 25 MB，多数几 KB），更大的回 413，等定时同步。这个地址不查 `Host`（靠签名认人，也不回数据），反向代理可以只把它放出去。本机裸仓库、debug 构建试了两次：从调 webhook 到审核页查得到新条目 0.1 秒和 0.7 秒（拉、索引、换上新的检索索引）。

**条目在提议之后被人改过**（`base_revision` 落后）：和 `spec.md` 第 5 节一样，要人看过合并结果再接受。

## 4. 读取

**建索引**：每来一个新提交，用 gix 算出改动的文件，只重新解析这些文件，更新 PostgreSQL 的 `items` 表和 tantivy，每改一条在 `changes` 表记一行（全局递增序号），然后 `NOTIFY tcms_changes`。

**取一份条目**：在一个只读的可重复读事务里，从 PostgreSQL 取出全部 `active` 条目、当时最大的 `changes` 序号和索引到的提交，三样对得上（`Store::snapshot`）。在这份条目上建 tantivy 索引（第 6 节）。`tcms get` 每次现取现建。

**服务里的那一份**（`crates/tcms-mcp/src/live.rs`）：`tcms serve` 常驻一份条目和检索索引。收到 `NOTIFY tcms_changes`、或者每 30 秒，查一次最大的变更序号，和手上这份不一样就整份重取重建，建好再换上；换的时候请求继续用旧的，不等。通知断了会重新订阅，断线期间漏的由定时检查补上。MCP 那边不写条目；条目的变化经过 `tcms reindex`、批准提议或在审核页改单条，这几条路写完都更新 PostgreSQL 里的索引并发通知，服务照上面的办法换上。同一个循环每次醒来也把 agent 用到了哪些条目写进 `item_uses`（第 3 节“用得多的晋升候选”）。

取条目和建索引放在一个专门的线程里（自己的单线程 tokio 运行时、自己的一个数据库连接），tantivy 也在这个线程里直接写成一个段，不起它的后台线程。这样每一份条目和索引的内存都从同一处分配，放掉以后下一次重建接着用。一开始放在 tokio 的工作线程和 tantivy 自己的线程里，glibc 每个线程一块内存区，1 万条换 5 次索引物理内存从约 80 MB 涨到约 220 MB，换 7 次约 240 MB，还在涨；改了以后换 5 次约 85 到 96 MB，稳住了（第 10 节）。

**`context_get`**（`crates/tcms-pack`）：

1. 在内存里按调用者可见的范围过滤。这一步不查数据库，行级安全（第 5 节）管不到，靠这里的过滤和测试。
2. 固定前缀照 `spec.md` 4.2 拼。
3. 剩下的用 tantivy 按任务描述打分，同分按地位、更新时间、id 排，装到预算为止，装不下的进目录。
4. 输出里带 `cursor`（取条目时的 `changes` 序号）。
5. 带了 `seen` 时在同一份条目上算更新说明（`crates/tcms-pack/src/update.rs`，2026-12-08，规则见 `spec.md` 4.4）：`seen` 按 id 排、去重，每项在按 id 排好的条目里二分查找；不在生效条目里的，走一遍条目看谁的 `supersedes` 指向它们。不查库；2000 项的开销见第 10 节。
6. 带了 `seen_proposals` 时 `context_get` 查一次库（2026-12-09，`ade-context.md` C3b）：按主键查这几条提议，只查这个令牌自己提的（`Store::own_proposals`，`WHERE id = ANY($1) AND proposer_token = $2`，不取正文），在取内存里那一份条目之前查；编完包再把处理过的加进更新说明（`crates/tcms-pack/src/proposals.rs`，写成的条目的版本号在内存里那一份上查）。所以 `tools.rs` 里的 `get` 改成了异步函数，但不带 `seen_proposals` 时不查库，和以前一样可重现。提议表不加列、不加迁移：调用方拿着提议 id，处理过的说一次就从 `proposals_next` 里去掉，用不着处理序号。开销见第 10 节。

**`context_changes`**：按序号查 `changes` 表，和两个提交之间的 git diff 等价，但能按范围过滤，也不用 agent 懂 git。

**订阅**：MCP 支持资源订阅。以后 agent 订阅 `ctx://changes`，服务收到 `NOTIFY` 后给订阅了相关范围的会话发更新通知。第 3 步没做：HTTP 那头是无状态的（不发会话 id），agent 用 `context_changes` 按 cursor 问。

## 5. PostgreSQL

- **版本**：PostgreSQL 15 及以上，打包服务器上用 17。第一版不要求任何扩展。
- **和 I.P. 怎么分**（2026-11-22 和 I.P. 改 PostgreSQL 的线程对过）：同一个库 `ip`；本系统用 schema `tcms`、登录角色 `tcms_app`，I.P. 用 schema `ip`、角色 `ip_app`；各自只拥有自己的 schema，对另一边没有任何权限，跨系统只走 MCP，不做跨 schema 的 SQL。打包服务器的 compose 只起一个 `postgres:17` 容器，初始化脚本建两个角色和两个 schema，密码走环境变量。`tcms_app` 没有在库里建 schema 的权限，所以连接时先查 schema 在不在，已经有了就不再 `CREATE SCHEMA`（`IF NOT EXISTS` 也会先查这个权限，2026-11-23 在 Docker 里试部署时发现）。
- **迁移记录和锁**：`tcms_app` 的 `search_path` 是 `tcms`，sqlx 的迁移记录表落在 `tcms._sqlx_migrations`。sqlx 迁移时的 advisory lock 键按库名算，I.P. 用自己的固定键，避开它。
- **通知频道**：LISTEN/NOTIFY 的频道是库级的，本系统的频道一律以 `tcms_` 开头（`tcms_changes`；`tcms_proposals`，提议建了、批准了、拒绝了，内容是 schema 名，2026-11-25 加的，原来给和 AFFiNE 同步用，2026-11-28 删了同步以后没有人订阅，留着给以后的编辑器），I.P. 用 `ip_` 开头。
- **表**（`spec.md` 3.4 的四张表改成下面这样，条目本身的历史交给 git）：

  | 表 | 内容 |
  | --- | --- |
  | `items` | 条目索引：id、范围、类型、地位、标题、正文、属性、状态、版本号、所在文件、最后的提交 |
  | `item_versions` | 版本号对应的提交和内容哈希 |
  | `proposals` | 提议 id（`prop_` 加 ULID）、动作、目标条目和当时的版本号、范围、类型、标题、正文、标签、复核日期、理由、证据、找到的矛盾（JSON）、内容哈希（`open` 的唯一）、抹了几处、提议的令牌和名字和岗位、状态（`open`、`accepted`、`rejected`）、提的时间、处理的时间和人和备注、写成的条目和提交；整理提议（`action` 是 `tidy`）的步骤在 `ops`（JSON，别的动作是空的，约束保证，2026-12-08，迁移 `0012_tidy.sql`）；提议时 agent 手上的条目 `seen`（JSON，可空：对话 id 和一串 id、版本号、从哪来的，服务在内存里记的；2026-12-08，迁移 `0013_proposal_seen.sql`，以前的提议为空） |
  | `changes` | 全局递增序号、条目 id、范围、版本号、提交、时间 |
  | `tokens` | 令牌 id（`tok_` 加 ULID）、种类（`agent` 或 `reviewer`）、名字、令牌的 SHA-256、岗位（只有 `agent` 有，约束保证）、团队、能声明的项目（`*` 是任何项目）、发的时间、过期时间、吊销时间。两种令牌互不通用：核对 MCP 的令牌只认 `agent`，审核页只认 `reviewer` |
  | `item_uses` | 条目被 agent 用了几次：条目 id、日期（UTC）、岗位、次数，一天一个岗位一行（2026-11-24，迁移 `0006_item_uses.sql`）。找用得多的晋升候选用（第 3 节），只留 90 天 |
  | `collab_rooms` | 多人同时改一条时还没写进提交的改动：条目 id、文档的代、从第几版开始改的、最后写进去的标题正文标签复核日期、整份 Yjs 文档（2026-11-29，迁移 `0011_collab_rooms.sql`）。平时是空的，见 `docs/editor.md` E5 |
  | `affine_*`（已删） | 和 AFFiNE 同步用的五张表（迁移 `0007` 到 `0009`，2026-11-24 到 11-26），2026-11-28 不再接 AFFiNE，迁移 `0010_drop_affine.sql` 删掉。前三个迁移留着，已经跑过的库按顺序接着跑 |
  | `audit` | 谁在什么时候做了什么（提议、批准、拒绝、令牌增删）。第 3 步记发令牌和吊销，第 4 步加提议、接受、拒绝，第 5 步加人在审核页改单条（`item.edit`），编辑器加整页保存（`file.edit`）、传附件（`asset.add`）。和 AFFiNE 同步时记过的 `affine.*`（2026-11-24 到 11-28）留在已有的库里，不再新记 |

- **行级安全**（2026-11-24 做了，迁移 `0005_row_security.sql`）：agent 经 MCP 查数据库的读（`context_read` 读现在这一版和旧版本，`context_changes` 查变更）都在一个只读、可重复读的事务里，开头用 `set_config(..., true)` 写上令牌能看的范围：`tcms.scopes` 是数组写法（比如 `{org,team:research,role:macro,project:q4}`），`tcms.all_projects` 是 `on` 或 `off`（令牌的项目是 `*` 时为 `on`）。只在这个事务里有效，连接放回池子以后不带到下一次。`items`、`item_versions`（按快照里那个版本当时的范围）、`changes` 上各有一条策略 `reach`，调函数 `visible_scope(scope)`：写了 `tcms.scopes` 就只放行这些范围（空数组什么都看不到），没写就不拦。没写的是服务自己的读写：建索引、取条目建检索索引、审核页、命令行，这些要看全部。
  - 是兜底：服务本身照样过滤。`context_changes` 的 SQL 里带范围条件；`context_read` 在 Rust 里再查一遍现在这一版和要的那个版本的范围，两个都要看得到（现在看不到的条目，旧版本当时看得到也不给）。`context_changes` 的 cursor 在写上范围之前取，是全部变更里最大的序号，和账号受不受行级安全管无关；变更带的标题是条目现在的标题，条目现在的范围看不到时不带。
  - 表的主人（服务的账号）也要受管，所以三张表都 `FORCE ROW LEVEL SECURITY`。超级用户和带 `BYPASSRLS` 的账号不受行级安全管，`tcms serve` 启动时查到会提醒一句，只剩服务本身的过滤。I.P. 的打包服务器和本仓库单独部署的 `deploy/docker-compose.yml`（2026-11-24 起，初始化脚本 `deploy/postgres-init/01-tcms-app.sh`）里，tcms 都用普通账号 `tcms_app` 连，它拥有 schema `tcms`，起作用；PostgreSQL 镜像建的超级用户只拿来管库、备份。老的数据卷怎么转见 `docs/deploy-docker.md`。Supabase 的 `postgres` 账号带 `BYPASSRLS`，要起作用得另建普通账号。
  - 管不到的：`context_get`、`context_search` 在服务内存里的那一份条目上过滤，不查数据库（上面第 4 节）；`context_propose` 找矛盾也用内存里的那一份；提议、令牌、用量、审计这几张表没加策略（agent 读不到这些表的内容，只写自己的提议）。
  - 测试（`crates/tcms-store/tests/row_security.rs`）建一个普通账号，只拥有自己的 schema，像部署时一样连：store 这里读单条不写范围条件，越权的是数据库拦下的；直接写不带条件的 SQL，写上范围以后三张表都只出来这些范围的行，同一个连接的下一个事务不受影响；写上范围以后看不到的行也改不了。整套测试用普通账号也跑过（本地）。CI 用的是超级用户，其他测试里行级安全不起作用，测的是服务自己的过滤。
- **迁移**：sqlx 的迁移文件（`crates/tcms-store/migrations/`），连接时自动跑。第一版用运行时查询（`sqlx::query`），每条 SQL 都由连真 PostgreSQL 的集成测试覆盖；以后表多了再考虑换成编译期检查的 `query!` 宏。批量写入用 `UNNEST`，一条语句写一批。
- **索引锁**：每次索引在一个事务里，开头拿 `pg_advisory_xact_lock`（键按 schema 名算），并确认库里记的索引提交没被别的进程改过，改过就重来一次。
- **兼容 Supabase**：只用标准 PostgreSQL，客户把 `DATABASE_URL` 指向 Supabase 就能跑，Supabase Studio 能直接看 `tcms` 的表。不依赖 Supabase 的鉴权、PostgREST、Realtime、Storage。
- **以后**：语义检索用 pgvector（PostgreSQL 许可证），做成可选，不开就不需要这个扩展。要开时打包镜像换成带 pgvector 的 PostgreSQL 17 镜像。

### 5.1 SQLite（桌面版，2026-12-27）

桌面版（I.P. 仓库 `docs/ip/desktop.md` 8.2）把本系统编进内核的进程，数据放在用户的电脑上，不能要求用户装 PostgreSQL。所以 `tcms-store` 有两个后端，对外是同一个 `Store`（`crates/tcms-store/src/store.rs`），上面的索引、编包、提议、批准、审核页都不分后端。服务端仍然用 PostgreSQL，行为没变。

- **怎么选**：`Store::connect(地址, schema)` 看地址：`sqlite:<目录>` 打开 `<目录>/<schema>.db`（默认的 schema 就是 `tcms.db`），别的当 PostgreSQL 连接串。`Store::open_sqlite(文件)` 给进程内接口用。命令行和基准把 `TCMS_DATABASE_URL` 写成 `sqlite:<目录>` 也能跑，给开发和测试用；服务端部署不要用。
- **编译开关**：PostgreSQL 在 `tcms-store` 的 `postgres` 特性里，`tcms-cli` 打开它。进程内接口（`tcms-embed`，第 7 节）不开，内核的依赖里就没有 sqlx。SQLite 总是编进去。
- **驱动**：rusqlite 0.41，自带 SQLite 源码。一个程序里只能链接一份 SQLite（`libsqlite3-sys` 写了 `links = "sqlite3"`，两个不兼容的版本 cargo 直接不让编），所以和 I.P. 内核用同一个 rusqlite 版本，**升级要两边一起**。
- **读写**：一个写连接，写都在 `BEGIN IMMEDIATE` 里、一次一个；读另开最多 4 个连接（用到才开，`query_only`），WAL 模式，读写互不等。别的进程占着写锁时每 1 毫秒试一次，最多等 10 秒；不用 SQLite 自带的 `busy_timeout`，它最后每 100 毫秒才试一次，对方连着写时会一直等不到。`synchronous=FULL`：提交了就落盘，提议和审计只在库里有，断电不能丢。rusqlite 是同步的，每次操作放到 tokio 的阻塞线程里做。
- **表**：和 PostgreSQL 一样的那几张（`crates/tcms-store/migrations-sqlite/0001_init.sql`），没有搬以前删掉的 `affine_*`。时间存 Unix 微秒，数组和 JSON 存 JSON 文字，表都是 `STRICT`。
- **迁移**：跑到第几个记在 `PRAGMA user_version`，打开时自动跑，一个事务里做完。库比程序新时拒绝打开（`Error::TooNew`），文件一个字节都不改。两个后端各有各的迁移，**以后改表要两边都加**。
- **提交队列**：PostgreSQL 靠 advisory lock 排队；SQLite 用进程里的一把锁加一把文件锁（`<库文件>-commit.lock`，标准库的 `File::try_lock`）。这段时间不占着写事务，因为批准的中间要更新索引，索引自己也要写库。改提议状态的都要先拿这把锁，读出来以后不会被别人改。
- **通知**：进程内的广播，提交以后才发，代替 LISTEN/NOTIFY。用 `sqlite:` 地址打开时，订阅的一方另外每秒看一次 `PRAGMA data_version`，看得到别的进程写的；进程内接口不看。
- **没有行级安全**：第 5 节数据库的那一道兜底，SQLite 没有。用两样东西补：
  - 替 agent 读的两个查询（`read_as`、`visible_changes`）过两遍范围：SQL 条件里写一遍，取出来以后在 Rust 里再查一遍，两遍各写各的（`crates/tcms-store/src/sqlite/tokens.rs`）。上面的工具照样再过滤一遍。
  - **每个替 agent 读的接口都要有“低权限的身份读不到范围外的条目”的测试**：两遍过滤各自单独的测试、库这一层的 `crates/tcms-store/tests/sqlite_reach.rs`、五个工具的 `crates/tcms-embed/tests/embed.rs`。后者核对工具列表，加了工具不补测试就不过。这几个测试不要环境变量，总会跑。
  - 拦的是经过本系统接口的读。库是用户电脑上的一个文件，能直接读这个文件的程序不受管。
- **测试**：整套测试在 CI 里跑两遍，`TCMS_TEST_DATABASE_URL` 分别指 PostgreSQL 和 `sqlite:<临时目录>`。只有 PostgreSQL 才有的（连接、行级安全）在 SQLite 那遍跳过。

**panic**：内核的 release 构建是 `panic = "abort"`，本系统里任何一处 panic 都会带走整个内核；写入线程、后台循环靠 tokio 接住 panic 的办法在那里不起作用。2026-12-27 排查了一遍：

- 自己的代码（不算测试）里剩下的 `expect`、`unwrap`、`unreachable!` 逐处看过，都是内部的不变量（序列化内存里的结构、写死的正则、刚检查过的值），和输入无关。
- 用随机拼的输入（控制字符、Markdown 和 YAML 的标记、检索语法、超大的数）跑解析、补 id、脱敏、编包、检索、读、提议、批准，找到一个真的：条目文件里有单独的 `\r` 时，comrak 把它算成换行，本系统不算，行号对不上，`parse_file` 会找错标题，在文件末尾时越界 panic。已修（`without_lone_cr`），加了测试。修完以后三个种子各 45 秒，一共约 91 万次解析、1.8 万轮调用、2294 次批准，没有再 panic。这是一次性的脚本，没进仓库。
- 第三方库（comrak、tantivy、gix、yrs）里的 panic 排除不了，只能靠上面这种办法找。导入别人给的上下文时，内核要当作可能出错的一步：先把 I.P. 自己的数据落盘再导入。

## 6. 检索

代码在 `crates/tcms-search`。

- tantivy，放在进程里。**第一版的索引建在内存里，不落盘**（原写“索引目录在数据目录下”）：从 PostgreSQL 取出全部生效条目，在当前线程里按 id 顺序直接写成一个段（tantivy 的 `single_segment_index_writer`，不起后台线程；这个接口标了 `doc(hidden)`，升级 tantivy 时要看它还在不在）。1 万条建一次约 0.2 到 0.3 秒，多用约 33 MB 内存（第 10 节）。条目多到启动明显变慢时再改成落盘。
- 分词：英文和数字按词、转小写，超过 64 字节的词跳过；中日韩文字按相邻两字（bigram），一段只有一个字时就是这个字；标点和空白只当分隔。不用词典。I.P. 的 `ip-store` 也是这么做的，当时量过 jieba-rs 要 33 MB 内存、加载 97 毫秒，所以没用。
- 字段：标题（权重 3）、标签（2）、正文（1），只记词频不记位置。范围、类型的过滤在内存里按条目做，不进 tantivy；索引里只有一个 `ord` 快速字段，指回内存里的条目。
- 查询：任务描述用同样的规则切词，去重后按出现顺序最多取 256 个；每个词在三个字段上各查一次，分数相加。收集所有命中的文档，不用 tantivy 的 top-k 剪枝，结果和段的布局无关。
- 排序：BM25 分数乘 1000 取整，分数高的在前，同分按地位、更新时间、id。同样的条目和请求，结果逐字节相同（测试里把条目倒着写进索引、从两个 schema 各建一次，比对输出）。
- 一个段：现在一次建完，段数不影响分数（测试里用普通的写入器分几次提交造出多个段再合并，和直接写成一个段的结果比对）；以后增量更新有删除时，tantivy 在合并前还把删掉的文档算进统计量，合成一个段才和重建的一样。
- 词的稀有程度（IDF）按全部条目算，包括调用者看不到的范围。看不到的条目不会出现在结果里，但会轻微影响排序。
- `context_search` 返回 id、版本、类型、范围、标题和一段摘录：正文里第一个命中词前面留 30 字，一共 120 字，换行换成空格；正文没命中时取开头。

## 7. 接口和部署

**接口**

- MCP（rmcp，`crates/tcms-mcp`）：`spec.md` 6.1 的工具。第 3 步有 `context_get`、`context_search`、`context_read`、`context_changes`，第 4 步加了 `context_propose`（标成不是只读、没有破坏性、重复调用结果一样）。资源 `ctx://item/<id>`、`ctx://changes` 还没做。
  - stdio（`tcms serve --stdio`）给同机、由 agent 启动的进程：令牌从环境变量 `TCMS_TOKEN` 读，启动时核对一次，以后每次调用再核对（吊销马上生效）；标准输出只放协议消息，提示写标准错误。
  - Streamable HTTP（`tcms serve`，默认 `127.0.0.1:7341`，`/mcp`）给远程的：每个请求带 `Authorization: Bearer <令牌>`，没带或不认时直接回 401，进不了 MCP；不发会话 id，直接回 JSON，不开 SSE。默认只接受 `Host` 是本机的请求（防 DNS 重绑定），对外提供时用 `--allowed-host` 加上域名。`/healthz` 不要令牌。收到 Ctrl-C 或 SIGTERM 时不再接新连接，做完手上的请求再退出。
  - 工具出错（参数不对、`role` 和令牌不一致等）回 `isError` 和一句话，协议层的错只用于令牌不认、工具名不认识。
- 审核页（`crates/tcms-review`，第 5 步）：和 `/mcp` 在同一个 axum 服务里（`--stdio` 时没有）。
  - `/review` 是一个静态页面，`app.js`、`app.css` 编进二进制（`include_str!`），不用构建前端，不加载外部资源；`/` 跳到 `/review`。
  - 页面调 `/api/*` 的 JSON 接口（`api.rs`）：`me`、`proposals`、`proposals/{id}`（含差异、相近的条目现在的正文、默认写进的文件）、`proposals/{id}/accept`、`proposals/{id}/reject`、`due`、`items`、`items/{id}`、`items/{id}/edit`、`items/{id}/promote`（晋升，做成一条提议）、`promotions`（系统找的晋升候选：`candidates` 是相近的，最多 50 组；`used` 是用得多的，最多 50 条，带 `uses`、`days`、`roles`；哪一条已经有晋升提议在等审核时带上提议 id；还带 `use_window_days`、`min_uses`、`min_use_days` 这几个门槛）、`remote`（和远端同步的情况，下面）、`files/{path}`（整个条目文件，给编辑器用：索引到的那个提交里的原文、文件开头的默认值、每条的 id、版本号、属性、正文和所在的行，见 `docs/editor.md` 第 4 节；还带 `proposals`，这一页上待审核的提议（改这一页里某一条的、新建时默认写进这个文件的），编辑器在那一条下面标出差异、就地接受拒绝，走的还是 `proposals/{id}/accept`、`reject`，见 `docs/editor.md` E4；`POST` 是整页保存，见上面）、`assets`（`POST` 传图片、附件，`GET assets/{名字}` 取回来，见上面）。另外 `/collab/{条目 id}` 是多人同时改一条的 WebSocket（不在 `/api` 下面：浏览器的 WebSocket 带不了 `Authorization`，连上以后第一条消息给令牌；`Origin` 要和 `Host` 一样），服务端用 yrs 存正在改的状态、转发，停手几秒问浏览器要 Markdown 写成提交，见 `docs/editor.md` E5。`items/{id}` 带上 `promote_to`（这一条能提到哪些范围）、`mentions` 和 `mentioned_by`（正文里提到别的条目：这一条提到了谁、谁提到了这一条，写法是链接地址 `ctx://item/<id>`，见 `docs/editor.md` E3），`proposals/{id}` 带上 `promotion`（换了范围的取代：从哪里到哪里）。每个请求带 `Authorization: Bearer <审核的人的令牌>`，每次都查库核对（吊销马上生效）。I.P. 控制台以后也可以调这些接口。
  - 令牌存在浏览器的 sessionStorage 里（关掉标签页就没了），每次请求放在请求头里，不用 cookie，所以没有跨站请求伪造的问题。页面只用 `textContent` 和建元素写内容，不拼 HTML。
  - 响应头：`Content-Security-Policy`（`default-src 'none'`，脚本、样式、请求只许同源，图片只许同源和 `blob:`（正文里的图片带令牌取回来、变成 `blob:` 地址显示，`<img>` 自己带不了令牌；外面网站的图片不显示），`frame-ancestors 'none'`）、`X-Content-Type-Options: nosniff`、`X-Frame-Options: DENY`、`Referrer-Policy: no-referrer`。和 `/mcp` 一样只接受 `Host` 是本机或 `--allowed-host` 写了的请求。
  - 出错时回 `{"error": 一句话, "code": ..., "current": 现在的版本号（版本落后时）}`：没找到 404，不是待审核、版本落后、目标没了、仓库正忙（HEAD 变了或工作区不干净）409，参数不对 400。
  - 和远端同步的情况：写入线程每次和远端打交道（定时同步、推送后同步、批准、改单条）以后，把结果记在内存里（`RemoteStatus`：远端、同步间隔、配没配推送通知、最近一次收到推送通知的时间、最近一次的时间和拉推结果、最近一次没出错的时间、合并不了时的说明；服务重启以后从头记）。`GET /api/remote` 返回它和服务器现在的时间（`now_ms`，网页拿它算“几分钟前”，不受浏览器时钟的影响）。页面登录以后、每 30 秒、每次批准或保存以后取一次，在顶上显示一行；没配远端时不显示。合并不了的说明从批准、改单条回的错误或同步结果里取，下次拉成功了就清掉。
  - 提交者是审核的人的名字，邮箱从 `TCMS_GIT_EMAIL` 读（没设时 `tcms@localhost`）；上下文仓库从 `--repo` 或 `TCMS_REPO` 读，打不开时启动时提醒，页面能看，写会失败。
- 进程内接口（`crates/tcms-embed`，2026-12-27，接口见 `spec.md` 6.6）：I.P. 桌面版的内核用 git 依赖引用本仓库、钉住提交，直接调，不起服务、不走 MCP、不发令牌。
  - 工具走的是 `tcms_mcp::tools` 里同一份代码，返回的 JSON 和 MCP 一样；写入走 `tcms-review` 的写入线程（gix 的仓库对象不能跨线程）。
  - 打开时顺序做：建或打开仓库、打开库、把索引带到 HEAD、取条目建检索索引、起后台循环。批准返回以前先换上新的检索索引，所以人点完批准，员工下一次取包就看得到。
  - 本仓库的 `rust-version` 是 1.89（文件锁用了标准库的 `File::try_lock`），内核写的是 1.85，接进去时内核要一起提。
  - 审核页有进程内的入口（`Tcms::review_page`，2026-12-27）：路由挂在内核自己的端口上，用一次性登录码登录（`crates/tcms-review/src/local.rs`）。
- 鉴权：Bearer 令牌（`tcms_` 加 64 位十六进制，32 字节随机数），库里只存 SHA-256。令牌绑定身份（岗位、团队、能声明的项目），身份决定范围（`spec.md` 6.1）。令牌用 `tcms token add|list|revoke` 管，发和吊销记进 `audit`。

**在智能岗位服务器上**

- 一个 PostgreSQL（和 I.P. 共用，见第 5 节），`tcms` 作为 systemd 服务，上下文仓库在 `/var/lib/tcms/context`，可以配一个客户自己的远端（GitHub、Gitea 等）。
- 服务配置 `tcms.yaml`：`database_url`、上下文仓库路径、远端、监听地址、预算默认值。密钥只从环境变量读。现在还没有这个文件，用命令行参数和环境变量（`TCMS_DATABASE_URL`、`TCMS_SCHEMA`、`TCMS_REPO`、`TCMS_LISTEN`、`TCMS_ALLOWED_HOSTS`、`TCMS_TOKEN`、`TCMS_GIT_EMAIL`、`TCMS_MAX_ASSET_MB`，远端的 `TCMS_REMOTE`、`TCMS_REMOTE_BRANCH`、`TCMS_GIT_TOKEN`、`TCMS_GIT_USERNAME`、`TCMS_SYNC_SECS`、`TCMS_WEBHOOK_SECRET`）。

**客户自己改造部署**

- 数据库换成客户自己的 PostgreSQL 或 Supabase：改 `database_url`。
- git 远端换成客户自己的：设 `TCMS_REMOTE`（`spec.md` 6.5）。
- 用容器跑：仓库根目录的 `Dockerfile`，单独部署用 `deploy/docker-compose.yml`（PostgreSQL 加 tcms），和 I.P. 一起部署用 I.P. 仓库 compose 里的 `tcms` 服务。见 `docs/deploy-docker.md`。
- 不接 MCP 的 agent：直接读上下文仓库的文件。

## 8. 以后自己做编辑器

2026-11-28 维护者定不再接 AFFiNE，自己做人用的编辑器（`spec.md` 第 8 节），方案见 [`editor.md`](editor.md)。之前和 AFFiNE 同步的 crate（`tcms-affine`、`affine-sync-client`）、AFFiNE 文档内核（`affine-doc`、`affine-store`）、它们的命令、基准和审核页里的那一页都删了，要看 git 历史（TCMS #21 到 #48）。

## 9. 依赖

都和 MIT 兼容（2026-11-22 在 crates.io 查的最新版本和许可证）。

| 用途 | crate | 许可证 |
| --- | --- | --- |
| 异步运行时 | tokio | MIT |
| PostgreSQL | sqlx 0.9（在 `tcms-store` 的 `postgres` 特性里） | MIT 或 Apache-2.0 |
| SQLite（5.1） | rusqlite 0.41，自带 SQLite 源码；和 I.P. 内核用同一个版本，两边一起升 | MIT；SQLite 本身是公有领域 |
| git | gix 0.90（纯 Rust，不依赖 libgit2）；和远端拉取、推送用 git 命令行（不是 crate，运行时要装 git） | MIT 或 Apache-2.0 |
| 全文检索 | tantivy 0.27（不开默认特性：只用内存索引，不要 mmap、压缩、词干） | MIT |
| MCP | rmcp 3.11（I.P. 用的 3.9；不开默认特性，只开服务端、stdio、Streamable HTTP 服务端，基准和测试另开客户端） | Apache-2.0 |
| HTTP | axum 0.8（只开 http1、tokio、json、query） | MIT |
| 令牌的随机数 | getrandom 0.4 | MIT 或 Apache-2.0 |
| Markdown | comrak 1.x | BSD-2-Clause |
| 文件监听 | notify 9 | CC0-1.0 |
| YAML | serde-saphyr 2（I.P. 也用它） | MIT 或 Apache-2.0 |
| 条目 id | ulid 3 | MIT |
| 内容哈希 | sha2 0.11 | MIT 或 Apache-2.0 |
| 脱敏 | regex 1 | MIT 或 Apache-2.0 |
| 审核时的差异 | similar 2 | Apache-2.0 |
| 命令行 | clap 4 | MIT 或 Apache-2.0 |
| 内存分配器 | tikv-jemallocator 0.7（带着 jemalloc 5.3 的源码，构建时用 C 编译器和 make 编；开后台线程；MSVC 上不用，用系统自带的） | MIT 或 Apache-2.0；jemalloc 本身是 BSD-2-Clause |
| 测试审核页的接口（只在测试里） | tower 0.5（util）、http-body-util 0.1 | MIT |
| 评测调模型（`crates/tcms-evals`，不进服务端，`evals/README.md`） | reqwest 0.13（不开默认特性，只开 json；连 https 时开 tcms-evals 的 `tls` 特性，加上 rustls-no-provider，TLS 用 rustls 0.23 加 ring，和 sqlx 同一套，不用 aws-lc-rs） | MIT 或 Apache-2.0 |
| 编辑器的前端（`web/editor`，不是 Rust 依赖，`docs/editor.md` 第 8 节） | prosemirror-model 1.25、prosemirror-state 1.4、prosemirror-view 1.42、prosemirror-commands 1.7、prosemirror-history 1.5、prosemirror-keymap 1.2、prosemirror-inputrules 1.6、prosemirror-schema-list 1.6、prosemirror-tables 1.8、prosemirror-markdown 1.14、markdown-it 15（带进来 prosemirror-transform、rope-sequence、w3c-keyname、entities、linkify-it、mdurl、uc.micro、punycode.js、orderedmap、argparse）；开发用 esbuild 0.28、typescript 7、@types/node。打进网页的依赖和许可声明写在 `crates/tcms-review/assets/editor/LICENSES.txt` | MIT；entities 是 BSD-2-Clause；argparse 是 PSF-2.0，只给 markdown-it 的命令行用，不打进网页；esbuild 是 MIT；typescript 是 Apache-2.0 |

第 2 步之后 `Cargo.lock` 里 383 个 crate（tantivy 带进来 74 个），第 3 步之后 430 个（rmcp、axum 和它们的依赖，加上测试用的 MCP 客户端带进来的 reqwest），第 4 步之后 432 个（多了 similar 和 tcms-write；regex 之前就在），第 5 步之后 436 个（axum 的 json、query 特性带进来 serde_path_to_error、serde_urlencoded、ryu，加上 tcms-review；tower、http-body-util 之前就在），换成 jemalloc 以后 438 个（多了 tikv-jemallocator、tikv-jemalloc-sys；cc、libc 之前就在），和 AFFiNE 同步第一步 A1 以后 443 个（多了 yrs 和它带进来的 async-lock、event-listener-strategy、smallstr，加上 tcms-affine），把 A1 搬进 affine-doc 以后 444 个（只多了 affine-doc 自己），A2 以后 454 个（多了 tokio-tungstenite、tungstenite 和它带进来的 sha1、digest、block-buffer、crypto-common、cpufeatures（0.2）、data-encoding，tokio-rustls，加上 tcms-affine-client，后来改名 affine-sync-client，个数不变），K2 的导出包以后 461 个（多了 zip 和它带进来的 flate2、typed-path、constant_time_eq、nix、cfg_aliases、zeroize_derive），A3a、A3b 没有新的依赖，还是 461 个（A3b 给 tcms-affine 加了 tokio，之前就在），K4 的本地存储以后 468 个（多了 rusqlite、hashlink、fallible-iterator、fallible-streaming-iterator、sqlite-wasm-rs、rsqlite-vfs，加上 affine-store；libsqlite3-sys 之前就在），A4a 没有新的依赖（让 tcms-review 用上 tcms-affine），2026-11-28 删掉 AFFiNE 相关的以后回到 438 个，编辑器 E5 多人同时写以后 450 个（多了 yrs 和它带进来的 async-lock、event-listener-strategy、smallstr，axum 的 ws 特性带进来的 tokio-tungstenite、tungstenite、sha1、digest、block-buffer、crypto-common、data-encoding，都是 MIT 或 MIT / Apache-2.0），C8 评测（`crates/tcms-evals`）以后 470 个（它的 `tls` 特性给 reqwest 开 TLS，带进来 hyper-rustls、tokio-rustls、rustls-platform-verifier、rustls-platform-verifier-android、rustls-native-certs、openssl-probe、webpki-root-certs，和只在别的平台上编的 jni、jni-macros、jni-sys、jni-sys-macros、combine、simd_cesu8、rustc_version、semver、security-framework、security-framework-sys、core-foundation、schannel，加上 tcms-evals；都是 MIT、MIT / Apache-2.0 或 Apache-2.0 / ISC / MIT，webpki-root-certs 是 CDLA-Permissive-2.0；rustls、ring、webpki-roots 之前就在），SQLite 后端和进程内接口以后 477 个（多了 rusqlite、hashlink、fallible-iterator、fallible-streaming-iterator，只在 wasm 上编的 sqlite-wasm-rs、rsqlite-vfs，加上 tcms-embed；都是 MIT 或 MIT / Apache-2.0；libsqlite3-sys 之前就在，从 0.40.0 换成 0.39.1，和内核一样），都可以按 MIT、Apache-2.0、BSD、ISC、Zlib、Unicode 这类宽松许可用。有几个是多选一、选项里带别的许可：htmlescape（Apache-2.0 / MIT / MPL-2.0）、constant_time_eq（CC0-1.0 / MIT-0 / Apache-2.0）、ryu（Apache-2.0 / BSL-1.0）、r-efi（两个版本，MIT / Apache-2.0 / LGPL-2.1），都按 MIT 或 Apache-2.0 用（ryu 按 Apache-2.0）；matchit（axum 的路由）是 MIT 加 BSD-3-Clause，两个都是宽松许可；webpki-roots 是 CDLA-Permissive-2.0（证书数据的宽松许可，第 1 步就有）。

## 10. 基准

`tcms bench` 要量的，CI 设门槛：

| 量什么 | 门槛 | 实测（2026-11-22/23，云端开发机 4 核，本地 PostgreSQL 16，release） |
| --- | --- | --- |
| 编一个 8 千 token 的上下文包（1 万条目，可见约 3700 条） | p95 < 20 毫秒 | 中位数 6.2 毫秒，p95 8.5 毫秒 |
| 带 2000 项 `seen` 编包（同上，再算更新说明；`seen` 里每 100 项一项改了、一项没了，更新说明约 1900 token，给全文约 2 条） | p95 < 20 毫秒（和编包一样） | 2026-12-08：中位数 10.9 毫秒，p95 16.8 到 19.1 毫秒（跑了两次）；同一次不带 `seen` 的编包中位数 10.7 到 11.5 毫秒、p95 18.2 到 19.4 毫秒。机器上同时有几个 agent 在编译（负载 7 到 11），整体比 11-23 量的慢；算更新说明本身在波动以内 |
| `context_search`（1 万条目） | p95 < 10 毫秒 | 中位数 0.3 毫秒，p95 0.8 毫秒 |
| 从 PostgreSQL 取出 1 万条生效条目 | 不设 | 68 毫秒 |
| 在 1 万条上建检索索引 | 不设 | 215 到 300 毫秒 |
| 取条目和建检索索引多用的内存（1 万条） | 不设 | 约 33 MB |
| 找一次晋升候选（1 万条，审核页打开“可以晋升的”时算） | < 250 毫秒 | 55 到 65 毫秒，20 组（2026-11-24；两两比时 245 毫秒） |
| 一个只改了一个文件的提交，到索引更新完 | < 200 毫秒 | 17 毫秒 |
| 从头重建 1 万条目的索引（空库） | < 3 秒（原估 10 秒，实测后收紧） | 288 毫秒 |
| 1 万条目、没有变更的全量索引 | 不设 | 63 毫秒 |
| 只读 git 和解析 1 万条目 | 不设 | 30 毫秒 |
| `context_get` 经过 stdio 一次往返（`tcms serve --stdio` 子进程，含核对令牌） | p95 < 30 毫秒 | 中位数 8.0 毫秒，p95 10.0 毫秒 |
| `context_get` 带 20 个 `seen_proposals` 经过 stdio 一次往返（10 条批准的、10 条拒掉的，多查一次库、更新说明里多一段；`ade-context.md` C3b） | p95 < 30 毫秒（和 `context_get` 一样） | 2026-12-09，超级用户，跑了两次：中位数 15.2 / 13.6 毫秒，p95 21.5 / 19.7 毫秒；同一次不带的 `context_get` 中位数 13.6 / 11.7 毫秒，p95 20.3 / 17.2 毫秒，多 1.5 到 2 毫秒（一次按主键查库加拼那一段）。机器上同时有别的 agent 在编译（负载 4 到 9），整体比 11-23 量的慢 |
| `context_search` 经过 stdio 一次往返 | p95 < 15 毫秒 | 中位数 0.9 毫秒，p95 1.6 毫秒 |
| `context_read` 经过 stdio 一次往返（带令牌范围的只读事务里查 PostgreSQL） | p95 < 15 毫秒 | 普通账号（行级安全起作用）中位数 0.7 毫秒，p95 0.9 毫秒；超级用户中位数 0.9 毫秒，p95 1.1 毫秒（2026-11-24） |
| `context_read` 分段读一次往返（`max_chars` 50，从正文前 50 字里的某处读起；`ade-context.md` C2） | p95 < 15 毫秒 | 超级用户中位数 0.75 到 0.96 毫秒，p95 0.91 到 1.28 毫秒；同一次整条读中位数 0.84 到 0.90 毫秒，p95 1.5 到 2.5 毫秒（2026-12-08，跑了两次，同时有几个 agent 在这台机器上编译、跑基准，偏慢） |
| `context_changes` 经过 stdio 一次往返（同上，从随机序号往后，默认最多 200 条） | p95 < 15 毫秒 | 普通账号中位数 2.1 毫秒，p95 2.5 毫秒；超级用户中位数 2.0 毫秒，p95 2.5 毫秒（2026-11-24） |
| 核对一次令牌（查 PostgreSQL） | p95 < 5 毫秒 | 中位数 0.13 毫秒，p95 0.17 毫秒 |
| `context_propose` 经过 stdio 一次往返（检查、找矛盾、写进 PostgreSQL） | p95 < 15 毫秒 | 中位数 1.4 毫秒，p95 2.1 毫秒 |
| 批准一条（排队、索引带到 HEAD、改文件、提交、增量索引；1 万条） | p95 < 250 毫秒 | 中位数 30 毫秒，p95 35 毫秒 |
| 批准一条整理提议（10 步：5 组两两合并、5 条归档，散在十来个文件里，一个提交；排队、索引带到 HEAD、一次查出所有条目、逐步查版本号、改文件、提交、增量索引；1 万条） | p95 < 250 毫秒（和批准一条一样） | 中位数 52.7 毫秒，p95 58.4 毫秒（2026-12-08，四个 agent 同时编译、跑测试的机器上，同一次批准一条中位数 52.9 毫秒、p95 54.7 毫秒） |
| 传一个附件（100 KB 的图，排队、提交、索引跟上；1 万条，编辑器用） | 不设 | 中位数 44 毫秒，p95 51 毫秒（2026-11-29，同一次批准一条 41、47 毫秒） |
| 取一个附件（打开仓库、找 HEAD、顺着路径读出来，审核页 `GET /api/assets/…` 做的事） | 不设 | 中位数 0.17 毫秒，p95 0.25 毫秒（2026-11-29） |
| 服务启动（取条目、建索引、握手） | 不设 | 约 0.3 秒 |
| 加一个文件、`tcms reindex`，到服务里搜得到（整份重建） | < 2 秒 | 约 0.3 到 0.4 秒（其中 reindex 约 25 毫秒） |
| 服务处理过请求以后的物理内存（1 万条，刚处理完） | 不设 | 约 74 到 77 MB（jemalloc 还没把放掉的内存还给系统；原来用 glibc 时约 55 到 63 MB） |
| 换过 5 次索引以后的物理内存（1 万条，刚换完） | < 160 MB | 约 97 到 106 MB（同上；原来用 glibc 时约 73 到 96 MB，改成专门线程之前约 220 MB，还在涨） |
| 空闲时内存（1 万条，换过 5 次索引以后不发请求，等 20 秒以上、稳下来） | < 50 MB | 约 40 到 41 MB（原来用 glibc 时约 86 MB，等多久都不降）；1000 条约 27 MB（glibc 约 43 MB） |

桌面版那种用法（SQLite、进程内接口，`tcms bench local`，2026-12-27，云端开发机 4 核，release，1 万条、500 个文件，8 千 token 的包）：

| 量什么 | 门槛 | 实测 |
| --- | --- | --- |
| 第一次打开（空库：全量索引、取条目、建检索索引） | < 5 秒 | 829 毫秒 |
| 再打开 | < 2 秒 | 542 毫秒 |
| 取上下文包 | p95 < 20 毫秒 | 中位数 9.9 毫秒，p95 15.6 毫秒 |
| 检索 | p95 < 10 毫秒 | 中位数 0.3 毫秒，p95 1.3 毫秒 |
| 读一条 | p95 < 5 毫秒 | 中位数 0.4 毫秒，p95 0.6 毫秒 |
| 问变化（从头问，最多 200 条） | p95 < 5 毫秒 | 中位数 1.1 毫秒，p95 1.5 毫秒 |
| 提议 | p95 < 15 毫秒 | 中位数 1.4 毫秒，p95 1.8 毫秒 |
| 批准一条，到各个岗位看得到（含重建检索索引） | p95 < 2 秒 | 中位数 445 毫秒，p95 656 毫秒 |
| 数据库文件 | 不设 | 24 MB |
| 打开以后进程多用的物理内存 | 不设 | 约 96 MB（基准进程 23 MB 到 119 MB） |

同一台机器上同一次比两种数据库（`bench index`、`bench read`，1 万条）：从头重建索引 PostgreSQL 379 毫秒、SQLite 266 毫秒；改一个文件后增量 24 和 20 毫秒；取出全部条目 105 和 41 毫秒。编包、检索不查库，差别是波动。

和 I.P. 内核链接成一个程序（2026-12-27，在内核仓库的临时副本上试的，没提交；Linux x86_64，内核自己的 release 设置：fat LTO、`panic = "abort"`、去掉符号）：`ip` 从 29.5 MB 变成 37.3 MB，多 7.8 MB；gzip 以后从 12.5 MB 变成 15.6 MB，多 3.2 MB。里面只有一份 SQLite（libsqlite3-sys 0.39.1），没有 sqlx；内核的依赖从 398 个变成 572 个（`Cargo.lock` 里数的，含别的平台的），rmcp 要从 3.9.0 升到 3.11 以上。链接出来的程序里打开、提议、批准、检索、取包都跑通了一遍。

`tcms bench index [--items N] [--check]` 量索引这几项，`tcms bench read [--items N] [--requests N] [--budget N] [--check]` 量读的这几项（含找一次晋升候选、带 2000 项 `seen` 编包），`tcms bench serve [--items N] [--requests N] [--budget N] [--check]` 起一个真的 `tcms serve --stdio` 子进程、用 MCP 客户端量服务这几项（`context_get` 另量一项带 20 个 `seen_proposals` 的，用批准的 10 条和拒掉的 10 条；提议量完一条马上拒掉，免得撞上每个令牌 20 条的上限；最后留 10 条量批准；再从全公司的记忆里每次挑新的 15 条做成 10 步的整理提议，量 10 次批准），`tcms bench local [--items N] [--requests N] [--budget N] [--check]` 量上面第二张表，在临时目录里放 SQLite 文件，不需要数据库；CI 里都带 `--check` 跑。`bench read` 造的条目内容有变化（1500 个中文两字词和 40 个英文词，常见词出现得多，每条 30 到 160 个词，约千分之三是规则、千分之二标了常驻），随机数种子固定。

加行级安全时（2026-11-24）用普通账号和超级用户各跑了一遍 `bench index`、`bench read`、`bench serve`，别的几项差别都在每次跑的波动以内（比如从头重建 1 万条 266 和 299 毫秒、取出 1 万条 75 和 69 毫秒）。CI 里的账号是超级用户，量不到行级安全的开销。

审核页（第 5 步）没有加新的基准：它的接口是人点一下调一次，不在热路径上；接受、改单条和 `tcms accept` 走同一个提交队列，批准的耗时已经在 `bench serve` 里量了。

包的解释和前缀体检（2026-12-08，`ade-context.md` C5）也没有加基准：`tcms get --explain` 和审核页“按岗位看包”是人看的，编完包以后另算（再打一次分、切一遍词），`compile` 没改，`bench read` 量的编包不受影响。

记下条目用了几次（2026-11-24）没有加新的基准：`context_get`、`context_read` 每次只多一次内存里的加一，写库在后台的循环里；`bench serve` 的往返已经含了它，加了以后量（普通账号）`context_get` 中位数 7.7 毫秒、p95 9.4 毫秒，`context_read` 中位数 0.8 毫秒、p95 1.0 毫秒，和以前差不多。找用得多的候选只多一次按 30 天汇总的查询，是人打开审核页时查的，不在热路径上。

提议时记下 agent 手上有什么（2026-12-08，`ade-context.md` C6）也没有加新的基准：`context_get` 多一次在互斥锁里复制这次的 `included`（或 `seen_next`），`context_read` 多记一项，`context_propose` 多取一份快照、多写一列。同一台机器上先后跑 `bench serve`（超级用户）：加之前 `context_get` 中位数 9.1 毫秒、p95 14.2 毫秒，加了以后两次 9.3 / 14.7 毫秒和 8.3 / 11.2 毫秒，在波动以内；`context_propose` 中位数 1.5 到 1.9 毫秒。

“空闲时内存 < 50 MB”是给第 3 步的常驻服务定的。2026-11-23 把 `tcms` 的内存分配器换成 jemalloc（开后台线程）以后达到了：1 万条换过 5 次索引、空闲 20 秒以后约 40 到 41 MB。其中约 15 到 16 MB 是程序和库映射进来的代码，条目和检索索引真正在用的约 12 MB（条目的结构体约 2 MB、字符串约 7 MB，tantivy 索引约 3 MB），剩下的约 12 MB 没再细分（运行时、数据库连接等）。

原来用 glibc 的 malloc 时没达到：处理过请求以后约 55 到 63 MB，换过几次索引以后约 73 到 97 MB，等多久都不降。量下来，多出来的是建索引时用过又放掉的内存：从 PostgreSQL 取出的行、tantivy 的写入缓冲、换下来的旧索引。glibc 把它们留在进程里，夹在还在用的内存中间，还不回去。用 gdb 在空闲的进程里调一次 `malloc_trim(0)`，物理内存马上降到约 44 到 49 MB，说明只要把放掉的内存还给系统就够了。试过的：

- 改成专门线程之前，换过分配器：mimalloc 换 1 次后约 158 MB；jemalloc（没开后台线程）换 5 次约 190 MB，空闲 10 秒后回到约 112 MB。那时的问题是多个线程各占一块内存，换分配器解决不了，没用。
- glibc 的环境变量（改成专门线程以后）：`MALLOC_ARENA_MAX=1`，处理过请求后约 51 MB，换 5 次后约 84 MB；`MALLOC_MMAP_THRESHOLD_=131072`，换 5 次后约 66 MB，两个一起设约 64 MB。都不够，还要部署的人自己设，没用。
- 在代码里调 glibc 的 `malloc_trim`：要写 `unsafe` 调 C 函数（项目里禁用了 `unsafe`），降下来也刚好在门槛边上，没用。
- mimalloc 0.1（改成专门线程以后）：处理过请求后约 100 MB，换 5 次后约 120 MB，更高，没用。
- jemalloc（tikv-jemallocator 0.7，开后台线程）：刚处理完、刚换完时比 glibc 高（见上表，都在 160 MB 以内），后台线程过几秒到十几秒把放掉的内存还给系统：1 万条时 5 秒左右降到约 41 到 46 MB，15 秒左右再降到约 40 MB，之后不变。用了它。

`tcms bench serve` 加了“空闲以后的物理内存”一项：换过 5 次索引以后不发请求，至少等 20 秒，再等到 3 秒里降得不到 1 MB（最多等 40 秒），超过 50 MB 时 `--check` 失败。条目再多会超过（几万条没量过），那时按原来的想法把正文移出内存：只留检索索引和标题、属性，正文按需从 PostgreSQL 取（编一个包多一次查询，约 1 毫秒）。
