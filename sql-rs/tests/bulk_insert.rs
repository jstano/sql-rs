//! Multi-row inserts. SQLite runs always; PostgreSQL needs `RUN_DOCKER_TESTS`.

use sql_rs::postgres::PostgresConnection;
use sql_rs::sqlite::SqliteConnection;
use sql_rs::{Error, Executor, IntoParams, params};
use testcontainers::runners::AsyncRunner;

#[derive(IntoParams)]
struct Row {
    // Declared in the opposite order of the columns, which must not matter.
    name: String,
    id: i64,
    note: Option<String>,
    flag: bool,
}

fn rows(range: std::ops::Range<i64>) -> impl Iterator<Item = Row> {
    range.map(|id| Row {
        name: format!("name {id}"),
        id,
        note: (id % 3 == 0).then(|| "x".to_string()),
        flag: id % 2 == 0,
    })
}

const COLUMNS: [&str; 4] = ["id", "name", "note", "flag"];

async fn count(db: &mut impl Executor) -> i64 {
    db.query_scalar("select count(*) from t")
        .fetch_one()
        .await
        .unwrap()
}

/// Checks the stored rows against what `rows` produced.
async fn verify(db: &mut impl Executor, total: i64) {
    assert_eq!(count(db).await, total);
    let (sum, notes, flags): (i64, i64, i64) = db
        .query(
            "select cast(sum(id) as bigint), count(note), \
             cast(sum(case when flag then 1 else 0 end) as bigint) from t \
             where name = 'name ' || cast(id as varchar(20))",
        )
        .fetch_one()
        .await
        .unwrap();
    let ids = 0..total;
    assert_eq!(sum, ids.clone().sum::<i64>());
    assert_eq!(notes, ids.clone().filter(|id| id % 3 == 0).count() as i64);
    assert_eq!(flags, ids.filter(|id| id % 2 == 0).count() as i64);
}

async fn scenario(db: &mut impl Executor, big: i64) {
    // No rows: nothing is sent.
    let n = db
        .bulk_insert("t")
        .columns(COLUMNS)
        .rows(Vec::<Row>::new())
        .execute()
        .await
        .unwrap();
    assert_eq!(n, 0);

    // A few rows, in one statement.
    let n = db
        .bulk_insert("t")
        .columns(COLUMNS)
        .rows(rows(0..5))
        .execute()
        .await
        .unwrap();
    assert_eq!(n, 5);
    verify(db, 5).await;
    db.update("delete from t").execute().await.unwrap();

    // Many rows, across several statements.
    let n = db
        .bulk_insert("t")
        .columns(COLUMNS)
        .rows(rows(0..big))
        .execute()
        .await
        .unwrap();
    assert_eq!(n, big as u64);
    verify(db, big).await;
    db.update("delete from t").execute().await.unwrap();

    // `row` and `Params` work too, and a small `max_parameters` forces chunking.
    let n = db
        .bulk_insert("t")
        .columns(["id", "name"])
        .row(params! { "id" => 1_i64, "name" => "a" })
        .row(params! { "name" => "b", "id" => 2_i64 })
        .row(params! { "id" => 3_i64, "name" => "c" })
        .max_parameters(4)
        .execute()
        .await
        .unwrap();
    assert_eq!(n, 3);
    assert_eq!(count(db).await, 3);

    // A failing chunk rolls back the chunks before it: the duplicate key is in the last
    // one, and ids 1-3 already exist.
    let err = db
        .bulk_insert("t")
        .columns(["id", "name"])
        .rows((10..16).map(|id| params! { "id" => id, "name" => "n" }))
        .row(params! { "id" => 1_i64, "name" => "dup" })
        .max_parameters(4)
        .execute()
        .await;
    assert!(err.is_err());
    assert_eq!(count(db).await, 3, "all or nothing");
    db.update("delete from t").execute().await.unwrap();

    // Inside the caller's transaction it is part of that transaction.
    let mut tx = db.begin().await.unwrap();
    tx.bulk_insert("t")
        .columns(COLUMNS)
        .rows(rows(0..50))
        .max_parameters(40)
        .execute()
        .await
        .unwrap();
    assert_eq!(count(&mut tx).await, 50);
    drop(tx);
    assert_eq!(count(db).await, 0);

    // Errors that are found before anything is sent.
    let missing = db
        .bulk_insert("t")
        .columns(["id", "name"])
        .row(params! { "id" => 1_i64 })
        .execute()
        .await;
    assert!(matches!(missing, Err(Error::MissingParameter(c)) if c == "name"));
    let none = db
        .bulk_insert("t")
        .row(params! { "id" => 1_i64 })
        .execute()
        .await;
    assert!(matches!(none, Err(Error::InvalidBulkInsert(_))));
    let wide = db
        .bulk_insert("t")
        .columns(COLUMNS)
        .row(rows(0..1).next().unwrap())
        .max_parameters(3)
        .execute()
        .await;
    assert!(matches!(wide, Err(Error::InvalidBulkInsert(_))));
    assert_eq!(count(db).await, 0);
}

const SQLITE_DDL: &str = "create table t (id integer primary key, name text not null, note text, flag integer not null default 0)";

#[tokio::test]
async fn sqlite_bulk_insert() {
    let mut db = SqliteConnection::connect(":memory:").await.unwrap();
    db.update(SQLITE_DDL).execute().await.unwrap();
    // 4 columns: 8,191 rows per statement, so 20,000 rows are three statements.
    scenario(&mut db, 20_000).await;
}

#[tokio::test]
async fn sqlite_bulk_insert_uses_the_boolean_mode() {
    let mut db = SqliteConnection::connect(":memory:")
        .await
        .unwrap()
        .with_boolean_mode(sql_rs::BooleanMode::YN);
    db.update("create table t (id integer primary key, flag text)")
        .execute()
        .await
        .unwrap();
    db.bulk_insert("t")
        .columns(["id", "flag"])
        .rows((0..3).map(|id| params! { "id" => id as i64, "flag" => id % 2 == 0 }))
        .execute()
        .await
        .unwrap();
    let flags: Vec<String> = db
        .query_scalar("select flag from t order by id")
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(flags, ["Y", "N", "Y"]);
}

#[tokio::test]
async fn postgres_bulk_insert() {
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
    db.update(
        "create table t (id bigint primary key, name text not null, note text, flag boolean not null default false)",
    )
    .execute()
    .await
    .unwrap();
    // 4 columns: 16,383 rows per statement, so 50,000 rows are four statements.
    scenario(&mut db, 50_000).await;
}
