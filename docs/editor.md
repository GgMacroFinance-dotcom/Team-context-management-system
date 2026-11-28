# 自己做编辑器（方案草案）

> 2026-11-28 写。维护者 2026-11-28 在卡片上选了“都按推荐定”，第 7 节 4 件事已定。维护者 2026-11-28 定：不再接 AFFiNE（TCMS #49 删掉了同步、AFFiNE 文档内核和乙的方案），参考 AFFiNE、BlockSuite 的开源设计，自己做人用的编辑器。
> 这次看了 `reference/blocksuite`（MPL-2.0，`5cb5cb6`）的结构：`packages/framework/store`（块模型、Yjs、快照）、`packages/framework/std`（行内编辑器、选区、命令、事件、剪贴板）、`packages/affine/blocks`（段落、列表、代码、表格、图片等 20 来种块）、`packages/affine/model`。只看设计，没有复制代码。

## 1. 结论先说

- **编辑器改的是条目，真相还是 git 里的 Markdown。** 一个 Markdown 文件在编辑器里是一页，每个二级标题是一条，条目的属性（类型、标签、复核日期）放在边栏里。保存就是一个提交，和审核页的“改单条”、批准提议排同一个队。PostgreSQL、检索、MCP 都不用改。
- **建议编辑的核心用现成的 MIT 库 ProseMirror，不照着 BlockSuite 从零写。** contenteditable 上的输入法、选区、撤销、粘贴是编辑器最难、最费时间的部分，BlockSuite 在 `std/inline`、`std/selection`、`std/clipboard` 上花了几年。ProseMirror 把这些做好了，中文输入法也稳。我们在它上面照 BlockSuite 的思路做块的种类、斜杠菜单、拖动把手、快捷键、Markdown 的进出。
- **第一版一个人改一条，保存时检查版本；多人同时写放到后面。** 现在的“改单条”已经是这样做的（打开时记版本号，保存时别人改过就停下）。多人实时写要上 CRDT（Yjs 加 y-prosemirror，服务端 yrs，都是 MIT），等第一版有人用了再做。
- **第一版（E0 到 E3）约 8 到 10 个 PR、6 到 8 周。** 之后再接提议、多人实时写。

## 2. 要编辑的是什么

条目的格式不变（`spec.md` 3.1、`architecture.md` 第 2 节）：一个文件按二级标题切成条目，id 和属性写在标题下的注释里，正文是 Markdown。

| 编辑器里 | 对应文件里 |
| --- | --- |
| 一页 | 一个 Markdown 文件（第一层目录是范围） |
| 页里的一节（大标题加正文） | 一个条目（`## 标题` 加正文） |
| 边栏：类型、标签、负责人、复核日期、状态 | 标题下注释里的属性 |
| 正文里的块：段落、三到六级标题、无序和有序列表、待办、引用、代码、分隔线、表格、图片、提示框 | 正文的 Markdown |
| 提到另一条（`@` 出候选） | 正文里的链接，指向 `ctx_` id |

正文里不能出现一级、二级标题（会切出新条目），编辑器里不给这两种块；从别处粘进来的会降成三级。

## 3. 参考 BlockSuite 拿什么

| BlockSuite 的设计 | 在哪 | 我们怎么做 |
| --- | --- | --- |
| 块有种类（flavour）、属性、子块，按 schema 检查能放在哪 | `store/src/schema`、`affine/model/src/blocks` | ProseMirror 的 schema 定块和行内样式，种类照上表，不做白板、数据库视图 |
| 行内编辑器：一段文字带样式（粗体、代码、链接） | `std/src/inline` | 用 ProseMirror 自带的 marks |
| 命令：一个操作是一串可组合的命令 | `std/src/command` | ProseMirror 的 command，斜杠菜单和快捷键都调命令 |
| 选区：文字选区和块选区两种 | `std/src/selection` | 文字用 ProseMirror 的；整块选中、拖动用 NodeSelection 和一个拖动把手 |
| 快照：块树和 Markdown、HTML 互相转 | `store/src/transformer`、`affine/blocks/*/src/markdown.ts` | 自己写 Markdown 进出（解析用 markdown-it，MIT），每种块一对转换函数，往返测试 |
| 斜杠菜单、块左边的把手、悬浮工具条 | `affine/widgets` | 照交互做，界面用审核页现有的样式 |

不做：白板（edgeless）、数据库视图、嵌入别的文档、AI。

