// 提到别的条目（docs/editor.md E3）：打 @ 打开、搜到的结果、挑、插进链接，写回 Markdown。
// 弹出的列表、点链接打开那一条要浏览器，在 scripts/mention-walk.js 里测。
import assert from "node:assert/strict";
import { test } from "node:test";

import { editPlugins } from "../src/commands.ts";
import { normalize } from "../src/markdown.ts";
import { type Mentions, mentionId, mentionPlugin, mentionState, pickMention, setMentionResults } from "../src/mention.ts";
import { slashPlugin } from "../src/slash.ts";
import { tablePlugins } from "../src/table.ts";
import { open } from "./fake-view.ts";

const A = "ctx_01JDX4M6Q8AAAAAAAAAAAAAAAA";
const B = "ctx_01JDX4M6Q8BBBBBBBBBBBBBBBB";
const mentions: Mentions = { search: () => new Promise(() => {}), open: () => {} };
const plugins = (m: Mentions | null = mentions) => [mentionPlugin(m), slashPlugin(), ...tablePlugins(), ...editPlugins()];
const RESULTS = [
  { id: A, title: "数字要有来源", kind: "rule" },
  { id: B, title: "统计局发布日", kind: "fact" },
];

test("链接地址 → 提到的条目", () => {
  assert.equal(mentionId(`ctx://item/${A}`), A);
  for (const no of [`ctx://item/${A}x`, "ctx://item/ctx_short", `https://x/${A}`, null, undefined, ""]) {
    assert.equal(mentionId(no), null, String(no));
  }
});

test("打 @ 打开；字母数字后面（邮箱）、代码块里、不能搜时不打开", () => {
  const v = open("见|", plugins());
  v.type("@");
  assert.equal(mentionState(v.state).active, true);
  const email = open("a|", plugins());
  email.type("@b");
  assert.equal(mentionState(email.state).active, false);
  assert.equal(email.markdown, "a@b");
  const code = open("```\nx|\n```", plugins());
  code.type(" @");
  assert.equal(mentionState(code.state).active, false);
  const none = open("见|", plugins(null));
  none.type("@");
  assert.equal(mentionState(none.state).active, false);
});

test("搜到的结果：只认按现在打的字搜的；挑一个换成链接，接着打的字不带链接", () => {
  const v = open("规则见|。", plugins());
  v.type("@数字");
  assert.equal(mentionState(v.state).query, "数字");
  // 按旧的字搜回来的不要。
  setMentionResults(v, "数", RESULTS);
  assert.equal(mentionState(v.state).searched, null);
  // 还没搜到时回车：不挑，菜单关掉，照常换行。
  const early = open("见|", plugins());
  early.type("@x");
  assert.equal(early.key("Enter"), true);
  assert.equal(mentionState(early.state).active, false);
  assert.equal(early.state.doc.childCount, 2);

  setMentionResults(v, "数字", RESULTS);
  assert.deepEqual(mentionState(v.state).items.map((i) => i.id), [A, B]);
  assert.ok(v.key("ArrowDown"));
  assert.equal(mentionState(v.state).index, 1);
  assert.ok(v.key("ArrowDown"));
  assert.equal(mentionState(v.state).index, 0);
  assert.ok(v.key("Enter"));
  assert.equal(mentionState(v.state).active, false);
  v.type("第一条");
  assert.equal(v.markdown, `规则见[数字要有来源](ctx://item/${A})第一条。`);
  // 写法是规范写法，读进来再写出去不变。
  assert.equal(normalize(v.markdown), v.markdown);
});

test("Esc 关掉，打的字留着；打空格、删掉 @ 时关掉", () => {
  const v = open("|", plugins());
  v.type("@abc");
  assert.ok(v.key("Escape"));
  assert.equal(mentionState(v.state).active, false);
  assert.equal(v.markdown, "@abc");
  const w = open("|", plugins());
  w.type("@ab ");
  assert.equal(mentionState(w.state).active, false);
  const x = open("|", plugins());
  x.type("@");
  x.dispatch(x.state.tr.delete(0, x.state.doc.content.size - 1));
  assert.equal(mentionState(x.state).active, false);
  assert.equal(pickMention(x), false);
});

test("提到的链接是普通的 Markdown 链接，粘贴进来、复制出去都留着", () => {
  const md = `见[数字要有来源](ctx://item/${A} "规则")和[统计局发布日](ctx://item/${B})。`;
  assert.equal(normalize(md), md);
});
