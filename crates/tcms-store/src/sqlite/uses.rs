use rusqlite::params;

use super::{SqliteStore, all, from_json};
use crate::{ItemUse, KEEP_DAYS, Result};

impl SqliteStore {
    pub(crate) async fn add_uses(&self, day: &str, uses: &[(String, String, i32)]) -> Result<()> {
        let day = day.to_owned();
        let uses: Vec<_> = uses.iter().filter(|(_, _, n)| *n > 0).cloned().collect();
        self.write(move |tx| {
            let mut add = tx.prepare_cached(
                "INSERT INTO item_uses (item_id, day, role, uses) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT (item_id, day, role) DO UPDATE SET uses = uses + excluded.uses",
            )?;
            for (id, role, n) in &uses {
                add.execute(params![id, day, role, n])?;
            }
            tx.execute(
                "DELETE FROM item_uses WHERE day < date(?1, ?2)",
                params![day, format!("-{KEEP_DAYS} days")],
            )?;
            Ok(())
        })
        .await
    }

    pub(crate) async fn recent_uses(&self, today: &str, days: i32) -> Result<Vec<ItemUse>> {
        let today = today.to_owned();
        self.read(move |c| {
            all(
                c,
                "SELECT item_id, sum(uses) AS total, count(DISTINCT day), json_group_array(DISTINCT role)
                 FROM item_uses WHERE day > date(?1, ?2) AND day <= ?1
                 GROUP BY item_id ORDER BY total DESC, item_id",
                params![today, format!("-{days} days")],
                |r| {
                    let mut roles: Vec<String> = from_json(r, 3)?;
                    roles.sort();
                    Ok(ItemUse {
                        item_id: r.get(0)?,
                        uses: r.get(1)?,
                        days: r.get(2)?,
                        roles,
                    })
                },
            )
        })
        .await
    }
}
