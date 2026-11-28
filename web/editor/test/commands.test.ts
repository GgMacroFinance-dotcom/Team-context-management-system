// 编辑命令和 Markdown 快捷输入（docs/editor.md E1）。不用浏览器：拿一个假的 view 喂打字。
import assert from "node:assert/strict";
import { test } from "node:test";

import { splitBlock } from "prosemirror-commands";
import { redo, undo } from "prosemirror-history";
import { EditorState, TextSelection } from "prosemirror-state";
import type { Command, Transaction } from "prosemirror-state";

import { editPlugins, splitItem, toggleTask, toggleTaskItem } from "../src/commands.ts";
import { toDoc, toMarkdown } from "../src/markdown.ts";

/** 一个够输入规则用的假 view。 */
class FakeView {
  state: EditorState;
  composing = false;
  constructor(state: EditorState) {
    this.state = state;
  }
  dispatch(tr: Transaction) {
    this.state = this.state.apply(tr);
  }
  /** 一个字一个字地打：输入规则接住了就不再插入。 */
  type(text: string) {
    for (const ch of text) {
      const { from, to } = this.state.selection;
      const handled = this.state.plugins.some((p) =>
        (p.props.handleTextInput as ((...a: unknown[]) => boolean) | undefined)?.call(p, this, from, to, ch, () => this.state.tr),
      );
      if (!handled) this.dispatch(this.state.tr.insertText(ch, from, to));
    }
  }
  run(cmd: Command): boolean {
    return cmd(this.state, (tr) => this.dispatch(tr));
  }
  get markdown(): string {
    return toMarkdown(this.state.doc);
  }
}

/** 打开一段正文，光标放在 `|` 的地方（`|` 不算正文）。没有 `|` 时放在最后。 */
function open(md: string): FakeView {
  // 先带着记号读一遍找光标的位置（U+2063，看不见的字），记号前面的位置和不带记号时一样。
  const marked = toDoc(md.replace("|", "\u2063"));
  const doc = toDoc(md.replace("|", ""));
  let pos = doc.content.size - 1;
  marked.descendants((node, p) => {
    if (node.isText && node.text!.includes("\u2063")) pos = p + node.text!.indexOf("\u2063");
  });
  const state = EditorState.create({ doc, plugins: editPlugins() });
  return new FakeView(state.apply(state.tr.setSelection(TextSelection.create(state.doc, pos))));
}

test("Markdown 快捷输入：块", () => {
  const cases: [string, string][] = [
    ["### 标题", "### 标题"],
    ["# 一级也给三级", "### 一级也给三级"],
    ["###### 六级", "###### 六级"],
    ["- 第一项", "- 第一项"],
    ["* 星号也是", "- 星号也是"],
    ["3. 从三开始", "3. 从三开始"],
    ["> 引用", "> 引用"],
    ["```sql select 1;", "```sql\nselect 1;\n```"],
    ["- [ ] 没做", "- [ ] 没做"],
    ["- [x] 做完", "- [x] 做完"],
  ];
  for (const [typed, md] of cases) {
    const v = open("");
    v.type(typed);
    assert.equal(v.markdown, md, typed);
  }
});

test("Markdown 快捷输入：分隔线换成一条线，光标在下一段", () => {
  const v = open("上面|");
  v.run(splitBlock);
  v.type("---下面");
  assert.equal(v.markdown, "上面\n\n---\n\n下面");
  // 段落里还有别的字时不换。
  const w = open("|后面有字");
  w.type("---");
  assert.equal(w.markdown, "\\---后面有字");
});

test("Markdown 快捷输入：行内样式", () => {
  const cases: [string, string][] = [
    ["写**粗体**接着", "写**粗体**接着"],
    ["写*斜体*接着", "写*斜体*接着"],
    ["写~~删掉~~接着", "写~~删掉~~接着"],
    ["写`api_key`接着", "写`api_key`接着"],
  ];
  for (const [typed, md] of cases) {
    const v = open("");
    v.type(typed);
    assert.equal(v.markdown, md, typed);
  }
});

test("代码块里不换", () => {
  const v = open("```\n|\n```");
  v.type("### 不是标题 **也不粗**");
  assert.equal(v.markdown, "```\n### 不是标题 **也不粗**\n```");
});

test("回车：待办接着是没勾的待办，普通项接着是普通项", () => {
  const v = open("- [x] 做完了|");
  v.run(splitItem);
  v.type("下一个");
  assert.equal(v.markdown, "- [x] 做完了\n- [ ] 下一个");
  const w = open("- 普通|");
  w.run(splitItem);
  w.type("下一个");
  assert.equal(w.markdown, "- 普通\n- 下一个");
});

test("勾上、取消待办；普通项和待办互换", () => {
  const v = open("- [ ] 没|做");
  assert.ok(v.run(toggleTask));
  assert.equal(v.markdown, "- [x] 没做");
  assert.ok(v.run(toggleTask));
  assert.equal(v.markdown, "- [ ] 没做");
  assert.ok(v.run(toggleTaskItem));
  assert.equal(v.markdown, "- 没做");
  assert.equal(v.run(toggleTask), false);
  assert.ok(v.run(toggleTaskItem));
  assert.equal(v.markdown, "- [ ] 没做");
  // 不在列表里时什么都不做。
  assert.equal(open("一段|").run(toggleTaskItem), false);
});

test("撤销、重做", () => {
  const v = open("一段|");
  v.type("加的字");
  assert.equal(v.markdown, "一段加的字");
  v.run(undo);
  assert.equal(v.markdown, "一段");
  v.run(redo);
  assert.equal(v.markdown, "一段加的字");
});
