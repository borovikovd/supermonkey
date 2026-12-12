use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, ErrorCode, OpenFlags, Transaction, TransactionBehavior};

use crate::model::Rev;

use super::sql::Db;
use super::tx::{StoreError, WriteTx};

pub const SCHEMA_VERSION: i32 = 9;
const MIN_MIGRATABLE_VERSION: i32 = 9;

struct Migration {
    to_version: i32,
    apply: fn(&Transaction<'_>) -> Result<(), rusqlite::Error>,
}

const MIGRATIONS: &[Migration] = &[];

const SCHEMA_SQL: &str = include_str!("schema.sql");
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);
const STMT_CACHE_CAP: usize = 256;

pub fn with_write_tx<T>(
    path: &Path,
    run: impl FnOnce(&mut WriteTx<'_>) -> Result<T, StoreError>,
) -> Result<T, StoreError> {
    let mut conn = open_writer(path)?;
    let next_rev = Rev(Db(&conn).rev()?.0 + 1);
    let tx = conn
        .transaction()
        .map_err(StoreError::sql("begin transaction"))?;
    let mut wtx = WriteTx::new(&tx, next_rev);
    let out = run(&mut wtx)?;
    let finished = wtx.finish();
    if finished.wrote {
        Db(&tx).execute(
            "UPDATE meta SET rev = ?1 WHERE id = 1",
            [next_rev],
            "update meta rev",
        )?;
    }
    tx.commit().map_err(StoreError::sql("commit transaction"))?;
    Ok(out)
}

pub fn open_writer(path: &Path) -> Result<Connection, StoreError> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|source| StoreError::Io {
            action: "create folder for",
            path: parent.to_path_buf(),
            source,
        })?;
    }
    if path.exists() {
        match try_open_existing(path) {
            Ok(Some(conn)) => return Ok(conn),
            Ok(None) => move_aside(path)?,
            Err(err) => return Err(err),
        }
    }
    create_fresh(path)
}

pub fn open_reader(path: &Path) -> Result<Connection, StoreError> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(path, flags)
        .map_err(StoreError::sql("open a read database connection"))?;
    conn.busy_timeout(BUSY_TIMEOUT)
        .map_err(StoreError::sql("set reader busy timeout"))?;
    conn.set_prepared_statement_cache_capacity(STMT_CACHE_CAP);
    conn.execute_batch(
        "PRAGMA temp_store = MEMORY; PRAGMA cache_size = -16000; PRAGMA mmap_size = 268435456;",
    )
    .map_err(StoreError::sql("configure reader pragmas"))?;
    Ok(conn)
}

fn try_open_existing(path: &Path) -> Result<Option<Connection>, StoreError> {
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let mut conn = match Connection::open_with_flags(path, flags) {
        Ok(c) => c,
        Err(e) if is_corrupt(&e) => return Ok(None),
        Err(e) => return Err(StoreError::sql("open the existing database")(e)),
    };
    conn.busy_timeout(BUSY_TIMEOUT)
        .map_err(StoreError::sql("set busy timeout"))?;
    let version: i32 = match conn.pragma_query_value(None, "user_version", |r| r.get(0)) {
        Ok(v) => v,
        Err(e) if is_corrupt(&e) => return Ok(None),
        Err(e) => return Err(StoreError::sql("read user_version")(e)),
    };
    if version < MIN_MIGRATABLE_VERSION || version > SCHEMA_VERSION {
        return Ok(None);
    }
    configure_writer(&conn)?;
    if version < SCHEMA_VERSION {
        apply_migrations(&mut conn, version, SCHEMA_VERSION, MIGRATIONS)?;
    }
    Ok(Some(conn))
}

fn apply_migrations(
    conn: &mut Connection,
    from_version: i32,
    target_version: i32,
    migrations: &[Migration],
) -> Result<(), StoreError> {
    let mut current = from_version;
    while current < target_version {
        let next = current.saturating_add(1);
        let Some(step) = migrations.iter().find(|m| m.to_version == next) else {
            return Err(StoreError::Invalid(
                "missing database schema migration step",
            ));
        };
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(StoreError::sql("begin schema migration transaction"))?;
        (step.apply)(&tx).map_err(StoreError::sql("apply schema migration"))?;
        tx.pragma_update(None, "user_version", step.to_version)
            .map_err(StoreError::sql("update schema user_version"))?;
        tx.commit()
            .map_err(StoreError::sql("commit schema migration"))?;
        current = step.to_version;
    }
    Ok(())
}

