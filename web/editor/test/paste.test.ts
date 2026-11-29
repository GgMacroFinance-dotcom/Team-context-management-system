// 粘贴和复制（docs/editor.md E1）：纯文本当 Markdown 读、什么时候用纯文本、复制出去是 Markdown。
// 网页（HTML）要 DOM，在 scripts/editor-walk.js 里用浏览器测。
import assert from "node:assert/strict";
import { test } from "node:test";

import { EditorState } from "prosemirror-state";

import { toDoc, toMarkdown } from "../src/markdown.ts";
import { cleanHTML, markdownSlice, preferMarkdown, sliceToMarkdown } from "../src/paste.ts";

/** 把 `text` 粘到正文 `md` 的最后，返回粘完的正文。 */
function pasteAtEnd(md: string, text: string): string {
  const state = EditorState.create({ doc: toDoc(md) });
  const end = state.doc.content.size - 1;
  const slice = markdownSlice(text);
  assert.ok(slice, text);
  const tr = state.tr.replaceRange(end, end, slice);
  return toMarkdown(tr.doc);
}

test("粘贴 Markdown：块和样式都认出来", () => {
  assert.equal(
    pasteAtEnd("前面一段", "## 口径\n\n- [ ] 核对\n- [x] **写进**周报\n\n```sql\nselect 1;\n```"),
    "前面一段\n\n### 口径\n\n- [ ] 核对\n- [x] **写进**周报\n\n```sql\nselect 1;\n```",
  );
});

test("粘贴一行字：接在光标所在的段落里，不另起一段", () => {
  assert.equal(pasteAtEnd("前面", "后面有*斜体*"), "前面后面有*斜体*");
});

test("有 HTML 的文本不当 Markdown 读，空文本也不读；表格、图片照 Markdown 读", () => {
  assert.equal(markdownSlice("| a |\n| --- |\n| 1 |")?.content.firstChild?.type.name, "table");
  assert.equal(markdownSlice("![图](a.png)")?.content.firstChild?.firstChild?.type.name, "image");
  assert.equal(markdownSlice("<div>x</div>"), null);
  assert.equal(markdownSlice("  \n"), null);
});

test("Windows 换行也认", () => {
  assert.equal(pasteAtEnd("前面", "\r\n- 一\r\n- 二\r\n"), "前面\n\n- 一\n- 二");
});

test("剪贴板里有纯文本和 HTML 时用哪个", () => {
  // VS Code 复制出来的：HTML 只是上了色的 div、span。
  const vscode = '<meta charset="utf-8"><div style="color: #d4d4d4;"><div><span style="color: #569cd6;">### 口径</span></div><div><span>- 第一项</span></div></div>';
  assert.equal(preferMarkdown("### 口径\n- 第一项", vscode), true);
  assert.equal(preferMarkdown("用 **粗体** 写", "<span>用 **粗体** 写</span>"), true);
  // 网页：有段落、列表这些标签，用 HTML。
  assert.equal(preferMarkdown("口径\n第一项", "<h2>口径</h2><ul><li>第一项</li></ul>"), false);
  assert.equal(preferMarkdown("- 列表", "<ul><li>列表</li></ul>"), false);
  // 纯文本看不出 Markdown：用 HTML（保留样式）。
  assert.equal(preferMarkdown("普通的一句话", "<span style='color:red'>普通的一句话</span>"), false);
  // 只有纯文本。
  assert.equal(preferMarkdown("普通的一句话", ""), true);
  assert.equal(preferMarkdown("", "<p>x</p>"), false);
});

test("复制出去是规范写法的 Markdown", () => {
  const doc = toDoc("### 口径\n\n同比按**上年同月**算。\n\n- [ ] 核对\n- 普通项");
  assert.equal(sliceToMarkdown(doc.slice(0, doc.content.size)), "### 口径\n\n同比按**上年同月**算。\n\n- [ ] 核对\n- 普通项");
  // 只选了一段里的几个字。
  let from = 0;
  doc.descendants((n, p) => {
    if (n.isText && n.text === "上年同月") from = p;
  });
  assert.equal(sliceToMarkdown(doc.slice(from, from + 4)), "**上年同月**");
  // 选了列表里的两项。
  const list = doc.child(2);
  let listPos = 0;
  doc.forEach((n, p) => {
    if (n === list) listPos = p;
  });
  assert.equal(sliceToMarkdown(doc.slice(listPos + 1, listPos + list.nodeSize - 1)), "- [ ] 核对\n- 普通项");
});

test("粘贴网页前去掉样式", () => {
  assert.equal(
    cleanHTML('<style>p{color:red}</style><p style="color: red" class="a">字</p><span STYLE=\'x\'>二</span><div style=x>三</div>'),
    '<p class="a">字</p><span>二</span><div>三</div>',
  );
});
