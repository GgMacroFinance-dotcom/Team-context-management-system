//! 桌面版的审核页（`docs/spec.md` 6.6）：编进内核、只听本机，打开它的人就是这台电脑的主人，不发审核令牌。
//!
//! 内核在人点“审核”时要一个一次性登录码（[`LocalLogins::link`]），用系统浏览器打开那个地址；网页拿它换一个
//! 会话（`POST /api/login`），之后和服务端的审核页一样，每个请求带 `Authorization: Bearer <会话>`。
//!
//! - 登录码放在地址的 `#` 后面，浏览器不会把它发给服务，也不进 `Referer`；打开以后网页马上把它从地址栏去掉。
//! - 打开浏览器的命令行别的程序看得到，所以登录码只能用一次、[`CODE_TTL`] 后作废。
//! - 不用 cookie：cookie 不分端口，本机别的服务收得到。会话只存在那个标签页里。
//! - 登录码和会话都只在内存里、只存哈希，进程退出就没了。

use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};
use tcms_store::Reviewer;

/// 登录码多久作废。
pub const CODE_TTL: Duration = Duration::from_secs(60);
/// 同时最多留几个没用的登录码、几个会话，多了丢最早的。
const MAX_CODES: usize = 8;
const MAX_SESSIONS: usize = 32;

type Hash = [u8; 32];

/// 登录码和会话。内核只在人点了“审核”以后调 [`LocalLogins::link`]，不要交给员工。
pub struct LocalLogins {
    who: Reviewer,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    codes: Vec<(Hash, Instant)>,
    sessions: Vec<Hash>,
}

impl LocalLogins {
    /// `name` 写进审计和提交信息。
    pub fn new(name: String) -> Self {
        Self {
            who: Reviewer {
                token_id: "本机".to_owned(),
                name,
            },
            state: Mutex::default(),
        }
    }

    /// 要一个一次性登录码，回审核页的地址（不带主机和端口）：`/review#login=<登录码>`。
    pub fn link(&self) -> Result<String, String> {
        let code = secret()?;
        let mut state = self.state();
        let now = Instant::now();
        state.codes.retain(|(_, until)| now < *until);
        push(&mut state.codes, (hash(&code), now + CODE_TTL), MAX_CODES);
        Ok(format!("/review#login={code}"))
    }

    /// 用登录码换一个会话。码不对、用过了、过期了时是 `None`。
    pub(crate) fn redeem(&self, code: &str) -> Result<Option<String>, String> {
        let session = secret()?;
        let mut state = self.state();
        let wanted = hash(code);
        let Some(i) = state.codes.iter().position(|(h, _)| *h == wanted) else {
            return Ok(None);
        };
        let (_, until) = state.codes.remove(i);
        if Instant::now() >= until {
            return Ok(None);
        }
        push(&mut state.sessions, hash(&session), MAX_SESSIONS);
        Ok(Some(session))
    }

    pub(crate) fn identify(&self, session: &str) -> Option<Reviewer> {
        let wanted = hash(session);
        self.state()
            .sessions
            .contains(&wanted)
            .then(|| self.who.clone())
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    #[cfg(test)]
    fn expire_codes(&self) {
        for (_, until) in &mut self.state().codes {
            *until = Instant::now();
        }
    }
}

fn push<T>(list: &mut Vec<T>, item: T, max: usize) {
    if list.len() >= max {
        list.remove(0);
    }
    list.push(item);
}

fn hash(secret: &str) -> Hash {
    Sha256::digest(secret.as_bytes()).into()
}

fn secret() -> Result<String, String> {
    let mut buf = [0u8; 32];
    getrandom::fill(&mut buf).map_err(|e| format!("生成随机数失败：{e}"))?;
    Ok(hex::encode(buf))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn code(logins: &LocalLogins) -> String {
        let link = logins.link().unwrap();
        link.strip_prefix("/review#login=").unwrap().to_owned()
    }

    #[test]
    fn codes_work_once_and_expire() {
        let logins = LocalLogins::new("我".to_owned());
        let c = code(&logins);
        let session = logins.redeem(&c).unwrap().unwrap();
        assert_eq!(logins.identify(&session).unwrap().actor(), "我（本机）");
        assert!(logins.redeem(&c).unwrap().is_none(), "只能用一次");
        assert!(logins.identify(&c).is_none(), "登录码不是会话");
        assert!(logins.redeem(&session).unwrap().is_none(), "会话不是登录码");
        assert!(logins.redeem("").unwrap().is_none());
        assert!(logins.identify("").is_none());

        let late = code(&logins);
        logins.expire_codes();
        assert!(logins.redeem(&late).unwrap().is_none(), "过期了");
    }

    #[test]
    fn only_the_newest_are_kept() {
        let logins = LocalLogins::new("我".to_owned());
        let codes: Vec<_> = (0..=MAX_CODES).map(|_| code(&logins)).collect();
        assert!(logins.redeem(&codes[0]).unwrap().is_none());
        assert!(logins.redeem(&codes[1]).unwrap().is_some());
    }
}
