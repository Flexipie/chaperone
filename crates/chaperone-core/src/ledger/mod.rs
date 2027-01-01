//! The ledger file: one SQLite database in WAL mode, versioned by
//! `PRAGMA user_version`. Agents open it with [`Ledger::open`], which never
//! creates or migrates. Only `chaperone migrate` calls
//! [`Ledger::open_and_migrate`].

mod error;
mod event;
mod evidence;
mod fold;
mod migrate;
pub(crate) mod projection;
mod redact;
mod write;

use std::cell::{Cell, RefCell};
use std::ffi::OsString;
use std::fs::File;
use std::io::{Read, Seek, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rusqlite::{Connection, OpenFlags};

use crate::pipeline::FactBundle;
use crate::said::{Said, Spend};
pub use error::LedgerError;
pub use event::{
    Actor, Applied, Change, Event, EventKind, Finding, Findings, Mutation, Payload, Refusal,
};
pub use evidence::{Evidence, Kept, Stored};
use migrate::{Migration, user_version};
pub(crate) use redact::payload as redact_payload;
pub use redact::text as redact_text;
pub(crate) use write::{
    Checked, MAX_LEASE_SECS, MIN_LEASE_SECS, canonical_at, exists, has_held, held_by, lease_held,
};
pub use write::{KINDS, PR_FLOWS, SESSION_CHECKS, SOURCES, SPEC_BODY_MAX_BYTES, STATUSES};

pub(crate) const MIGRATIONS: &[Migration] = &[
    (include_str!("../../migrations/0001_ledger.sql"), None),
    (include_str!("../../migrations/0002_events_job.sql"), None),
    (
        include_str!("../../migrations/0003_keys.sql"),
        Some(fold::fill_spec_keys),
    ),
    (
        include_str!("../../migrations/0004_events_dossier.sql"),
        None,
    ),
    (
        include_str!("../../migrations/0005_events_backlog.sql"),
        None,
    ),
    (
        include_str!("../../migrations/0006_events_merged.sql"),
        None,
    ),
    (include_str!("../../migrations/0007_escapes.sql"), None),
    (include_str!("../../migrations/0008_queue.sql"), None),
    (include_str!("../../migrations/0009_queue_run.sql"), None),
    (
        include_str!("../../migrations/0010_orchestrators.sql"),
        None,
    ),
];

pub const SCHEMA_VERSION: i64 = MIGRATIONS.len() as i64;

/// `PRAGMA application_id`, set by 0001: "CHAP".
pub const APPLICATION_ID: i64 = 0x4348_4150;

/// How long a statement waits for a lock before it fails with `busy`.
const BUSY_GIVE_UP: Duration = Duration::from_secs(5);

pub struct Ledger {
    conn: Connection,
    pub(crate) said: RefCell<Option<Said>>,
    pub(crate) spend: Cell<Option<&'static Spend>>,
    /// GitHub merged for this handle's caller: a pause since then no longer stops its record.
    pub(crate) merged: Cell<bool>,
}

impl Ledger {
    /// Opens an existing ledger at this binary's schema version. A missing
    /// file or any other version is refused, and a newer file is not written.
    pub fn open(path: &Path) -> Result<Self, LedgerError> {
        refuse_unless_current(path)?;
        let flags = OpenFlags::default().difference(OpenFlags::SQLITE_OPEN_CREATE);
        let mut conn = Connection::open_with_flags(path, flags)?;
        owner_only(path)?;
        apply_pragmas(&mut conn)?;
        check_schema(&conn)?;
        Ok(Self {
            conn,
            said: RefCell::default(),
            spend: Cell::default(),
            merged: Cell::default(),
        })
    }

    /// Opens an existing ledger for reading only, with [`Ledger::open`]'s
    /// refusals. SQLite refuses every write on it, and it never checkpoints.
    pub fn open_read_only(path: &Path) -> Result<Self, LedgerError> {
        refuse_unless_current(path)?;
        let mut conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        read_pragmas(&mut conn)?;
        conn.pragma_update(None, "query_only", "ON")?;
        check_schema(&conn)?;
        Ok(Self {
            conn,
            said: RefCell::default(),
            spend: Cell::default(),
            merged: Cell::default(),
        })
    }

    /// `PRAGMA data_version`: it changes when another connection commits.
    pub fn data_version(&self) -> Result<i64, LedgerError> {
        Ok(self
            .conn
            .query_row("PRAGMA data_version", [], |r| r.get(0))?)
    }

    /// Holds lane `lane`'s run lock and its check lock named `name`, which
    /// `lanes` shows as running until the files drop.
    pub fn lock_check(
        &self,
        ledger: &Path,
        lane: i64,
        name: &str,
    ) -> Result<Result<Vec<File>, Refusal>, LedgerError> {
        let mut held = match lock_lane(ledger, lane)? {
            Ok(lock) => vec![lock],
            Err(refused) => return Ok(Err(refused)),
        };
        if let Some(path) = check_path(&self.conn, lane) {
            let mut named = File::options()
                .create(true)
                .truncate(false)
                .write(true)
                .open(path)?;
            named.lock()?;
            named.set_len(0)?;
            named.write_all(name.as_bytes())?;
            held.push(named);
        }
        Ok(Ok(held))
    }

    /// Creates the ledger if missing and migrates it to this binary's
    /// version, after a backup of the old version.
    pub fn open_and_migrate(path: &Path) -> Result<Self, LedgerError> {
        Self::open_and_migrate_with(path, MIGRATIONS)
    }

    pub(crate) fn open_and_migrate_with(
        path: &Path,
        migrations: &[Migration],
    ) -> Result<Self, LedgerError> {
        let supported = migrations.len() as i64;
        // A bare file name has the parent "", which cannot be opened to sync.
        let dir = match path.parent() {
            Some(dir) if !dir.as_os_str().is_empty() => dir,
            _ => Path::new("."),
        };
        std::fs::create_dir_all(dir)?;
        // Serialises create, backup and migrate across processes. Switching
        // to WAL does not wait on the busy handler, and two backups of one
        // version must not race.
        let lock = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(lock_path(path, ".lock"))?;
        lock.lock()?;
        // Read-only, under the lock: a read-write close would checkpoint a
        // newer binary's WAL into the file we are refusing.
        let found = match probe(path)? {
            None => 0,
            Some(probed) if foreign(probed) => {
                return Err(LedgerError::NotALedger(path.into()));
            }
            Some((found, ..)) if found > supported => {
                return Err(LedgerError::SchemaMismatch { found, supported });
            }
            Some((found, ..)) => found,
        };
        let mut conn = Connection::open(path)?;
        owner_only(path)?;
        apply_pragmas(&mut conn)?;
        if found > 0 && found < supported {
            migrate::backup(&conn, dir, path, found)?;
        }
        migrate::migrate(&conn, migrations)?;
        drop(lock);
        std::fs::create_dir_all(dir.join("evidence").join("sha256"))?;
        Ok(Self {
            conn,
            said: RefCell::default(),
            spend: Cell::default(),
            merged: Cell::default(),
        })
    }

    /// The CLI's clock, RFC 3339 UTC with milliseconds, the form `apply`
    /// takes. The write calls it only when no clock is passed, under the
    /// write lock.
    pub fn now(&self) -> Result<String, LedgerError> {
        Ok(self
            .conn
            .query_row("SELECT strftime('%Y-%m-%dT%H:%M:%fZ', 'now')", [], |r| {
                r.get(0)
            })?)
    }

    /// In `now`'s UTC format, so merged_at compares as text.
    pub fn day_began(&self) -> Result<String, LedgerError> {
        let midnight = "'now', 'localtime', 'start of day', 'utc'";
        let sql = format!("SELECT strftime('%Y-%m-%dT%H:%M:%fZ', {midnight})");
        Ok(self.conn.query_row(&sql, [], |r| r.get(0))?)
    }

    /// The facts lane `lane_id`'s gates read, from its events. `head` is
    /// the commit being handed off (`commit.sha`).
    pub fn project(&self, lane_id: i64, head: Option<&str>) -> Result<FactBundle, LedgerError> {
        projection::project(&self.conn, lane_id, head)
    }

    pub fn file(&self) -> Option<PathBuf> {
        self.conn.path().map(PathBuf::from)
    }

    pub(crate) fn conn(&self) -> &Connection {
        &self.conn
    }
}

/// Refuses a missing file, another program's, or any other version.
fn refuse_unless_current(path: &Path) -> Result<(), LedgerError> {
    let probed = probe(path)?.ok_or_else(|| LedgerError::Missing(path.into()))?;
    if foreign(probed) {
        return Err(LedgerError::NotALedger(path.into()));
    }
    let found = probed.0;
    if found != SCHEMA_VERSION {
        return Err(LedgerError::SchemaMismatch {
            found,
            supported: SCHEMA_VERSION,
        });
    }
    Ok(())
}

/// Not ours: anything but an empty file that lacks Chaperone's
/// `application_id` at a positive version. Checked before the version, so
/// another program's database is never told to upgrade or migrate.
fn foreign((found, has_schema, app): (i64, bool, i64)) -> bool {
    let empty = found == 0 && !has_schema;
    !empty && (found < 1 || app != APPLICATION_ID)
}

/// Refuses a connection whose file is not at this binary's version.
/// [`Ledger::apply`] re-checks it inside its transaction, because a newer
/// binary can migrate the file after this one opened it.
pub(crate) fn check_schema(conn: &Connection) -> Result<(), LedgerError> {
    let found = user_version(conn)?;
    if found != SCHEMA_VERSION {
        return Err(LedgerError::SchemaMismatch {
            found,
            supported: SCHEMA_VERSION,
        });
    }
    Ok(())
}

/// Makes the ledger, its `-wal` and its `-shm` readable and writable by
/// their owner alone (0600): SQLite creates the ledger with the umask's
/// mode, and it holds every handoff, note and prompt. Called before the
/// first page is written; the bundled SQLite gives a `-wal` or `-shm` it
/// creates later the ledger's mode. A file that is already private is left
/// alone, and a read-only open changes nothing.
#[cfg_attr(not(unix), allow(unused_variables))]
fn owner_only(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    for suffix in ["", "-wal", "-shm"] {
        use std::os::unix::fs::PermissionsExt;
        let mut file = OsString::from(path);
        file.push(suffix);
        let Ok(meta) = std::fs::metadata(&file) else {
            continue;
        };
        if meta.permissions().mode() & 0o077 == 0 {
            continue;
        }
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).map_err(|e| {
            let file = Path::new(&file).display();
            std::io::Error::new(e.kind(), format!("cannot make {file} owner-only: {e}"))
        })?;
    }
    Ok(())
}