## 4. 架构

- 前端：新目录 `web/editor/`，TypeScript，依赖 `prosemirror-*`、`markdown-it`（都是 MIT），用 esbuild 打成一个 JS 文件。
- 打好的 JS 提交进 `crates/tcms-review/assets/editor/`，和审核页现在一样编进程序。这样只装 Rust 也能构建；CI 里重新打一遍，和提交的对不上就报错。
- 页面挂在审核页里：浏览条目时多一个“编辑”，打开整个文件。同一个令牌、同一套接口和响应头，CSP 不用放宽。
- 服务端加两个接口：`GET /api/files/{path}`（整个文件，带每条的版本号）、`POST /api/files/{path}`（改了的几条，带打开时的版本号）。写走现有的提交队列：一次保存一个提交，提交者是审核的人。改了别人刚改过的那条就停下，把两边给人看。
- 存草稿：没保存的改动先存在浏览器里，关掉页面再打开还在。

## 5. 分步

| 步 | 内容 | 验收 | 估计 |
| --- | --- | --- | --- |
| E0 | 前端构建（esbuild、锁版本、CI 检查打包结果是最新的）；编辑页能打开一个文件，只读显示成块；Markdown 进出的往返测试 | `scripts/review-demo.sh` 造的示例仓库和测试里的样例，每个文件，读进来不改再写出去，和原文一字不差（或只差空白规范化，规则写清楚） | 2 个 PR，1.5 周 |
| E1 | 改一条的正文：段落、标题、列表、待办、引用、代码、分隔线；撤销重做；粘贴 Markdown 和网页；保存成提交 | 浏览器里改、保存，git 里多一个提交；有人先改了时停下 | 2 到 3 个 PR，2 周 |
| E2 | 整页：加、删（归档）、拖动排序条目；边栏改属性；斜杠菜单、块把手、快捷键；草稿 | 无头浏览器把一页从头写一遍、改属性、排序，保存后 `tcms reindex` 结果对 | 2 到 3 个 PR，2 周 |
| E3 | 表格；图片和附件（放进上下文仓库的 `assets/`，大小有上限）；`@` 提到别的条目 | 插表格、图片，刷新以后还在；提到的条目在检索结果里点得到 | 2 个 PR，1.5 周 |
| E4 | 提议显示在编辑器里：要改的那条上标出差异，就地接受、拒绝 | 和审核页处理结果一样，审计一样 | 1 到 2 个 PR，1 周 |
| E5 | 多人同时写：Yjs 加 y-prosemirror，服务端用 yrs 存一份正在改的状态，停手几秒以后写成提交；看得到别人的光标 | 两个浏览器同时改同一页，都在、git 里提交对 | 3 到 4 个 PR，3 到 4 周 |

基准（`tcms bench`，照规矩新热路径要有）：一个 100 条的文件读成块和写回 Markdown；保存一条从请求到提交完（和批准一条比）。前端打开 100 条的页面到能输入的时间用无头浏览器量，不进 CI 门槛。

## 6. 许可

- ProseMirror、markdown-it、esbuild、（E5 的）Yjs、y-prosemirror、yrs：都是 MIT。打包进 JS 时带上它们的许可声明。
- BlockSuite 是 MPL-2.0、AFFiNE 前端是 MIT：只看设计，不复制代码（`CLAUDE.md` 第 5 条）。确实要用某段 MIT 代码时照 `reference/README.md` 的规则单独开 PR 放进 `third_party/`。

## 7. 定下来的事（2026-11-28，都按推荐）

1. **编辑的核心用什么。** 推荐 ProseMirror。别的选项：Lexical（Meta，MIT，也成熟，和 React 绑得紧一些）；照 BlockSuite 从零写自己的（最自由，但输入法、选区、粘贴要自己啃，第一版至少多 2 到 3 个月）。
2. **第一版要不要多人同时写。** 推荐先不要（E5 放后面）：一个团队里同一条同时有两个人改的时候少，版本检查已经挡住了互相覆盖。
3. **放在哪。** 推荐挂在审核页里（同一个服务、同一个令牌）。另一个选项是单独的前端应用，以后 I.P. 的桌面端、手机端也能用，但要另做登录和部署。
4. **前端要不要引入构建。** 推荐引入（esbuild，打好的结果提交进仓库）。现在审核页是手写的 JS，不用构建；编辑器用 ProseMirror 绕不开打包。

