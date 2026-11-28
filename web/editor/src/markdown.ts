// 条目正文的 Markdown 和编辑器文档互相转（docs/editor.md 第 2、3 节）。
//
// 解析用 markdown-it（CommonMark 加删除线），转成 schema.ts 里的块；写回用 prosemirror-markdown 的序列化，
// 几种块换成我们的写法。写回的样子是“规范写法”，规则见 `normalize` 上面的说明：照规范写法写的正文，
// 读进来再写出去一字不差；别的写法读进来再写出去会变成规范写法，但再来一遍就不变了。
//
// 表、图片、HTML 这几种写法第一版表示不了（`unsupported`），这样的条目编辑器只读，不会改坏。

import MarkdownIt from "markdown-it";
import type { Token } from "markdown-it";
import { MarkdownParser, MarkdownSerializer, defaultMarkdownSerializer } from "prosemirror-markdown";
import type { Node } from "prosemirror-model";

import { MAX_HEADING, MIN_HEADING, schema } from "./schema.ts";

// 待办：列表项的第一段以 `[ ] `、`[x] `（或 `[X] `）开头。
const TASK = /^\[([ xX])\] /;

function tokenizer() {
  // html 打开只是为了认出来、标成表示不了；linkify 不开，不把正文里的网址悄悄变成链接。
  const md = new MarkdownIt("commonmark", { html: true }).enable("strikethrough");
  // 软换行原样留成换行（prosemirror-markdown 默认换成空格，中文里会多出空格，写回也会把行并起来）。
  md.core.ruler.push("tcms_softbreak", (state) => {
    for (const block of state.tokens) {
      for (const t of block.children ?? []) {
        if (t.type === "softbreak") {
          t.type = "text";
          t.content = "\n";
        }
      }
    }
  });
  // 待办：把 `[ ] ` 从第一段里拿掉，记在列表项上。
  md.core.ruler.push("tcms_tasks", (state) => {
    const toks = state.tokens;
    for (let i = 0; i + 2 < toks.length; i++) {
      if (toks[i].type !== "list_item_open") continue;
      const para = toks[i + 1];
      const inline = toks[i + 2];
      if (para.type !== "paragraph_open" || inline.type !== "inline") continue;
      const m = TASK.exec(inline.content);
      const first = inline.children?.[0];
      if (!m || !first || first.type !== "text" || !first.content.startsWith(m[0])) continue;
      toks[i].meta = { ...(toks[i].meta ?? {}), checked: m[1] !== " " };
      inline.content = inline.content.slice(m[0].length);
      first.content = first.content.slice(m[0].length);
    }
  });
  return md;
}

const md = tokenizer();

function listIsTight(tokens: Token[], i: number): boolean {
  while (++i < tokens.length) {
    if (tokens[i].type !== "list_item_open") return tokens[i].hidden;
  }
  return false;
}

const parser = new MarkdownParser(schema, md, {
  paragraph: { block: "paragraph" },
  blockquote: { block: "blockquote" },
  heading: {
    block: "heading",
    // 正文里不该有一级、二级标题；万一有，降成三级。
    getAttrs: (tok) => ({
      level: Math.min(MAX_HEADING, Math.max(MIN_HEADING, Number(tok.tag.slice(1)))),
    }),
  },
  code_block: { block: "code_block", noCloseToken: true },
  fence: {
    block: "code_block",
    getAttrs: (tok) => ({ params: tok.info.trim() }),
    noCloseToken: true,
  },
  hr: { node: "horizontal_rule" },
  bullet_list: {
    block: "bullet_list",
    getAttrs: (_tok, toks, i) => ({ tight: listIsTight(toks, i) }),
  },
  ordered_list: {
    block: "ordered_list",
    getAttrs: (tok, toks, i) => ({
      order: Number(tok.attrGet("start") ?? 1),
      tight: listIsTight(toks, i),
    }),
  },
  list_item: {
    block: "list_item",
    getAttrs: (tok) => ({ checked: tok.meta?.checked ?? null }),
  },
  hardbreak: { node: "hard_break" },
  em: { mark: "em" },
  strong: { mark: "strong" },
  s: { mark: "strike" },
  link: {
    mark: "link",
    getAttrs: (tok) => ({ href: tok.attrGet("href"), title: tok.attrGet("title") || null }),
  },
  code_inline: { mark: "code", noCloseToken: true },
});

