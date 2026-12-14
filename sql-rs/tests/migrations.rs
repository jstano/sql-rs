//! Migration tests: SQLite always, PostgreSQL when `RUN_DOCKER_TESTS` is set.

use sql_rs::postgres::PostgresConnection;
use sql_rs::sqlite::SqliteConnection;
use sql_rs::{Error, Executor, Migration, MigrationState, Migrator};
use testcontainers::runners::AsyncRunner;

fn m(version: i64, sql: &'static str) -> Migration {
    Migration::new(version, format!("step {version}"), sql)
}

async fn sqlite() -> SqliteConnection {
    SqliteConnection::connect(":memory:").await.unwrap()
}

async fn count(db: &mut impl Executor, table: &str) -> i64 {
    db.query_scalar(format!("select count(*) from {table}"))
        .fetch_one()
        .await
        .unwrap()
}

async fn versions(db: &mut impl Executor) -> Vec<i64> {
    db.query_scalar("select version from sql_rs_migrations order by version")
        .fetch_all()
        .await
        .unwrap()
}

fn message(err: Error) -> String {
    assert!(matches!(err, Error::Migration(_)), "{err:?}");
    err.to_string()
}

#[tokio::test]
async fn sqlite_applies_all_then_is_a_no_op() {
    let mut db = sqlite().await;
    let migrator = Migrator::new(vec![
        m(2, "insert into users values (1, 'a')"),
        m(1, "create table users (id integer primary key, name text)"),
    ]);
    assert!(
        migrator
            .status(&mut db)
            .await
            .unwrap()
            .iter()
            .all(|s| s.state == MigrationState::Pending)
    );

    let report = migrator.run(&mut db).await.unwrap();
    let applied: Vec<i64> = report.applied.iter().map(|a| a.version).collect();
    assert_eq!(applied, [1, 2]);
    assert_eq!(count(&mut db, "users").await, 1);
    assert_eq!(versions(&mut db).await, [1, 2]);

    let again = migrator.run(&mut db).await.unwrap();
    assert!(again.applied.is_empty());
    assert_eq!(again.already_applied, 2);
    assert_eq!(count(&mut db, "users").await, 1);
    assert!(
        migrator
            .status(&mut db)
            .await
            .unwrap()
            .iter()
            .all(|s| s.state == MigrationState::Applied)
    );
}

#[tokio::test]
async fn sqlite_failing_migration_rolls_back_and_keeps_earlier_ones() {
    let mut db = sqlite().await;
    let migrator = Migrator::new(vec![
        m(1, "create table a (id integer)"),
        m(
            2,
            "create table b (id integer); insert into nope values (1);",
        ),
        m(3, "create table c (id integer)"),
    ]);
    let err = message(migrator.run(&mut db).await.unwrap_err());
    assert!(err.contains("migration 2"), "{err}");
    assert_eq!(versions(&mut db).await, [1]);
    // The failed script's first statement was rolled back with it; version 3 never ran.
    let tables: Vec<String> = db
        .query_scalar("select name from sqlite_master where type = 'table' order by name")
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(tables, ["a", "sql_rs_migrations"]);

    // Fixing the script lets the rest through.
    let fixed = Migrator::new(vec![
        m(1, "create table a (id integer)"),
        m(2, "create table b (id integer)"),
        m(3, "create table c (id integer)"),
    ]);
    fixed.run(&mut db).await.unwrap();
    assert_eq!(versions(&mut db).await, [1, 2, 3]);
}

#[tokio::test]
async fn sqlite_validation_errors() {
    let mut db = sqlite().await;
    Migrator::new(vec![m(1, "create table a (id integer)"), m(3, "select 1")])
        .run(&mut db)
        .await
        .unwrap();

    // Changed script.
    let changed = Migrator::new(vec![m(1, "create table a (id integer, x text)")]);
    let err = message(changed.run(&mut db).await.unwrap_err());
    assert!(err.contains("changed after it was applied"), "{err}");
    let status = changed.status(&mut db).await.unwrap();
    assert_eq!(status[0].state, MigrationState::ChecksumMismatch);
    assert_eq!(status[1].state, MigrationState::Missing);

    // Missing from the source.
    let missing = Migrator::new(vec![m(1, "create table a (id integer)")]);
    let err = message(missing.run(&mut db).await.unwrap_err());
    assert!(err.contains("missing from the source"), "{err}");
    missing
        .clone()
        .ignore_missing(true)
        .run(&mut db)
        .await
        .unwrap();

    // Out of order.
    let late = Migrator::new(vec![
        m(1, "create table a (id integer)"),
        m(2, "create table late (id integer)"),
        m(3, "select 1"),
    ]);
    let err = message(late.run(&mut db).await.unwrap_err());
    assert!(err.contains("out_of_order"), "{err}");
    assert_eq!(versions(&mut db).await, [1, 3], "nothing applied on error");
    let report = late.out_of_order(true).run(&mut db).await.unwrap();
    assert_eq!(report.applied.len(), 1);
    assert_eq!(versions(&mut db).await, [1, 2, 3]);
}