fn apply_pragmas(conn: &mut Connection) -> Result<(), LedgerError> {
    read_pragmas(conn)?;
    let mode: String = conn.query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0))?;
    if mode != "wal" {
        return Err(std::io::Error::other(format!("journal_mode is {mode}, not wal")).into());
    }
    conn.pragma_update(None, "synchronous", "FULL")?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    Ok(())
}

/// The pragmas a read-only connection takes too: they write nothing.
fn read_pragmas(conn: &mut Connection) -> Result<(), LedgerError> {
    // Retries the lock every 1 ms and gives up 5 s after a step's first
    // busy callback (SQLite restarts the count at 0 for each step).
    // SQLite's own busy_timeout backs off to 100 ms sleeps, and a writer that
    // just committed takes the lock again before a sleeper wakes, so under a
    // burst of writers a waiter could starve for the whole 5 s (#62).
    let mut first_busy = Instant::now();
    conn.busy_handler(Some(move |n| {
        if n == 0 {
            first_busy = Instant::now();
        }
        std::thread::sleep(Duration::from_millis(1));
        first_busy.elapsed() < BUSY_GIVE_UP
    }))?;
    // 512 KiB, not the default 2 MiB: the default cache alone put `work list`
    // at R14's 8 MiB M1, and no measured latency moved (#74).
    conn.pragma_update(None, "cache_size", -512)?;
    Ok(())
}

