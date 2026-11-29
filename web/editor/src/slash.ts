// 斜杠菜单（docs/editor.md E2，参考 BlockSuite 的 slash menu 的交互，没有用它的代码）：
// 在行首或空格后面打 `/`，弹出块的种类；接着打字筛选（中文名、英文、拼音首字母都行），上下键挑，回车、Tab 选，
// Esc 关掉（打的字留着）。选了以后删掉 `/…`，把这一块换成选的种类。
//
// 菜单的状态和命令不碰 DOM，在 Node 里测（test/slash.test.ts）；菜单的样子在插件的 view 里画。

import { setBlockType, wrapIn } from "prosemirror-commands";
import { Plugin, PluginKey, TextSelection } from "prosemirror-state";
import type { Command, EditorState, Transaction } from "prosemirror-state";
import type { EditorView } from "prosemirror-view";
import { wrapInList } from "prosemirror-schema-list";

import { assetsOf, chooseAndUpload } from "./assets.ts";
import { listItemAt } from "./commands.ts";
import { insertTable } from "./table.ts";
import { schema } from "./schema.ts";

const { nodes } = schema;

export interface SlashItem {
  id: string;
  label: string;
  /** 筛选用的词：英文、记号、拼音首字母。中文名本身也能筛。 */
  keys: string[];
  command: Command;
  /** 什么时候列出来。不写就总是列。 */
  when?: (state: EditorState) => boolean;
}

/** 能上传时（编辑时，审核页给了上传）才列出图片、附件。 */
const canUpload = (state: EditorState) => !!assetsOf(state)?.upload;

/** 变成待办：在列表项里就把这一项改成待办，不在就先包成无序列表。 */
const makeTask: Command = (state, dispatch) => {
  const item = listItemAt(state);
  if (item) {
    dispatch?.(state.tr.setNodeAttribute(item.pos, "checked", false));
    return true;
  }
  let wrapped: Transaction | null = null;
  if (!wrapInList(nodes.bullet_list)(state, (tr) => (wrapped = tr))) return false;
  if (dispatch) {
    const tr = wrapped! as Transaction;
    const inner = listItemAt(state.apply(tr));
    if (inner) tr.setNodeAttribute(inner.pos, "checked", false);
    dispatch(tr);
  }
  return true;
};

/** 分隔线：空段落换成分隔线加一个空段落；段落里有字时放在这一块后面。 */
const insertRule: Command = (state, dispatch) => {
  const { $from } = state.selection;
  if (dispatch) {
    const empty = $from.parent.content.size === 0;
    const from = empty ? $from.before() : $from.after();
    const to = empty ? $from.after() : $from.after();
    const tr = state.tr.replaceWith(from, to, [nodes.horizontal_rule.create(), nodes.paragraph.create()]);
    dispatch(tr.setSelection(TextSelection.create(tr.doc, from + 2)).scrollIntoView());
  }
  return true;
};

export const SLASH_ITEMS: SlashItem[] = [
  { id: "paragraph", label: "正文", keys: ["text", "p", "zw", "dl", "段落"], command: setBlockType(nodes.paragraph) },
  ...[3, 4, 5, 6].map((level) => ({
    id: `h${level}`,
    label: `${"三四五六"[level - 3]}级标题`,
    keys: [`h${level}`, "heading", "bt", "#".repeat(level)],
    command: setBlockType(nodes.heading, { level }),
  })),
  { id: "bullet", label: "无序列表", keys: ["ul", "list", "-", "lb", "列表"], command: wrapInList(nodes.bullet_list) },
  { id: "ordered", label: "有序列表", keys: ["ol", "1.", "number", "yxlb", "编号"], command: wrapInList(nodes.ordered_list) },
  { id: "task", label: "待办", keys: ["todo", "task", "[]", "db", "checkbox"], command: makeTask },
  { id: "quote", label: "引用", keys: ["quote", ">", "yy"], command: wrapIn(nodes.blockquote) },
  { id: "code", label: "代码块", keys: ["code", "```", "dmk", "dm"], command: setBlockType(nodes.code_block) },
  { id: "hr", label: "分隔线", keys: ["hr", "---", "divider", "fgx"], command: insertRule },
  { id: "table", label: "表格", keys: ["table", "bg", "|"], command: insertTable },
  { id: "image", label: "图片", keys: ["image", "img", "tp", "picture"], command: chooseAndUpload(true), when: canUpload },
  { id: "file", label: "附件", keys: ["file", "attach", "fj", "wj"], command: chooseAndUpload(false), when: canUpload },
];

/** 按打的字筛选。空的时候全列出来。给了 `state` 时去掉这时用不了的（`when`）。 */
export function filterSlash(query: string, state?: EditorState): SlashItem[] {
  const q = query.trim().toLowerCase();
  const items = state ? SLASH_ITEMS.filter((it) => !it.when || it.when(state)) : SLASH_ITEMS;
  if (!q) return items;
  return items.filter((it) => it.label.includes(q) || it.keys.some((k) => k.toLowerCase().startsWith(q)));
}

export interface SlashState {
  active: boolean;
  /** `/` 所在的位置。 */
  from: number;
  query: string;
  /** 选中的是筛出来的第几个。 */
  index: number;
}