#[tokio::test]
async fn sqlite_no_transaction_migration_and_failure_record() {
    let mut db = sqlite().await;
    let migrator = Migrator::new(vec![
        m(1, "create table a (id integer); insert into a values (1)"),
        m(2, "-- sql-rs: no-transaction\nvacuum"),
    ]);
    migrator.run(&mut db).await.unwrap();
    assert_eq!(versions(&mut db).await, [1, 2]);

    let broken = Migrator::new(vec![
        m(1, "create table a (id integer); insert into a values (1)"),
        m(2, "-- sql-rs: no-transaction\nvacuum"),
        m(
            3,
            "-- sql-rs: no-transaction\ncreate table half (id integer); select * from nope",
        ),
    ]);
    message(broken.run(&mut db).await.unwrap_err());
    // Not rolled back, and recorded as failed, so the next run refuses.
    assert_eq!(count(&mut db, "half").await, 0);
    let err = message(broken.run(&mut db).await.unwrap_err());
    assert!(err.contains("failed earlier"), "{err}");
    assert_eq!(
        broken.status(&mut db).await.unwrap()[2].state,
        MigrationState::Failed
    );
}

#[tokio::test]
async fn sqlite_custom_table_name() {
    let mut db = sqlite().await;
    Migrator::new(vec![m(1, "create table a (id integer)")])
        .table("history")
        .run(&mut db)
        .await
        .unwrap();
    assert_eq!(count(&mut db, "history").await, 1);
    assert!(
        Migrator::new(vec![])
            .table("bad name")
            .run(&mut db)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn sqlite_from_dir() {
    let dir = std::env::temp_dir().join(format!("sql_rs_migrations_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("V2__add_row.sql"), "insert into t values (1);\r\n").unwrap();
    std::fs::write(
        dir.join("V1__create_t.sql"),
        "create table t (id integer);\n",
    )
    .unwrap();
    std::fs::write(dir.join("README.md"), "ignored").unwrap();

    let migrator = Migrator::from_dir(&dir).unwrap();
    let described: Vec<(i64, &str)> = migrator
        .migrations()
        .iter()
        .map(|m| (m.version, m.description.as_str()))
        .collect();
    assert_eq!(described, [(1, "create t"), (2, "add row")]);

    let mut db = sqlite().await;
    migrator.run(&mut db).await.unwrap();
    assert_eq!(count(&mut db, "t").await, 1);

    // Line endings do not change the checksum.
    std::fs::write(dir.join("V2__add_row.sql"), "insert into t values (1);\n").unwrap();
    let report = Migrator::from_dir(&dir)
        .unwrap()
        .run(&mut db)
        .await
        .unwrap();
    assert!(report.applied.is_empty());

    // A badly named script is an error.
    std::fs::write(dir.join("V1_1__dotted.sql"), "select 1").unwrap();
    message(Migrator::from_dir(&dir).unwrap_err());
    std::fs::remove_dir_all(&dir).unwrap();
    message(Migrator::from_dir(&dir).unwrap_err());
}

#[tokio::test]
async fn sqlite_from_files_embeds_scripts() {
    let migrator = Migrator::from_files([
        ("V1__a.sql", "create table a (id integer)"),
        ("V2__b.sql", "create table b (id integer)"),
    ])
    .unwrap();
    let mut db = sqlite().await;
    assert_eq!(migrator.run(&mut db).await.unwrap().applied.len(), 2);
}

#[tokio::test]
async fn postgres_migrations() {
    if std::env::var("RUN_DOCKER_TESTS").is_err() {
        eprintln!("skipping: set RUN_DOCKER_TESTS=1 to run");
        return;
    }
    let container = testcontainers_modules::postgres::Postgres::default()
        .start()
        .await
        .expect("postgres container should start");
    let port = container.get_host_port_ipv4(5432).await.unwrap();
    let url = format!("host=localhost port={port} user=postgres password=postgres");
    let mut db = PostgresConnection::connect(&url).await.unwrap();

    let migrator = Migrator::new(vec![
        m(1, "create table users (id int primary key, name text)"),
        m(
            2,
            "insert into users values (1, 'a'); insert into users values (2, 'b')",
        ),
        m(
            3,
            "-- sql-rs: no-transaction\ncreate index concurrently users_name on users (name)",
        ),
    ]);
    let report = migrator.run(&mut db).await.unwrap();
    assert_eq!(report.applied.len(), 3);
    assert_eq!(count(&mut db, "users").await, 2);
    assert!(migrator.run(&mut db).await.unwrap().applied.is_empty());
    assert!(
        migrator
            .status(&mut db)
            .await
            .unwrap()
            .iter()
            .all(|s| s.state == MigrationState::Applied)
    );

    // A failing migration rolls back, the lock is released (the next run proceeds).
    let failing = Migrator::new(vec![
        m(10, "create table x (id int); insert into nope values (1)"),
        m(11, "select 1"),
    ])
    .table("other_history");
    message(failing.run(&mut db).await.unwrap_err());
    let tables: i64 = db
        .query_scalar("select count(*) from pg_tables where tablename = 'x'")
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(tables, 0);
    let fixed = Migrator::new(vec![m(10, "create table x (id int)")]).table("other_history");
    fixed.run(&mut db).await.unwrap();

    // Two migrators racing on two connections: both succeed, each version once.
    let racing = Migrator::new(vec![
        m(1, "create table r1 (id int)"),
        m(2, "create table r2 (id int)"),
        m(3, "create table r3 (id int)"),
    ])
    .table("race_history");
    let mut a = PostgresConnection::connect(&url).await.unwrap();
    let mut b = PostgresConnection::connect(&url).await.unwrap();
    let (ra, rb) = tokio::join!(racing.run(&mut a), racing.run(&mut b));
    let (ra, rb) = (ra.unwrap(), rb.unwrap());
    assert_eq!(ra.applied.len() + rb.applied.len(), 3);
    assert_eq!(count(&mut db, "race_history").await, 3);
}
