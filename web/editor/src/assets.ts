// 图片和附件（docs/editor.md E3）。
//
// - 放在哪：上传的文件放进上下文仓库根目录的 `assets/`，一个文件一个提交（服务端 `POST /api/assets`）。
//   文件名是内容的哈希前 12 位加原来的名字，同一个文件传两次还是那一个。
// - 正文里怎么写：图片是 `![说明](../assets/xxx.png)`，附件是一个链接 `[名字](../assets/xxx.pdf)`，
//   地址都相对这一条所在的文件写，在 GitHub 上看 Markdown 也找得到。
// - 怎么显示：`<img>` 不能带令牌，所以用令牌取回来（`fetch`），变成 `blob:` 地址再显示。CSP 的 img-src 只放开了
//   `blob:`，外面网站的图片不显示（不往别处发请求），只写出地址。
// - 怎么下载附件：只读时点链接、编辑时按住 Ctrl/⌘ 点，用令牌取回来存成文件。
// - 怎么插：斜杠菜单的“图片”“附件”挑文件；粘贴、拖进来的文件也上传。

import type { Node } from "prosemirror-model";
import { Plugin, PluginKey, TextSelection } from "prosemirror-state";
import type { Command, EditorState } from "prosemirror-state";
import type { EditorView, NodeView } from "prosemirror-view";

import { schema } from "./schema.ts";

export const ASSET_DIR = "assets";

/** 上传以后服务端回的。 */
export interface Uploaded {
  /** 仓库里的路径，`assets/<哈希>-<名字>`。 */
  path: string;
  /** 原来的名字（插附件时当链接的字）。 */
  name: string;
  /** 是不是能显示的图片（png、jpeg、gif、webp）。 */
  image: boolean;
}

/** 编辑器取、传附件用的：审核页给（带上令牌）。 */
export interface Assets {
  /** 这一条所在的文件（仓库里的路径），正文里的相对地址照它算。 */
  file: string;
  /** 取仓库里的一个附件。 */
  fetch(path: string): Promise<Blob>;
  /** 上传一个文件。不给时不能插图片、附件（只读）。出错时抛出来，审核页自己写明为什么。 */
  upload?(file: File): Promise<Uploaded>;
}