/// `user_version`, whether the file has any schema, and `application_id`,
/// read on a read-only connection, which cannot checkpoint or otherwise
/// write the file. `None` when there is no file. A file that is not SQLite
/// at all is not a ledger.
fn probe(path: &Path) -> Result<Option<(i64, bool, i64)>, LedgerError> {
    if !path.try_exists()? {
        return Ok(None);
    }
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    conn.busy_timeout(Duration::from_millis(5000))?;
    let read = || -> Result<_, LedgerError> {
        let has_schema =
            conn.query_row("SELECT count(*) > 0 FROM sqlite_schema", [], |r| r.get(0))?;
        let app = conn.query_row("PRAGMA application_id", [], |r| r.get(0))?;
        Ok((user_version(&conn)?, has_schema, app))
    };
    match read() {
        Err(LedgerError::Sqlite(e))
            if e.sqlite_error_code() == Some(rusqlite::ErrorCode::NotADatabase) =>
        {
            Err(LedgerError::NotALedger(path.into()))
        }
        probed => probed.map(Some),
    }
}

/// Holds lane `lane`'s run lock, a file beside the ledger at `ledger`,
/// until the file is dropped (or the process ends), as `migrate` holds its
/// own. The file is never removed: that would race the next run (#154).
pub fn lock_lane(ledger: &Path, lane: i64) -> Result<Result<File, Refusal>, LedgerError> {
    let held = Refusal::Conflict {
        entity: "work item",
        message: format!("lane {lane} has a check run in progress; wait for it to end"),
    };
    try_lock(&lock_path(ledger, &format!(".lane-{lane}.lock")), held)
}

