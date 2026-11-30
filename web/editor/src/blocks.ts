// 正文里挪块（docs/editor.md 最后几节）：每块左边一个把手，拖着改块的先后；Alt+Shift+↑↓ 把光标所在的块往上、往下挪。
//
// 能互相换先后的是“一组”块：正文最外面一层（段落、标题、整个列表、引用、代码块、表格、分隔线），或者一个列表里的
// 各项（嵌套的列表也是一组）。一组用它的内容从哪开始（`start`）来认：正文是 0，列表是列表开头后面一格。
// 正文最外面一层的块只在正文里换先后；列表里的一项能拖进别的列表（嵌套的也行），也能拖到正文里，变回它里面的段落
// （带着的子列表变成正文里的列表，待办的勾去掉）。一个列表最后一项拖走了，这个列表也去掉。
//
// 挪就是一个事务：删掉这一块、插到新位置，撤销一次就回去。一起改时别人正好在这一块里打的字，挪的时候
// 跟着这一块一起被换成挪之前的样子（Yjs 里是删了再加一块新的）。
//
// 触屏上没有“鼠标停在一块上”，也没有浏览器的拖放：点一下某一块（光标进去），把手出在这一块左边；按住把手拖，
// 用 pointer 事件跟着手指走，松手的地方跟鼠标一样算空当。
//
// `moveTo`、`moveChild`、`moveTopBlock`、`moveBlock` 不碰 DOM，在 Node 里测（test/blocks.test.ts）；把手在 `blockHandles` 里。

import { NodeSelection, Plugin, PluginKey, TextSelection } from "prosemirror-state";
import type { Command, EditorState, Transaction } from "prosemirror-state";
import { Fragment } from "prosemirror-model";
import type { Node } from "prosemirror-model";
import type { EditorView } from "prosemirror-view";

/** 一组块里的第几块：`start` 是这一组的内容从哪开始（正文是 0），`index` 是第几块。 */
export interface Spot {
  start: number;
  index: number;
}

const isList = (node: Node) => node.type.name === "bullet_list" || node.type.name === "ordered_list";

/** `start` 开始的那一组块的父节点：正文，或者一个列表；`start` 不对（文档变了）时 `null`。 */
function groupAt(doc: Node, start: number): Node | null {
  if (start === 0) return doc;
  if (start < 1 || start > doc.content.size) return null;
  const $start = doc.resolve(start);
  const parent = $start.parent;
  return isList(parent) && $start.parentOffset === 0 ? parent : null;
}

/** 一组里第 `index` 块前面的位置（`index` 等于块数时是最后）。 */
function childPos(doc: Node, start: number, index: number): number {
  const group = groupAt(doc, start)!;
  let pos = start;
  for (let i = 0; i < index; i++) pos += group.child(i).nodeSize;
  return pos;
}

/** 光标（选区开头）所在的最外层块是第几块。 */
export function topIndex(state: EditorState): number {
  return state.selection.$from.index(0);
}

/** 光标所在的各层列表项，从最里面到最外面。 */
export function itemsAt(state: EditorState): Spot[] {
  const $from = state.selection.$from;
  const spots: Spot[] = [];
  for (let d = $from.depth; d > 0; d--) {
    if ($from.node(d).type.name === "list_item") spots.push({ start: $from.start(d - 1), index: $from.index(d - 1) });
  }
  return spots;
}

/**
 * 把 `from` 那一块挪到 `to` 那一组的第 `to.index` 个空当（0 是最前，块数是最后）。挪不动时返回 `null`：
 * 原地、越界、组不对、正文最外面一层的块往列表里放、一项放进它自己的子列表里。挪完光标放进挪过去的那一块开头。
 */
export function moveTo(state: EditorState, from: Spot, to: Spot): Transaction | null {
  const doc = state.doc;
  const src = groupAt(doc, from.start);
  const dst = groupAt(doc, to.start);
  if (!src || !dst) return null;
  if (from.index < 0 || from.index >= src.childCount || to.index < 0 || to.index > dst.childCount) return null;
  if (from.start === to.start && (to.index === from.index || to.index === from.index + 1)) return null;
  const node = src.child(from.index);
  const isItem = node.type.name === "list_item";
  // 正文最外面一层的块不往列表里放。
  if (!isItem && to.start !== 0) return null;
  const at0 = childPos(doc, from.start, from.index);
  const target = childPos(doc, to.start, to.index);
  if (target > at0 && target < at0 + node.nodeSize) return null;
  // 放进列表还是这一项；放进正文是它里面的块（勾去掉）。
  const content = isItem && to.start === 0 ? node.content : node;
  // 这个列表就这一项：整个列表去掉。
  const [delFrom, delTo] = isItem && src.childCount === 1 ? [from.start - 1, from.start - 1 + src.nodeSize] : [at0, at0 + node.nodeSize];
  // 先放再删：删的要是正文里唯一的一块，先删会让正文空着（正文至少一块）。
  const tr = state.tr.insert(target, content);
  // 删的正好挨着放的地方时，不能把刚放进去的算进来。
  tr.delete(tr.mapping.map(delFrom, 1), tr.mapping.map(delTo, -1));
  const pos = tr.mapping.slice(1).map(target, -1);
  const $in = tr.doc.resolve(Math.min(pos + 1, tr.doc.content.size));
  const first = content instanceof Fragment ? content.firstChild! : content;
  const sel = first.isTextblock || first.childCount ? TextSelection.near($in) : NodeSelection.create(tr.doc, pos);
  return tr.setSelection(sel).scrollIntoView();
}