const base = defaultMarkdownSerializer;

const serializer = new MarkdownSerializer(
  {
    ...base.nodes,
    heading(state, node) {
      state.write(`${"#".repeat(node.attrs.level)} `);
      state.renderInline(node, false);
      state.closeBlock(node);
    },
    bullet_list(state, node) {
      state.renderList(node, "  ", () => "- ");
    },
    list_item(state, node) {
      if (node.attrs.checked !== null) state.write(node.attrs.checked ? "[x] " : "[ ] ");
      state.renderContent(node);
    },
    horizontal_rule(state, node) {
      state.write("---");
      state.closeBlock(node);
    },
  },
  {
    ...base.marks,
    em: { open: "*", close: "*", mixable: true, expelEnclosingWhitespace: true },
    strong: { open: "**", close: "**", mixable: true, expelEnclosingWhitespace: true },
    strike: { open: "~~", close: "~~", mixable: true, expelEnclosingWhitespace: true },
  },
);

/** 正文里第一版表示不了的写法（去重，按出现的先后）。空的就能编辑。 */
export function unsupported(markdown: string): string[] {
  const found: string[] = [];
  const add = (what: string) => {
    if (!found.includes(what)) found.push(what);
  };
  const walk = (tokens: Token[]) => {
    for (const t of tokens) {
      if (t.type === "table_open") add("表格");
      else if (t.type === "html_block" || t.type === "html_inline") add("HTML");
      else if (t.type === "image") add("图片");
      if (t.children) walk(t.children);
    }
  };
  // 表格在 commonmark 预设里没开，单独开一份认表格。
  walk(new MarkdownIt("commonmark", { html: true }).enable(["strikethrough", "table"]).parse(markdown, {}));
  return found;
}

export class UnsupportedError extends Error {
  readonly what: string[];
  constructor(what: string[]) {
    super(`正文里有编辑器还表示不了的写法：${what.join("、")}`);
    this.what = what;
  }
}

/** 只读 Markdown，不检查表示不了的写法（调用的人先查过 `unsupported`）。粘贴用。 */
export function parseMarkdown(markdown: string): Node {
  return parser.parse(markdown);
}

/** 正文 → 编辑器文档。有表示不了的写法时报 [`UnsupportedError`]。 */
export function toDoc(markdown: string): Node {
  const what = unsupported(markdown);
  if (what.length) throw new UnsupportedError(what);
  const doc = parser.parse(markdown);
  // 空正文也要有一段，编辑器才放得下光标。
  return doc.childCount ? doc : schema.node("doc", null, [schema.node("paragraph")]);
}

/**
 * 编辑器文档 → 正文（规范写法）：
 * - 段落、块之间空一行；文件末尾不留空行。
 * - 无序列表用 `- `，有序列表用 `1. `（从几开始照原样），下一级缩进到上一级的文字对齐处。
 * - 待办 `- [ ] `、`- [x] `。
 * - 代码块用 ``` 围起来（原来是缩进的也换成围起来的）。
 * - 斜体 `*`、粗体 `**`、删除线 `~~`、分隔线 `---`。
 * - 标题用 `###` 这样的井号写法（原来是下划线的也换）。
 * - 换行：段落里的软换行原样留着；硬换行写成行末的反斜杠。
 */
export function toMarkdown(doc: Node): string {
  return serializer.serialize(doc, { tightLists: false }).replace(/\n+$/, "");
}

/** 读进来再写出去，就是规范写法。 */
export function normalize(markdown: string): string {
  return toMarkdown(toDoc(markdown));
}

