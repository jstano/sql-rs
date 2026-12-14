//! PostgreSQL prepared statement cache tests. Skipped unless `RUN_DOCKER_TESTS` is set.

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

/// How many server-side prepared statements of this session have exactly this text.
async fn prepared(db: &mut impl Executor, sql: &str) -> i64 {
    db.query_scalar("select count(*) from pg_prepared_statements where statement = :s")
        .param("s", sql)
        .fetch_one()
        .await
        .unwrap()
}

async fn one(db: &mut impl Executor, sql: &str) -> i32 {
    db.query_scalar(sql).fetch_one().await.unwrap()
}

#[tokio::test]
async fn a_repeated_statement_is_prepared_once() {
    let Some((_c, url)) = start().await else {
        return;
    };
    let mut db = PostgresConnection::connect(&url).await.unwrap();
    let sql = "select 41 + 1";
    for _ in 0..5 {
        assert_eq!(one(&mut db, sql).await, 42);
    }
    assert_eq!(prepared(&mut db, sql).await, 1);

    // `run` shares the cache too.
    db.update("create table t (id int)")
        .execute()
        .await
        .unwrap();
    let insert = "insert into t values (1)";
    for _ in 0..3 {
        db.update(insert).execute().await.unwrap();
    }
    assert_eq!(prepared(&mut db, insert).await, 1);
}

#[tokio::test]
async fn capacity_bounds_the_cache_and_zero_disables_it() {
    let Some((_c, url)) = start().await else {
        return;
    };
    let mut db = PostgresConnection::connect(&url)
        .await
        .unwrap()
        .with_statement_cache_capacity(2);
    for sql in ["select 1", "select 2", "select 3"] {
        assert_eq!(one(&mut db, sql).await.to_string(), &sql[7..]);
    }
    let mut kept = 0;
    for sql in ["select 1", "select 2", "select 3"] {
        kept += prepared(&mut db, sql).await;
    }
    // The prepared-statement count query itself also lives in the 2-entry cache.
    assert!(kept <= 2, "kept {kept}");

    let mut db = PostgresConnection::connect(&url)
        .await
        .unwrap()
        .with_statement_cache_capacity(0);
    for _ in 0..3 {
        assert_eq!(one(&mut db, "select 7").await, 7);
    }
    assert_eq!(prepared(&mut db, "select 7").await, 0);
}

#[tokio::test]
async fn a_stale_plan_is_retried_outside_a_transaction() {
    let Some((_c, url)) = start().await else {
        return;
    };
    let mut db = PostgresConnection::connect(&url).await.unwrap();
    db.update("create table t (id int, v int)")
        .execute()
        .await
        .unwrap();
    db.update("insert into t values (1, 5)")
        .execute()
        .await
        .unwrap();

    let select = "select v from t";
    assert_eq!(one(&mut db, select).await, 5);
    db.update("alter table t alter column v type text")
        .execute()
        .await
        .unwrap();
    let v: String = db.query_scalar(select).fetch_one().await.unwrap();
    assert_eq!(v, "5");
    // The refreshed statement is cached again.
    assert_eq!(prepared(&mut db, select).await, 1);
}

#[tokio::test]
async fn a_stale_plan_inside_a_transaction_is_an_error() {
    let Some((_c, url)) = start().await else {
        return;
    };
    let mut db = PostgresConnection::connect(&url).await.unwrap();
    db.update("create table t (id int, v int)")
        .execute()
        .await
        .unwrap();
    let select = "select v from t";
    assert_eq!(
        db.query_scalar::<i32>(select)
            .fetch_all()
            .await
            .unwrap()
            .len(),
        0
    );
    db.update("alter table t alter column v type text")
        .execute()
        .await
        .unwrap();

    let mut tx = db.begin().await.unwrap();
    let result = tx.query_scalar::<String>(select).fetch_all().await;
    assert!(result.is_err(), "stale plan inside a transaction must fail");
    tx.rollback().await.unwrap();

    // The entry was evicted, so the next use prepares afresh.
    let rows: Vec<String> = db.query_scalar(select).fetch_all().await.unwrap();
    assert!(rows.is_empty());
}

#[tokio::test]
async fn the_pool_applies_the_capacity() {
    let Some((_c, url)) = start().await else {
        return;
    };
    let pool = PostgresPool::builder(PostgresManager::new(url).with_statement_cache_capacity(0))
        .max_size(1)
        .build()
        .unwrap();
    let mut conn = pool.get().await.unwrap();
    for _ in 0..3 {
        assert_eq!(one(&mut conn, "select 9").await, 9);
    }
    assert_eq!(prepared(&mut conn, "select 9").await, 0);
}
