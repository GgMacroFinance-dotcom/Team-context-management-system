// 粘贴和复制（docs/editor.md E1）。
//
// - 粘贴纯文本：当作 Markdown 读（正文本来就是 Markdown），读出来的块和样式放进去，表格也是。有 HTML 这些
//   还表示不了的写法时，照纯文本一行一段放进去，不丢字。Shift 粘贴（只要纯文本）也是一行一段。
// - 粘贴网页（剪贴板里有 HTML）：照 schema 认块和样式，另外一级、二级标题降成三级，GitHub 那样带勾选框的列表项
//   认成待办，`<pre><code class="language-x">` 认出代码的语言，表格照 schema 认（格子里只留字）。图片只认网址（`data:` 的不要）；剪贴板里是图片文件、附件时上传（assets.ts）。
// - 从代码编辑器（VS Code 等）复制的 Markdown：剪贴板里的 HTML 只是上了颜色的纯文本，这时用纯文本当 Markdown 读。
// - 复制出去：纯文本是规范写法的 Markdown，贴到别的地方还是这个样子。

import { DOMParser, Fragment, Slice } from "prosemirror-model";
import type { ParseRule } from "prosemirror-model";

import { parseMarkdown, toMarkdown, unsupported } from "./markdown.ts";
import { schema } from "./schema.ts";

/** 纯文本当 Markdown 读成一段可以放进去的内容。读不了（有表示不了的写法）时是 null。 */
export function markdownSlice(text: string): Slice | null {
  const md = text.replace(/\r\n?/g, "\n");
  if (!md.trim() || unsupported(md).length) return null;
  const doc = parseMarkdown(md);
  if (!doc.childCount) return null;
  // 只有一段字：接在光标所在的段落里。别的（标题、列表、几段）：在光标处断开，整块放进去。
  if (doc.childCount === 1 && doc.firstChild!.type === schema.nodes.paragraph) return Slice.maxOpen(doc.content);
  return new Slice(doc.content, 0, 0);
}

// 看起来像 Markdown 的行：标题、列表、待办、引用、代码围栏、分隔线。
const MD_LINE = /^(?: {0,3}#{1,6} |\s*[-*+] |\s*\d+[.)] |\s*> ?|\s*(?:```|~~~)|\s*(?:---|\*\*\*|___)\s*$)/m;
// 看起来像 Markdown 的行内写法：粗体、行内代码、链接。
const MD_INLINE = /\*\*[^*\n]+\*\*|`[^`\n]+`|\[[^\]\n]+\]\([^)\s]+\)/;
// 网页里有结构的标签：有这些时 HTML 比纯文本信息多，照 HTML 读。
const STRUCTURE = /<(?:p|h[1-6]|ul|ol|li|pre|blockquote|strong|b|em|i|a|code|table|hr)[\s>/]/i;

/** 剪贴板里同时有纯文本和 HTML 时，要不要用纯文本当 Markdown 读。 */
export function preferMarkdown(text: string, html: string): boolean {
  if (!text.trim()) return false;
  if (!html.trim()) return true;
  return !STRUCTURE.test(html) && (MD_LINE.test(text) || MD_INLINE.test(text));
}

/**
 * 读网页之前去掉样式：`<style>` 块和 `style="…"`。我们不要别处的颜色、字体，而且审核页的 CSP 不许内联样式，
 * 留着浏览器会在控制台报一条“违反 CSP”。
 */
export function cleanHTML(html: string): string {
  return html
    .replace(/<style[\s>][\s\S]*?<\/style\s*>/gi, "")
    .replace(/\sstyle\s*=\s*(?:"[^"]*"|'[^']*'|[^\s>]+)/gi, "");
}

/** 读网页用的规则：schema 自己的规则，加上几条从别处粘进来常见的写法。 */
export function clipboardParser(): DOMParser {
  const extra: ParseRule[] = [
    // 正文里不能有一级、二级标题。
    { tag: "h1", node: "heading", attrs: { level: 3 } },
    { tag: "h2", node: "heading", attrs: { level: 3 } },
    // 带勾选框的列表项（GitHub、很多网页）是待办；勾选框本身不要。
    {
      tag: "li",
      node: "list_item",
      priority: 60,
      getAttrs: (dom) => {
        const box = (dom as HTMLElement).querySelector(":scope > input[type=checkbox], :scope > p > input[type=checkbox]");
        return box ? { checked: (box as HTMLInputElement).checked || box.hasAttribute("checked") } : false;
      },
    },
    { tag: "input", ignore: true },
    // `<pre><code class="language-sql">` 的语言。
    {
      tag: "pre",
      priority: 60,
      preserveWhitespace: "full",
      getAttrs: (dom) => {
        const cls = (dom as HTMLElement).querySelector("code")?.className ?? "";
        const m = /(?:^|\s)(?:language|lang)-([\w+-]+)/.exec(cls);
        return m ? { params: m[1] } : false;
      },
      node: "code_block",
    },
  ];
  const base = DOMParser.fromSchema(schema);
  return new DOMParser(schema, [...extra, ...base.rules]);
}

/** 复制出去的纯文本：规范写法的 Markdown。 */
export function sliceToMarkdown(slice: Slice): string {
  let content: Fragment = slice.content;
  const first = content.firstChild;
  if (first && !first.isBlock) {
    content = Fragment.from(schema.node("paragraph", null, content));
  } else if (first?.type === schema.nodes.list_item) {
    content = Fragment.from(schema.node("bullet_list", { tight: true }, content));
  }
  try {
    return toMarkdown(schema.node("doc", null, content));
  } catch {
    return slice.content.textBetween(0, slice.content.size, "\n\n");
  }
}
