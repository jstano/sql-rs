//! `SqlType` and the `FromRow` / `IntoParams` attributes. SQLite needs no Docker; the
//! PostgreSQL enum test is skipped unless `RUN_DOCKER_TESTS` is set.
#![cfg(feature = "sqlite")]

use sql_rs::sqlite::SqliteConnection;
use sql_rs::{ColumnPlan, Error, Executor, FromRow, IntoParams, NullKind, Row, SqlType, Value};
use std::sync::Arc;
use testcontainers::runners::AsyncRunner;

#[derive(Debug, Clone, Copy, PartialEq, SqlType)]
struct UserId(i64);

#[derive(Debug, Clone, PartialEq, SqlType)]
struct Handle(String);

#[derive(Debug, Clone, Copy, PartialEq, SqlType)]
#[sql(rename_all = "snake_case")]
enum Status {
    InProgress,
    Done,
    #[sql(rename = "WON'T DO")]
    Dropped,
}

#[derive(Debug, Clone, Copy, PartialEq, SqlType)]
enum Plain {
    Alpha,
    Beta,
}

#[derive(Debug, Clone, Copy, PartialEq, SqlType)]
#[sql(rename_all = "SCREAMING_SNAKE_CASE")]
enum Shout {
    FirstThing,
}

#[derive(Debug, Clone, Copy, PartialEq, SqlType)]
#[repr(i32)]
enum Level {
    Low = 1,
    High = 10,
}

#[derive(Debug, Clone, Copy, PartialEq, SqlType)]
#[sql(repr = "i16")]
enum Small {
    A = 3,
    B,
}

async fn db() -> SqliteConnection {
    SqliteConnection::connect(":memory:").await.unwrap()
}

#[tokio::test]
async fn newtype_round_trips_and_binds_typed_null() {
    let mut db = db().await;
    db.update("create table t (id integer, owner integer, handle text)")
        .execute()
        .await
        .unwrap();
    db.update("insert into t values (:id, :owner, :handle)")
        .param("id", UserId(7))
        .param("owner", None::<UserId>)
        .param("handle", Some(Handle("bob".into())))
        .execute()
        .await
        .unwrap();
    let row: (UserId, Option<UserId>, Handle) = db
        .query("select id, owner, handle from t")
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(row, (UserId(7), None, Handle("bob".into())));
    assert_eq!(Value::from(None::<UserId>), Value::TypedNull(NullKind::I64));
    assert_eq!(
        Value::from(None::<Handle>),
        Value::TypedNull(NullKind::Text)
    );
    assert_eq!(Value::from(UserId(3)), Value::I64(3));
}

#[tokio::test]
async fn newtype_errors_name_the_type() {
    let mut db = db().await;
    let err = db
        .query_scalar::<UserId>("select 'x'")
        .fetch_one()
        .await
        .unwrap_err();
    assert_eq!(err.to_string(), "cannot convert column #0 (Text) to UserId");
}

#[tokio::test]
async fn text_enum_uses_rename_and_rename_all() {
    let mut db = db().await;
    db.update("create table t (s text, p text, c text)")
        .execute()
        .await
        .unwrap();
    db.update("insert into t values (:s, :p, :c)")
        .param("s", Status::InProgress)
        .param("p", Plain::Beta)
        .param("c", Shout::FirstThing)
        .execute()
        .await
        .unwrap();
    let (s, p, c): (String, String, String) =
        db.query("select s, p, c from t").fetch_one().await.unwrap();
    assert_eq!(
        (s.as_str(), p.as_str(), c.as_str()),
        ("in_progress", "Beta", "FIRST_THING")
    );
    let back: (Status, Plain, Shout) = db.query("select s, p, c from t").fetch_one().await.unwrap();
    assert_eq!(back, (Status::InProgress, Plain::Beta, Shout::FirstThing));
    assert_eq!(Value::from(Status::Dropped), Value::Text("WON'T DO".into()));
    assert_eq!(
        Status::try_from(Value::Text("WON'T DO".into())).unwrap(),
        Status::Dropped
    );
    assert_eq!(
        Value::from(None::<Status>),
        Value::TypedNull(NullKind::Text)
    );
    assert_eq!(
        Status::try_from(Value::Text("done".into())).unwrap(),
        Status::Done
    );
}

#[test]
fn unknown_enum_text_does_not_leak_the_value() {
    let err = Status::try_from(Value::Text("top-secret".into())).unwrap_err();
    let msg = err.to_string();
    assert_eq!(msg, "cannot convert Text to Status");
    assert!(!msg.contains("secret"));
    let err = Plain::try_from(Value::I32(1)).unwrap_err();
    assert_eq!(err.to_string(), "cannot convert I32 to Plain");
    assert!(matches!(
        Status::try_from(Value::Null),
        Err(Error::Conversion { .. })
    ));
}

