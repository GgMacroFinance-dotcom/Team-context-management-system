// 在网页上改一条的正文（docs/editor.md E1）：可以输入的 ProseMirror，加上 commands.ts 里的命令和快捷键。
// 保存不在这里做，审核页拿 `markdown()` 发给 `/api/items/{id}/edit`，带上打开时的版本号。

import type { Slice } from "prosemirror-model";
import { EditorState, Plugin } from "prosemirror-state";
import { EditorView } from "prosemirror-view";

import { type Assets, assetsPlugin } from "./assets.ts";
import { blockHandles } from "./blocks.ts";
import { editPlugins } from "./commands.ts";
import { type Mentions, mentionPlugin } from "./mention.ts";
import { slashPlugin } from "./slash.ts";
import { tablePlugins } from "./table.ts";
import { UnsupportedError, normalize, toDoc, toMarkdown } from "./markdown.ts";
import { cleanHTML, clipboardParser, markdownSlice, preferMarkdown, sliceToMarkdown } from "./paste.ts";
import { schema } from "./schema.ts";

export interface Editing {
  ok: true;
  /** 现在的正文（规范写法）。 */
  markdown(): string;
  /** 和打开时比改了没有。只是写法换成规范写法不算改。 */
  dirty(): boolean;
  focus(): void;
  destroy(): void;
}

export interface CannotEdit {
  ok: false;
  /** 正文里还表示不了的写法（HTML）。 */
  unsupported: string[];
}

/** 点待办前面的方框（`li` 本身，不是里面的字）勾上、取消。 */
export const taskClick = new Plugin({
  props: {
    handleClickOn(view, _pos, node, nodePos, event, direct) {
      if (!direct || node.type !== schema.nodes.list_item || node.attrs.checked === null) return false;
      if (event.target !== view.nodeDOM(nodePos)) return false;
      view.dispatch(view.state.tr.setNodeAttribute(nodePos, "checked", !node.attrs.checked));
      return true;
    },
  },
});

/** 粘贴、复制（规则见 paste.ts）。 */
export const clipboardPlugin = new Plugin({
  props: {
    // 返回空时 prosemirror-view 照纯文本一行一段放进去（类型上写的是一定返回 Slice，实际允许空）。
    clipboardTextParser: (text, _context, plain) => (plain ? null : markdownSlice(text)) as unknown as Slice,
    clipboardParser: clipboardParser(),
    transformPastedHTML: (html) => cleanHTML(html),
    clipboardTextSerializer: (slice) => sliceToMarkdown(slice),
    // 剪贴板里有 HTML 但只是代码编辑器上了色的 Markdown：用纯文本读。
    handlePaste(view, event) {
      const data = event.clipboardData;
      if (!data || view.state.selection.$from.parent.type.spec.code) return false;
      const text = data.getData("text/plain");
      const html = data.getData("text/html");
      if (!html || !preferMarkdown(text, html)) return false;
      const slice = markdownSlice(text);
      if (!slice) return false;
      view.dispatch(view.state.tr.replaceSelection(slice).scrollIntoView().setMeta("uiEvent", "paste"));
      return true;
    },
  },
});

export interface EditOptions {
  /** 每次改动以后调。 */
  onChange?: () => void;
  /** 比“改了没有”用的原文。从草稿接着改时，`markdown` 是草稿、这里是这一条现在的正文。默认就是 `markdown`。 */
  original?: string;
  /** 显示图片、上传图片和附件用的（审核页给）。不给时图片只写出地址，也不能插图片、附件。 */
  assets?: Assets;
  /** 打 `@` 搜条目、点提到的链接打开那一条（审核页给）。不给时不弹候选。 */
  mentions?: Mentions;
}

/** 在 `el` 里打开一条正文来改。 */
export function editBody(el: HTMLElement, markdown: string, options: EditOptions = {}): Editing | CannotEdit {
  const onChange = options.onChange ?? (() => {});
  let doc;
  try {
    doc = toDoc(markdown);
  } catch (e) {
    if (e instanceof UnsupportedError) return { ok: false, unsupported: e.what };
    throw e;
  }
  let original: string;
  try {
    original = normalize(options.original ?? markdown);
  } catch {
    // 原文有表示不了的写法（草稿是在这之前存的）：怎么改都算改了。
    original = "\u0000";
  }
  const view: EditorView = new EditorView(el, {
    state: EditorState.create({ doc, plugins: [assetsPlugin(options.assets ?? null), mentionPlugin(options.mentions ?? null), slashPlugin(), ...tablePlugins(), ...editPlugins(), blockHandles(), taskClick, clipboardPlugin] }),
    attributes: { class: "tcms-body editing", spellcheck: "false" },
    dispatchTransaction(tr) {
      view.updateState(view.state.apply(tr));
      if (tr.docChanged) onChange();
    },
  });
  return {
    ok: true,
    markdown: () => toMarkdown(view.state.doc),
    dirty: () => toMarkdown(view.state.doc) !== original,
    focus: () => view.focus(),
    destroy: () => view.destroy(),
  };
}