/// Not the run lock: a verify is never refused for a text.
pub fn lock_explain(ledger: &Path, lane: i64) -> Result<File, LedgerError> {
    let lock = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(lock_path(ledger, &format!(".lane-{lane}.explain")))?;
    lock.lock()?;
    Ok(lock)
}

/// Tries only its own lock, never the run lock, so a read cannot refuse a
/// check that starts now.
pub(crate) fn running_check(conn: &Connection, lane: i64) -> Result<Option<String>, LedgerError> {
    let Some(path) = check_path(conn, lane) else {
        return Ok(None);
    };
    let mut file = match File::open(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        file => file?,
    };
    match file.try_lock_shared() {
        Ok(()) => Ok(None),
        Err(std::fs::TryLockError::WouldBlock) => {
            let mut name = String::new();
            file.read_to_string(&mut name)?;
            Ok(Some(name).filter(|n| !n.is_empty()))
        }
        Err(std::fs::TryLockError::Error(e)) => Err(e.into()),
    }
}

fn check_path(conn: &Connection, lane: i64) -> Option<PathBuf> {
    let ledger = conn.path().filter(|p| !p.is_empty())?;
    Some(lock_path(Path::new(ledger), &format!(".lane-{lane}.check")))
}

/// [`lock_lane`] for the one `queue run` at a time on the ledger.
pub fn lock_queue(ledger: &Path) -> Result<Result<File, Refusal>, LedgerError> {
    let held = Refusal::Conflict {
        entity: "queue",
        message: "another queue run is starting lanes".into(),
    };
    try_lock(&lock_path(ledger, ".queue.lock"), held)
}

/// Seconds between two sweeps for merged PRs that nobody asked for.
pub const SWEEP_EVERY: u64 = 300;

/// Whether such a sweep is due at `now` (Unix seconds), and if so takes it:
/// the time is kept in a file beside the ledger, so of all the callers on
/// the machine one sweeps.
pub fn take_sweep(ledger: &Path, now: u64) -> Result<bool, LedgerError> {
    let mut file = File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(lock_path(ledger, ".sweep"))?;
    match file.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => return Ok(false),
        Err(std::fs::TryLockError::Error(e)) => return Err(e.into()),
    }
    let mut last = String::new();
    file.read_to_string(&mut last)?;
    let last = last.parse::<u64>().ok();
    if last.is_some_and(|at| at <= now && now - at < SWEEP_EVERY) {
        return Ok(false);
    }
    file.set_len(0)?;
    file.rewind()?;
    file.write_all(now.to_string().as_bytes())?;
    Ok(true)
}

