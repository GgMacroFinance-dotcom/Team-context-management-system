// 提到别的条目（docs/editor.md E3）：打 `@` 接着打字，弹出搜到的条目，上下键挑、回车或 Tab 选，Esc 关掉。
// 选了以后 `@…` 换成一个链接：字是那一条的标题，地址是 `ctx://item/<id>`（服务端 tcms_core::mention 认的就是这个）。
// 只读时点这个链接到那一条的条目页，编辑时按住 Ctrl/⌘ 点。
//
// 搜条目是审核页给的（`Mentions.search`，带令牌调 `/api/items?q=`），异步回来以后用 meta 交给插件的状态；
// 搜的时候打的字又变了，旧的结果不要。状态和命令不碰 DOM，在 Node 里测（test/mention.test.ts）。

import { Plugin, PluginKey } from "prosemirror-state";
import type { EditorState, Transaction } from "prosemirror-state";
import type { EditorView } from "prosemirror-view";

import { schema } from "./schema.ts";

export const MENTION_PREFIX = "ctx://item/";
const ID = /^ctx:\/\/item\/(ctx_[0-9A-Z]{26})$/;

/** 链接地址 → 提到的条目 id；不是提到别的条目时为 null。 */
export function mentionId(href: string | null | undefined): string | null {
  const m = ID.exec(href ?? "");
  return m ? m[1] : null;
}

export interface MentionItem {
  id: string;
  title: string;
  /** 类型（显示用）。 */
  kind?: string;
  /** 范围（显示用）。 */
  scope?: string;
}

/** 审核页给的：搜条目、打开一条。 */
export interface Mentions {
  /** 按打的字搜条目。只读时不用给。 */
  search?(query: string): Promise<MentionItem[]>;
  /** 点提到的链接时打开那一条。 */
  open(id: string): void;
}

export interface MentionState {
  active: boolean;
  /** `@` 所在的位置。 */
  from: number;
  query: string;
  /** 搜到的结果是按哪个字搜的（和 `query` 不一样时还在搜）。 */
  searched: string | null;
  items: MentionItem[];
  index: number;
}

const CLOSED: MentionState = { active: false, from: 0, query: "", searched: null, items: [], index: 0 };
/** 打的字最长几个，再长就当不是在提到条目。 */
const MAX_QUERY = 20;
/** 最多列几条。 */
export const MAX_ITEMS = 8;

export const mentionKey = new PluginKey<MentionState>("tcms-mention");

type Meta = { open: number } | { close: true } | { index: number } | { results: string; items: MentionItem[] };

export function mentionState(state: EditorState): MentionState {
  return mentionKey.getState(state) ?? CLOSED;
}

/** 菜单开着时，`@` 后面到光标的字；光标跑到别处、`@` 被删了、打了空格就是 null（关掉）。 */
function queryOf(state: EditorState, from: number): string | null {
  const { selection, doc } = state;
  if (!selection.empty || from >= doc.content.size) return null;
  const head = selection.head;
  if (head <= from || !doc.resolve(from).sameParent(selection.$head)) return null;
  const text = doc.textBetween(from, head, "\n", "\n");
  if (!text.startsWith("@")) return null;
  const q = text.slice(1);
  if (q.length > MAX_QUERY || /\s/.test(q)) return null;
  return q;
}

/** 搜到的结果交给插件（审核页回来以后调；测试里直接调）。 */
export function setMentionResults(view: Pick<EditorView, "state" | "dispatch">, query: string, items: MentionItem[]) {
  view.dispatch(view.state.tr.setMeta(mentionKey, { results: query, items: items.slice(0, MAX_ITEMS) }));
}

/** 选第 `index` 个：`@…` 换成指向那一条的链接，接着打的字不带链接。 */
export function pickMention(view: Pick<EditorView, "state" | "dispatch">, index?: number): boolean {
  const st = mentionState(view.state);
  const it = st.active && st.searched === st.query ? st.items[index ?? st.index] : undefined;
  if (!it) return false;
  const link = schema.marks.link.create({ href: MENTION_PREFIX + it.id, title: null });
  const tr = view.state.tr
    .replaceWith(st.from, view.state.selection.head, schema.text(it.title || it.id, [link]))
    .removeStoredMark(schema.marks.link)
    .setMeta(mentionKey, { close: true });
  view.dispatch(tr.scrollIntoView());
  return true;
}

function setMeta(view: Pick<EditorView, "state" | "dispatch">, meta: Meta) {
  view.dispatch(view.state.tr.setMeta(mentionKey, meta));
}

/** `@` 前面是字母、数字、`.` 这些时不弹（邮箱地址）。 */
const EMAIL_BEFORE = /[A-Za-z0-9._%+-]$/;

function apply(tr: Transaction, prev: MentionState, state: EditorState): MentionState {
  const meta = tr.getMeta(mentionKey) as Meta | undefined;
  if (meta && "close" in meta) return CLOSED;
  if (meta && "open" in meta) return { ...CLOSED, active: true, from: meta.open };
  if (!prev.active) return prev;
  const from = tr.mapping.map(prev.from);
  const query = queryOf(state, from);
  if (query === null) return CLOSED;
  let { items, searched, index } = prev;
  if (meta && "results" in meta) {
    if (meta.results !== query) return { ...prev, from, query };
    items = meta.items;
    searched = query;
    index = 0;
  }
  if (meta && "index" in meta && items.length) index = (meta.index + items.length) % items.length;
  if (query !== prev.query && !(meta && "results" in meta)) index = 0;
  return { active: true, from, query, searched, items, index };
}