/** 把一组里的第 `from` 块挪到同一组的第 `gap` 个空当。 */
export function moveChild(state: EditorState, start: number, from: number, gap: number): Transaction | null {
  return moveTo(state, { start, index: from }, { start, index: gap });
}

/** 把正文最外面一层的第 `from` 块挪到第 `gap` 个空当。 */
export function moveTopBlock(state: EditorState, from: number, gap: number): Transaction | null {
  return moveChild(state, 0, from, gap);
}

/**
 * 光标所在的块往上（`-1`）或往下（`1`）挪一块。光标在列表里时挪的是这一项；这一项在列表里挪到头了，
 * 往外一层挪（外面那一项，最后是整个列表）。
 */
export function moveBlock(dir: -1 | 1): Command {
  return (state, dispatch) => {
    const spots = [...itemsAt(state), { start: 0, index: topIndex(state) }];
    for (const { start, index } of spots) {
      const tr = moveChild(state, start, index, dir < 0 ? index - 1 : index + 2);
      if (!tr) continue;
      dispatch?.(tr);
      return true;
    }
    return false;
  };
}

const key = new PluginKey<null>("blockHandles");

/** 一组里鼠标在哪一块上：拿每块的 DOM 比纵坐标，返回第几块（没有块时 `-1`）。 */
function indexAt(view: EditorView, start: number, y: number): number {
  let best = -1;
  groupAt(view.state.doc, start)?.forEach((_node, offset, i) => {
    const dom = view.nodeDOM(start + offset);
    if (!(dom instanceof HTMLElement)) return;
    if (best < 0 || y >= dom.getBoundingClientRect().top) best = i;
  });
  return best;
}

/** 拖到一组里的哪个空当：鼠标在某一块的上半截是它前面，下半截是它后面。 */
function gapAt(view: EditorView, start: number, y: number): number {
  let gap = 0;
  groupAt(view.state.doc, start)?.forEach((_node, offset, i) => {
    const dom = view.nodeDOM(start + offset);
    if (!(dom instanceof HTMLElement)) return;
    const r = dom.getBoundingClientRect();
    if (y >= r.top + r.height / 2) gap = i + 1;
  });
  return gap;
}

const inside = (dom: unknown, y: number) => {
  if (!(dom instanceof HTMLElement)) return false;
  const r = dom.getBoundingClientRect();
  return y >= r.top && y < r.bottom;
};

/** 鼠标所在的最里面那一项（第 `top` 块是列表时往里找），不在列表项上时 `null`。 */
function itemAtY(view: EditorView, top: number, y: number): Spot | null {
  const doc = view.state.doc;
  let node = doc.child(top);
  let pos = childPos(doc, 0, top);
  let found: Spot | null = null;
  while (isList(node) && inside(view.nodeDOM(pos), y)) {
    const start = pos + 1;
    const index = indexAt(view, start, y);
    if (index < 0) break;
    found = { start, index };
    const item = node.child(index);
    const itemPos = childPos(doc, start, index);
    let next: { node: Node; pos: number } | null = null;
    item.forEach((child, offset) => {
      if (isList(child) && inside(view.nodeDOM(itemPos + 1 + offset), y)) next = { node: child, pos: itemPos + 1 + offset };
    });
    if (!next) break;
    ({ node, pos } = next);
  }
  return found;
}

/**
 * 拖 `from` 时放到哪：正文最外面一层的块放在正文的空当；列表里的一项放在鼠标所在的最里面那个列表的空当，
 * 鼠标不在列表上时放在正文的空当（拖出列表）。
 */
function targetAt(view: EditorView, from: Spot, y: number): Spot {
  if (from.start !== 0) {
    const top = indexAt(view, 0, y);
    const list = top >= 0 ? itemAtY(view, top, y) : null;
    if (list) return { start: list.start, index: gapAt(view, list.start, y) };
  }
  return { start: 0, index: gapAt(view, 0, y) };
}

