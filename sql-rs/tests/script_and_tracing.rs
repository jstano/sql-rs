//! `execute_script` and statement logging, checked against SQLite (no Docker needed).
#![cfg(feature = "sqlite")]

use sql_rs::sqlite::SqliteConnection;
use sql_rs::{Executor, set_slow_statement_threshold, slow_statement_threshold};
use std::sync::{Mutex, Once};
use std::thread::ThreadId;
use std::time::Duration;
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Level, Metadata, Subscriber};

const SCRIPT: &str = "
    create table item (id integer primary key, name text);
    insert into item (name) values ('a');
    insert into item (name) values ('b'); -- a comment; with a semicolon
    update item set name = 'c' where name = 'b';
";

async fn count(db: &mut impl Executor) -> i64 {
    db.query_scalar::<i64>("select count(*) from item")
        .fetch_one()
        .await
        .unwrap()
}

#[tokio::test]
async fn script_runs_several_statements() {
    let mut db = SqliteConnection::connect(":memory:").await.unwrap();
    db.execute_script(SCRIPT).await.unwrap();
    let names: Vec<String> = db
        .query_scalar("select name from item order by id")
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(names, ["a", "c"]);
    // A failing statement stops the script and reports the error.
    assert!(db.execute_script("select 1; not sql;").await.is_err());
}

#[tokio::test]
async fn script_inside_a_transaction_rolls_back_with_it() {
    let mut db = SqliteConnection::connect(":memory:").await.unwrap();
    db.execute_script("create table item (id integer primary key, name text)")
        .await
        .unwrap();
    let mut tx = db.begin().await.unwrap();
    tx.execute_script("insert into item (name) values ('a'); insert into item (name) values ('b')")
        .await
        .unwrap();
    assert_eq!(count(&mut tx).await, 2);
    tx.rollback().await.unwrap();
    assert_eq!(count(&mut db).await, 0);

    let mut tx = db.begin().await.unwrap();
    tx.execute_script("insert into item (name) values ('a')")
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(count(&mut db).await, 1);
}

#[tokio::test]
async fn script_flushes_a_dropped_transaction_first() {
    let mut db = SqliteConnection::connect(":memory:").await.unwrap();
    db.execute_script("create table item (id integer primary key, name text)")
        .await
        .unwrap();
    {
        let mut tx = db.begin().await.unwrap();
        tx.update("insert into item (name) values ('lost')")
            .execute()
            .await
            .unwrap();
    } // dropped: the rollback is pending
    // If the script ran before the rollback, its work would be rolled back with it.
    db.execute_script("insert into item (name) values ('kept')")
        .await
        .unwrap();
    let names: Vec<String> = db
        .query_scalar("select name from item")
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(names, ["kept"]);
}

#[derive(Debug, Clone)]
struct Captured {
    level: Level,
    target: String,
    fields: Vec<(String, String)>,
}

impl Captured {
    fn field(&self, name: &str) -> Option<&str> {
        self.fields
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }
}

// A global subscriber, because a thread-local one races with the other tests in this file
// registering the same callsites first. Events are keyed by thread; `#[tokio::test]` runs
// each test on one thread.
static EVENTS: Mutex<Vec<(ThreadId, Captured)>> = Mutex::new(Vec::new());

fn install() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| tracing::subscriber::set_global_default(Collector).unwrap());
}

struct Collector;

struct Fields(Vec<(String, String)>);

impl Visit for Fields {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.0
            .push((field.name().to_string(), format!("{value:?}")));
    }
    fn record_str(&mut self, field: &Field, value: &str) {
        self.0.push((field.name().to_string(), value.to_string()));
    }
}