fn create_fresh(path: &Path) -> Result<Connection, StoreError> {
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
        | OpenFlags::SQLITE_OPEN_CREATE
        | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(path, flags)
        .map_err(StoreError::sql("create a fresh database"))?;
    configure_writer(&conn)?;
    conn.execute_batch(SCHEMA_SQL)
        .map_err(StoreError::sql("initialize database schema"))?;
    conn.pragma_update(None, "user_version", SCHEMA_VERSION)
        .map_err(StoreError::sql("set schema user_version"))?;
    Ok(conn)
}

fn configure_writer(conn: &Connection) -> Result<(), StoreError> {
    conn.busy_timeout(BUSY_TIMEOUT)
        .map_err(StoreError::sql("set writer busy timeout"))?;
    conn.set_prepared_statement_cache_capacity(STMT_CACHE_CAP);
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA synchronous = NORMAL;
         PRAGMA foreign_keys = ON;
         PRAGMA temp_store = MEMORY;
         PRAGMA cache_size = -32000;
         PRAGMA mmap_size = 268435456;",
    )
    .map_err(StoreError::sql("configure writer pragmas"))?;
    Ok(())
}

fn is_corrupt(err: &rusqlite::Error) -> bool {
    matches!(
        err.sqlite_error_code(),
        Some(ErrorCode::NotADatabase | ErrorCode::DatabaseCorrupt)
    )
}

