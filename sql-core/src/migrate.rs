//! Versioned migrations with a history table, in the style of Flyway.
//!
//! ```ignore
//! let migrator = Migrator::from_dir("migrations")?; // V1__create_users.sql, V2__...
//! let report = migrator.run(&mut db).await?;
//! ```
//!
//! Versions are plain integers (`V1__x.sql`, `V20240101__y.sql`); dotted versions such
//! as `V1_1__x.sql` and repeatable `R__x.sql` files are not supported and are rejected.
//! A migration is identified by its version, ordered by it, and guarded by a checksum
//! of its script (line endings normalised), so editing an applied script is an error.

use crate::transaction::flush;
use crate::{Dialect, Error, Executor, IsolationLevel, Result, TransactionOptions};
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::path::Path;
use std::time::Instant;

/// The default name of the history table.
pub const DEFAULT_MIGRATION_TABLE: &str = "sql_rs_migrations";

/// First-line marker that makes a migration run outside a transaction.
const NO_TRANSACTION_MARKER: &str = "sql-rs: no-transaction";

/// One versioned script.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Migration {
    pub version: i64,
    pub description: String,
    pub sql: Cow<'static, str>,
    /// Stable hash of the script (FNV-1a 64 of the script, CRLF folded to LF).
    pub checksum: i64,
    /// Whether the script runs inside a transaction (the default). Set by a leading
    /// `-- sql-rs: no-transaction` comment line, or [`Migration::no_transaction`].
    pub transactional: bool,
}

impl Migration {
    pub fn new(
        version: i64,
        description: impl Into<String>,
        sql: impl Into<Cow<'static, str>>,
    ) -> Self {
        let sql = sql.into();
        let sql = match sql.strip_prefix('\u{feff}') {
            Some(rest) => Cow::Owned(rest.to_string()),
            None => sql,
        };
        Migration {
            version,
            description: description.into(),
            checksum: checksum(&sql),
            transactional: !has_no_transaction_marker(&sql),
            sql,
        }
    }

    /// Runs the script without a surrounding transaction, for statements that cannot
    /// run in one (PostgreSQL `CREATE INDEX CONCURRENTLY`, SQLite `VACUUM`). A failure
    /// cannot be rolled back; it is recorded as a failed history row, and the next run
    /// refuses to continue until that row is removed by hand.
    pub fn no_transaction(mut self) -> Self {
        self.transactional = false;
        self
    }

    /// Builds a migration from a Flyway-style file name (`V3__add_index.sql`).
    pub fn from_file(file_name: &str, sql: impl Into<Cow<'static, str>>) -> Result<Self> {
        let (version, description) = parse_file_name(file_name)?;
        Ok(Migration::new(version, description, sql))
    }
}

/// A stable 64-bit FNV-1a hash of `sql` with `\r\n` normalised to `\n`, as stored in the
/// history table. It does not depend on the Rust version.
pub fn checksum(sql: &str) -> i64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut bytes = sql.bytes().peekable();
    while let Some(byte) = bytes.next() {
        if byte == b'\r' && bytes.peek() == Some(&b'\n') {
            continue;
        }
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash as i64
}

fn has_no_transaction_marker(sql: &str) -> bool {
    for line in sql.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        match line.strip_prefix("--") {
            Some(comment) if comment.trim().eq_ignore_ascii_case(NO_TRANSACTION_MARKER) => {
                return true;
            }
            Some(_) => {}
            None => return false,
        }
    }
    false
}

fn parse_file_name(name: &str) -> Result<(i64, String)> {
    let bad = |why: &str| {
        Error::Migration(format!(
            "invalid migration file name \"{name}\": {why} (expected V<version>__<description>.sql, e.g. V1__create_users.sql)"
        ))
    };
    let stem = match name.len().checked_sub(4) {
        Some(at) if name.is_char_boundary(at) && name[at..].eq_ignore_ascii_case(".sql") => {
            &name[..at]
        }
        _ => return Err(bad("not a .sql file")),
    };
    let rest = stem
        .strip_prefix('V')
        .or_else(|| stem.strip_prefix('v'))
        .ok_or_else(|| bad("must start with V (repeatable R__ files are not supported)"))?;
    let (version, description) = rest
        .split_once("__")
        .ok_or_else(|| bad("missing the __ between version and description"))?;
    if version.is_empty() || !version.bytes().all(|b| b.is_ascii_digit()) {
        return Err(bad(
            "the version must be an integer (dotted versions are not supported)",
        ));
    }
    let version: i64 = version
        .parse()
        .map_err(|_| bad("the version is too large"))?;
    let description = description.replace('_', " ");
    if description.trim().is_empty() {
        return Err(bad("empty description"));
    }
    Ok((version, description))
}