/** 正文里的地址 → 仓库里 `assets/` 下面的路径；不是（外面的网址、别的文件）时为 null。 */
export function resolveAsset(file: string, src: string): string | null {
  if (/^[a-z][a-z0-9+.-]*:|^\/\//i.test(src)) return null;
  let s = src.split(/[?#]/)[0];
  try {
    s = decodeURI(s);
  } catch {
    // 不是合法的转义，照原样。
  }
  const parts = s.startsWith("/") ? [] : file.split("/").slice(0, -1);
  for (const seg of s.split("/")) {
    if (!seg || seg === ".") continue;
    if (seg === "..") {
      if (!parts.length) return null;
      parts.pop();
    } else {
      parts.push(seg);
    }
  }
  return parts.length === 2 && parts[0] === ASSET_DIR ? parts.join("/") : null;
}

/** 仓库里的路径 → 正文里相对 `file` 的地址。 */
export function relativeTo(file: string, path: string): string {
  return "../".repeat(file.split("/").length - 1) + path;
}

/** 附件存下来时的名字：去掉前面的哈希。 */
export function downloadName(path: string): string {
  const base = path.split("/").pop() ?? path;
  return base.replace(/^[0-9a-f]{12}-/, "");
}

/** 插图片时的说明：文件名去掉扩展名。 */
function altOf(name: string): string {
  return name.replace(/\.[^.]+$/, "");
}

export const assetsKey = new PluginKey<Assets | null>("tcms-assets");

export function assetsOf(state: EditorState): Assets | null {
  return assetsKey.getState(state) ?? null;
}

// 取回来的 `blob:` 地址，按仓库里的路径记着。文件名里有内容的哈希，同一个路径内容不会变，整个页面共用。
const urls = new Map<string, Promise<string>>();

function blobURL(assets: Assets, path: string): Promise<string> {
  let u = urls.get(path);
  if (!u) {
    u = assets.fetch(path).then((b) => URL.createObjectURL(b));
    u.catch(() => urls.delete(path));
    urls.set(path, u);
  }
  return u;
}

/** 图片：仓库里的用令牌取回来显示；外面的、取不到的写出地址。 */
class ImageView implements NodeView {
  dom: HTMLElement;

  constructor(node: Node, assets: Assets | null) {
    const { src, alt, title } = node.attrs as { src: string; alt: string | null; title: string | null };
    this.dom = document.createElement("span");
    this.dom.className = "tcms-image";
    const path = assets ? resolveAsset(assets.file, src) : null;
    const note = (text: string) => {
      this.dom.classList.add("missing");
      this.dom.textContent = `${text}${alt ? `（${alt}）` : ""}：${src}`;
    };
    if (!assets || !path) {
      note("外面的图片不显示");
      return;
    }
    const img = document.createElement("img");
    img.alt = alt ?? "";
    if (title) img.title = title;
    this.dom.append(img);
    blobURL(assets, path).then(
      (u) => {
        img.src = u;
      },
      () => note("图片取不到"),
    );
  }

  ignoreMutation() {
    return true;
  }
}

/** 下载附件。 */
function download(assets: Assets, path: string) {
  blobURL(assets, path).then((u) => {
    const a = document.createElement("a");
    a.href = u;
    a.download = downloadName(path);
    document.body.append(a);
    a.click();
    a.remove();
  });
}

/** 插一个上传好的文件：图片放进一段（空段落里就用这一段），附件是光标处的一个链接。 */
export function insertUploaded(view: Pick<EditorView, "state" | "dispatch">, up: Uploaded, asImage: boolean): void {
  const assets = assetsOf(view.state);
  if (!assets) return;
  const src = relativeTo(assets.file, up.path);
  const { state } = view;
  const { $from } = state.selection;
  const inCode = !!$from.parent.type.spec.code;
  const inCell = $from.depth >= 1 && $from.node(-1).type.spec.tableRole !== undefined;
  const tr = state.tr;
  if (asImage) {
    const img = schema.nodes.image.create({ src, alt: altOf(up.name) || null });
    const emptyPara = $from.parent.type === schema.nodes.paragraph && $from.parent.content.size === 0;
    if (emptyPara || (inCell && !inCode)) {
      tr.replaceSelectionWith(img, false);
    } else {
      // 图片单独一段，放在这一块后面，光标放在图片后面。
      const at = $from.after();
      tr.insert(at, schema.nodes.paragraph.create(null, img));
      tr.setSelection(TextSelection.create(tr.doc, at + 2));
    }
  } else {
    const text = schema.text(up.name, [schema.marks.link.create({ href: src })]);
    if (inCode) {
      const at = $from.after();
      tr.insert(at, schema.nodes.paragraph.create(null, text));
      tr.setSelection(TextSelection.create(tr.doc, at + 1 + text.nodeSize));
    } else {
      tr.replaceSelectionWith(text, false);
      // 接着打的字不带链接。
      tr.removeStoredMark(schema.marks.link);
    }
  }
  view.dispatch(tr.scrollIntoView());
}

/** 一个一个传，传好一个插一个。`asImage` 为空时，图片插成图片、别的插成附件。 */
export async function uploadFiles(view: EditorView, files: File[], asImage: boolean | null): Promise<void> {
  const assets = assetsOf(view.state);
  if (!assets?.upload) return;
  for (const f of files) {
    let up: Uploaded;
    try {
      up = await assets.upload(f);
    } catch {
      // 审核页已经写明了为什么，剩下的不传了。
      return;
    }
    if (view.isDestroyed) return;
    insertUploaded(view, up, asImage ?? up.image);
  }
}

const IMAGE_TYPES = "image/png,image/jpeg,image/gif,image/webp";

/** 斜杠菜单的“图片”“附件”：挑文件、上传、插进来。不能上传（只读、审核页没给）时不能选。 */
export function chooseAndUpload(asImage: boolean): Command {
  return (state, dispatch, view) => {
    if (!assetsOf(state)?.upload) return false;
    if (dispatch && view) {
      const input = document.createElement("input");
      input.type = "file";
      input.multiple = true;
      if (asImage) input.accept = IMAGE_TYPES;
      input.hidden = true;
      input.addEventListener("change", () => {
        const files = [...(input.files ?? [])];
        input.remove();
        if (files.length) void uploadFiles(view, files, asImage);
      });
      document.body.append(input);
      input.click();
    }
    return true;
  };
}

/** 剪贴板、拖进来的东西里的文件。剪贴板里同时有字（不只是文件名）时不算，照字粘贴。 */
export function droppedFiles(data: DataTransfer | null): File[] {
  if (!data) return [];
  const files = [...data.files];
  if (!files.length) return [];
  const text = data.getData("text/plain").trim();
  if (text && !files.some((f) => f.name === text)) return [];
  return files;
}

/** 显示图片、下载附件、粘贴和拖进来的文件上传。`assets` 为空时图片只写出地址。 */
export function assetsPlugin(assets: Assets | null): Plugin {
  return new Plugin({
    key: assetsKey,
    state: { init: () => assets, apply: (_tr, v) => v },
    props: {
      nodeViews: { image: (node) => new ImageView(node, assets) },
      handleDOMEvents: {
        click(view, event) {
          const a = (event.target as HTMLElement | null)?.closest?.("a[href]");
          if (!a || !assets || !view.dom.contains(a)) return false;
          const path = resolveAsset(assets.file, a.getAttribute("href") ?? "");
          if (!path) return false;
          if (view.editable && !(event.ctrlKey || event.metaKey)) return false;
          event.preventDefault();
          download(assets, path);
          return true;
        },
      },
      handlePaste(view, event) {
        const files = droppedFiles(event.clipboardData);
        if (!files.length || !assets?.upload) return false;
        event.preventDefault();
        void uploadFiles(view, files, null);
        return true;
      },
      handleDrop(view, event, _slice, moved) {
        if (moved) return false;
        const files = droppedFiles((event as DragEvent).dataTransfer);
        if (!files.length || !assets?.upload) return false;
        event.preventDefault();
        const at = view.posAtCoords({ left: event.clientX, top: event.clientY });
        if (at) view.dispatch(view.state.tr.setSelection(TextSelection.near(view.state.doc.resolve(at.pos))));
        void uploadFiles(view, files, null);
        return true;
      },
    },
  });
}
