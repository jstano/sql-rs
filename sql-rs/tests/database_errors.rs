//! Structured database errors (SQLSTATE, constraint names, `is_*` helpers).
//! The SQLite test needs no Docker; the PostgreSQL ones are skipped unless
//! `RUN_DOCKER_TESTS` is set.

use sql_rs::postgres::PostgresConnection;
use sql_rs::sqlite::SqliteConnection;
use sql_rs::{DatabaseErrorKind, Error, Executor, IsolationLevel, TransactionOptions};
use testcontainers::runners::AsyncRunner;

async fn fails(db: &mut impl Executor, sql: &str) -> Error {
    db.update(sql)
        .execute()
        .await
        .expect_err("statement should fail")
}

#[tokio::test]
async fn sqlite_errors() {
    let mut db = SqliteConnection::connect(":memory:").await.unwrap();
    db.update("pragma foreign_keys = on")
        .execute()
        .await
        .unwrap();
    db.batch(
        "create table parent (id integer primary key, email text unique);
         create table child (
            id integer primary key,
            parent_id integer references parent (id),
            name text not null,
            qty integer constraint positive check (qty > 0)
         );
         insert into parent values (1, 'a@x');
         insert into child values (1, 1, 'n', 1)",
    )
    .await
    .unwrap();

    let err = fails(&mut db, "insert into parent values (2, 'a@x')").await;
    assert!(err.is_unique_violation(), "{err:?}");
    assert!(!err.is_foreign_key_violation() && !err.is_deadlock());
    let db_err = err.as_database_error().unwrap();
    assert_eq!(db_err.kind(), DatabaseErrorKind::UniqueViolation);
    assert_eq!(db_err.table(), Some("parent"));
    assert_eq!(db_err.column(), Some("email"));
    assert_eq!(db_err.number(), Some(2067));
    assert_eq!(err.code(), Some("2067"));
    assert!(
        err.to_string()
            .starts_with("database error: UNIQUE constraint failed")
    );

    let err = fails(&mut db, "insert into parent values (1, 'b@x')").await;
    assert!(err.is_unique_violation(), "{err:?}");
    assert_eq!(err.code(), Some("1555"), "primary key");

    let err = fails(&mut db, "insert into child values (2, 99, 'n', 1)").await;
    assert!(err.is_foreign_key_violation(), "{err:?}");
    assert!(!err.is_unique_violation());

    let err = fails(&mut db, "insert into child values (2, 1, null, 1)").await;
    let db_err = err.as_database_error().unwrap();
    assert_eq!(db_err.kind(), DatabaseErrorKind::NotNullViolation);
    assert_eq!(db_err.table(), Some("child"));
    assert_eq!(db_err.column(), Some("name"));

    let err = fails(&mut db, "insert into child values (2, 1, 'n', 0)").await;
    let db_err = err.as_database_error().unwrap();
    assert_eq!(db_err.kind(), DatabaseErrorKind::CheckViolation);
    assert_eq!(db_err.constraint(), Some("positive"));
    assert_eq!(err.constraint(), Some("positive"));

    // Not a server error: no structured details.
    let err = db.update("not sql").execute().await.unwrap_err();
    assert!(
        !err.is_unique_violation() && err.code().is_some(),
        "{err:?}"
    );
    let err = Error::NoRows;
    assert!(!err.is_unique_violation() && !err.is_deadlock() && err.code().is_none());
}

async fn start_postgres() -> Option<(
    testcontainers::ContainerAsync<testcontainers_modules::postgres::Postgres>,
    String,
)> {
    if std::env::var("RUN_DOCKER_TESTS").is_err() {
        eprintln!("skipping: set RUN_DOCKER_TESTS=1 to run");
        return None;
    }
    let container = testcontainers_modules::postgres::Postgres::default()
        .start()
        .await
        .expect("postgres container should start");
    let port = container.get_host_port_ipv4(5432).await.unwrap();
    let url = format!("host=localhost port={port} user=postgres password=postgres");
    Some((container, url))
}