/// Splits a script on lines consisting only of `GO` (any case), the SQL Server tool
/// convention for batch separators. Empty batches are dropped. `GO` inside a string or
/// block comment on a line of its own is split too.
fn split_go(sql: &str) -> Vec<String> {
    let mut batches = Vec::new();
    let mut current = String::new();
    let mut finish = |current: &mut String| {
        if !current.trim().is_empty() {
            batches.push(std::mem::take(current));
        }
        current.clear();
    };
    for line in sql.lines() {
        if line.trim().eq_ignore_ascii_case("go") {
            finish(&mut current);
        } else {
            current.push_str(line);
            current.push('\n');
        }
    }
    finish(&mut current);
    batches
}

impl Dialect {
    fn migration_checksum_column(self) -> &'static str {
        match self {
            Dialect::SqlServer => "[checksum]",
            _ => "checksum",
        }
    }

    fn migration_table_sql(self, table: &str) -> String {
        match self {
            Dialect::Postgres => format!(
                "create table if not exists {table} (version bigint primary key, \
                 description varchar(255) not null, checksum bigint not null, \
                 applied_at timestamptz not null default now(), \
                 execution_ms bigint not null, success integer not null)"
            ),
            Dialect::SqlServer => format!(
                "if object_id(N'{table}', N'U') is null create table {table} \
                 (version bigint not null primary key, description nvarchar(255) not null, \
                 [checksum] bigint not null, applied_at datetime2 not null default sysutcdatetime(), \
                 execution_ms bigint not null, success int not null)"
            ),
            Dialect::Sqlite => format!(
                "create table if not exists {table} (version integer not null primary key, \
                 description text not null, checksum integer not null, \
                 applied_at text not null default (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')), \
                 execution_ms integer not null, success integer not null)"
            ),
        }
    }

    /// A query returning 1 when the history table exists, else 0.
    fn migration_table_exists_sql(self, table: &str) -> String {
        match self {
            Dialect::Postgres => {
                format!("select case when to_regclass('{table}') is null then 0 else 1 end")
            }
            Dialect::SqlServer => {
                format!("select case when object_id(N'{table}', N'U') is null then 0 else 1 end")
            }
            Dialect::Sqlite => {
                let name = table.rsplit('.').next().unwrap_or(table);
                format!(
                    "select count(*) from sqlite_master where type = 'table' and name = '{name}'"
                )
            }
        }
    }

    /// Statements taking and releasing a session-level lock that serialises migrators
    /// on the same database, or `None` where the database serialises them already.
    fn migration_lock_sql(self, table: &str) -> Option<(String, String)> {
        match self {
            Dialect::Postgres => {
                let key = checksum(table);
                Some((
                    format!("select pg_advisory_lock({key})"),
                    format!("select pg_advisory_unlock({key})"),
                ))
            }
            Dialect::SqlServer => Some((
                format!(
                    "DECLARE @r int; EXEC @r = sp_getapplock @Resource = N'sql_rs:{table}', \
                     @LockMode = 'Exclusive', @LockOwner = 'Session', @LockTimeout = -1; \
                     IF @r < 0 THROW 51000, N'could not acquire the migration lock', 1"
                ),
                format!(
                    "EXEC sp_releaseapplock @Resource = N'sql_rs:{table}', @LockOwner = 'Session'"
                ),
            )),
            // `BEGIN IMMEDIATE` (taken per migration) is the lock.
            Dialect::Sqlite => None,
        }
    }
}