定了：编辑核心用 ProseMirror；第一版不做多人同时写（E5 放后面）；挂在审核页里；前端引入 esbuild，打好的结果提交进仓库。下一步做 E0。

## 8. 进度

### E0 第一半（2026-11-28）

- `web/editor/`：TypeScript，不编译直接用 Node 22 跑（Node 22.18 起自带去掉类型的功能），类型检查用 `tsc --noEmit`。依赖锁死版本（`package-lock.json`）：`prosemirror-model` 1.25、`prosemirror-markdown` 1.14、`markdown-it` 15（都是 MIT；markdown-it 带进来的 `entities` 是 BSD-2-Clause，`argparse` 是 PSF-2.0，只给 markdown-it 的命令行用，不会打进网页）。开发用 `typescript` 7（Apache-2.0）、`@types/node`（MIT）。
- `src/schema.ts`：第 2 节表里的块，图片、表格、提到别的条目到 E3。
- `src/markdown.ts`：正文 ↔ 编辑器文档。规范写法写在 `toMarkdown` 上面：照规范写法写的正文读进来再写出去一字不差；别的写法（`*` 列表、缩进代码块、下划线标题、一二级标题……）变成规范写法，再来一遍不变，意思不变。表格、图片、HTML 认得出来（`unsupported`），这样的条目编辑器只读。软换行原样留着（prosemirror-markdown 默认换成空格，中文里会多出空格）。
- 测试 `npm test`（30 个）：14 段规范写法一字不差、12 种别的写法换成规范写法、转义、待办、空正文、表示不了的写法。CI 加了 `editor` 这一项（类型检查、测试）。
- 基准 `npm run bench`：100 条、共约 5 万字的正文，读进来再写回去，中位数约 18 毫秒、p95 约 29 毫秒（开发机，2026-11-28）。不进 CI 门槛。
- esbuild 打包、服务端取文件的接口、编辑页只读显示，在 E0 的后一半。

### E0 后一半（2026-11-28）

- 打包：`npm run build`（`web/editor/build.ts`，esbuild 0.28，MIT）把 `src/main.ts` 和依赖打成 `crates/tcms-review/assets/editor/editor.js`（压缩后约 300 KB），旁边写 `LICENSES.txt`（打进去的每个依赖的名字、版本、许可证全文）。两个文件都提交进仓库，`include_str!` 编进程序，只装 Rust 也能构建。同一个 esbuild 版本、同样的依赖，打出来一字不差；CI 的 `editor` 这一项跑 `npm run check-build`，和提交的对不上就报错。
- 加了 `prosemirror-state` 1.4、`prosemirror-view` 1.42（MIT），显示块用。
- 服务端：`GET /api/files/{path}`，路径照 `encodeURIComponent` 一段一段编码。回索引到的那个提交里的原文、文件开头的默认值、每条的 id、版本号、属性、正文、所在的行（`span`，从 0 开始、左闭右开），和解析时的警告。版本号和文件取自同一个提交，不会一新一旧。不是条目文件的路径回 400，没有的文件回 404。保存（`POST`）在 E1。
- 网页：条目页的“文件”后面多一个“按块看整个文件”，打开 `#/files/<路径>`。编辑器的 JS 这时才加载（只加载一次），每条显示成只读的块，标题点进去是原来的条目页。有表格、图片、HTML 的条目显示原文，写明第一版表示不了。CSP 没改。
- `scripts/review-demo.sh` 的示例仓库加了 `role-macro/口径.md`（几种块都有，最后一条有表格），用无头浏览器打开看过：块显示对，不能输入，表格那条显示原文，控制台没有报错。
- 测试：`tcms-review` 的集成测试加了 `whole_file_for_editor`（取 JS 和许可声明、取整个文件、改一条以后版本号跟着变、错的路径、agent 的令牌）。

### E1 第一个 PR（2026-11-28）