#[tokio::test]
async fn integer_enums_use_the_discriminant() {
    let mut db = db().await;
    db.update("create table t (l integer, s integer)")
        .execute()
        .await
        .unwrap();
    db.update("insert into t values (:l, :s)")
        .param("l", Level::High)
        .param("s", Small::B)
        .execute()
        .await
        .unwrap();
    let raw: (i64, i64) = db.query("select l, s from t").fetch_one().await.unwrap();
    assert_eq!(raw, (10, 4));
    let back: (Level, Small) = db.query("select l, s from t").fetch_one().await.unwrap();
    assert_eq!(back, (Level::High, Small::B));
    assert_eq!(Value::from(Level::Low), Value::I32(1));
    assert_eq!(Value::from(Small::A), Value::I16(3));
    assert_eq!(Value::from(None::<Level>), Value::TypedNull(NullKind::I32));
    assert_eq!(Value::from(None::<Small>), Value::TypedNull(NullKind::I16));
    // Any integer width that holds a discriminant reads back.
    assert_eq!(Level::try_from(Value::I16(10)).unwrap(), Level::High);
    let err = Level::try_from(Value::I32(5)).unwrap_err();
    assert_eq!(err.to_string(), "cannot convert I64 to Level");
    let err = Level::try_from(Value::Text("x".into())).unwrap_err();
    assert_eq!(err.to_string(), "cannot convert Text to Level");
}

#[derive(Debug, PartialEq, FromRow, IntoParams)]
#[sql(rename_all = "camelCase")]
struct Person {
    user_id: UserId,
    first_name: String,
    #[sql(rename = "LAST")]
    last_name: String,
    #[sql(default)]
    nickname: String,
    #[sql(default)]
    note: Option<String>,
}

#[tokio::test]
async fn rename_all_and_default() {
    let mut db = db().await;
    let rows: Vec<Person> = db
        .query(
            "select 1 as userId, 'Ann' as firstName, 'Lee' as last \
             union all select 2, 'Bob', 'Ray' order by 1",
        )
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].first_name, "Ann");
    assert_eq!(rows[1].last_name, "Ray");
    // Missing columns take Default::default().
    assert_eq!(rows[1].nickname, "");
    assert_eq!(rows[1].note, None);

    // A column that is present but NULL is not missing: `String` cannot read it.
    let err = db
        .query::<Person>("select 1 as userId, 'A' as firstName, 'B' as last, null as nickname")
        .fetch_one()
        .await
        .unwrap_err();
    assert_eq!(
        err.to_string(),
        "cannot convert column \"nickname\" (Null) to String"
    );

    // IntoParams uses the same names.
    let p = Person {
        user_id: UserId(1),
        first_name: "Ann".into(),
        last_name: "Lee".into(),
        nickname: String::new(),
        note: None,
    }
    .into_params();
    assert_eq!(p.get("userId"), Some(&Value::I64(1)));
    assert_eq!(p.get("firstName"), Some(&Value::Text("Ann".into())));
    assert_eq!(p.get("LAST"), Some(&Value::Text("Lee".into())));
}

#[derive(Debug, PartialEq, FromRow, IntoParams)]
struct Address {
    city: String,
    zip: String,
}

#[derive(Debug, PartialEq, FromRow, IntoParams)]
struct Customer {
    id: i64,
    #[sql(flatten)]
    address: Address,
    name: String,
}

#[tokio::test]
async fn flatten_reads_nested_columns_and_survives_column_changes() {
    let mut db = db().await;
    let rows: Vec<Customer> = db
        .query(
            "select 1 as id, 'Oslo' as city, '0150' as zip, 'Ann' as name \
             union all select 2, 'Rome', '00100', 'Bob' order by 1",
        )
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(
        rows[1].address,
        Address {
            city: "Rome".into(),
            zip: "00100".into()
        }
    );
    assert_eq!(rows[1].name, "Bob");

    // A different column order in a second query.
    let rows: Vec<Customer> = db
        .query("select 'Ann' as name, '0150' as zip, 3 as id, 'Oslo' as city")
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(rows[0].id, 3);
    assert_eq!(rows[0].address.city, "Oslo");
    assert_eq!(rows[0].address.zip, "0150");

    // Missing nested column is reported by name.
    let err = db
        .query::<Customer>("select 1 as id, 'x' as city, 'n' as name")
        .fetch_one()
        .await
        .unwrap_err();
    assert!(
        matches!(err, Error::NoSuchColumn(ref n) if n == "zip"),
        "{err}"
    );

    let p = Customer {
        id: 1,
        address: Address {
            city: "Oslo".into(),
            zip: "1".into(),
        },
        name: "Ann".into(),
    }
    .into_params();
    assert_eq!(p.get("city"), Some(&Value::Text("Oslo".into())));
    assert_eq!(p.get("id"), Some(&Value::I64(1)));
}