/// A row of the history table.
#[derive(Debug, Clone, PartialEq, Eq)]
struct AppliedRow {
    version: i64,
    description: String,
    checksum: i64,
    success: bool,
}

/// What [`Migrator::status`] knows about one version.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum MigrationState {
    /// Applied, and the script is unchanged.
    Applied,
    /// In the source, not applied yet.
    Pending,
    /// A non-transactional migration that started and failed.
    Failed,
    /// Applied, but no longer in the source.
    Missing,
    /// Applied, but the script has changed since.
    ChecksumMismatch,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrationStatus {
    pub version: i64,
    pub description: String,
    pub state: MigrationState,
}

/// A migration this run applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppliedMigration {
    pub version: i64,
    pub description: String,
    pub execution_ms: i64,
}

/// The outcome of [`Migrator::run`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MigrationReport {
    /// Migrations applied by this run, in order.
    pub applied: Vec<AppliedMigration>,
    /// Migrations that were already applied (or applied meanwhile by another process).
    pub already_applied: usize,
}

/// A set of migrations and the settings for running them.
///
/// [`run`](Self::run) takes a lock (PostgreSQL `pg_advisory_lock`, SQL Server
/// `sp_getapplock`, both waiting without a timeout) so that several processes may
/// migrate at once; each version is applied once. On SQLite each migration begins with
/// `BEGIN IMMEDIATE` and rechecks the history, so a competing migrator waits for the
/// connection's busy timeout and may fail with `SQLITE_BUSY` if that is exceeded.
#[derive(Debug, Clone)]
pub struct Migrator {
    migrations: Vec<Migration>,
    table: String,
    out_of_order: bool,
    ignore_missing: bool,
}

impl Migrator {
    pub fn new(migrations: Vec<Migration>) -> Self {
        let mut migrations = migrations;
        migrations.sort_by_key(|m| m.version);
        Migrator {
            migrations,
            table: DEFAULT_MIGRATION_TABLE.to_string(),
            out_of_order: false,
            ignore_missing: false,
        }
    }

    /// Reads `V<version>__<description>.sql` files from `path` (not recursive). Other
    /// files are ignored; a `.sql` file with a name that does not fit is an error. The
    /// files are read synchronously.
    pub fn from_dir(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let io = |e: std::io::Error| {
            Error::Migration(format!(
                "cannot read migrations from {}: {e}",
                path.display()
            ))
        };
        let mut migrations = Vec::new();
        for entry in std::fs::read_dir(path).map_err(io)? {
            let entry = entry.map_err(io)?;
            if !entry.file_type().map_err(io)?.is_file() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            if !name.to_ascii_lowercase().ends_with(".sql") {
                continue;
            }
            let sql = std::fs::read_to_string(entry.path()).map_err(io)?;
            migrations.push(Migration::from_file(&name, sql)?);
        }
        Ok(Self::new(migrations))
    }

