use std::collections::HashSet;

use rusqlite::{Row, params};

use crate::model::{
    AccountId, DraftId, HistoryId, IMPORTANT_POSITION, Identity, NoticeId, NoticeKind,
    OTHER_POSITION, Rev, SendAsAddress, SettingKey, SplitKind, SyncStatus, SystemLabel, ThreadId,
};

use super::sql::{json_col, to_json};
use super::{Db, StoreError, Table, WriteTx};

macro_rules! account_cols {
    () => {
        "id, email, display_name, send_as, position, hue, history_id, sync_status, needs_signin, connected"
    };
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountRecord {
    pub id: AccountId,
    pub email: String,
    pub display_name: String,
    pub send_as: Vec<SendAsAddress>,
    pub position: i32,
    pub hue: i64,
    pub history_id: Option<HistoryId>,
    pub sync_status: SyncStatus,
    pub needs_signin: bool,
    pub connected: bool,
}

impl AccountRecord {
    #[must_use]
    pub fn into_identity(self) -> Identity {
        Identity::new(self.email, self.display_name, self.send_as)
    }

    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get(0)?,
            email: row.get(1)?,
            display_name: row.get(2)?,
            send_as: json_col(row, 3)?,
            position: row.get(4)?,
            hue: row.get(5)?,
            history_id: row.get(6)?,
            sync_status: row.get(7)?,
            needs_signin: row.get(8)?,
            connected: row.get(9)?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoticeRecord {
    pub id: NoticeId,
    pub account: AccountId,
    pub kind: NoticeKind,
    pub message: String,
    pub draft: Option<DraftId>,
    pub thread: Option<ThreadId>,
}

impl NoticeRecord {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get(0)?,
            account: row.get(1)?,
            kind: row.get(2)?,
            message: row.get(3)?,
            draft: row.get(4)?,
            thread: row.get(5)?,
        })
    }
}

impl Db<'_> {
    pub fn rev(self) -> Result<Rev, StoreError> {
        self.one(
            "SELECT rev FROM meta WHERE id = 1",
            [],
            "read meta rev",
            |r| r.get(0),
        )
    }

    pub fn accounts(self) -> Result<Vec<AccountRecord>, StoreError> {
        self.all(
            concat!(
                "SELECT ",
                account_cols!(),
                " FROM accounts ORDER BY position, id"
            ),
            [],
            "list accounts",
            AccountRecord::from_row,
        )
    }

    pub fn account_ids(self) -> Result<Vec<AccountId>, StoreError> {
        self.all(
            "SELECT id FROM accounts ORDER BY position, id",
            [],
            "list account ids",
            |r| r.get(0),
        )
    }

    pub fn account(self, id: AccountId) -> Result<Option<AccountRecord>, StoreError> {
        self.optional(
            concat!("SELECT ", account_cols!(), " FROM accounts WHERE id = ?1"),
            [id],
            "read account",
            AccountRecord::from_row,
        )
    }

    pub fn account_by_email(self, email: &str) -> Result<Option<AccountRecord>, StoreError> {
        self.optional(
            concat!(
                "SELECT ",
                account_cols!(),
                " FROM accounts WHERE email = ?1"
            ),
            [email],
            "read account by email",
            AccountRecord::from_row,
        )
    }

    pub fn inbox_unread(self, account: AccountId) -> Result<u32, StoreError> {
        let count: i64 = self.one(
            "SELECT COUNT(*) FROM threads WHERE account_id = ?1 AND in_inbox = 1 AND unread = 1",
            [account],
            "count inbox unread",
            |r| r.get(0),
        )?;
        Ok(u32::try_from(count.max(0)).unwrap_or(u32::MAX))
    }

    pub fn setting_is_on(
        self,
        account: Option<AccountId>,
        key: SettingKey,
    ) -> Result<bool, StoreError> {
        let raw_account = account.map_or(0_i64, |a| a.0);
        let value = self.optional(
            "SELECT value FROM settings WHERE account_id = ?1 AND key = ?2",
            params![raw_account, key],
            "read setting",
            |r| Ok(r.get_ref(0)?.as_str()? == "on"),
        )?;
        let default = matches!(key, SettingKey::RemoteImages);
        Ok(value.unwrap_or(default))
    }

    pub fn notices(self, account: AccountId) -> Result<Vec<NoticeRecord>, StoreError> {
        self.all(
            "SELECT id, account_id, kind, message, draft_id, thread_id FROM notices WHERE account_id = ?1 ORDER BY id",
            [account],
            "list notices",
            NoticeRecord::from_row,
        )
    }
}

