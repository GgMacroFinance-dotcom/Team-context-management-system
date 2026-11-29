// 打进审核页的入口（docs/editor.md 第 4 节）：esbuild 把它和依赖打成 crates/tcms-review/assets/editor/editor.js，
// 网页上是全局的 `tcmsEditor`：`showBody` 只读显示一条正文，`editBody` 打开来改（E1）。
// 图片、附件（E3）：两个都可以给 `Assets`（这一条在哪个文件、怎么带令牌取和传），见 assets.ts。
// 提到别的条目（E3）：两个都可以给 `Mentions`（怎么搜条目、怎么打开一条），见 mention.ts。
// 提议（E4）：`showDiff` 把现在的正文和提议的正文比出来，只读显示，见 diff.ts。

import { EditorState, Plugin } from "prosemirror-state";
import { Decoration, DecorationSet, EditorView } from "prosemirror-view";

import { type Assets, assetsPlugin } from "./assets.ts";
import { type Diffed, diffMarkdown } from "./diff.ts";
import { type Mentions, mentionPlugin } from "./mention.ts";
import { UnsupportedError, toDoc } from "./markdown.ts";

export interface Shown {
  /** 显示成块了没有。 */
  ok: boolean;
  /** 显示不了时，正文里还表示不了的写法（HTML）。 */
  unsupported: string[];
  destroy(): void;
}

export interface ShowOptions {
  /** 取图片、附件用的（审核页给，带令牌）。不给时图片只写出地址。 */
  assets?: Assets;
  /** 点提到别的条目的链接时打开那一条。 */
  mentions?: Mentions;
}

/** 在 `el` 里把一条的正文显示成只读的块。表示不了的正文不碰 `el`，返回 `ok: false`。 */
export function showBody(el: HTMLElement, markdown: string, options: ShowOptions = {}): Shown {
  let doc;
  try {
    doc = toDoc(markdown);
  } catch (e) {
    if (e instanceof UnsupportedError) return { ok: false, unsupported: e.what, destroy() {} };
    throw e;
  }
  const view = new EditorView(el, {
    state: EditorState.create({ doc, plugins: [assetsPlugin(options.assets ?? null), mentionPlugin(options.mentions ?? null)] }),
    editable: () => false,
    attributes: { class: "tcms-body" },
  });
  return { ok: true, unsupported: [], destroy: () => view.destroy() };
}

export interface ShownDiff extends Shown {
  /** 两边一样。 */
  same: boolean;
}

/**
 * 提议（E4）：在 `el` 里把 `before`（现在的正文）改成 `after`（提议的正文）的差异显示成只读的块，
 * 删掉的标 `diff-removed`（字是 `<del>`），加上的标 `diff-added`（字是 `<ins>`）。表示不了时不碰 `el`。
 */
export function showDiff(el: HTMLElement, before: string, after: string, options: ShowOptions = {}): ShownDiff {
  let d: Diffed;
  try {
    d = diffMarkdown(before, after);
  } catch (e) {
    if (e instanceof UnsupportedError) return { ok: false, unsupported: e.what, same: false, destroy() {} };
    throw e;
  }
  const decorations = DecorationSet.create(
    d.doc,
    d.marks.map((m) =>
      m.block
        ? Decoration.node(m.from, m.to, { class: `diff-${m.change}`, "data-diff": m.change })
        : Decoration.inline(m.from, m.to, { nodeName: m.change === "added" ? "ins" : "del", class: `diff-${m.change}` }),
    ),
  );
  const view = new EditorView(el, {
    state: EditorState.create({
      doc: d.doc,
      plugins: [
        assetsPlugin(options.assets ?? null),
        mentionPlugin(options.mentions ?? null),
        new Plugin({ props: { decorations: () => decorations } }),
      ],
    }),
    editable: () => false,
    attributes: { class: "tcms-body tcms-diff" },
  });
  return { ok: true, unsupported: [], same: d.same, destroy: () => view.destroy() };
}

export { editBody } from "./edit.ts";
export { collabBody } from "./collab.ts";
export type { Collab, CollabOptions, CollabStatus, Meta } from "./collab.ts";
export type { CannotEdit, EditOptions, Editing } from "./edit.ts";
export type { Assets, Uploaded } from "./assets.ts";
export type { MentionItem, Mentions } from "./mention.ts";