/** 打 `@` 出候选、选了插链接、点链接打开那一条。`mentions` 为空时只显示链接，不能点、不弹候选。 */
export function mentionPlugin(mentions: Mentions | null): Plugin<MentionState> {
  return new Plugin<MentionState>({
    key: mentionKey,
    state: { init: () => CLOSED, apply: (tr, prev, _old, state) => apply(tr, prev, state) },
    props: {
      handleTextInput(view, from, to, text) {
        if (text !== "@" || !mentions?.search || mentionState(view.state).active) return false;
        const $from = view.state.doc.resolve(from);
        if ($from.parent.type.spec.code) return false;
        const before = $from.parent.textBetween(0, $from.parentOffset, "\n", "\n");
        if (EMAIL_BEFORE.test(before)) return false;
        view.dispatch(view.state.tr.insertText("@", from, to).setMeta(mentionKey, { open: from }));
        return true;
      },
      handleKeyDown(view, event) {
        const st = mentionState(view.state);
        if (!st.active) return false;
        switch (event.key) {
          case "ArrowDown":
            if (!st.items.length) return false;
            setMeta(view, { index: st.index + 1 });
            return true;
          case "ArrowUp":
            if (!st.items.length) return false;
            setMeta(view, { index: st.index - 1 });
            return true;
          case "Enter":
          case "Tab":
            // 还没搜到（或没搜到）时回车照常换行，菜单关掉。
            if (pickMention(view)) return true;
            setMeta(view, { close: true });
            return false;
          case "Escape":
            setMeta(view, { close: true });
            return true;
          default:
            return false;
        }
      },
      handleDOMEvents: {
        click(view, event) {
          const a = (event.target as HTMLElement | null)?.closest?.("a[href]");
          if (!a || !mentions || !view.dom.contains(a)) return false;
          const id = mentionId(a.getAttribute("href"));
          if (!id) return false;
          if (view.editable && !(event.ctrlKey || event.metaKey)) return false;
          event.preventDefault();
          mentions.open(id);
          return true;
        },
      },
    },
    view: (editorView) => new MentionMenu(editorView, mentions),
  });
}

/** 候选的样子：跟在 `@` 下面的列表，搜的时候写“正在找…”。位置用 CSSOM 设（审核页的 CSP 不许 style 属性）。 */
class MentionMenu {
  private readonly view: EditorView;
  private readonly mentions: Mentions | null;
  private readonly dom: HTMLElement;
  private shown = "";
  private asked: string | null = null;
  private timer: ReturnType<typeof setTimeout> | undefined;

  constructor(view: EditorView, mentions: Mentions | null) {
    this.view = view;
    this.mentions = mentions;
    this.dom = document.createElement("div");
    this.dom.className = "mention-menu";
    this.dom.setAttribute("role", "listbox");
    this.dom.setAttribute("aria-label", "提到哪一条");
    this.dom.hidden = true;
    document.body.append(this.dom);
  }

  /** 打的字变了：停一下再搜（一个字一个字打时不每个字都搜）。 */
  private ask(query: string) {
    if (this.asked === query) return;
    this.asked = query;
    clearTimeout(this.timer);
    const search = this.mentions?.search;
    if (!search || !query) return;
    this.timer = setTimeout(() => {
      search(query).then(
        (items) => {
          const st = mentionState(this.view.state);
          if (!this.view.isDestroyed && st.active && st.query === query) setMentionResults(this.view, query, items);
        },
        () => {
          if (!this.view.isDestroyed && mentionState(this.view.state).query === query) setMentionResults(this.view, query, []);
        },
      );
    }, 150);
  }

  update() {
    const st = mentionState(this.view.state);
    if (!st.active) {
      this.dom.hidden = true;
      this.shown = "";
      this.asked = null;
      clearTimeout(this.timer);
      return;
    }
    this.ask(st.query);
    const ready = st.searched === st.query;
    const key = `${st.query}\u0000${st.index}\u0000${ready}\u0000${st.items.map((i) => i.id).join(",")}`;
    if (key !== this.shown) {
      this.shown = key;
      const note = (text: string) => {
        const row = document.createElement("div");
        row.className = "slash-note";
        row.textContent = text;
        return row;
      };
      if (!st.query) {
        this.dom.replaceChildren(note("接着打条目的标题、标签里的字"));
      } else if (!ready) {
        this.dom.replaceChildren(note("正在找…"));
      } else if (!st.items.length) {
        this.dom.replaceChildren(note("没找到"));
      } else {
        this.dom.replaceChildren(
          ...st.items.map((it, i) => {
            const row = document.createElement("div");
            row.className = i === st.index ? "slash-item on" : "slash-item";
            row.setAttribute("role", "option");
            row.setAttribute("aria-selected", String(i === st.index));
            row.dataset.mention = it.id;
            row.textContent = it.title || it.id;
            if (it.kind || it.scope) {
              const small = document.createElement("span");
              small.className = "slash-meta";
              small.textContent = [it.kind, it.scope].filter(Boolean).join(" · ");
              row.append(small);
            }
            row.addEventListener("mousedown", (ev) => {
              ev.preventDefault();
              pickMention(this.view, i);
              this.view.focus();
            });
            return row;
          }),
        );
      }
    }
    const at = this.view.coordsAtPos(st.from);
    this.dom.style.left = `${at.left + window.scrollX}px`;
    this.dom.style.top = `${at.bottom + window.scrollY + 4}px`;
    this.dom.hidden = false;
  }

  destroy() {
    clearTimeout(this.timer);
    this.dom.remove();
  }
}