    /// Builds migrations from `(file name, script)` pairs, for embedding with
    /// `include_str!`: `Migrator::from_files([("V1__a.sql", include_str!("../m/V1__a.sql"))])`.
    pub fn from_files<'a>(
        files: impl IntoIterator<Item = (&'a str, &'static str)>,
    ) -> Result<Self> {
        let migrations = files
            .into_iter()
            .map(|(name, sql)| Migration::from_file(name, sql))
            .collect::<Result<Vec<_>>>()?;
        Ok(Self::new(migrations))
    }

    /// Names the history table (default `sql_rs_migrations`); may be schema-qualified.
    /// Only letters, digits, `_` and `.` are allowed, since the name is not quoted.
    pub fn table(mut self, name: impl Into<String>) -> Self {
        self.table = name.into();
        self
    }

    /// Allows a pending version lower than the highest applied one (default: error).
    pub fn out_of_order(mut self, allow: bool) -> Self {
        self.out_of_order = allow;
        self
    }

    /// Tolerates applied versions that are no longer in the source (default: error).
    pub fn ignore_missing(mut self, ignore: bool) -> Self {
        self.ignore_missing = ignore;
        self
    }

    pub fn migrations(&self) -> &[Migration] {
        &self.migrations
    }

    /// Applies the pending migrations in version order, each in its own transaction
    /// (unless marked no-transaction), after validating the history. Safe to call from
    /// several processes at once. Nothing is applied if validation fails.
    pub async fn run<E: Executor>(&self, db: &mut E) -> Result<MigrationReport> {
        self.check_config()?;
        flush(db).await?;
        let dialect = db.dialect();
        let lock = dialect.migration_lock_sql(&self.table);
        if let Some((acquire, _)) = &lock {
            db.execute_script(acquire).await?;
        }
        let result = self.run_locked(db).await;
        // Released on every path; the migration's own error wins over an unlock error.
        let unlocked = match &lock {
            Some((_, release)) => match flush(db).await {
                Ok(()) => db.execute_script(release).await,
                Err(e) => Err(e),
            },
            None => Ok(()),
        };
        let report = result?;
        unlocked?;
        Ok(report)
    }

    async fn run_locked<E: Executor>(&self, db: &mut E) -> Result<MigrationReport> {
        let dialect = db.dialect();
        db.execute_script(&dialect.migration_table_sql(&self.table))
            .await?;
        let applied = self.load_applied(db).await?;
        let pending = self.plan(&applied)?;
        let mut report = MigrationReport {
            already_applied: self.migrations.len() - pending.len(),
            ..Default::default()
        };
        for migration in pending {
            match self.apply(db, migration).await? {
                Some(execution_ms) => report.applied.push(AppliedMigration {
                    version: migration.version,
                    description: migration.description.clone(),
                    execution_ms,
                }),
                None => report.already_applied += 1,
            }
        }
        Ok(report)
    }

    /// Lists every known version with its state, without changing the database (a
    /// missing history table means everything is pending).
    pub async fn status<E: Executor>(&self, db: &mut E) -> Result<Vec<MigrationStatus>> {
        self.check_config()?;
        let dialect = db.dialect();
        let exists: i64 = db
            .query_scalar(dialect.migration_table_exists_sql(&self.table))
            .fetch_one()
            .await?;
        let applied = if exists == 0 {
            Vec::new()
        } else {
            self.load_applied(db).await?
        };
        Ok(self.statuses(&applied))
    }

    fn check_config(&self) -> Result<()> {
        let valid = !self.table.is_empty()
            && !self.table.starts_with('.')
            && !self.table.ends_with('.')
            && self
                .table
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.');
        if !valid {
            return Err(Error::Migration(format!(
                "invalid history table name \"{}\": use letters, digits, _ and . only",
                self.table
            )));
        }
        if let Some(pair) = self
            .migrations
            .windows(2)
            .find(|p| p[0].version == p[1].version)
        {
            return Err(Error::Migration(format!(
                "two migrations have version {}: \"{}\" and \"{}\"",
                pair[0].version, pair[0].description, pair[1].description
            )));
        }
        Ok(())
    }

    async fn load_applied<E: Executor>(&self, db: &mut E) -> Result<Vec<AppliedRow>> {
        let sql = format!(
            "select version, description, {}, success from {} order by version",
            db.dialect().migration_checksum_column(),
            self.table
        );
        db.query_map(sql, |row| {
            Ok(AppliedRow {
                version: row.take(0)?,
                description: row.take(1)?,
                checksum: row.take(2)?,
                success: row.take::<i64>(3)? != 0,
            })
        })
        .fetch_all()
        .await
    }

    /// Validates the history against the source and returns what to apply, in order.
    fn plan(&self, applied: &[AppliedRow]) -> Result<Vec<&Migration>> {
        let by_version: BTreeMap<i64, &Migration> =
            self.migrations.iter().map(|m| (m.version, m)).collect();
        let mut highest = None;
        for row in applied {
            if !row.success {
                return Err(Error::Migration(format!(
                    "migration {} ({}) failed earlier and left the database in an unknown \
                     state; repair it by hand and delete its row from {}",
                    row.version, row.description, self.table
                )));
            }
            match by_version.get(&row.version) {
                None if self.ignore_missing => {}
                None => {
                    return Err(Error::Migration(format!(
                        "migration {} ({}) is applied but missing from the source \
                         (use ignore_missing(true) to allow it)",
                        row.version, row.description
                    )));
                }
                Some(m) if m.checksum != row.checksum => {
                    return Err(Error::Migration(format!(
                        "migration {} ({}) was changed after it was applied (checksum {} \
                         in the database, {} in the source)",
                        row.version, row.description, row.checksum, m.checksum
                    )));
                }
                Some(_) => {}
            }
            highest = highest.max(Some(row.version));
        }
        let applied_versions: BTreeMap<i64, ()> = applied.iter().map(|r| (r.version, ())).collect();
        let pending: Vec<&Migration> = self
            .migrations
            .iter()
            .filter(|m| !applied_versions.contains_key(&m.version))
            .collect();
        if !self.out_of_order
            && let Some(highest) = highest
            && let Some(m) = pending.iter().find(|m| m.version < highest)
        {
            return Err(Error::Migration(format!(
                "migration {} ({}) is pending but version {highest} is already applied \
                 (use out_of_order(true) to allow it)",
                m.version, m.description
            )));
        }
        Ok(pending)
    }

    fn statuses(&self, applied: &[AppliedRow]) -> Vec<MigrationStatus> {
        let mut all: BTreeMap<i64, MigrationStatus> = BTreeMap::new();
        for m in &self.migrations {
            all.insert(
                m.version,
                MigrationStatus {
                    version: m.version,
                    description: m.description.clone(),
                    state: MigrationState::Pending,
                },
            );
        }
        for row in applied {
            let source = self.migrations.iter().find(|m| m.version == row.version);
            let state = match source {
                _ if !row.success => MigrationState::Failed,
                None => MigrationState::Missing,
                Some(m) if m.checksum != row.checksum => MigrationState::ChecksumMismatch,
                Some(_) => MigrationState::Applied,
            };
            all.insert(
                row.version,
                MigrationStatus {
                    version: row.version,
                    description: source
                        .map_or_else(|| row.description.clone(), |m| m.description.clone()),
                    state,
                },
            );
        }
        all.into_values().collect()
    }

    fn insert_sql(&self, dialect: Dialect) -> String {
        format!(
            "insert into {} (version, description, {}, execution_ms, success) \
             values (:version, :description, :checksum, :execution_ms, :success)",
            self.table,
            dialect.migration_checksum_column()
        )
    }

    /// Applies one migration. `None` means another process applied it first.
    async fn apply<E: Executor>(&self, db: &mut E, m: &Migration) -> Result<Option<i64>> {
        let context = |e: Error| {
            Error::Migration(format!(
                "migration {} ({}) failed: {e}",
                m.version, m.description
            ))
        };
        let dialect = db.dialect();
        let batches = if dialect == Dialect::SqlServer {
            split_go(&m.sql)
        } else {
            vec![m.sql.to_string()]
        };
        let insert = self.insert_sql(dialect);
        let description: String = m.description.chars().take(255).collect();
        let record = |execution_ms: i64, success: bool| {
            let mut params = crate::Params::new();
            params.insert("version", m.version);
            params.insert("description", description.clone());
            params.insert("checksum", m.checksum);
            params.insert("execution_ms", execution_ms);
            params.insert("success", i32::from(success));
            params
        };

        if !m.transactional {
            flush(db).await?;
            let started = Instant::now();
            for batch in &batches {
                if let Err(e) = db.execute_script(batch).await {
                    let ms = started.elapsed().as_millis() as i64;
                    // Best effort: the script's own error is the one worth reporting.
                    let _ = db
                        .update(insert.as_str())
                        .params(record(ms, false))
                        .execute()
                        .await;
                    return Err(context(e));
                }
            }
            let ms = started.elapsed().as_millis() as i64;
            db.update(insert)
                .params(record(ms, true))
                .execute()
                .await
                .map_err(context)?;
            return Ok(Some(ms));
        }

        // SQLite takes its write lock at BEGIN only when asked, and that lock is what
        // serialises competing migrators there.
        let options = if dialect == Dialect::Sqlite {
            TransactionOptions::new().isolation_level(IsolationLevel::Serializable)
        } else {
            TransactionOptions::new()
        };
        let mut tx = db.begin_with(options).await.map_err(context)?;
        let exists: i64 = tx
            .query_scalar(format!(
                "select count(*) from {} where version = :version",
                self.table
            ))
            .param("version", m.version)
            .fetch_one()
            .await
            .map_err(context)?;
        if exists > 0 {
            tx.rollback().await?;
            return Ok(None);
        }
        let started = Instant::now();
        for batch in &batches {
            tx.execute_script(batch).await.map_err(context)?;
        }
        let ms = started.elapsed().as_millis() as i64;
        tx.update(insert)
            .params(record(ms, true))
            .execute()
            .await
            .map_err(context)?;
        tx.commit().await.map_err(context)?;
        Ok(Some(ms))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(version: i64, m: &Migration) -> AppliedRow {
        AppliedRow {
            version,
            description: m.description.clone(),
            checksum: m.checksum,
            success: true,
        }
    }

    fn migrator() -> Migrator {
        Migrator::new(vec![
            Migration::new(3, "c", "select 3"),
            Migration::new(1, "a", "select 1"),
            Migration::new(2, "b", "select 2"),
        ])
    }

    #[test]
    fn parses_file_names() {
        assert_eq!(
            parse_file_name("V1__create_users.sql").unwrap(),
            (1, "create users".into())
        );
        assert_eq!(
            parse_file_name("v20240101__x.SQL").unwrap(),
            (20240101, "x".into())
        );
        for bad in [
            "V1_1__x.sql",
            "R__x.sql",
            "V1_x.sql",
            "V__x.sql",
            "V1__.sql",
            "V1__x.txt",
            "V99999999999999999999__x.sql",
            "é",
        ] {
            assert!(
                matches!(parse_file_name(bad), Err(Error::Migration(_))),
                "{bad}"
            );
        }
    }

    #[test]
    fn checksum_is_stable_and_ignores_line_endings() {
        // Pinned: this value must never change, or every applied migration would fail.
        assert_eq!(checksum(""), 0xcbf2_9ce4_8422_2325_u64 as i64);
        assert_eq!(checksum("select 1;\n"), 4_837_266_779_196_117_043);
        assert_eq!(checksum("a\r\nb\r\n"), checksum("a\nb\n"));
        assert_ne!(checksum("a\nb"), checksum("a\n b"));
        assert_ne!(checksum("a\rb"), checksum("a\nb"));
    }

    #[test]
    fn no_transaction_marker() {
        assert!(!Migration::new(1, "x", "create table t (a int)").no_transaction_flag());
        assert!(
            Migration::new(1, "x", "\n-- sql-rs: no-transaction\ncreate index c")
                .no_transaction_flag()
        );
        assert!(
            Migration::new(1, "x", "-- note\n--  SQL-RS: No-Transaction \nx").no_transaction_flag()
        );
        assert!(
            !Migration::new(1, "x", "create x;\n-- sql-rs: no-transaction").no_transaction_flag()
        );
        assert!(
            Migration::new(1, "x", "select 1")
                .no_transaction()
                .no_transaction_flag()
        );
    }

    impl Migration {
        fn no_transaction_flag(&self) -> bool {
            !self.transactional
        }
    }

    #[test]
    fn bom_is_stripped() {
        let m = Migration::new(1, "x", "\u{feff}select 1");
        assert_eq!(m.sql, "select 1");
        assert_eq!(m.checksum, checksum("select 1"));
    }

    #[test]
    fn splits_on_go_lines() {
        assert_eq!(
            split_go("create table t (a int)\nGO\n  go  \ncreate view v as select 1\r\nGo\n"),
            vec!["create table t (a int)\n", "create view v as select 1\n"]
        );
        assert_eq!(
            split_go("select 'go'\nselect 1 -- go"),
            vec!["select 'go'\nselect 1 -- go\n"]
        );
        assert!(split_go("GO\n\nGO").is_empty());
    }

    #[test]
    fn migrations_are_sorted() {
        let versions: Vec<i64> = migrator().migrations().iter().map(|m| m.version).collect();
        assert_eq!(versions, [1, 2, 3]);
    }

    #[test]
    fn plan_returns_pending_in_order() {
        let m = migrator();
        let all: Vec<i64> = m.plan(&[]).unwrap().iter().map(|m| m.version).collect();
        assert_eq!(all, [1, 2, 3]);
        let applied = [row(1, &m.migrations[0])];
        let rest: Vec<i64> = m
            .plan(&applied)
            .unwrap()
            .iter()
            .map(|m| m.version)
            .collect();
        assert_eq!(rest, [2, 3]);
    }

    #[test]
    fn plan_rejects_a_changed_checksum() {
        let m = migrator();
        let mut applied = row(1, &m.migrations[0]);
        applied.checksum += 1;
        let err = m.plan(&[applied]).unwrap_err().to_string();
        assert!(err.contains("changed after it was applied"), "{err}");
    }

    #[test]
    fn plan_rejects_a_missing_source_unless_ignored() {
        let m = migrator();
        let gone = AppliedRow {
            version: 0,
            description: "gone".into(),
            checksum: 0,
            success: true,
        };
        let err = m.plan(std::slice::from_ref(&gone)).unwrap_err().to_string();
        assert!(err.contains("missing from the source"), "{err}");
        assert!(m.clone().ignore_missing(true).plan(&[gone]).is_ok());
    }

    #[test]
    fn plan_rejects_out_of_order_unless_allowed() {
        let m = migrator();
        let applied = [row(1, &m.migrations[0]), row(3, &m.migrations[2])];
        let err = m.plan(&applied).unwrap_err().to_string();
        assert!(err.contains("out_of_order"), "{err}");
        let pending: Vec<i64> = m
            .clone()
            .out_of_order(true)
            .plan(&applied)
            .unwrap()
            .iter()
            .map(|m| m.version)
            .collect();
        assert_eq!(pending, [2]);
    }

    #[test]
    fn plan_rejects_an_earlier_failure() {
        let m = migrator();
        let mut failed = row(1, &m.migrations[0]);
        failed.success = false;
        let err = m.plan(&[failed]).unwrap_err().to_string();
        assert!(err.contains("failed earlier"), "{err}");
    }

    #[test]
    fn statuses_cover_every_state() {
        let m = migrator();
        let mut bad = row(2, &m.migrations[1]);
        bad.checksum += 1;
        let gone = AppliedRow {
            version: 0,
            description: "old".into(),
            checksum: 0,
            success: true,
        };
        let states: Vec<(i64, MigrationState)> = m
            .statuses(&[gone, row(1, &m.migrations[0]), bad])
            .into_iter()
            .map(|s| (s.version, s.state))
            .collect();
        assert_eq!(
            states,
            [
                (0, MigrationState::Missing),
                (1, MigrationState::Applied),
                (2, MigrationState::ChecksumMismatch),
                (3, MigrationState::Pending),
            ]
        );
    }

    #[test]
    fn config_is_checked() {
        assert!(migrator().check_config().is_ok());
        assert!(migrator().table("app.history_1").check_config().is_ok());
        assert!(migrator().table("x; drop table y").check_config().is_err());
        assert!(migrator().table("").check_config().is_err());
        let dup = Migrator::new(vec![
            Migration::new(1, "a", "x"),
            Migration::new(1, "b", "y"),
        ]);
        assert!(
            dup.check_config()
                .unwrap_err()
                .to_string()
                .contains("version 1")
        );
    }

    #[test]
    fn dialect_sql() {
        assert!(Dialect::Sqlite.migration_lock_sql("t").is_none());
        let (acquire, release) = Dialect::Postgres.migration_lock_sql("t").unwrap();
        assert!(acquire.starts_with("select pg_advisory_lock("));
        assert!(release.starts_with("select pg_advisory_unlock("));
        assert_ne!(
            Dialect::Postgres.migration_lock_sql("t"),
            Dialect::Postgres.migration_lock_sql("u")
        );
        assert!(
            Dialect::SqlServer
                .migration_lock_sql("t")
                .unwrap()
                .0
                .contains("sp_getapplock")
        );
    }
}
