//! Round trips of the integer, `datetimeoffset`, `time` crate and JSON types through every
//! backend. SQLite always runs; PostgreSQL needs `RUN_DOCKER_TESTS`; SQL Server is
//! `#[ignore]`d (amd64-only image, see AGENTS.md) and also needs `RUN_DOCKER_TESTS`.

use sql_rs::chrono::{DateTime, FixedOffset, NaiveDate, NaiveDateTime, NaiveTime};
use sql_rs::{Dialect, Error, Executor, Json, Value, serde_json};
use testcontainers::runners::AsyncRunner;
use time::macros::{date, datetime, time};
use time::{Date, OffsetDateTime, PrimitiveDateTime, Time};

async fn get<T>(db: &mut impl Executor, column: &str, id: i32) -> T
where
    T: TryFrom<Value, Error = Error> + Send + 'static,
{
    db.query_scalar::<T>(format!("select {column} from ct where id = :id"))
        .param("id", id)
        .fetch_one()
        .await
        .unwrap_or_else(|e| panic!("reading {column}: {e}"))
}

#[derive(Debug, PartialEq, serde::Serialize, serde::Deserialize)]
struct Doc {
    name: String,
    tags: Vec<i32>,
}

async fn scenario(db: &mut impl Executor) {
    let dialect = db.dialect();
    let (ts, ts_naive, big, doc) = match dialect {
        Dialect::Postgres => ("timestamptz", "timestamp", "numeric(20,0)", "jsonb"),
        Dialect::SqlServer => (
            "datetimeoffset",
            "datetime2",
            "numeric(20,0)",
            "nvarchar(max)",
        ),
        _ => ("text", "text", "", "text"),
    };
    let big_column = format!("big {big}");
    db.batch(&format!(
        "create table ct (id int primary key, small smallint, n bigint, {big_column}, \
         ts {ts}, tn {ts_naive}, d date, t time, doc {doc})"
    ))
    .await
    .unwrap();

    let at = DateTime::parse_from_rfc3339("2026-01-02T03:04:05.123456+02:00").unwrap();
    let json = serde_json::json!({"a": [1, 2, {"b": null}], "c": "x"});
    let typed = Doc {
        name: "n".into(),
        tags: vec![1, 2, 3],
    };
    let od = datetime!(2026-01-02 03:04:05.123_456 +05:30);

    // Row 1: every new type with a value.
    db.update("insert into ct values (:id, :small, :n, :big, :ts, :tn, :d, :t, :doc)")
        .param("id", 1)
        .param("small", i16::from(200_u8)) // a u8 is bound as an i16
        .param("n", 65_535_u16)
        .param("big", u64::MAX)
        .param("ts", at)
        .param("tn", datetime!(2026-01-02 03:04:05.123_456))
        .param("d", date!(2026 - 01 - 02))
        .param("t", time!(03:04:05.123_456))
        .param("doc", json.clone())
        .execute()
        .await
        .unwrap();

    assert_eq!(get::<u8>(db, "small", 1).await, 200);
    assert_eq!(get::<i16>(db, "small", 1).await, 200);
    assert!(
        db.query_scalar::<i8>("select small from ct")
            .fetch_one()
            .await
            .is_err()
    );
    assert_eq!(get::<u16>(db, "n", 1).await, 65_535);
    assert_eq!(get::<usize>(db, "n", 1).await, 65_535);
    assert_eq!(get::<u64>(db, "big", 1).await, u64::MAX);
    let read_at = get::<DateTime<FixedOffset>>(db, "ts", 1).await;
    assert_eq!(read_at, at, "same instant");
    match dialect {
        // PostgreSQL stores the instant only; SQL Server and SQLite keep the offset.
        Dialect::Postgres => assert_eq!(read_at.offset().local_minus_utc(), 0),
        _ => assert_eq!(read_at.offset().local_minus_utc(), 7200),
    }
    assert_eq!(
        get::<DateTime<sql_rs::chrono::Utc>>(db, "ts", 1).await,
        at.to_utc()
    );
    assert_eq!(
        get::<OffsetDateTime>(db, "ts", 1).await,
        datetime!(2026-01-02 03:04:05.123_456 +02:00)
    );
    assert_eq!(
        get::<PrimitiveDateTime>(db, "tn", 1).await,
        datetime!(2026-01-02 03:04:05.123_456)
    );
    assert_eq!(
        get::<NaiveDateTime>(db, "tn", 1).await,
        NaiveDate::from_ymd_opt(2026, 1, 2)
            .unwrap()
            .and_hms_micro_opt(3, 4, 5, 123_456)
            .unwrap()
    );
    assert_eq!(get::<Date>(db, "d", 1).await, date!(2026 - 01 - 02));
    assert_eq!(get::<Time>(db, "t", 1).await, time!(03:04:05.123_456));
    assert_eq!(
        get::<NaiveTime>(db, "t", 1).await,
        NaiveTime::from_hms_micro_opt(3, 4, 5, 123_456).unwrap()
    );
    // JSON: parsed, typed and (a JSON column read as text) still readable as a String.
    assert_eq!(get::<serde_json::Value>(db, "doc", 1).await, json);
    let text: String = get(db, "doc", 1).await;
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&text).unwrap(),
        json
    );

    // A typed document, and a timestamp with a `time` offset.
    db.update("insert into ct (id, doc, ts) values (:id, :doc, :ts)")
        .param("id", 3)
        .param("doc", Json(&typed).to_value().unwrap())
        .param("ts", od)
        .execute()
        .await
        .unwrap();
    let Json(back): Json<Doc> = get(db, "doc", 3).await;
    assert_eq!(back, typed);
    assert_eq!(
        get::<OffsetDateTime>(db, "ts", 3).await.unix_timestamp(),
        od.unix_timestamp()
    );
    if dialect != Dialect::Postgres {
        assert_eq!(get::<OffsetDateTime>(db, "ts", 3).await, od);
    }

    // PostgreSQL also binds an offset timestamp to `timestamp`, as UTC.
    if dialect == Dialect::Postgres {
        db.update("update ct set tn = :v where id = 3")
            .param("v", at)
            .execute()
            .await
            .unwrap();
        assert_eq!(get::<NaiveDateTime>(db, "tn", 3).await, at.naive_utc());
    }

    // Row 2: typed NULLs for every new type.
    db.update("insert into ct values (:id, :small, :n, :big, :ts, :tn, :d, :t, :doc)")
        .param("id", 2)
        .param("small", None::<i8>)
        .param("n", None::<u64>)
        .param("big", None::<usize>)
        .param("ts", None::<DateTime<FixedOffset>>)
        .param("tn", None::<PrimitiveDateTime>)
        .param("d", None::<Date>)
        .param("t", None::<Time>)
        .param("doc", None::<serde_json::Value>)
        .execute()
        .await
        .unwrap();
    assert_eq!(get::<Option<u8>>(db, "small", 2).await, None);
    assert_eq!(get::<Option<u16>>(db, "n", 2).await, None);
    assert_eq!(get::<Option<u64>>(db, "big", 2).await, None);
    assert_eq!(
        get::<Option<DateTime<FixedOffset>>>(db, "ts", 2).await,
        None
    );
    assert_eq!(get::<Option<OffsetDateTime>>(db, "ts", 2).await, None);
    assert_eq!(get::<Option<PrimitiveDateTime>>(db, "tn", 2).await, None);
    assert_eq!(get::<Option<Date>>(db, "d", 2).await, None);
    assert_eq!(get::<Option<Time>>(db, "t", 2).await, None);
    assert_eq!(get::<Option<serde_json::Value>>(db, "doc", 2).await, None);
    assert_eq!(
        get::<Option<Json<Doc>>>(db, "doc", 2).await.map(|j| j.0),
        None
    );
    // A column that fits is a range error, not a wrap-around.
    db.update("update ct set small = -5 where id = 2")
        .execute()
        .await
        .unwrap();
    assert_eq!(get::<i8>(db, "small", 2).await, -5);
    assert!(
        db.query_scalar::<u8>("select small from ct where id = 2")
            .fetch_one()
            .await
            .is_err()
    );
}

