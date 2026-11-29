//! 图片和附件（`docs/editor.md` E3）：人在编辑器里上传的文件放进上下文仓库根目录的 `assets/`，一个文件一个提交。
//!
//! - 文件名：内容的 SHA-256 前 12 位（十六进制）加原来的名字（[`safe_name`] 整理过），比如
//!   `assets/3f2a9c01b7de-季度报告.pdf`。同样的内容、同样的名字传两次还是那一个文件，第二次不提交。
//! - 大小有上限（调用的人给，`tcms serve --max-asset-mb`），空文件不要。
//! - 扩展名是 png、jpg、jpeg、gif、webp 的要真的是这种图片（看文件开头的几个字节），审核页才把它当图片显示；
//!   别的文件（包括 svg）都当附件，下载时不在网页里打开。
//! - `assets/` 不是范围，索引器不读这里，检索、MCP 都看不到这些文件；正文里引用它们的链接照常索引。
//!
//! 和改单条排在同一个提交队列里：配了远端时先拉 → 提交（HEAD 没变才提交）→ 索引 → 配了远端时推上去。

use sha2::{Digest, Sha256};
use tcms_git::{ContextRepo, FileEdit};
use tcms_store::Store;

use crate::accept::WriteError;
use crate::edit_item::Committer;
use crate::sync::{RemoteReport, pull_before, push_after};

/// 放附件的目录（上下文仓库的根目录下）。
pub const ASSET_DIR: &str = "assets";
/// 文件名里内容哈希的长度（十六进制的位数）。
const HASH_LEN: usize = 12;
/// 整理过的名字最多几个字（不算哈希）。
const MAX_NAME_CHARS: usize = 80;

/// 上传好了。
#[derive(Debug, Clone)]
pub struct AssetAdded {
    /// 仓库里的路径，`assets/<哈希>-<名字>`。
    pub path: String,
    /// 整理过的名字（不带哈希）。
    pub name: String,
    pub bytes: usize,
    /// 是能在网页里显示的图片（[`image_type`]）。
    pub image: bool,
    /// 新的提交；已经有一样的文件时为空。
    pub commit: Option<String>,
    /// 配了远端时，拉和推的结果。
    pub remote: Option<RemoteReport>,
}

/// 能在网页里显示的图片：扩展名 → 类型。
pub fn image_type(path: &str) -> Option<&'static str> {
    let ext = path.rsplit_once('.')?.1.to_ascii_lowercase();
    Some(match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        _ => return None,
    })
}

/// 内容和扩展名说的图片对得上（看开头的几个字节）。
fn looks_like(mime: &str, bytes: &[u8]) -> bool {
    match mime {
        "image/png" => bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
        "image/jpeg" => bytes.starts_with(&[0xFF, 0xD8, 0xFF]),
        "image/gif" => bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a"),
        "image/webp" => bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP",
        _ => false,
    }
}

/// 整理上传的文件名，放进路径和 Markdown 链接里都不用转义：
/// 只留最后一段（去掉目录）；字母（包括中文）、数字、`.`、`-`、`_` 留着，别的（空格、括号、`#`、`%`……）换成 `-`，
/// 连着的 `-` 并成一个；开头不能是 `.`、`-`；最多 80 个字，扩展名小写、留着。整理完是空的时候叫 `file`。
pub fn safe_name(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or("");
    let mut out = String::new();
    for c in base.chars() {
        let keep = c.is_alphanumeric() || matches!(c, '.' | '-' | '_');
        let c = if keep { c } else { '-' };
        if c == '-' && out.ends_with('-') {
            continue;
        }
        out.push(c);
    }
    let out = out.trim_start_matches(['.', '-']).trim_end_matches('-');
    let (stem, ext) = match out.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() && !e.is_empty() && e.chars().count() <= 10 => {
            (s, Some(e.to_lowercase()))
        }
        _ => (out, None),
    };
    let room = MAX_NAME_CHARS.saturating_sub(ext.as_ref().map_or(0, |e| e.chars().count() + 1));
    let stem: String = stem.chars().take(room).collect();
    let stem = stem.trim_end_matches(['.', '-']);
    let stem = if stem.is_empty() { "file" } else { stem };
    match ext {
        Some(e) => format!("{stem}.{e}"),
        None => stem.to_owned(),
    }
}

