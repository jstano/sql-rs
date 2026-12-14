//! `AnyConnection` / `AnyPool` chosen by URL. SQLite always runs; PostgreSQL needs Docker
//! and `RUN_DOCKER_TESTS`; the SQL Server test is `#[ignore]`d like the other ones.

use sql_rs::{AnyConnection, AnyManager, AnyPool, BooleanMode, Dialect, Error, Executor, Pool};
use testcontainers::runners::AsyncRunner;

async fn scenario(db: &mut impl Executor) {
    db.update("drop table if exists any_item")
        .execute()
        .await
        .unwrap();
    db.update("create table any_item (id bigint primary key, name varchar(50) not null, active smallint not null)")
        .execute()
        .await
        .unwrap();
    for (id, name) in [(1_i64, "one"), (2, "two")] {
        let n = db
            .update("insert into any_item (id, name, active) values (:id, :name, 1)")
            .param("id", id)
            .param("name", name)
            .execute()
            .await
            .unwrap();
        assert_eq!(n, 1);
    }
    let rows: Vec<(i64, String)> = db
        .query("select id, name from any_item where id in (:ids) order by id")
        .param("ids", vec![1_i64, 2])
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(rows, vec![(1, "one".to_string()), (2, "two".to_string())]);

    // Rolled back on drop.
    {
        let mut tx = db.begin().await.unwrap();
        tx.update("insert into any_item (id, name, active) values (3, 'three', 1)")
            .execute()
            .await
            .unwrap();
    }
    // Committed, with a savepoint rolled back inside.
    let mut tx = db.begin().await.unwrap();
    tx.update("insert into any_item (id, name, active) values (4, 'four', 1)")
        .execute()
        .await
        .unwrap();
    {
        let mut inner = tx.begin().await.unwrap();
        inner
            .update("insert into any_item (id, name, active) values (5, 'five', 1)")
            .execute()
            .await
            .unwrap();
        inner.rollback().await.unwrap();
    }
    tx.commit().await.unwrap();

    let ids: Vec<i64> = db
        .query_scalar("select id from any_item order by id")
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(ids, vec![1, 2, 4]);
}

#[tokio::test]
async fn sqlite_connection_from_url() {
    let mut db = AnyConnection::connect("sqlite::memory:").await.unwrap();
    assert_eq!(db.dialect(), Dialect::Sqlite);
    scenario(&mut db).await;

    let db = AnyConnection::connect("sqlite::memory:")
        .await
        .unwrap()
        .with_boolean_mode(BooleanMode::YN);
    assert_eq!(db.boolean_mode(), BooleanMode::YN);
}

#[tokio::test]
async fn sqlite_pool_from_url() {
    let path = std::env::temp_dir().join(format!("sql-rs-any-{}.db", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let url = format!("sqlite://{}", path.display());

    let manager = AnyManager::from_url(&url)
        .unwrap()
        .with_boolean_mode(BooleanMode::YN);
    let pool: AnyPool = Pool::builder(manager).max_size(1).build().unwrap();
    {
        let mut conn = pool.get().await.unwrap();
        assert_eq!(conn.boolean_mode(), BooleanMode::YN);
        scenario(&mut *conn).await;
    }
    // The same slot again: a leaked transaction must not survive the return.
    {
        let mut conn = pool.get().await.unwrap();
        let _tx = conn.begin().await.unwrap();
    }
    let mut conn = pool.get().await.unwrap();
    let n: i64 = conn
        .query_scalar("select count(*) from any_item")
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(n, 3);
    drop(conn);
    pool.close();
    let _ = std::fs::remove_file(&path);
}

#[tokio::test]
async fn bad_urls_are_reported() {
    for url in ["mysql://h/db", "no-scheme", "sqlite:"] {
        let err = AnyConnection::connect(url).await.err().unwrap();
        assert!(matches!(err, Error::InvalidUrl(_)), "{url}: {err}");
    }
    assert!(AnyManager::from_url("sqlite::memory:").is_ok());
}

#[tokio::test]
async fn postgres_from_url() {
    if std::env::var("RUN_DOCKER_TESTS").is_err() {
        eprintln!("skipping: set RUN_DOCKER_TESTS=1 to run");
        return;
    }
    let container = testcontainers_modules::postgres::Postgres::default()
        .start()
        .await
        .expect("postgres container should start");
    let port = container.get_host_port_ipv4(5432).await.unwrap();
    let url = format!("postgres://postgres:postgres@localhost:{port}/postgres");

    let mut db = AnyConnection::connect(&url).await.unwrap();
    assert_eq!(db.dialect(), Dialect::Postgres);
    scenario(&mut db).await;
    drop(db);

    let pool: AnyPool = Pool::builder(AnyManager::from_url(&url).unwrap())
        .max_size(2)
        .build()
        .unwrap();
    let mut conn = pool.get().await.unwrap();
    scenario(&mut *conn).await;
}

#[tokio::test]
#[ignore = "needs the amd64-only SQL Server image; see AGENTS.md"]
async fn sqlserver_from_url() {
    if std::env::var("RUN_DOCKER_TESTS").is_err() {
        eprintln!("skipping: set RUN_DOCKER_TESTS=1 to run");
        return;
    }
    let container = testcontainers_modules::mssql_server::MssqlServer::default()
        .with_accept_eula()
        .start()
        .await
        .expect("sql server container should start");
    let port = container.get_host_port_ipv4(1433).await.unwrap();
    let url = format!(
        "sqlserver://sa:yourStrong%28%21%29Password@localhost:{port}/master?TrustServerCertificate=true"
    );
    let mut db = AnyConnection::connect(&url).await.unwrap();
    assert_eq!(db.dialect(), Dialect::SqlServer);
    let one: i32 = db.query_scalar("select 1").fetch_one().await.unwrap();
    assert_eq!(one, 1);
}
