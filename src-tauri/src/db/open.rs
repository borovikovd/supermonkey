use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, ErrorCode, OpenFlags};

use crate::model::Rev;

use super::sql::Db;
use super::tx::{StoreError, WriteTx};

pub const SCHEMA_VERSION: i32 = 9;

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
    let conn = match Connection::open_with_flags(path, flags) {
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
    if version != SCHEMA_VERSION {
        return Ok(None);
    }
    configure_writer(&conn)?;
    Ok(Some(conn))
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
