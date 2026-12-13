//! PostgreSQL regression tests. Skipped unless `RUN_DOCKER_TESTS` is set.

use sql_rs::Executor;
use sql_rs::postgres::{PostgresConnection, PostgresManager, PostgresPool};
use testcontainers::runners::AsyncRunner;

async fn start() -> Option<(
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

async fn count(db: &mut impl Executor, table: &str) -> i64 {
    db.query_scalar(format!("select count(*) from {table}"))
        .fetch_one()
        .await
        .unwrap()
}

#[tokio::test]
async fn commit_of_an_aborted_transaction_fails() {
    let Some((_c, url)) = start().await else {
        return;
    };
    let mut db = PostgresConnection::connect(&url).await.unwrap();
    db.update("create table t (id int primary key)")
        .execute()
        .await
        .unwrap();

    let mut tx = db.begin().await.unwrap();
    tx.update("insert into t values (1)")
        .execute()
        .await
        .unwrap();
    // Swallow an error: the transaction is now aborted.
    assert!(
        tx.update("insert into t values (1)")
            .execute()
            .await
            .is_err()
    );
    let err = tx.commit().await.expect_err("commit must fail");
    assert!(
        err.to_string().contains("aborted") || format!("{err:?}").contains("aborted"),
        "{err:?}"
    );

    // The connection recovers and nothing was committed.
    assert_eq!(count(&mut db, "t").await, 0);
    let tx = db.begin().await.unwrap();
    tx.commit().await.unwrap();

    // A healthy transaction still commits.
    let mut tx = db.begin().await.unwrap();
    tx.update("insert into t values (2)")
        .execute()
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(count(&mut db, "t").await, 1);
}

#[tokio::test]
async fn enum_domain_and_json_round_trip() {
    let Some((_c, url)) = start().await else {
        return;
    };
    let mut db = PostgresConnection::connect(&url).await.unwrap();
    for sql in [
        "create type mood as enum ('sad', 'ok')",
        "create domain name_d as text",
        "create domain pos as int check (value > 0)",
        "create table r (m mood, d name_d, p pos, j json, b jsonb, n name_d)",
    ] {
        db.update(sql).execute().await.unwrap();
    }
    db.update("insert into r values (:m, :d, :p, :j, :b, null)")
        .param("m", "ok")
        .param("d", "dom")
        .param("p", 5_i32)
        .param("j", r#"{"a": 1}"#)
        .param("b", r#"{"a":1}"#)
        .execute()
        .await
        .unwrap();

    let row: (String, String, i32, String, String, Option<String>) = db
        .query("select m, d, p, j, b, n from r")
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(
        row,
        (
            "ok".into(),
            "dom".into(),
            5,
            r#"{"a": 1}"#.into(),
            r#"{"a": 1}"#.into(), // jsonb normalises its text
            None
        )
    );
}

#[tokio::test]
async fn pool_discards_a_dead_connection() {
    let Some((_c, url)) = start().await else {
        return;
    };
    let pool: PostgresPool = PostgresPool::builder(PostgresManager::new(&url))
        .max_size(1)
        .build()
        .unwrap();
    let mut killer = PostgresConnection::connect(&url).await.unwrap();

    let pid: i32 = {
        let mut c = pool.get().await.unwrap();
        c.query_scalar("select pg_backend_pid()")
            .fetch_one()
            .await
            .unwrap()
    };
    killer
        .query_scalar::<bool>("select pg_terminate_backend(:p)")
        .param("p", pid)
        .fetch_one()
        .await
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;

    let mut c = pool.get().await.unwrap();
    let one: i32 = c.query_scalar("select 1").fetch_one().await.unwrap();
    assert_eq!(one, 1);
}