/// A big unsigned number into a `bigint` column is an error, not a silent wrap.
async fn too_big_for_bigint(db: &mut impl Executor) {
    db.batch("create table cb (n bigint)").await.unwrap();
    let r = db
        .update("insert into cb values (:n)")
        .param("n", u64::MAX)
        .execute()
        .await;
    assert!(r.is_err(), "u64::MAX does not fit a bigint");
    db.update("insert into cb values (:n)")
        .param("n", i64::MAX as u64)
        .execute()
        .await
        .unwrap();
    let n: u64 = db
        .query_scalar("select n from cb")
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(n, i64::MAX as u64);
}

#[tokio::test]
async fn sqlite() {
    use sql_rs::sqlite::SqliteConnection;
    let mut db = SqliteConnection::connect(":memory:").await.unwrap();
    scenario(&mut db).await;
}

#[tokio::test]
async fn postgres() {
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
    let mut db = sql_rs::postgres::PostgresConnection::connect(&url)
        .await
        .unwrap();
    scenario(&mut db).await;
    too_big_for_bigint(&mut db).await;
}

#[tokio::test]
#[ignore]
async fn sqlserver() {
    if std::env::var("RUN_DOCKER_TESTS").is_err() {
        eprintln!("skipping sqlserver: set RUN_DOCKER_TESTS=1 to run");
        return;
    }
    let container = testcontainers_modules::mssql_server::MssqlServer::default()
        .with_accept_eula()
        .start()
        .await
        .expect("mssql container should start");
    let port = container.get_host_port_ipv4(1433).await.unwrap();
    let url = format!(
        "Server=localhost,{port};Database=master;User Id=sa;Password=yourStrong(!)Password;TrustServerCertificate=true;"
    );
    let mut db = sql_rs::sqlserver::SqlServerConnection::connect(&url)
        .await
        .unwrap();
    scenario(&mut db).await;
    too_big_for_bigint(&mut db).await;
}