- 文件页（`#/files/<路径>`）每条下面一个“改这一条”，点了换成可以输入的编辑器，一次只改一条。保存走现有的 `POST /api/items/{id}/edit`，只发正文和打开时的版本号；服务端照旧检查版本、写成一个提交（提交者是审核的人），所以接口没有改。
- 发出去的正文是规范写法（第 3 节 `toMarkdown`）。“改了没有”是和打开时的正文的规范写法比，只是写法不同不算改；真改了保存时整条正文换成规范写法。
- 别人先改了（409 `stale`）：不覆盖，把现在的正文和你改的并排列出来，编辑器里你改的还在；“重新打开”从现在的版本开始。
- 新依赖（都是 MIT，挑发布满两周的版本）：`prosemirror-commands` 1.7、`prosemirror-history` 1.5、`prosemirror-keymap` 1.2、`prosemirror-inputrules` 1.6、`prosemirror-schema-list` 1.6，带进来 `rope-sequence`、`w3c-keyname`（MIT）。打包后约 330 KB。
- `src/commands.ts`（不碰 DOM）：
  - Markdown 快捷输入：`### ` 标题（`# `、`## ` 也给三级）、`- `/`* `/`+ ` 无序列表、`3. ` 有序列表、`> ` 引用、```` ```sql ```` 代码块、列表项开头 `[ ] `/`[x] ` 待办、一段里只打 `---` 换成分隔线；`**粗**`、`*斜*`、`~~删~~`、`` `代码` `` 打完收尾的记号换成样式。代码块里不换。退格撤掉刚换的。
  - 快捷键：Ctrl/⌘-Z 撤销，Ctrl/⌘-Shift-Z、Ctrl/⌘-Y 重做；Ctrl/⌘-B/I/E 粗体、斜体、行内代码，Ctrl/⌘-Shift-X 删除线；回车在待办里接着是没勾的待办；Tab、Shift-Tab 列表缩进；Shift-回车 硬换行；Ctrl/⌘-回车 勾选待办（代码块里是跳出代码块）；Ctrl/⌘-Shift-9 普通列表项和待办互换；Ctrl-Shift-0/3–6 段落、三到六级标题，Ctrl-Shift-\\ 代码块。
  - 点待办前面的方框勾上、取消（`edit.ts`）。
- 测试：`test/commands.test.ts` 7 个（拿一个假的 view 一个字一个字地打），`npm test` 共 37 个。`scripts/editor-walk.js`：无头浏览器对着 `review-demo.sh` 的数据把上面这些点一遍（快捷输入、保存成提交、规范写法写进文件、勾待办、撤销、放弃、别人先改了时停下），开发机上全过，不进 CI（要起 PostgreSQL 和服务）。
- 还没做：粘贴 Markdown 和网页（E1 第二个 PR）；改了没保存就点链接离开会丢（关页面、刷新浏览器会问），草稿在 E2。


### E1 第二个 PR：粘贴和复制（2026-11-28）

规则写在 `web/editor/src/paste.ts` 开头。

- **粘贴纯文本**：当 Markdown 读，块和样式都放进去。一级、二级标题照旧降成三级。
  - 只有一段字时，接在光标所在的段落里。
  - 别的情况（标题、列表、几段），在光标处断开，整块放进去。
  - 有表格、图片、HTML 时不当 Markdown 读，照纯文本一行一段放进去，不丢字。
  - Shift 粘贴（只要纯文本）也是一行一段。
- **粘贴网页**：照 schema 认块和样式，另外加了几条：
  - 一级、二级标题降成三级。
  - 带勾选框的列表项（GitHub 等）认成待办，勾选框本身不要。
  - `<pre><code class="language-x">` 认出代码的语言。
  - 读之前去掉 `<style>` 和 `style="…"`：一是不要别处的颜色、字体；二是审核页的 CSP 不许内联样式，留着浏览器会报错。
  - 图片、表格放不进来，里面的字留下。
- **从代码编辑器（VS Code 等）复制的 Markdown**：这时剪贴板里的 HTML 只是上了颜色的纯文本，没有段落、列表这些标签，所以改用纯文本当 Markdown 读（`preferMarkdown`）。
- **复制出去**：纯文本是规范写法的 Markdown，选一部分也行（几个字、列表里的几项）。
- **测试**：
  - `test/paste.test.ts` 7 个：纯文本当 Markdown 读、什么时候用纯文本、复制出来的 Markdown、去掉样式。`npm test` 共 44 个。
  - 网页粘贴要 DOM，放在 `scripts/editor-walk.js` 里测：用 `DataTransfer` 发粘贴、复制事件，贴网页、贴 VS Code 那样的 HTML、贴纯文本，再复制出来，保存以后查文件。开发机上全过。
- **E1 做完了**。还没在真的浏览器里手动粘贴过：只用无头 Chromium 发过事件，没有用系统剪贴板，也没有从 Word、飞书、Google Docs 复制过。