#[tokio::test]
async fn postgres_errors() {
    let Some((_c, url)) = start_postgres().await else {
        return;
    };
    let mut db = PostgresConnection::connect(&url).await.unwrap();
    db.batch(
        "create table parent (id int primary key, email text constraint parent_email_key unique);
         create table child (
            id int primary key,
            parent_id int constraint child_parent_fk references parent (id),
            name text not null,
            qty int constraint child_qty_positive check (qty > 0)
         );
         insert into parent values (1, 'a@x');
         insert into child values (1, 1, 'n', 1)",
    )
    .await
    .unwrap();

    let err = fails(&mut db, "insert into parent values (2, 'a@x')").await;
    assert!(err.is_unique_violation(), "{err:?}");
    assert!(!err.is_foreign_key_violation());
    assert_eq!(err.code(), Some("23505"));
    assert_eq!(err.constraint(), Some("parent_email_key"));
    let db_err = err.as_database_error().unwrap();
    assert_eq!(db_err.table(), Some("parent"));
    assert!(
        std::error::Error::source(db_err).is_some(),
        "driver error kept"
    );

    let err = fails(&mut db, "insert into child values (2, 99, 'n', 1)").await;
    assert!(err.is_foreign_key_violation(), "{err:?}");
    assert_eq!(err.code(), Some("23503"));
    assert_eq!(err.constraint(), Some("child_parent_fk"));

    let err = fails(&mut db, "insert into child values (2, 1, null, 1)").await;
    let db_err = err.as_database_error().unwrap();
    assert_eq!(db_err.kind(), DatabaseErrorKind::NotNullViolation);
    assert_eq!(db_err.column(), Some("name"));

    let err = fails(&mut db, "insert into child values (2, 1, 'n', 0)").await;
    let db_err = err.as_database_error().unwrap();
    assert_eq!(db_err.kind(), DatabaseErrorKind::CheckViolation);
    assert_eq!(db_err.constraint(), Some("child_qty_positive"));

    // Failures in a stream (not at prepare time) are classified too.
    let err = db
        .query_scalar::<i64>("select 1 / (id - 1) from parent")
        .fetch_all()
        .await
        .unwrap_err();
    assert_eq!(err.code(), Some("22012"), "{err:?}");
    assert!(!err.is_unique_violation());

    // A failed commit of an aborted transaction stays a plain driver error.
    let mut tx = db.begin().await.unwrap();
    let _ = fails(&mut tx, "insert into parent values (1, 'z')").await;
    let err = tx.commit().await.unwrap_err();
    assert!(matches!(err, Error::Driver(_)), "{err:?}");

    // Serialization failure: a concurrent committed update under a snapshot.
    let mut other = PostgresConnection::connect(&url).await.unwrap();
    db.update("insert into child values (10, 1, 'n', 5)")
        .execute()
        .await
        .unwrap();
    let options = TransactionOptions::new().isolation_level(IsolationLevel::Serializable);
    let mut tx = db.begin_with(options).await.unwrap();
    let qty: i32 = tx
        .query_scalar("select qty from child where id = 10")
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(qty, 5);
    other
        .update("update child set qty = 6 where id = 10")
        .execute()
        .await
        .unwrap();
    let err = fails(&mut tx, "update child set qty = 7 where id = 10").await;
    assert!(err.is_serialization_failure(), "{err:?}");
    assert_eq!(err.code(), Some("40001"));
    assert!(!err.is_deadlock());
    drop(tx);

    // Deadlock: each transaction locks one row, then asks for the other's.
    db.update("insert into child values (11, 1, 'n', 1), (12, 1, 'n', 1)")
        .execute()
        .await
        .unwrap();
    let mut a = db.begin().await.unwrap();
    let mut b = other.begin().await.unwrap();
    a.update("update child set qty = 2 where id = 11")
        .execute()
        .await
        .unwrap();
    b.update("update child set qty = 2 where id = 12")
        .execute()
        .await
        .unwrap();
    let (ra, rb) = tokio::join!(
        a.update("update child set qty = 3 where id = 12").execute(),
        b.update("update child set qty = 3 where id = 11").execute(),
    );
    let victims: Vec<_> = [ra, rb].into_iter().filter_map(Result::err).collect();
    assert_eq!(victims.len(), 1, "exactly one deadlock victim: {victims:?}");
    assert!(victims[0].is_deadlock(), "{:?}", victims[0]);
    assert_eq!(victims[0].code(), Some("40P01"));
    assert!(!victims[0].is_serialization_failure());
}