/// 上传的文件放在仓库里的哪里。
pub fn asset_path(name: &str, bytes: &[u8]) -> String {
    let hash = hex(&Sha256::digest(bytes));
    format!("{ASSET_DIR}/{}-{}", &hash[..HASH_LEN], safe_name(name))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// 是 `assets/` 下面一个文件的路径（只有一层，名字里没有 `/`、`..`）。取附件时先查。
pub fn is_asset_path(path: &str) -> bool {
    match path.split_once('/') {
        Some((dir, name)) => {
            dir == ASSET_DIR
                && !name.is_empty()
                && !name.contains(['/', '\\'])
                && !name.starts_with('.')
                && !name.chars().any(char::is_control)
        }
        None => false,
    }
}

fn bad<T>(m: impl Into<String>) -> Result<T, WriteError> {
    Err(WriteError::Invalid(m.into()))
}

/// 上传一个文件。`max_bytes` 是大小上限。
pub async fn add_asset(
    repo: &ContextRepo,
    store: &Store,
    name: &str,
    bytes: &[u8],
    max_bytes: usize,
    by: &Committer,
) -> Result<AssetAdded, WriteError> {
    if bytes.is_empty() {
        return bad("空文件不用传");
    }
    if bytes.len() > max_bytes {
        return bad(format!(
            "文件太大：{}，上限是 {}",
            human(bytes.len()),
            human(max_bytes)
        ));
    }
    let path = asset_path(name, bytes);
    let image = match image_type(&path) {
        Some(mime) if looks_like(mime, bytes) => true,
        Some(mime) => return bad(format!("文件名说是图片（{mime}），内容不是")),
        None => false,
    };
    let clean = path[ASSET_DIR.len() + 1 + HASH_LEN + 1..].to_owned();

    let lock = store.begin_commit().await?;
    let mut report = pull_before(by.remote.as_ref(), repo, &by.author).await?;
    let head = repo.head()?;
    let existing = match head {
        Some(h) => repo.read_file(h, &path)?,
        None => None,
    };
    let commit = match existing {
        Some(old) if old == bytes => None,
        Some(_) => return bad(format!("{path} 已经有了，内容不一样")),
        None => {
            let message = format!(
                "人传附件：{clean}\n\nAsset: {path}\nBytes: {}\nUploaded-by: {}\n",
                bytes.len(),
                by.actor
            );
            let id = repo.commit_on(
                head,
                &[FileEdit {
                    path: path.clone(),
                    content: Some(bytes.to_vec()),
                }],
                &message,
                &by.author,
            )?;
            Some(id.to_string())
        }
    };
    // 条目没变，索引只是跟到新的提交（拉下来了别人的提交时也跟上）。
    tcms_index::reindex(repo, store, false).await?;
    if commit.is_some() {
        let detail = serde_json::json!({"commit": commit, "bytes": bytes.len(), "image": image});
        lock.finish(&by.actor, "asset.add", &path, detail).await?;
    } else {
        drop(lock);
    }
    push_after(by.remote.as_ref(), repo, &mut report).await;
    Ok(AssetAdded {
        path,
        name: clean,
        bytes: bytes.len(),
        image,
        commit,
        remote: report,
    })
}

/// 给人看的大小。
fn human(n: usize) -> String {
    if n >= 1024 * 1024 {
        format!("{:.1} MB", n as f64 / (1024.0 * 1024.0))
    } else {
        format!("{:.1} KB", n as f64 / 1024.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        for (from, to) in [
            ("季度报告.pdf", "季度报告.pdf"),
            ("C:\\Users\\a\\图 (1).PNG", "图-1.png"),
            ("/tmp/x/a b#c%d.txt", "a-b-c-d.txt"),
            ("..hidden", "hidden"),
            ("---", "file"),
            ("", "file"),
            ("(1).png", "1.png"),
            ("没有扩展名", "没有扩展名"),
            ("a.b.tar.gz", "a.b.tar.gz"),
            ("<script>.html", "script.html"),
        ] {
            assert_eq!(safe_name(from), to, "{from}");
        }
        let long = format!("{}.pdf", "长".repeat(200));
        let n = safe_name(&long);
        assert_eq!(n.chars().count(), MAX_NAME_CHARS);
        assert!(n.ends_with(".pdf"));
    }

    #[test]
    fn paths() {
        let p = asset_path("a.png", b"x");
        // sha256("x") = 2d711642b726b044…
        assert_eq!(p, "assets/2d711642b726-a.png");
        assert!(is_asset_path(&p));
        for bad in [
            "assets/",
            "assets/../x",
            "assets/a/b.png",
            "assets/.git",
            "org/a.md",
            "a.png",
            "assets\\x",
        ] {
            assert!(!is_asset_path(bad), "{bad}");
        }
        assert_eq!(image_type("assets/x.JPG"), Some("image/jpeg"));
        assert_eq!(image_type("assets/x.svg"), None);
        assert!(looks_like("image/png", b"\x89PNG\r\n\x1a\nrest"));
        assert!(!looks_like("image/png", b"<svg>"));
        assert!(looks_like("image/webp", b"RIFF\0\0\0\0WEBPVP8 "));
    }
}