/// [`lock_lane`] for the one pass at a time over the repos' orchestrators.
pub fn lock_orchestrators(ledger: &Path) -> Result<Result<File, Refusal>, LedgerError> {
    let held = Refusal::Conflict {
        entity: "orchestrator",
        message: "another run is starting or waking orchestrators".into(),
    };
    try_lock(&lock_path(ledger, ".orchestrators.lock"), held)
}

fn try_lock(path: &Path, held: Refusal) -> Result<Result<File, Refusal>, LedgerError> {
    let lock = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)?;
    match lock.try_lock() {
        Ok(()) => Ok(Ok(lock)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(Err(held)),
        Err(std::fs::TryLockError::Error(e)) => Err(e.into()),
    }
}

/// Readers see the old file or the new one, never a part.
pub fn replace(path: &Path, value: &serde_json::Value) -> std::io::Result<()> {
    let pending = path.with_extension(std::process::id().to_string());
    let mut options = File::options();
    options.write(true).create(true).truncate(true).mode(0o600);
    options
        .open(&pending)?
        .write_all(value.to_string().as_bytes())?;
    std::fs::rename(pending, path)
}

pub(crate) fn lock_path(path: &Path, suffix: &str) -> PathBuf {
    let mut name = OsString::from(path.as_os_str());
    name.push(suffix);
    name.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reader_of_the_running_check_never_refuses_one_that_starts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ledger.db");
        let ledger = Ledger::open_and_migrate(&path).unwrap();
        drop(ledger.lock_check(&path, 1, "verify").unwrap().unwrap());
        assert_eq!(running_check(&ledger.conn, 1).unwrap(), None);
        let reader = File::open(check_path(&ledger.conn, 1).unwrap()).unwrap();
        reader.lock_shared().unwrap();
        let released = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            drop(reader);
        });
        let held = ledger.lock_check(&path, 1, "diff").unwrap();
        assert_eq!(
            running_check(&ledger.conn, 1).unwrap().as_deref(),
            Some("diff")
        );
        assert!(ledger.lock_check(&path, 1, "verify").unwrap().is_err());
        drop(held);
        released.join().unwrap();
    }

    const V2: &[Migration] = &[MIGRATIONS[0], ("CREATE TABLE extra (a)", None)];

    fn pragma<T: rusqlite::types::FromSql>(conn: &Connection, name: &str) -> T {
        conn.query_row(&format!("PRAGMA {name}"), [], |r| r.get(0))
            .unwrap()
    }

    fn has_table(conn: &Connection, name: &str) -> bool {
        conn.query_row(
            "SELECT count(*) FROM sqlite_schema WHERE type = 'table' AND name = ?1",
            [name],
            |r| r.get::<_, i64>(0),
        )
        .unwrap()
            == 1
    }

    fn read_only(path: &Path) -> Connection {
        Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap()
    }

    #[test]
    fn a_sweep_is_taken_once_in_five_minutes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ledger.db");
        let take = |now| take_sweep(&path, now).unwrap();
        assert!(take(1000));
        assert!(!take(1000) && !take(1299));
        assert!(take(1300) && !take(1301));
        assert!(take(900), "a clock set back does not stop the sweeps");
        std::fs::write(dir.path().join("ledger.db.sweep"), "cut sh").unwrap();
        assert!(take(901));
    }

    /// A new ledger and its WAL files are the owner's alone, and opening
    /// one an older binary left group-readable tightens it.
    #[cfg(unix)]
    #[test]
    fn ledger_files_are_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ledger.db");
        let files = ["ledger.db", "ledger.db-wal", "ledger.db-shm"].map(|f| dir.path().join(f));
        let modes = || {
            files
                .each_ref()
                .map(|f| f.metadata().unwrap().permissions().mode() & 0o777)
        };
        let ledger = Ledger::open_and_migrate(&path).unwrap();
        assert_eq!(modes(), [0o600; 3]);
        for f in &files {
            std::fs::set_permissions(f, std::fs::Permissions::from_mode(0o644)).unwrap();
        }
        let again = Ledger::open(&path).unwrap();
        assert_eq!(modes(), [0o600; 3]);
        drop((ledger, again));
    }

    #[test]
    fn fresh_file_has_pragmas_schema_and_evidence_dir() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("ledger.db");
        let ledger = Ledger::open_and_migrate(&path).unwrap();
        let conn = ledger.conn();
        assert_eq!(pragma::<String>(conn, "journal_mode"), "wal");
        assert_eq!(pragma::<i64>(conn, "synchronous"), 2);
        assert_eq!(pragma::<i64>(conn, "foreign_keys"), 1);
        assert_eq!(user_version(conn).unwrap(), SCHEMA_VERSION);
        assert_eq!(pragma::<i64>(conn, "application_id"), APPLICATION_ID);
        for table in [
            "events",
            "specs",
            "spec_versions",
            "lanes",
            "gate_results",
            "findings",
            "messages",
            "spec_keys",
        ] {
            assert!(has_table(conn, table), "{table}");
        }
        for column in [
            "pid",
            "exit_code",
            "cli_session_id",
            "port_base",
            "port_count",
            "viewer_hint",
        ] {
            let notnull: i64 = conn
                .query_row(
                    "SELECT \"notnull\" FROM pragma_table_info('lanes') WHERE name = ?1",
                    [column],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(notnull, 0, "{column}");
        }
        let parent = path.parent().unwrap();
        assert!(parent.join("evidence/sha256").is_dir());
        drop(ledger);

        // Already current: no backup, and the agent open accepts it.
        Ledger::open_and_migrate(&path).unwrap();
        assert!(!parent.join("backups").exists());
        let ledger = Ledger::open(&path).unwrap();
        assert_eq!(pragma::<i64>(ledger.conn(), "synchronous"), 2);
        assert_eq!(pragma::<i64>(ledger.conn(), "cache_size"), -512);
    }

    #[test]
    fn missing_or_foreign_file_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ledger.db");
        assert!(matches!(Ledger::open(&path), Err(LedgerError::Missing(_))));
        assert!(!path.exists());

        // An empty file is a ledger not yet migrated.
        File::create(&path).unwrap();
        let err = Ledger::open(&path).err().unwrap();
        assert!(matches!(
            err,
            LedgerError::SchemaMismatch {
                found: 0,
                supported: SCHEMA_VERSION
            }
        ));
        assert!(err.to_string().contains("chaperone migrate"), "{err}");

        // Not a ledger, never read or migrated: another SQLite file at v0,
        // at a negative user_version, or at v1 or above without Chaperone's
        // application_id; or a file that is not SQLite at all.
        Connection::open(&path)
            .unwrap()
            .execute_batch("CREATE TABLE old (a)")
            .unwrap();
        for version in [0, -1, 1, 40] {
            Connection::open(&path)
                .unwrap()
                .pragma_update(None, "user_version", version)
                .unwrap();
            let before = std::fs::read(&path).unwrap();
            for result in [Ledger::open(&path), Ledger::open_and_migrate(&path)] {
                assert!(
                    matches!(result, Err(LedgerError::NotALedger(_))),
                    "v{version}"
                );
            }
            assert!(
                before == std::fs::read(&path).unwrap(),
                "v{version} changed"
            );
        }
        assert!(!has_table(&read_only(&path), "events"));
        let text = dir.path().join("notes.txt");
        std::fs::write(&text, "not a database, just some text").unwrap();
        for result in [Ledger::open(&text), Ledger::open_and_migrate(&text)] {
            assert!(matches!(result, Err(LedgerError::NotALedger(_))));
        }
    }

    #[test]
    fn newer_file_refused_bytes_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ledger.db");
        let wal = dir.path().join("ledger.db-wal");
        // A newer binary killed with frames still in its WAL: copy its files
        // while its connection is open, so nothing in this process holds them.
        let src = dir.path().join("newer.db");
        let newer = Connection::open(&src).unwrap();
        newer
            .execute_batch(&format!(
                "PRAGMA journal_mode = WAL; PRAGMA wal_autocheckpoint = 0;
                 CREATE TABLE t (a); INSERT INTO t VALUES (1); PRAGMA user_version = {};
                 PRAGMA application_id = 1128808784;",
                SCHEMA_VERSION + 1
            ))
            .unwrap();
        std::fs::copy(&src, &path).unwrap();
        std::fs::copy(dir.path().join("newer.db-wal"), &wal).unwrap();
        drop(newer);
        let before = (std::fs::read(&path).unwrap(), std::fs::read(&wal).unwrap());
        assert!(!before.1.is_empty());

        for result in [Ledger::open(&path), Ledger::open_and_migrate(&path)] {
            let err = result.err().unwrap();
            assert!(matches!(
                err,
                LedgerError::SchemaMismatch {
                    found,
                    supported: SCHEMA_VERSION
                } if found == SCHEMA_VERSION + 1
            ));
            assert!(err.to_string().contains("left untouched"), "{err}");
        }
        let after = (std::fs::read(&path).unwrap(), std::fs::read(&wal).unwrap());
        assert!(before == after, "ledger or WAL bytes changed");
        assert!(!dir.path().join("backups").exists());
    }

    #[test]
    fn upgrade_backs_up_first() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ledger.db");
        Ledger::open_and_migrate_with(&path, &MIGRATIONS[..1])
            .unwrap()
            .conn()
            .execute(
                "INSERT INTO specs VALUES (1, 'Flexipie/harness#1', 't', 'draft', 1, 1, 'now')",
                [],
            )
            .unwrap();

        let ledger = Ledger::open_and_migrate_with(&path, V2).unwrap();
        assert_eq!(user_version(ledger.conn()).unwrap(), 2);
        assert!(has_table(ledger.conn(), "extra"));

        let backups: Vec<_> = std::fs::read_dir(dir.path().join("backups"))
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(backups, ["ledger-v1-0.sqlite"]);
        let backup = read_only(&dir.path().join("backups/ledger-v1-0.sqlite"));
        assert_eq!(user_version(&backup).unwrap(), 1);
        assert!(!has_table(&backup, "extra"));
        let key: String = backup
            .query_row("SELECT external_key FROM specs", [], |r| r.get(0))
            .unwrap();
        assert_eq!(key, "Flexipie/harness#1");
    }

    #[test]
    fn failed_migration_rolls_back() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ledger.db");
        let broken = &[MIGRATIONS[0], ("CREATE TABLE half (a); not sql", None)];
        assert!(matches!(
            Ledger::open_and_migrate_with(&path, broken),
            Err(LedgerError::Sqlite(_))
        ));
        let conn = read_only(&path);
        assert_eq!(user_version(&conn).unwrap(), 1);
        assert!(has_table(&conn, "events"));
        assert!(!has_table(&conn, "half"));
    }

    #[test]
    fn concurrent_create_and_upgrade() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ledger.db");
        let race = |migrations: &'static [Migration]| {
            std::thread::scope(|s| {
                let runs: Vec<_> = (0..4)
                    .map(|_| s.spawn(|| Ledger::open_and_migrate_with(&path, migrations).map(drop)))
                    .collect();
                for run in runs {
                    run.join().unwrap().unwrap();
                }
            });
        };

        race(&MIGRATIONS[..1]);
        assert_eq!(user_version(&read_only(&path)).unwrap(), 1);
        assert!(!dir.path().join("backups").exists());

        race(V2);
        assert_eq!(user_version(&read_only(&path)).unwrap(), 2);
        let backups: Vec<_> = std::fs::read_dir(dir.path().join("backups"))
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(backups, ["ledger-v1-0.sqlite"]);
    }
}