impl Subscriber for Collector {
    fn enabled(&self, _: &Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _: &Attributes<'_>) -> Id {
        Id::from_u64(1)
    }
    fn record(&self, _: &Id, _: &Record<'_>) {}
    fn record_follows_from(&self, _: &Id, _: &Id) {}
    fn event(&self, event: &Event<'_>) {
        let mut fields = Fields(Vec::new());
        event.record(&mut fields);
        EVENTS.lock().unwrap().push((
            std::thread::current().id(),
            Captured {
                level: *event.metadata().level(),
                target: event.metadata().target().to_string(),
                fields: fields.0,
            },
        ));
    }
    fn enter(&self, _: &Id) {}
    fn exit(&self, _: &Id) {}
}

fn all_events() -> Vec<Captured> {
    let me = std::thread::current().id();
    let events = EVENTS.lock().unwrap();
    events
        .iter()
        .filter(|(thread, _)| *thread == me)
        .map(|(_, e)| e.clone())
        .collect()
}

fn sql_events() -> Vec<Captured> {
    all_events()
        .into_iter()
        .filter(|e| e.target == "sql_rs")
        .collect()
}

fn clear_events() {
    let me = std::thread::current().id();
    EVENTS.lock().unwrap().retain(|(thread, _)| *thread != me);
}

// One test, because the slow-statement threshold is process-wide.
#[tokio::test]
async fn statements_are_logged_without_parameter_values() {
    assert_eq!(slow_statement_threshold(), Some(Duration::from_secs(1)));
    install();

    let mut db = SqliteConnection::connect(":memory:").await.unwrap();
    db.execute_script("create table item (id integer primary key, name text)")
        .await
        .unwrap();
    db.update("insert into item (name) values (:name)")
        .param("name", "top-secret-value")
        .execute()
        .await
        .unwrap();
    let rows: Vec<String> = db
        .query_scalar("select name from item where name = :name")
        .param("name", "top-secret-value")
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    let tx = db.begin().await.unwrap();
    tx.commit().await.unwrap();
    assert!(
        db.update("insert into nope values (:a)")
            .param("a", "top-secret-value")
            .execute()
            .await
            .is_err()
    );

    let logged = sql_events();
    assert!(logged.iter().all(|e| e.level == Level::DEBUG));
    let by_kind = |kind: &str| -> Vec<&Captured> {
        logged
            .iter()
            .filter(|e| e.field("kind") == Some(kind))
            .collect()
    };

    let script = &by_kind("script")[0];
    assert!(script.field("sql").unwrap().contains("create table item"));

    let update = &by_kind("update")[0];
    assert_eq!(
        update.field("sql"),
        Some("insert into item (name) values (?1)")
    );
    assert_eq!(update.field("params"), Some("1"));
    assert_eq!(update.field("rows"), Some("1"));
    assert!(update.field("elapsed_ms").is_some());

    let query = &by_kind("query")[0];
    assert_eq!(query.field("rows"), Some("1"));
    assert_eq!(query.field("params"), Some("1"));

    assert_eq!(by_kind("begin").len(), 1);
    assert_eq!(by_kind("commit").len(), 1);

    let failed = by_kind("update")[1];
    assert!(failed.field("error").is_some());

    // Values are never logged, not even in a failure.
    assert!(
        all_events()
            .iter()
            .all(|e| e.fields.iter().all(|(_, v)| !v.contains("top-secret")))
    );

    // A zero threshold turns every statement into a warning.
    clear_events();
    set_slow_statement_threshold(Some(Duration::ZERO));
    assert_eq!(slow_statement_threshold(), Some(Duration::ZERO));
    db.update("insert into item (name) values (:name)")
        .param("name", "top-secret-value")
        .execute()
        .await
        .unwrap();
    let logged = sql_events();
    assert_eq!(logged.len(), 1);
    assert_eq!(logged[0].level, Level::WARN);
    assert_eq!(logged[0].field("message"), Some("slow statement"));

    // Slow warnings can be switched off.
    clear_events();
    set_slow_statement_threshold(None);
    assert_eq!(slow_statement_threshold(), None);
    db.update("delete from item").execute().await.unwrap();
    assert_eq!(sql_events()[0].level, Level::DEBUG);

    // A stream that is dropped early is still logged.
    clear_events();
    {
        use futures_util::StreamExt;
        let stream = db
            .query_scalar::<i64>("select 1 union all select 2")
            .fetch();
        futures_util::pin_mut!(stream);
        stream.next().await.unwrap().unwrap();
    }
    let logged = sql_events();
    assert_eq!(logged.len(), 1);
    assert_eq!(logged[0].field("rows"), Some("1"));
    assert!(logged[0].field("message").unwrap().contains("dropped"));

    set_slow_statement_threshold(Some(Duration::from_secs(1)));
}
