use rusqlite::params;

use crate::model::{AccountId, Pin, PinKind, Split, SplitId, SplitKind, ThreadId, split_position};

use super::sql::id_list;
use super::{Db, StoreError, Table, WriteTx};

impl Db<'_> {
    pub fn splits(self, account: AccountId) -> Result<Vec<Split>, StoreError> {
        self.all(
            "SELECT id, name, kind, position, query, enabled, hide_when_empty FROM splits WHERE account_id = ?1 ORDER BY position, id",
            [account],
            "list splits",
            |r| {
                Ok(Split {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    kind: r.get(2)?,
                    position: r.get(3)?,
                    query: r.get(4)?,
                    enabled: r.get(5)?,
                    hide_when_empty: r.get(6)?,
                })
            },
        )
    }

    pub fn pins(self, account: AccountId) -> Result<Vec<Pin>, StoreError> {
        let mut out = Vec::new();
        self.visit(
            "SELECT kind, value, split_id FROM split_overrides WHERE account_id = ?1",
            [account],
            "list pins",
            |r| {
                if let Some(pin) = Pin::new(r.get(0)?, r.get_ref(1)?.as_str()?, r.get(2)?) {
                    out.push(pin);
                }
                Ok(())
            },
        )?;
        Ok(out)
    }

    pub fn pin_target(
        self,
        account: AccountId,
        kind: PinKind,
        value: &str,
    ) -> Result<Option<SplitId>, StoreError> {
        self.optional(
            "SELECT split_id FROM split_overrides WHERE account_id = ?1 AND kind = ?2 AND value = ?3",
            params![account, kind, value],
            "read pin target",
            |r| r.get(0),
        )
    }
}

impl WriteTx<'_> {
    pub fn save_splits(
        &mut self,
        account: AccountId,
        splits: &[Split],
        deleted: &[SplitId],
    ) -> Result<(), StoreError> {
        let orphaned_threads = self.delete_splits(account, deleted)?;
        for (idx, split) in splits.iter().enumerate() {
            let pos = split_position(split.kind, i32::try_from(idx).unwrap_or(i32::MAX));
            self.upsert_split(account, split, pos)?;
        }
        self.touch(Some(account), Table::Splits);
        self.invalidate_routing(account);
        self.reroute_inbox(account)?;
        for tid in orphaned_threads {
            let rev = self.stamp();
            self.read().execute(
                "UPDATE threads SET rev = ?2 WHERE id = ?1",
                params![tid, rev],
                "stamp thread from deleted split",
            )?;
            self.record().thread(account, tid);
        }
        Ok(())
    }

    fn delete_splits(
        &mut self,
        account: AccountId,
        deleted: &[SplitId],
    ) -> Result<Vec<ThreadId>, StoreError> {
        if deleted.is_empty() {
            return Ok(Vec::new());
        }
        let del_json = id_list(deleted)?;
        let orphaned = self.read().all(
            "SELECT id FROM threads WHERE account_id = ?1 AND split_id IN (SELECT value FROM json_each(?2))",
            params![account, del_json],
            "find threads in deleted splits",
            |r| r.get::<_, ThreadId>(0),
        )?;
        let removed = self.read().execute(
            "DELETE FROM splits WHERE account_id = ?1 AND kind = ?2 AND id IN (SELECT value FROM json_each(?3))",
            params![account, SplitKind::Custom, del_json],
            "delete custom splits",
        )?;
        if removed > 0 {
            self.touch(Some(account), Table::Pins);
        }
        Ok(orphaned)
    }

    fn upsert_split(&self, account: AccountId, split: &Split, pos: i32) -> Result<(), StoreError> {
        if split.id.is_saved() {
            self.read().execute(
                "UPDATE splits SET name = ?3, position = ?4, query = ?5, enabled = ?6, hide_when_empty = ?7 WHERE account_id = ?1 AND id = ?2",
                params![
                    account,
                    split.id,
                    split.name,
                    pos,
                    split.query,
                    split.enabled,
                    split.hide_when_empty,
                ],
                "update split",
            )?;
        } else {
            self.read().insert(
                "INSERT INTO splits (account_id, name, kind, position, query, enabled, hide_when_empty) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    account,
                    split.name,
                    SplitKind::Custom,
                    pos,
                    split.query,
                    split.enabled,
                    split.hide_when_empty,
                ],
                "insert custom split",
            )?;
        }
        Ok(())
    }

    pub fn set_pin(
        &mut self,
        account: AccountId,
        kind: PinKind,
        value: &str,
        split: SplitId,
    ) -> Result<Option<SplitId>, StoreError> {
        let previous = self.read().pin_target(account, kind, value)?;
        self.read().execute(
            "INSERT INTO split_overrides (account_id, kind, value, split_id) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(account_id, kind, value) DO UPDATE SET split_id = excluded.split_id",
            params![account, kind, value, split],
            "upsert pin",
        )?;
        self.touch(Some(account), Table::Pins);
        self.invalidate_routing(account);
        self.reroute_inbox(account)?;
        Ok(previous)
    }

    pub fn remove_pin(
        &mut self,
        account: AccountId,
        kind: PinKind,
        value: &str,
    ) -> Result<(), StoreError> {
        let changed = self.read().execute(
            "DELETE FROM split_overrides WHERE account_id = ?1 AND kind = ?2 AND value = ?3",
            params![account, kind, value],
            "remove pin",
        )?;
        if changed > 0 {
            self.touch(Some(account), Table::Pins);
            self.invalidate_routing(account);
            self.reroute_inbox(account)?;
        }
        Ok(())
    }
}
