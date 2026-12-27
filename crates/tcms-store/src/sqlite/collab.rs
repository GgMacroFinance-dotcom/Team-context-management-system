use rusqlite::{OptionalExtension, params};

use super::{SqliteStore, all, from_json, json, now_us};
use crate::{CollabRoom, Result};

impl SqliteStore {
    pub(crate) async fn save_collab_room(&self, room: &CollabRoom) -> Result<()> {
        let room = room.clone();
        self.write(move |tx| {
            tx.execute(
                "INSERT INTO collab_rooms (item_id, epoch, revision, snapshot, state, updated_us)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT (item_id) DO UPDATE SET epoch = excluded.epoch, revision = excluded.revision,
                     snapshot = excluded.snapshot, state = excluded.state, updated_us = excluded.updated_us",
                params![
                    room.item_id,
                    room.epoch,
                    room.revision,
                    json(&room.snapshot),
                    room.state,
                    now_us()
                ],
            )?;
            Ok(())
        })
        .await
    }

    pub(crate) async fn load_collab_room(&self, item_id: &str) -> Result<Option<CollabRoom>> {
        let id = item_id.to_owned();
        self.read(move |c| {
            Ok(c.prepare_cached(
                "SELECT item_id, epoch, revision, snapshot, state FROM collab_rooms WHERE item_id = ?1",
            )?
            .query_row([id], |r| {
                Ok(CollabRoom {
                    item_id: r.get(0)?,
                    epoch: r.get(1)?,
                    revision: r.get(2)?,
                    snapshot: from_json(r, 3)?,
                    state: r.get(4)?,
                })
            })
            .optional()?)
        })
        .await
    }

    pub(crate) async fn delete_collab_room(&self, item_id: &str, epoch: i64) -> Result<()> {
        let id = item_id.to_owned();
        self.write(move |tx| {
            tx.execute(
                "DELETE FROM collab_rooms WHERE item_id = ?1 AND epoch = ?2",
                params![id, epoch],
            )?;
            Ok(())
        })
        .await
    }

    pub(crate) async fn collab_room_items(&self) -> Result<Vec<String>> {
        self.read(|c| {
            all(
                c,
                "SELECT item_id FROM collab_rooms ORDER BY item_id",
                [],
                |r| r.get(0),
            )
        })
        .await
    }
}
