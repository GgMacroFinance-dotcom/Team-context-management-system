use sqlx::Row;

use super::PgStore;
use crate::{CollabRoom, Result};

impl PgStore {
    /// 存一个房间（有就换掉）。
    pub async fn save_collab_room(&self, room: &CollabRoom) -> Result<()> {
        sqlx::query(
            "INSERT INTO collab_rooms (item_id, epoch, revision, snapshot, state, updated_at) \
             VALUES ($1, $2, $3, $4, $5, now()) \
             ON CONFLICT (item_id) DO UPDATE SET epoch = EXCLUDED.epoch, revision = EXCLUDED.revision, \
             snapshot = EXCLUDED.snapshot, state = EXCLUDED.state, updated_at = now()",
        )
        .bind(&room.item_id)
        .bind(room.epoch)
        .bind(room.revision)
        .bind(&room.snapshot)
        .bind(&room.state)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn load_collab_room(&self, item_id: &str) -> Result<Option<CollabRoom>> {
        let row = sqlx::query(
            "SELECT item_id, epoch, revision, snapshot, state FROM collab_rooms WHERE item_id = $1",
        )
        .bind(item_id)
        .fetch_optional(&self.pool)
        .await?;
        row.map(|r| {
            Ok(CollabRoom {
                item_id: r.try_get("item_id")?,
                epoch: r.try_get("epoch")?,
                revision: r.try_get("revision")?,
                snapshot: r.try_get("snapshot")?,
                state: r.try_get("state")?,
            })
        })
        .transpose()
    }

    /// 删掉一个房间：只删这一代的（别的服务进程刚存了新的一代就留着）。
    pub async fn delete_collab_room(&self, item_id: &str, epoch: i64) -> Result<()> {
        sqlx::query("DELETE FROM collab_rooms WHERE item_id = $1 AND epoch = $2")
            .bind(item_id)
            .bind(epoch)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// 存着没写进去的改动的条目 id。
    pub async fn collab_room_items(&self) -> Result<Vec<String>> {
        let rows = sqlx::query("SELECT item_id FROM collab_rooms ORDER BY item_id")
            .fetch_all(&self.pool)
            .await?;
        rows.iter().map(|r| Ok(r.try_get("item_id")?)).collect()
    }
}