const CLOSED: SlashState = { active: false, from: 0, query: "", index: 0 };
/** 筛选的字最长几个，再长就当不是在用菜单。 */
const MAX_QUERY = 12;

export const slashKey = new PluginKey<SlashState>("tcms-slash");

type Meta = { open: number } | { close: true } | { index: number };

/** 菜单开着时，`/` 后面到光标的字；光标跑到别处、`/` 被删了就是 null（关掉菜单）。 */
function queryOf(state: EditorState, from: number): string | null {
  const { selection, doc } = state;
  if (!selection.empty || from >= doc.content.size) return null;
  const head = selection.head;
  const $from = doc.resolve(from);
  if (head <= from || !$from.sameParent(selection.$head)) return null;
  const text = doc.textBetween(from, head, "\n", "\n");
  if (!text.startsWith("/")) return null;
  const q = text.slice(1);
  if (q.length > MAX_QUERY || /\s/.test(q)) return null;
  return q;
}

export function slashState(state: EditorState): SlashState {
  return slashKey.getState(state) ?? CLOSED;
}

/** 选第 `index` 个：删掉 `/…`，执行这一项的命令。 */
export function pickSlash(view: Pick<EditorView, "state" | "dispatch">, index?: number): boolean {
  const st = slashState(view.state);
  if (!st.active) return false;
  const items = filterSlash(st.query, view.state);
  const item = items[index ?? st.index];
  if (!item) return false;
  view.dispatch(view.state.tr.delete(st.from, view.state.selection.head).setMeta(slashKey, { close: true }));
  // 图片、附件要用 view 弹出挑文件的框。
  item.command(view.state, (tr) => view.dispatch(tr), view as EditorView);
  return true;
}

function setMeta(view: Pick<EditorView, "state" | "dispatch">, meta: Meta) {
  view.dispatch(view.state.tr.setMeta(slashKey, meta));
}

export function slashPlugin(): Plugin<SlashState> {
  return new Plugin<SlashState>({
    key: slashKey,
    state: {
      init: () => CLOSED,
      apply(tr, prev, _old, state) {
        const meta = tr.getMeta(slashKey) as Meta | undefined;
        if (meta && "close" in meta) return CLOSED;
        if (meta && "open" in meta) return { active: true, from: meta.open, query: "", index: 0 };
        if (!prev.active) return prev;
        const from = tr.mapping.map(prev.from);
        const query = queryOf(state, from);
        const count = query === null ? 0 : filterSlash(query, state).length;
        if (query === null || !count) return CLOSED;
        const index = meta && "index" in meta ? (meta.index + count) % count : query === prev.query ? prev.index : 0;
        return { active: true, from, query, index };
      },
    },
    props: {
      handleTextInput(view, from, to, text) {
        if (text !== "/" || slashState(view.state).active) return false;
        const $from = view.state.doc.resolve(from);
        if ($from.parent.type.spec.code) return false;
        const before = $from.parent.textBetween(0, $from.parentOffset, "\n", "\n");
        if (before && !/\s$/.test(before)) return false;
        view.dispatch(view.state.tr.insertText("/", from, to).setMeta(slashKey, { open: from }));
        return true;
      },
      handleKeyDown(view, event) {
        const st = slashState(view.state);
        if (!st.active) return false;
        switch (event.key) {
          case "ArrowDown":
            setMeta(view, { index: st.index + 1 });
            return true;
          case "ArrowUp":
            setMeta(view, { index: st.index - 1 });
            return true;
          case "Enter":
          case "Tab":
            return pickSlash(view);
          case "Escape":
            setMeta(view, { close: true });
            return true;
          default:
            return false;
        }
      },
    },
    view: (editorView) => new SlashMenu(editorView),
  });
}

/** 菜单的样子：一个列表，跟在 `/` 下面。位置用 CSSOM 设（审核页的 CSP 不许 style 属性）。 */
class SlashMenu {
  private readonly view: EditorView;
  private readonly dom: HTMLElement;
  private shown = "";

  constructor(view: EditorView) {
    this.view = view;
    this.dom = document.createElement("div");
    this.dom.className = "slash-menu";
    this.dom.setAttribute("role", "listbox");
    this.dom.hidden = true;
    document.body.append(this.dom);
    this.update();
  }

  update() {
    const st = slashState(this.view.state);
    if (!st.active) {
      this.dom.hidden = true;
      this.shown = "";
      return;
    }
    const items = filterSlash(st.query, this.view.state);
    const key = `${st.query}\u0000${st.index}`;
    if (key !== this.shown) {
      this.shown = key;
      this.dom.replaceChildren(
        ...items.map((it, i) => {
          const row = document.createElement("div");
          row.className = i === st.index ? "slash-item on" : "slash-item";
          row.setAttribute("role", "option");
          row.setAttribute("aria-selected", String(i === st.index));
          row.dataset.slash = it.id;
          row.textContent = it.label;
          row.addEventListener("mousedown", (ev) => {
            ev.preventDefault();
            pickSlash(this.view, i);
            this.view.focus();
          });
          return row;
        }),
      );
    }
    const at = this.view.coordsAtPos(st.from);
    this.dom.style.left = `${at.left + window.scrollX}px`;
    this.dom.style.top = `${at.bottom + window.scrollY + 4}px`;
    this.dom.hidden = false;
  }

  destroy() {
    this.dom.remove();
  }
}