fn move_aside(path: &Path) -> Result<(), StoreError> {
    let mut n = 1u32;
    let target = loop {
        let mut candidate = path.as_os_str().to_owned();
        candidate.push(format!(".old-{n}"));
        let p = PathBuf::from(candidate);
        if !p.exists() {
            break p;
        }
        n = n.saturating_add(1);
    };
    fs::rename(path, &target).map_err(|source| StoreError::Io {
        action: "move aside old database",
        path: path.to_path_buf(),
        source,
    })?;
    for suffix in ["-wal", "-shm"] {
        let mut side = path.as_os_str().to_owned();
        side.push(suffix);
        let side_path = PathBuf::from(side);
        if side_path.exists() {
            let mut dest = target.as_os_str().to_owned();
            dest.push(suffix);
            if let Err(err) = fs::rename(&side_path, PathBuf::from(dest)) {
                tracing::warn!(error = %err, "failed to move aside SQLite sidecar");
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{
        AccountId, GmailThreadId, Millis, SettingKey, Split, SplitId, SplitKind, ThreadId,
    };

    fn read_user_version(conn: &Connection) -> i32 {
        conn.pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap()
    }

    fn seed_migration_fixture(path: &Path) -> (AccountId, ThreadId) {
        with_write_tx(path, |tx| {
            let acct = tx.create_account("ana@example.com", "Ana")?;
            let mut splits = tx.read().splits(acct.id)?;
            splits.push(Split {
                id: SplitId(0),
                name: "Receipts".to_owned(),
                kind: SplitKind::Custom,
                position: 100,
                query: "subject:receipt".to_owned(),
                enabled: true,
                hide_when_empty: false,
            });
            tx.save_splits(acct.id, &splits, &[])?;
            tx.set_setting(Some(acct.id), SettingKey::Muted, true)?;
            let tid = tx.place_thread(acct.id, &GmailThreadId("gt-1".to_owned()), None)?;
            tx.set_thread_snooze(tid, Some(Millis(50_000)))?;
            Ok((acct.id, tid))
        })
        .unwrap()
    }

    #[test]
    fn migrations_table_covers_min_to_current_version_contiguously() {
        let mut expected = Vec::new();
        let mut v = MIN_MIGRATABLE_VERSION;
        while v < SCHEMA_VERSION {
            v += 1;
            expected.push(v);
        }
        let actual: Vec<i32> = MIGRATIONS.iter().map(|m| m.to_version).collect();
        assert_eq!(
            actual, expected,
            "MIGRATIONS must cover every step from MIN_MIGRATABLE_VERSION + 1 through SCHEMA_VERSION"
        );
    }

    #[test]
    fn apply_migrations_advances_version_and_preserves_existing_rows() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("migrate.db");
        let (acct_id, tid) = seed_migration_fixture(&path);

        let steps = [
            Migration {
                to_version: SCHEMA_VERSION + 1,
                apply: |tx| {
                    tx.execute_batch(
                        "ALTER TABLE accounts ADD COLUMN note TEXT NOT NULL DEFAULT '';",
                    )
                },
            },
            Migration {
                to_version: SCHEMA_VERSION + 2,
                apply: |tx| {
                    tx.execute_batch(
                        "UPDATE accounts SET note = 'migrated';
                         CREATE INDEX idx_accounts_note ON accounts(note);",
                    )
                },
            },
        ];

        let mut conn = open_writer(&path).unwrap();
        apply_migrations(&mut conn, SCHEMA_VERSION, SCHEMA_VERSION + 2, &steps).unwrap();

        assert_eq!(read_user_version(&conn), SCHEMA_VERSION + 2);
        let note: String = conn
            .query_row("SELECT note FROM accounts WHERE id = ?1", [acct_id], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(note, "migrated");

        let db = Db(&conn);
        assert_eq!(
            db.account(acct_id).unwrap().unwrap().email,
            "ana@example.com"
        );
        assert!(db.setting_is_on(Some(acct_id), SettingKey::Muted).unwrap());
        assert!(
            db.splits(acct_id)
                .unwrap()
                .iter()
                .any(|s| s.name == "Receipts"),
            "custom split survives forward migrations"
        );
        assert_eq!(
            db.thread_account_and_snooze(tid).unwrap(),
            Some((acct_id, Some(Millis(50_000)))),
            "snooze timestamp survives forward migrations"
        );
    }

    fn read_migration_steps(conn: &Connection) -> Vec<i64> {
        Db(conn)
            .all(
                "SELECT step FROM migration_log ORDER BY step",
                [],
                "read migration log",
                |r| r.get(0),
            )
            .unwrap()
    }

    #[test]
    fn apply_migrations_rolls_back_failed_step_without_losing_prior_steps() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rollback.db");
        let (_acct_id, _tid) = seed_migration_fixture(&path);

        let failing_steps = [
            Migration {
                to_version: SCHEMA_VERSION + 1,
                apply: |tx| {
                    tx.execute_batch(
                        "CREATE TABLE migration_log (step INTEGER PRIMARY KEY);
                         INSERT INTO migration_log (step) VALUES (1);",
                    )
                },
            },
            Migration {
                to_version: SCHEMA_VERSION + 2,
                apply: |tx| {
                    tx.execute_batch(
                        "INSERT INTO migration_log (step) VALUES (2);
                         INVALID SQL TO TRIGGER ROLLBACK;",
                    )
                },
            },
        ];

        let mut conn = open_writer(&path).unwrap();
        let err = apply_migrations(
            &mut conn,
            SCHEMA_VERSION,
            SCHEMA_VERSION + 2,
            &failing_steps,
        );
        assert!(err.is_err(), "failing step propagates StoreError");
        assert_eq!(
            read_user_version(&conn),
            SCHEMA_VERSION + 1,
            "committed step 1 remains and failed step 2 leaves user_version rolled back"
        );
        assert_eq!(
            read_migration_steps(&conn),
            vec![1],
            "failed step 2 rolled back its partial insert atomically"
        );

        let fixed_steps = [Migration {
            to_version: SCHEMA_VERSION + 2,
            apply: |tx| tx.execute_batch("INSERT INTO migration_log (step) VALUES (2);"),
        }];
        apply_migrations(
            &mut conn,
            SCHEMA_VERSION + 1,
            SCHEMA_VERSION + 2,
            &fixed_steps,
        )
        .unwrap();
        assert_eq!(read_user_version(&conn), SCHEMA_VERSION + 2);
        assert_eq!(read_migration_steps(&conn), vec![1, 2]);
        assert_eq!(Db(&conn).accounts().unwrap().len(), 1);
    }
}
