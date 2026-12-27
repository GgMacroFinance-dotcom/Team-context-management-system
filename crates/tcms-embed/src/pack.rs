//! 导出、导入上下文（`docs/spec.md` 6.7）：I.P. 包里 `context/` 那一部分。包的格式、校验和大小上限由内核管，
//! 这里只管上下文仓库。

use std::path::Path;

use tcms_git::{Author, ContextRepo};
use tcms_write::Committer;

pub use tcms_core::redact;
pub use tcms_write::{ImportItem, ImportReport, ImportSkip, Snapshot};

use crate::{ReviewError, Reviewer};

/// 要合进来的一份上下文。
#[derive(Debug, Clone, Default)]
pub struct Incoming {
    /// 路径（用 `/` 分隔）到内容，和 [`Snapshot::files`] 一样。
    pub files: std::collections::BTreeMap<String, Vec<u8>>,
    /// 上次导入同一来源以后存下的 [`ImportReport::baseline`]，第一次是空的。
    pub baseline: std::collections::BTreeMap<String, String>,
    /// 来源的 id。
    pub source: String,
    /// 给人看的来源，写进提交信息和提议的理由。
    pub label: String,
}

/// 读出一个上下文仓库当前提交的内容，不带历史。只读仓库，不用开着 [`crate::Tcms`]。
pub fn snapshot(repo: &Path) -> Result<Snapshot, crate::Error> {
    ContextRepo::open(repo)
        .and_then(|r| tcms_write::snapshot(&r))
        .map_err(|source| crate::Error::Repo {
            path: repo.display().to_string(),
            source,
        })
}

impl Reviewer {
    /// 只看导入会做什么，什么都不写。
    pub async fn preview_import(&self, pack: Incoming) -> Result<ImportReport, ReviewError> {
        self.writer.import(self.import_args(pack)?, false).await
    }

    /// 导入。返回时各个 [`crate::Agent`] 已经看得到。出错时仓库里的内容和导入前一样。
    pub async fn import(&self, pack: Incoming) -> Result<ImportReport, ReviewError> {
        let done = self.writer.import(self.import_args(pack)?, true).await?;
        self.refresh().await;
        Ok(done)
    }

    /// 退回刚做完的一次导入，`previous` 是 [`ImportReport::previous`]。内核自己那一半没写成时用，
    /// 也用在上次导入做到一半进程断了以后。
    pub async fn undo_import(&self, previous: Option<&str>) -> Result<(), ReviewError> {
        self.writer
            .undo_import(previous.map(str::to_owned), self.actor(), self.author())
            .await?;
        self.refresh().await;
        Ok(())
    }

    /// 现在的 HEAD：导入前记下来，断了以后退得回来。
    pub fn head(&self) -> Result<Option<String>, ReviewError> {
        self.writer.head()
    }

    fn author(&self) -> Author {
        Author {
            name: self.name.clone(),
            ..Author::default()
        }
    }

    fn import_args(&self, pack: Incoming) -> Result<tcms_write::ImportArgs, ReviewError> {
        let line = |what, s: &str| {
            crate::one_line(what, s).map_err(|e| ReviewError::invalid(e.to_string()))
        };
        Ok(tcms_write::ImportArgs {
            files: pack.files,
            baseline: pack.baseline,
            source: line("来源的 id", &pack.source)?,
            label: line("来源的名字", &pack.label)?,
            by: Committer {
                actor: self.actor(),
                author: self.author(),
                remote: None,
            },
        })
    }

    /// 已经写进去了：这里换不上时后台还会再换，不算失败。
    async fn refresh(&self) {
        if let Err(e) = self.live.refresh().await {
            eprintln!("导入以后更新检索索引失败，过一会儿再试：{e}");
        }
        crate::reload_teams(&self.teams, &self.writer, &self.live);
    }
}