#[derive(Debug, Clone, Copy)]
pub struct NewNotice<'a> {
    pub account: AccountId,
    pub kind: NoticeKind,
    pub message: &'a str,
    pub draft: Option<&'a DraftId>,
    pub thread: Option<ThreadId>,
}

impl WriteTx<'_> {
    pub fn create_account(
        &mut self,
        email: &str,
        display_name: &str,
    ) -> Result<AccountRecord, StoreError> {
        let db = self.read();
        let next_pos: i32 = db.one(
            "SELECT COALESCE(MAX(position), -1) + 1 FROM accounts",
            [],
            "next account position",
            |r| r.get(0),
        )?;
        let hue = i64::from(next_pos);
        let id = AccountId(db.insert(
            "INSERT INTO accounts (email, display_name, send_as, position, hue) VALUES (?1, ?2, '[]', ?3, ?4)",
            params![email, display_name, next_pos, hue],
            "insert account",
        )?);
        for sys in SystemLabel::SEEDED {
            db.execute(
                "INSERT INTO labels (account_id, id, gmail_id, name, system) VALUES (?1, ?2, ?2, ?2, 1)",
                params![id, sys.id()],
                "seed system label",
            )?;
        }
        db.execute(
            "INSERT INTO splits (account_id, name, kind, position, query, enabled, hide_when_empty) VALUES (?1, 'Important', ?2, ?3, '', 1, 1)",
            params![id, SplitKind::Important, IMPORTANT_POSITION],
            "seed important split",
        )?;
        db.execute(
            "INSERT INTO splits (account_id, name, kind, position, query, enabled, hide_when_empty) VALUES (?1, 'Other', ?2, ?3, '', 1, 1)",
            params![id, SplitKind::Other, OTHER_POSITION],
            "seed other split",
        )?;
        self.touch(None, Table::Accounts);
        self.touch(Some(id), Table::Accounts);
        self.touch(Some(id), Table::Labels);
        self.touch(Some(id), Table::Splits);
        self.read()
            .account(id)?
            .ok_or(StoreError::NotFound("account"))
    }

    pub fn remove_account(&mut self, account: AccountId) -> Result<Option<String>, StoreError> {
        let Some(existing) = self.read().account(account)? else {
            return Ok(None);
        };
        let db = self.read();
        db.execute(
            "DELETE FROM messages_fts WHERE rowid IN (SELECT id FROM messages WHERE account_id = ?1)",
            [account],
            "delete account fts rows",
        )?;
        db.execute(
            "DELETE FROM settings WHERE account_id = ?1",
            [account],
            "delete account settings",
        )?;
        db.execute(
            "DELETE FROM accounts WHERE id = ?1",
            [account],
            "delete account",
        )?;
        self.invalidate_routing(account);
        self.touch(None, Table::Accounts);
        for table in Table::ALL {
            self.touch(Some(account), table);
        }
        Ok(Some(existing.email))
    }

    pub fn set_profile(
        &mut self,
        account: AccountId,
        display_name: &str,
        send_as: &[SendAsAddress],
    ) -> Result<(), StoreError> {
        let Some(before) = self.read().account(account)? else {
            return Ok(());
        };
        if before.display_name == display_name && before.send_as == send_as {
            return Ok(());
        }
        let encoded = to_json(send_as)?;
        self.read().execute(
            "UPDATE accounts SET display_name = ?2, send_as = ?3 WHERE id = ?1",
            params![account, display_name, encoded],
            "update account profile",
        )?;
        self.touch(None, Table::Accounts);
        self.touch(Some(account), Table::Accounts);
        let emails_before: HashSet<String> = before
            .send_as
            .iter()
            .map(|s| s.email.to_ascii_lowercase())
            .collect();
        let emails_after: HashSet<String> = send_as
            .iter()
            .map(|s| s.email.to_ascii_lowercase())
            .collect();
        if emails_before != emails_after {
            self.invalidate_routing(account);
            self.reroute_inbox(account)?;
        }
        Ok(())
    }

    fn touch_if_changed(&mut self, changed: usize, account: AccountId, table: Table, global: bool) {
        if changed > 0 {
            if global {
                self.touch(None, table);
            }
            self.touch(Some(account), table);
        }
    }

    pub fn set_history(
        &mut self,
        account: AccountId,
        history_id: HistoryId,
    ) -> Result<(), StoreError> {
        let changed = self.read().execute(
            "UPDATE accounts SET history_id = ?2 WHERE id = ?1 AND (history_id IS NULL OR history_id != ?2)",
            params![account, history_id],
            "update history_id",
        )?;
        self.touch_if_changed(changed, account, Table::SyncCursor, false);
        Ok(())
    }

    pub fn clear_history(&mut self, account: AccountId) -> Result<(), StoreError> {
        let changed = self.read().execute(
            "UPDATE accounts SET history_id = NULL WHERE id = ?1 AND history_id IS NOT NULL",
            [account],
            "clear history_id",
        )?;
        self.touch_if_changed(changed, account, Table::SyncCursor, false);
        Ok(())
    }

    pub fn set_sync_status(
        &mut self,
        account: AccountId,
        status: SyncStatus,
    ) -> Result<(), StoreError> {
        let changed = self.read().execute(
            "UPDATE accounts SET sync_status = ?2 WHERE id = ?1 AND sync_status != ?2",
            params![account, status],
            "update sync_status",
        )?;
        self.touch_if_changed(changed, account, Table::Accounts, true);
        Ok(())
    }

    pub fn set_needs_signin(&mut self, account: AccountId, needs: bool) -> Result<(), StoreError> {
        let changed = self.read().execute(
            "UPDATE accounts SET needs_signin = ?2 WHERE id = ?1 AND needs_signin != ?2",
            params![account, needs],
            "update needs_signin",
        )?;
        self.touch_if_changed(changed, account, Table::Accounts, true);
        Ok(())
    }

    pub fn set_connected(&mut self, account: AccountId, connected: bool) -> Result<(), StoreError> {
        let changed = self.read().execute(
            "UPDATE accounts SET connected = ?2 WHERE id = ?1 AND connected != ?2",
            params![account, connected],
            "update connected",
        )?;
        self.touch_if_changed(changed, account, Table::SyncCursor, false);
        Ok(())
    }

    pub fn set_setting(
        &mut self,
        account: Option<AccountId>,
        key: SettingKey,
        on: bool,
    ) -> Result<(), StoreError> {
        let raw_account = account.map_or(0_i64, |a| a.0);
        let value = if on { "on" } else { "off" };
        let current = self.read().setting_is_on(account, key)?;
        if current == on
            && self
                .read()
                .optional(
                    "SELECT 1 FROM settings WHERE account_id = ?1 AND key = ?2",
                    params![raw_account, key],
                    "check setting exists",
                    |r| r.get::<_, i64>(0),
                )?
                .is_some()
        {
            return Ok(());
        }
        self.read().execute(
            "INSERT INTO settings (account_id, key, value) VALUES (?1, ?2, ?3)
             ON CONFLICT(account_id, key) DO UPDATE SET value = excluded.value",
            params![raw_account, key, value],
            "upsert setting",
        )?;
        self.touch(account, Table::Settings);
        if account.is_some() {
            self.touch(None, Table::Accounts);
        }
        Ok(())
    }

    pub fn add_notice(&mut self, notice: &NewNotice<'_>) -> Result<NoticeId, StoreError> {
        let id = NoticeId(self.read().insert(
            "INSERT INTO notices (account_id, kind, message, draft_id, thread_id) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                notice.account,
                notice.kind,
                notice.message,
                notice.draft,
                notice.thread,
            ],
            "insert notice",
        )?);
        self.touch(Some(notice.account), Table::Notices);
        Ok(id)
    }

    pub fn delete_notice(&mut self, id: NoticeId) -> Result<(), StoreError> {
        let account: Option<AccountId> = self.read().optional(
            "SELECT account_id FROM notices WHERE id = ?1",
            [id],
            "find notice account",
            |r| r.get(0),
        )?;
        let Some(account) = account else {
            return Ok(());
        };
        let changed =
            self.read()
                .execute("DELETE FROM notices WHERE id = ?1", [id], "delete notice")?;
        if changed > 0 {
            self.touch(Some(account), Table::Notices);
        }
        Ok(())
    }
}
