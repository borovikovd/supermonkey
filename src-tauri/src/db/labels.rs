use std::collections::{HashMap, HashSet};

use rusqlite::{Row, params};

use crate::model::{AccountId, LabelId, MessageId, ThreadId};

use super::sql::{json_col, to_json};
use super::{Db, StoreError, Table, WriteTx};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LabelRecord {
    pub id: LabelId,
    pub gmail_id: Option<LabelId>,
    pub name: String,
    pub system: bool,
}

impl LabelRecord {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get(0)?,
            gmail_id: row.get(1)?,
            name: row.get(2)?,
            system: row.get(3)?,
        })
    }
}

impl Db<'_> {
    pub fn labels(self, account: AccountId) -> Result<Vec<LabelRecord>, StoreError> {
        self.all(
            "SELECT id, gmail_id, name, system FROM labels WHERE account_id = ?1 ORDER BY system DESC, name COLLATE NOCASE, id",
            [account],
            "list labels",
            LabelRecord::from_row,
        )
    }

    pub fn label_by_id(
        self,
        account: AccountId,
        id: &LabelId,
    ) -> Result<Option<LabelRecord>, StoreError> {
        self.optional(
            "SELECT id, gmail_id, name, system FROM labels WHERE account_id = ?1 AND id = ?2",
            params![account, id],
            "read label",
            LabelRecord::from_row,
        )
    }

    pub fn label_by_gmail(
        self,
        account: AccountId,
        gmail_id: &LabelId,
    ) -> Result<Option<LabelRecord>, StoreError> {
        self.optional(
            "SELECT id, gmail_id, name, system FROM labels WHERE account_id = ?1 AND gmail_id = ?2",
            params![account, gmail_id],
            "read label by gmail id",
            LabelRecord::from_row,
        )
    }

    pub fn user_label_names(
        self,
        account: AccountId,
    ) -> Result<HashMap<LabelId, String>, StoreError> {
        let mut out = HashMap::new();
        self.visit(
            "SELECT id, name FROM labels WHERE account_id = ?1 AND system = 0",
            [account],
            "read user label names",
            |r| {
                out.insert(r.get::<_, LabelId>(0)?, r.get::<_, String>(1)?);
                Ok(())
            },
        )?;
        Ok(out)
    }
}

impl WriteTx<'_> {
    pub fn sync_labels(
        &mut self,
        account: AccountId,
        remote: &[(LabelId, String, bool)],
    ) -> Result<(), StoreError> {
        let before = self.read().labels(account)?;
        let by_gmail: HashMap<&LabelId, &LabelRecord> = before
            .iter()
            .filter_map(|l| l.gmail_id.as_ref().map(|g| (g, l)))
            .collect();
        let remote_ids: HashSet<&LabelId> = remote.iter().map(|(id, _, _)| id).collect();
        let db = self.read();
        let mut changed = false;
        let mut names_changed = false;

        for (gmail_id, name, system) in remote {
            if let Some(local) = by_gmail.get(gmail_id) {
                if local.name != *name || local.system != *system {
                    db.execute(
                        "UPDATE labels SET name = ?3, system = ?4 WHERE account_id = ?1 AND id = ?2",
                        params![account, local.id, name, system],
                        "update synced label",
                    )?;
                    changed = true;
                    names_changed |= !local.system || !*system;
                }
            } else {
                db.execute(
                    "INSERT INTO labels (account_id, id, gmail_id, name, system) VALUES (?1, ?2, ?2, ?3, ?4)
                     ON CONFLICT(account_id, id) DO UPDATE SET gmail_id = excluded.gmail_id, name = excluded.name, system = excluded.system",
                    params![account, gmail_id, name, system],
                    "upsert synced label",
                )?;
                changed = true;
                names_changed |= !*system;
            }
        }

        for old in &before {
            if let Some(gid) = &old.gmail_id
                && !old.system
                && !remote_ids.contains(gid)
            {
                db.execute(
                    "DELETE FROM labels WHERE account_id = ?1 AND id = ?2",
                    params![account, old.id],
                    "prune deleted remote label",
                )?;
                changed = true;
                names_changed = true;
            }
        }

        if changed {
            self.touch(Some(account), Table::Labels);
        }
        if names_changed {
            self.invalidate_routing(account);
            self.reroute_inbox(account)?;
        }
        Ok(())
    }

    pub fn create_local_label(
        &mut self,
        account: AccountId,
        id: &LabelId,
        name: &str,
    ) -> Result<(), StoreError> {
        self.read().execute(
            "INSERT INTO labels (account_id, id, gmail_id, name, system) VALUES (?1, ?2, NULL, ?3, 0)",
            params![account, id, name],
            "insert local label",
        )?;
        self.touch(Some(account), Table::Labels);
        self.invalidate_routing(account);
        self.reroute_inbox(account)?;
        Ok(())
    }

    pub fn assign_gmail_label(
        &mut self,
        account: AccountId,
        local_id: &LabelId,
        gmail_id: &LabelId,
        name: &str,
    ) -> Result<Option<LabelId>, StoreError> {
        let collision = self.read().label_by_gmail(account, gmail_id)?;
        if let Some(collision) = collision
            && collision.id != *local_id
        {
            self.rewrite_label_references(account, local_id, &collision.id)?;
            self.read().execute(
                "DELETE FROM labels WHERE account_id = ?1 AND id = ?2",
                params![account, local_id],
                "remove merged local label",
            )?;
            self.touch(Some(account), Table::Labels);
            self.invalidate_routing(account);
            self.reroute_inbox(account)?;
            return Ok(Some(collision.id));
        }
        self.read().execute(
            "UPDATE labels SET gmail_id = ?3, name = ?4 WHERE account_id = ?1 AND id = ?2",
            params![account, local_id, gmail_id, name],
            "assign gmail label id",
        )?;
        self.touch(Some(account), Table::Labels);
        self.invalidate_routing(account);
        self.reroute_inbox(account)?;
        Ok(None)
    }

    pub fn delete_label(&mut self, account: AccountId, id: &LabelId) -> Result<(), StoreError> {
        let changed = self.read().execute(
            "DELETE FROM labels WHERE account_id = ?1 AND id = ?2",
            params![account, id],
            "delete label",
        )?;
        if changed > 0 {
            self.touch(Some(account), Table::Labels);
            self.invalidate_routing(account);
            self.reroute_inbox(account)?;
        }
        Ok(())
    }

    fn rewrite_label_references(
        &mut self,
        account: AccountId,
        from: &LabelId,
        to: &LabelId,
    ) -> Result<(), StoreError> {
        let rows: Vec<(MessageId, ThreadId, Vec<LabelId>)> = self.read().all(
            "SELECT id, thread_id, label_ids FROM messages WHERE account_id = ?1 AND EXISTS (SELECT 1 FROM json_each(label_ids) WHERE value = ?2)",
            params![account, from],
            "find messages with merged label",
            |r| Ok((r.get(0)?, r.get(1)?, json_col(r, 2)?)),
        )?;
        let mut affected_threads = HashSet::new();
        for (msg_id, thread_id, mut labels) in rows {
            for label in &mut labels {
                if label == from {
                    *label = to.clone();
                }
            }
            labels.sort();
            labels.dedup();
            let rev = self.stamp();
            let encoded = to_json(&labels)?;
            self.read().execute(
                "UPDATE messages SET label_ids = ?2, rev = ?3 WHERE id = ?1",
                params![msg_id, encoded, rev],
                "rewrite message label",
            )?;
            affected_threads.insert(thread_id);
        }
        for tid in affected_threads {
            self.derive_thread(tid)?;
        }
        Ok(())
    }
}