/**
 * 把手：鼠标停在一块上时，这一块左边出现一个“⋮⋮”，按住拖到别的块的上半截、下半截放下。拖的时候有一条线标出放在哪。
 * 停在列表的一项上时，这一项的符号左边再出一个小把手，拖它能放进别的列表、也能拖出列表放到正文里。
 * 触屏上点一下某一块，把手出在光标所在的那一块（和那一项）；按住把手拖（pointer 事件，不走浏览器的拖放）。
 * 把手和那条线放在编辑器外面那层（不在可编辑的区域里），位置用 CSSOM 设（审核页的 CSP 不许 style 属性）。
 */
export function blockHandles(): Plugin {
  let dragFrom: Spot | null = null;
  return new Plugin({
    key,
    view(view) {
      const holder = view.dom.parentElement;
      if (!holder) return {};
      holder.classList.add("block-handles");
      // 用 div：Chromium 里按钮拖不起来。
      const makeHandle = (className: string, label: string) => {
        const el = document.createElement("div");
        el.className = className;
        el.setAttribute("role", "button");
        el.draggable = true;
        el.textContent = "⋮⋮";
        el.title = `拖着挪${label}（也可以 Alt+Shift+↑↓）`;
        el.setAttribute("aria-label", `拖着挪${label}`);
        el.hidden = true;
        return el;
      };
      const handle = makeHandle("block-handle", "这一块");
      const itemHandle = makeHandle("block-handle item-handle", "列表里这一项");
      const line = document.createElement("div");
      line.className = "block-drop-line";
      line.hidden = true;
      holder.append(handle, itemHandle, line);
      // 两个把手各自对着哪一块。
      let current = -1;
      let item: Spot | null = null;
      // 最近一次按下是手指（或笔）：把手跟着光标所在的块，不跟鼠标。
      let touch = false;
      // 正在用手指拖：按下把手的那个 pointer。
      let touchPointer: number | null = null;

      const rectOf = (spot: Spot, where: "top" | "bottom") => {
        if (!groupAt(view.state.doc, spot.start)) return null;
        const dom = view.nodeDOM(childPos(view.state.doc, spot.start, spot.index));
        if (!(dom instanceof HTMLElement)) return null;
        const r = dom.getBoundingClientRect();
        const h = holder.getBoundingClientRect();
        return { y: (where === "top" ? r.top : r.bottom) - h.top, x: r.left - h.left };
      };
      const show = (i: number) => {
        const at = i >= 0 && i < view.state.doc.childCount ? rectOf({ start: 0, index: i }, "top") : null;
        current = at ? i : -1;
        handle.hidden = !at;
        if (at) handle.style.top = `${at.y}px`;
      };
      const showItem = (spot: Spot | null) => {
        const group = spot && groupAt(view.state.doc, spot.start);
        const at = spot && group && spot.index < group.childCount ? rectOf(spot, "top") : null;
        item = at ? spot : null;
        itemHandle.hidden = !at;
        if (!at) return;
        // 在这一项的符号（• 1. ☐）左边。
        itemHandle.style.top = `${at.y}px`;
        itemHandle.style.left = `${Math.max(at.x - 40, 0)}px`;
      };
      const hideAll = () => {
        handle.hidden = true;
        itemHandle.hidden = true;
      };
      const showLine = (from: Spot, y: number) => {
        const to = targetAt(view, from, y);
        const n = groupAt(view.state.doc, to.start)?.childCount ?? 0;
        const at = !moveTo(view.state, from, to)
          ? null
          : to.index < n
            ? rectOf(to, "top")
            : rectOf({ start: to.start, index: n - 1 }, "bottom");
        line.hidden = !at;
        if (!at) return;
        line.style.top = `${at.y}px`;
        // 放进列表：线从这个列表的项开始画。
        line.style.left = to.start === 0 ? "" : `${at.x}px`;
      };
      const spotOf = (el: EventTarget | null): Spot | null =>
        el === itemHandle ? item : current >= 0 ? { start: 0, index: current } : null;

      const onMove = (e: MouseEvent) => {
        if (dragFrom !== null || !view.editable || touch) return;
        const top = indexAt(view, 0, e.clientY);
        show(top);
        showItem(top >= 0 ? itemAtY(view, top, e.clientY) : null);
      };
      const onLeave = (e: MouseEvent) => {
        if (dragFrom === null && !holder.contains(e.relatedTarget as globalThis.Node | null)) hideAll();
      };
      const onPointerDown = (e: PointerEvent) => {
        touch = e.pointerType !== "mouse";
      };
      const onBlur = () => {
        if (touch && dragFrom === null) hideAll();
      };
      // 手指按住把手：按下就开始拖（把手只有拖这一个用处，不用等长按）。
      const onHandleDown = (e: PointerEvent) => {
        const spot = spotOf(e.currentTarget);
        if (e.pointerType === "mouse" || !spot || !view.editable) return;
        e.preventDefault();
        touch = true;
        touchPointer = e.pointerId;
        dragFrom = spot;
        (e.currentTarget as HTMLElement).setPointerCapture(e.pointerId);
        holder.classList.add("block-dragging");
      };
      const onHandleMove = (e: PointerEvent) => {
        if (e.pointerId !== touchPointer || !dragFrom) return;
        e.preventDefault();
        // 拖到窗口上下边上时往那边滚，长的正文也能拖过去。
        const edge = 40;
        if (e.clientY < edge) window.scrollBy(0, -12);
        else if (e.clientY > window.innerHeight - edge) window.scrollBy(0, 12);
        showLine(dragFrom, e.clientY);
      };
      const endDrag = () => {
        touchPointer = null;
        dragFrom = null;
        line.hidden = true;
        holder.classList.remove("block-dragging");
      };
      const onHandleUp = (e: PointerEvent) => {
        if (e.pointerId !== touchPointer || !dragFrom) return;
        const from = dragFrom;
        const tr = moveTo(view.state, from, targetAt(view, from, e.clientY));
        endDrag();
        if (tr) view.dispatch(tr);
        view.focus();
      };
      const onHandleCancel = (e: PointerEvent) => {
        if (e.pointerId === touchPointer) endDrag();
      };
      const onDragStart = (e: DragEvent) => {
        // 手指拖的时候，有的浏览器长按会再起一次浏览器的拖放：不要。
        if (touchPointer !== null) {
          e.preventDefault();
          return;
        }
        const spot = spotOf(e.currentTarget);
        if (!spot || !e.dataTransfer) return;
        dragFrom = spot;
        const pos = childPos(view.state.doc, spot.start, spot.index);
        const dom = view.nodeDOM(pos);
        e.dataTransfer.effectAllowed = "move";
        e.dataTransfer.setData("text/plain", view.state.doc.nodeAt(pos)?.textContent ?? "");
        if (dom instanceof HTMLElement) e.dataTransfer.setDragImage(dom, 0, 0);
        holder.classList.add("block-dragging");
      };
      const onDragOver = (e: DragEvent) => {
        if (dragFrom === null) return;
        e.preventDefault();
        showLine(dragFrom, e.clientY);
      };
      view.dom.addEventListener("mousemove", onMove);
      holder.addEventListener("mouseleave", onLeave);
      view.dom.addEventListener("dragover", onDragOver);
      view.dom.addEventListener("pointerdown", onPointerDown, true);
      view.dom.addEventListener("blur", onBlur);
      for (const el of [handle, itemHandle]) {
        el.addEventListener("dragstart", onDragStart);
        el.addEventListener("dragend", endDrag);
        el.addEventListener("pointerdown", onHandleDown);
        el.addEventListener("pointermove", onHandleMove);
        el.addEventListener("pointerup", onHandleUp);
        el.addEventListener("pointercancel", onHandleCancel);
      }
      return {
        update() {
          if (dragFrom !== null) return;
          if (touch && view.editable && view.hasFocus()) {
            // 触屏：把手跟着光标所在的块，小把手跟着光标所在的最里面那一项。
            show(topIndex(view.state));
            showItem(itemsAt(view.state)[0] ?? null);
            return;
          }
          // 内容变了（别人改的、挪完了）：把手跟着这一块；那一项对不上了就收起。
          if (!handle.hidden) show(Math.min(current, view.state.doc.childCount - 1));
          if (!itemHandle.hidden) showItem(item);
        },
        destroy() {
          view.dom.removeEventListener("mousemove", onMove);
          holder.removeEventListener("mouseleave", onLeave);
          view.dom.removeEventListener("dragover", onDragOver);
          view.dom.removeEventListener("pointerdown", onPointerDown, true);
          view.dom.removeEventListener("blur", onBlur);
          handle.remove();
          itemHandle.remove();
          line.remove();
          holder.classList.remove("block-handles", "block-dragging");
        },
      };
    },
    props: {
      // 放下：是从把手拖来的就挪这一块（这一项）；别的（拖文字、图片、文件）照 ProseMirror 和别的插件原来的做法。
      handleDrop(view, event) {
        if (dragFrom === null) return false;
        const from = dragFrom;
        dragFrom = null;
        const tr = moveTo(view.state, from, targetAt(view, from, (event as DragEvent).clientY));
        if (tr) view.dispatch(tr);
        view.focus();
        return true;
      },
    },
  });
}
