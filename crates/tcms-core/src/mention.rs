//! 正文里提到别的条目（`docs/editor.md` E3）：一个链接，地址是 `ctx://item/<id>`，比如
//! `[数字要有来源](ctx://item/ctx_01JDX4M6Q8AAAAAAAAAAAAAAAA)`。链接的字是写的时候那一条的标题，
//! 那一条后来改了标题，链接的字不跟着变；id 不变，点得到。agent 看到这样的链接，用 `context_read` 读那个 id。

use crate::ItemId;

/// 提到别的条目的链接地址的开头。
pub const MENTION_PREFIX: &str = "ctx://item/";

/// 正文里提到的条目，按第一次出现的先后，去重。只认 `ctx://item/` 后面紧跟一个合法 id 的。
/// 不管是不是在代码块里（代码块里一般不会写这样的地址）。
pub fn mentions(body: &str) -> Vec<ItemId> {
    let mut out: Vec<ItemId> = Vec::new();
    let mut rest = body;
    while let Some(at) = rest.find(MENTION_PREFIX) {
        rest = &rest[at + MENTION_PREFIX.len()..];
        let end = rest
            .find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .unwrap_or(rest.len());
        if let Ok(id) = rest[..end].parse::<ItemId>()
            && !out.contains(&id)
        {
            out.push(id);
        }
        rest = &rest[end..];
    }
    out
}

/// 正文里有没有提到 `id`。
pub fn mentions_id(body: &str, id: &str) -> bool {
    let mut rest = body;
    while let Some(at) = rest.find(MENTION_PREFIX) {
        rest = &rest[at + MENTION_PREFIX.len()..];
        if let Some(after) = rest.strip_prefix(id)
            && !after.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
        {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "ctx_01JDX4M6Q8AAAAAAAAAAAAAAAA";
    const B: &str = "ctx_01JDX4M6Q8BBBBBBBBBBBBBBBB";

    #[test]
    fn finds_mentions() {
        let body = format!(
            "见[规则](ctx://item/{A})和[另一条](ctx://item/{B} \"标题\")，再提一次[规则](ctx://item/{A})。\
             不算的：ctx://item/ctx_short、ctx://item/{A}X、[x](https://example.com/{B})"
        );
        let got: Vec<String> = mentions(&body).iter().map(ToString::to_string).collect();
        assert_eq!(got, [A, B]);
        assert!(mentions_id(&body, A));
        assert!(mentions_id(&body, B));
        assert!(!mentions_id(
            "ctx://item/ctx_01JDX4M6Q8AAAAAAAAAAAAAAAAX",
            A
        ));
        assert!(!mentions_id(&format!("{A} 没有前缀"), A));
        assert!(mentions("").is_empty());
    }
}