#[test]
fn flatten_plan_follows_the_row_columns() {
    let cols = |names: &[&str]| -> Arc<[String]> { names.iter().map(|s| s.to_string()).collect() };
    let row = |c: &Arc<[String]>, v: Vec<Value>| Row::new(Arc::clone(c), v);
    let text = |s: &str| Value::Text(s.into());

    let first = cols(&["id", "city", "zip", "name"]);
    let second = cols(&["zip", "name", "city", "id"]);
    let mut plan = ColumnPlan::new();

    let c = Customer::from_row_planned(
        &mut row(
            &first,
            vec![Value::I64(1), text("Oslo"), text("0150"), text("Ann")],
        ),
        &mut plan,
    )
    .unwrap();
    assert_eq!(
        (c.id, c.address.city.as_str(), c.address.zip.as_str()),
        (1, "Oslo", "0150")
    );
    // Same Arc: nothing is rebuilt, neither the parent nor the nested plan.
    Customer::from_row_planned(
        &mut row(
            &first,
            vec![Value::I64(2), text("Rome"), text("001"), text("Bob")],
        ),
        &mut plan,
    )
    .unwrap();
    assert_eq!((plan.builds(), plan.child(0).builds()), (1, 1));

    // A new column list (new Arc) re-resolves both levels.
    let c = Customer::from_row_planned(
        &mut row(
            &second,
            vec![text("9"), text("Cy"), text("Nice"), Value::I64(3)],
        ),
        &mut plan,
    )
    .unwrap();
    assert_eq!(
        (
            c.id,
            c.address.city.as_str(),
            c.address.zip.as_str(),
            c.name.as_str()
        ),
        (3, "Nice", "9", "Cy")
    );
    assert_eq!((plan.builds(), plan.child(0).builds()), (2, 2));
}

#[derive(Debug, PartialEq, FromRow)]
struct Aged {
    name: String,
    #[sql(try_from = "i64")]
    age: u8,
    #[sql(try_from = "i64", default)]
    shoe: u8,
}

#[tokio::test]
async fn try_from_converts_and_names_the_column_on_error() {
    let mut db = db().await;
    let a: Aged = db
        .query("select 'Ann' as name, 41 as age")
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(
        a,
        Aged {
            name: "Ann".into(),
            age: 41,
            shoe: 0
        }
    );
    let a: Aged = db
        .query("select 'Ann' as name, 41 as age, 44 as shoe")
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(a.shoe, 44);

    let err = db
        .query::<Aged>("select 'Ann' as name, 300 as age")
        .fetch_one()
        .await
        .unwrap_err();
    assert_eq!(err.to_string(), "cannot convert column \"age\" (i64) to u8");
    // The raw read still fails like any other column.
    let err = db
        .query::<Aged>("select 'Ann' as name, 'x' as age")
        .fetch_one()
        .await
        .unwrap_err();
    assert_eq!(
        err.to_string(),
        "cannot convert column \"age\" (Text) to i64"
    );
}

// ---- PostgreSQL enum type ----

#[derive(Debug, Clone, Copy, PartialEq, SqlType)]
#[sql(rename_all = "lowercase")]
enum Mood {
    Happy,
    Sad,
}

#[tokio::test]
async fn postgres_native_enum_binds_and_reads_through_the_derive() {
    use sql_rs::postgres::PostgresConnection;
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
    db.update("create type mood as enum ('happy', 'sad')")
        .execute()
        .await
        .unwrap();
    db.update("create table person (id int primary key, mood mood, uid bigint)")
        .execute()
        .await
        .unwrap();
    db.update("insert into person values (1, :m, :u), (2, :n, :v)")
        .param("m", Mood::Sad)
        .param("u", UserId(5))
        .param("n", None::<Mood>)
        .param("v", None::<UserId>)
        .execute()
        .await
        .unwrap();
    let rows: Vec<(i32, Option<Mood>, Option<UserId>)> = db
        .query("select id, mood, uid from person order by id")
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(
        rows,
        vec![(1, Some(Mood::Sad), Some(UserId(5))), (2, None, None)]
    );
}
