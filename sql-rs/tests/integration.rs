//! Runs the same scenario against real PostgreSQL and SQL Server containers.
//! Skipped unless `RUN_DOCKER_TESTS` is set.

use futures_util::TryStreamExt;
use sql_rs::chrono::{DateTime, NaiveDate, NaiveDateTime, NaiveTime, Utc};
use sql_rs::{
    BooleanMode, ConnectionManager, Decimal, Dialect, Error, Executor, FromRow, IntoParams,
    IsolationLevel, Pool, TransactionOptions, Uuid, params,
};
use std::time::Duration;
use testcontainers::runners::AsyncRunner;

fn docker_tests_enabled() -> bool {
    std::env::var("RUN_DOCKER_TESTS").is_ok()
}

#[derive(Debug, PartialEq, FromRow, IntoParams)]
struct Item {
    id: i64,
    #[sql(rename = "name")]
    title: String,
    active: bool,
    amount: Option<Decimal>,
    created: Option<NaiveDate>,
}

fn item(id: i64, title: &str, active: bool) -> Item {
    Item {
        id,
        title: title.into(),
        active,
        amount: None,
        created: None,
    }
}

async fn count(db: &mut impl Executor) -> i64 {
    db.query_scalar("select count(*) from item")
        .fetch_one()
        .await
        .unwrap()
}

async fn scenario(db: &mut impl Executor) {
    let flag_type = match (db.boolean_mode(), db.dialect()) {
        (BooleanMode::Native, Dialect::SqlServer) => "bit",
        (BooleanMode::Native, _) => "boolean",
        _ => "varchar(3)",
    };
    db.update(format!(
        "create table item (id bigint primary key, name varchar(50) not null, \
         active {flag_type} not null, amount numeric(10,2), created date)"
    ))
    .execute()
    .await
    .unwrap();

    // Insert with the params! macro, including a repeated-name-free full row.
    let insert = "insert into item (id, name, active, amount, created) \
                  values (:id, :name, :active, :amount, :created)";
    let n = db
        .update(insert)
        .params(params! {
            "id" => 1_i64,
            "name" => "apple",
            "active" => true,
            "amount" => Decimal::new(1250, 2),
            "created" => NaiveDate::from_ymd_opt(2026, 1, 2).unwrap(),
        })
        .execute()
        .await
        .unwrap();
    assert_eq!(n, 1);

    // Batch insert from derived IntoParams structs.
    let counts = db
        .update(insert)
        .execute_batch([item(2, "banana", false), item(3, "it's :cherry", true)])
        .await
        .unwrap();
    assert_eq!(counts, vec![1, 1]);

    // Derived FromRow, collections, repeated parameter.
    let items = db
        .query::<Item>("select * from item where id in (:ids) or id = :first order by id")
        .param("ids", vec![2_i64, 3])
        .param("first", 1_i64)
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(items.len(), 3);
    assert_eq!(
        items[0],
        Item {
            id: 1,
            title: "apple".into(),
            active: true,
            amount: Some(Decimal::new(1250, 2)),
            created: NaiveDate::from_ymd_opt(2026, 1, 2),
        }
    );
    assert_eq!(items[1], item(2, "banana", false));
    assert_eq!(items[2].title, "it's :cherry");

    // Streaming.
    let ids: Vec<i64> = db
        .query_scalar::<i64>("select id from item order by id")
        .fetch()
        .try_collect()
        .await
        .unwrap();
    assert_eq!(ids, vec![1, 2, 3]);

    // Scalars, optional, one, tuples, closures.
    assert_eq!(count(db).await, 3);
    let missing = db
        .query_scalar::<String>("select name from item where id = :id")
        .param("id", 99_i64)
        .fetch_optional()
        .await
        .unwrap();
    assert_eq!(missing, None);
    assert!(matches!(
        db.query_scalar::<i64>("select id from item")
            .fetch_optional()
            .await,
        Err(Error::TooManyRows)
    ));
    assert!(matches!(
        db.query_scalar::<i64>("select id from item where id = -1")
            .fetch_one()
            .await,
        Err(Error::NoRows)
    ));
    let (id, name): (i64, String) = db
        .query("select id, name from item where id = :id")
        .param("id", 2_i64)
        .fetch_one()
        .await
        .unwrap();
    assert_eq!((id, name.as_str()), (2, "banana"));
    let doubled = db
        .query_map("select id from item order by id", |row| {
            Ok(row.take::<i64>(0)? * 2)
        })
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(doubled, vec![2, 4, 6]);

    // Transactions: explicit rollback, drop rolls back, commit persists.
    let mut tx = db.begin().await.unwrap();
    tx.update("delete from item where id <> 1")
        .execute()
        .await
        .unwrap();
    assert_eq!(count(&mut tx).await, 1);
    tx.rollback().await.unwrap();
    assert_eq!(count(db).await, 3, "rollback");

    {
        let mut tx = db.begin().await.unwrap();
        tx.update("delete from item where id <> 1")
            .execute()
            .await
            .unwrap();
        // dropped without commit
    }
    assert_eq!(
        count(db).await,
        3,
        "drop rolls back (lazily, before the next statement)"
    );

    // Savepoints: an inner rollback keeps the outer work, an inner commit joins it.
    let mut tx = db
        .begin_with(TransactionOptions::new().isolation_level(IsolationLevel::Serializable))
        .await
        .unwrap();
    tx.update("update item set name = :n where id = 1")
        .param("n", "outer")
        .execute()
        .await
        .unwrap();
    {
        let mut inner = tx.begin().await.unwrap();
        inner
            .update("delete from item where id = 3")
            .execute()
            .await
            .unwrap();
        inner.rollback().await.unwrap();
    }
    assert_eq!(
        count(&mut tx).await,
        3,
        "inner rollback undoes only inner work"
    );
    {
        let mut inner = tx.begin().await.unwrap();
        inner
            .update("delete from item where id = 2")
            .execute()
            .await
            .unwrap();
        inner.commit().await.unwrap();
    }
    {
        let mut inner = tx.begin().await.unwrap();
        inner
            .update("delete from item where id = 3")
            .execute()
            .await
            .unwrap();
        // dropped: rolled back to the savepoint before the next statement
    }
    assert_eq!(count(&mut tx).await, 2);
    tx.commit().await.unwrap();

    assert_eq!(count(db).await, 2, "commit persists");
    let name: String = db
        .query_scalar("select name from item where id = 1")
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(name, "outer");

    generated_keys(db).await;
}

async fn generated_keys(db: &mut impl Executor) {
    let id_type = match db.dialect() {
        Dialect::SqlServer => "int identity primary key",
        Dialect::Sqlite => "integer primary key",
        _ => "serial primary key",
    };
    db.update("drop table if exists keyed")
        .execute()
        .await
        .unwrap();
    db.update(format!(
        "create table keyed (id {id_type}, name varchar(20) not null unique)"
    ))
    .execute()
    .await
    .unwrap();

    for (name, expected) in [("a", 1_i64), ("b", 2)] {
        let id: i64 = db
            .update("insert into keyed (name) values (:name) -- trailing")
            .param("name", name)
            // Unquoted, so the case does not have to match.
            .execute_returning_key("ID")
            .await
            .unwrap_or_else(|e| panic!("insert {name}: {e:?}"));
        assert_eq!(id, expected);
    }

    let none = db
        .update("insert into keyed (name) select name from keyed where id = -1")
        .execute_returning_key::<i64>("id")
        .await;
    assert!(matches!(none, Err(Error::NoRows)), "{none:?}");

    let duplicate = db
        .update("insert into keyed (name) values ('a')")
        .execute_returning_key::<i64>("id")
        .await;
    assert!(
        duplicate.as_ref().is_err_and(Error::is_unique_violation),
        "{duplicate:?}"
    );

    let mut tx = db.begin().await.unwrap();
    let several = tx
        .update("insert into keyed (name) select concat(name, '2') from keyed")
        .execute_returning_key::<i64>("id")
        .await;
    assert!(matches!(several, Err(Error::TooManyRows)), "{several:?}");
    tx.rollback().await.unwrap();
}

/// `None::<T>` binds as a typed NULL of every kind and reads back as `None`.
/// PostgreSQL and SQLite only: the column types are not valid on SQL Server.
async fn typed_nulls(db: &mut impl Executor) {
    let types: [&str; 14] = match db.dialect() {
        Dialect::Postgres => [
            "boolean",
            "smallint",
            "integer",
            "bigint",
            "real",
            "double precision",
            "numeric(10,2)",
            "text",
            "bytea",
            "date",
            "time",
            "timestamp",
            "timestamptz",
            "uuid",
        ],
        _ => [
            "integer", "integer", "integer", "integer", "real", "real", "numeric", "text", "blob",
            "text", "text", "text", "text", "text",
        ],
    };
    let columns: Vec<String> = types
        .iter()
        .enumerate()
        .map(|(i, t)| format!("c{i} {t}"))
        .collect();
    db.update(format!("create table typed_null ({})", columns.join(", ")))
        .execute()
        .await
        .unwrap();
    let names: Vec<String> = (0..14).map(|i| format!("c{i}")).collect();
    let marks: Vec<String> = names.iter().map(|n| format!(":{n}")).collect();
    db.update(format!(
        "insert into typed_null ({}) values ({})",
        names.join(", "),
        marks.join(", ")
    ))
    .param("c0", None::<bool>)
    .param("c1", None::<i16>)
    .param("c2", None::<i32>)
    .param("c3", None::<i64>)
    .param("c4", None::<f32>)
    .param("c5", None::<f64>)
    .param("c6", None::<Decimal>)
    .param("c7", None::<String>)
    .param("c8", None::<Vec<u8>>)
    .param("c9", None::<NaiveDate>)
    .param("c10", None::<NaiveTime>)
    .param("c11", None::<NaiveDateTime>)
    .param("c12", None::<DateTime<Utc>>)
    .param("c13", None::<Uuid>)
    .execute()
    .await
    .unwrap();

    macro_rules! assert_none {
        ($col:literal, $t:ty) => {
            let v: Option<$t> = db
                .query_scalar(concat!("select ", $col, " from typed_null"))
                .fetch_one()
                .await
                .unwrap();
            assert_eq!(v, None, "{}", $col);
        };
    }
    assert_none!("c0", bool);
    assert_none!("c1", i16);
    assert_none!("c2", i32);
    assert_none!("c3", i64);
    assert_none!("c4", f32);
    assert_none!("c5", f64);
    assert_none!("c6", Decimal);
    assert_none!("c7", String);
    assert_none!("c8", Vec<u8>);
    assert_none!("c9", NaiveDate);
    assert_none!("c10", NaiveTime);
    assert_none!("c11", NaiveDateTime);
    assert_none!("c12", DateTime<Utc>);
    assert_none!("c13", Uuid);
}

/// Needs no Docker, so it always runs.
#[tokio::test]
async fn sqlite() {
    use sql_rs::sqlite::{SqliteConnection, SqliteManager, SqlitePool};

    for mode in [BooleanMode::Native, BooleanMode::YN] {
        let mut conn = SqliteConnection::connect(":memory:")
            .await
            .unwrap()
            .with_boolean_mode(mode);
        scenario(&mut conn).await;
    }
    sqlite_behaviour().await;
    typed_nulls(&mut SqliteConnection::connect(":memory:").await.unwrap()).await;

    let path = std::env::temp_dir().join(format!("sql-rs-{}.db", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let pool: SqlitePool = SqlitePool::builder(SqliteManager::new(&path))
        .max_size(1)
        .build()
        .unwrap();
    let mut other = SqliteConnection::connect(&path).await.unwrap();
    pool_scenario(pool.clone(), &mut other).await;
    pool.close();
    drop(other);
    let _ = std::fs::remove_file(&path);
}

async fn sqlite_behaviour() {
    use sql_rs::chrono::{DateTime, Utc};
    use sql_rs::sqlite::SqliteConnection;

    let mut db = SqliteConnection::connect(":memory:").await.unwrap();
    db.update("create table t (id integer primary key, at text, uid text)")
        .execute()
        .await
        .unwrap();

    // Types SQLite lacks survive a round trip.
    let at = DateTime::from_timestamp(1_700_000_000, 500_000_000).unwrap();
    let uid = Uuid::from_u128(7);
    db.update("insert into t values (1, :at, :uid)")
        .param("at", at)
        .param("uid", uid)
        .execute()
        .await
        .unwrap();
    let row: (DateTime<Utc>, Uuid) = db.query("select at, uid from t").fetch_one().await.unwrap();
    assert_eq!(row, (at, uid));

    // Row counts are not carried over from an earlier statement.
    let n = db.update("create table u (x)").execute().await.unwrap();
    assert_eq!(n, 0);

    // A placeholder the rewriter did not bind is an error, not NULL.
    let unbound = db.update("insert into u values (@x)").execute().await;
    assert!(matches!(unbound, Err(Error::Driver(_))), "{unbound:?}");

    // Stopping a stream early leaves the connection usable.
    db.update(
        "with recursive n(x) as (select 1 union all select x + 1 from n where x < 1000) \
         insert into u select x from n",
    )
    .execute()
    .await
    .unwrap();
    {
        let rows = db.query_scalar::<i64>("select x from u").fetch();
        futures_util::pin_mut!(rows);
        assert_eq!(rows.try_next().await.unwrap(), Some(1));
    }

    // When SQLite rolls back by itself, nothing later runs in autocommit.
    let mut tx = db.begin().await.unwrap();
    let conflict = tx
        .update("insert or rollback into t (id) values (1)")
        .execute()
        .await;
    assert!(conflict.is_err());
    assert!(tx.update("delete from t").execute().await.is_err());
    assert!(tx.begin().await.is_err());
    assert!(tx.commit().await.is_err());
    let n: i64 = db
        .query_scalar("select count(*) from t")
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(n, 1, "the connection recovers");
}

#[tokio::test]
async fn postgres() {
    use sql_rs::postgres::{PostgresConnection, PostgresManager, PostgresPool};

    if !docker_tests_enabled() {
        eprintln!("skipping postgres: set RUN_DOCKER_TESTS=1 to run");
        return;
    }
    let container = testcontainers_modules::postgres::Postgres::default()
        .start()
        .await
        .expect("postgres container should start");
    let port = container.get_host_port_ipv4(5432).await.unwrap();
    let url = format!("host=localhost port={port} user=postgres password=postgres");

    for mode in [BooleanMode::Native, BooleanMode::YN] {
        let mut conn = PostgresConnection::connect(&url)
            .await
            .unwrap()
            .with_boolean_mode(mode);
        conn.update("drop table if exists item")
            .execute()
            .await
            .unwrap();
        scenario(&mut conn).await;
    }

    postgres_binding(&url).await;
    typed_nulls(&mut PostgresConnection::connect(&url).await.unwrap()).await;

    // Pool: connections are reused, and a leaked transaction is rolled back on return.
    let pool: PostgresPool = PostgresPool::builder(PostgresManager::new(&url))
        .max_size(1)
        .build()
        .unwrap();
    let mut other = PostgresConnection::connect(&url).await.unwrap();
    pool_scenario(pool, &mut other).await;

    // Session settings from `init_sql` stick to the connection.
    let pool = PostgresPool::builder(PostgresManager::new(&url))
        .init_sql("set statement_timeout = '5s'")
        .build()
        .unwrap();
    let mut conn = pool.get().await.unwrap();
    let value: String = conn
        .query_scalar("select current_setting('statement_timeout')")
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(value, "5s");
}

/// Parameters are converted to the column's type or rejected, never reinterpreted.
async fn postgres_binding(url: &str) {
    use sql_rs::postgres::PostgresConnection;

    let mut db = PostgresConnection::connect(url).await.unwrap();
    for sql in [
        "create type mood as enum ('happy', 'sad')",
        "create domain positive as int check (value > 0)",
        "create temp table typed (id int4, s text, m mood, p positive, j json)",
        "insert into typed (id, s) values (825373492, 'victim')",
    ] {
        db.update(sql).execute().await.unwrap();
    }

    let wrong = db
        .query_scalar::<String>("select s from typed where id = :id")
        .param("id", "1234")
        .fetch_all()
        .await;
    assert!(matches!(wrong, Err(Error::Driver(_))), "{wrong:?}");
    let wrong = db
        .update("insert into typed (s) values (:s)")
        .param("s", true)
        .execute()
        .await;
    assert!(matches!(wrong, Err(Error::Driver(_))), "{wrong:?}");

    let n = db
        .update("insert into typed (m, p, j) values (:m, :p, :j)")
        .param("m", "happy")
        .param("p", 5_i64)
        .param("j", "{}")
        .execute()
        .await
        .unwrap();
    assert_eq!(n, 1);
}

/// Run against a pool of size 1, so every `get` must hand back the same slot.
/// `other` is a separate, unpooled connection.
async fn pool_scenario<M: ConnectionManager>(pool: Pool<M>, other: &mut impl Executor) {
    {
        let mut conn = pool.get().await.unwrap();
        conn.update("drop table if exists item")
            .execute()
            .await
            .unwrap();
        scenario(&mut *conn).await;
    }

    // A transaction leaked on a returned connection is rolled back right away, so it
    // does not keep its row locks while the connection sits idle.
    {
        let mut conn = pool.get().await.unwrap();
        let mut tx = conn.begin().await.unwrap();
        tx.update("delete from item where id = 3")
            .execute()
            .await
            .unwrap();
        std::mem::forget(tx);
    }
    let update = other
        .update("update item set name = 'unlocked' where id = 3")
        .execute();
    let n = tokio::time::timeout(Duration::from_secs(10), update)
        .await
        .expect("row lock was released without another borrow")
        .unwrap();
    assert_eq!(n, 1, "the delete was rolled back");

    // Everything is Send, so statements and transactions work inside spawned tasks,
    // and pool errors convert with `?`.
    let handle = tokio::spawn({
        let pool = pool.clone();
        async move {
            let mut conn = pool.get().await?;
            let mut tx = conn.begin().await?;
            tx.update("delete from item where id = 1").execute().await?;
            let n = count(&mut tx).await;
            tx.commit().await?;
            Ok::<_, Error>(n)
        }
    });
    assert_eq!(handle.await.unwrap().unwrap(), 1);

    // A `begin` dropped after it was sent, as by a timeout, leaves no transaction
    // open: later statements autocommit. tiberius never learns the id of a SQL Server
    // transaction whose reply went unread, so that connection fails until the pool
    // replaces it.
    let mut conn = pool.get().await.unwrap();
    {
        let mut begin = std::pin::pin!(conn.begin());
        let _ = futures_util::poll!(begin.as_mut());
    }
    if conn.dialect() == Dialect::SqlServer {
        let unusable = conn
            .update("delete from item where id = -1")
            .execute()
            .await;
        assert!(
            unusable.is_err(),
            "nothing runs in the orphaned transaction"
        );
        drop(conn);
        conn = pool.get().await.unwrap();
    }
    conn.update("insert into item (id, name, active) values (100, 'kept', :active)")
        .param("active", true)
        .execute()
        .await
        .unwrap();
    let seen = other
        .query_scalar::<i64>("select count(*) from item where id = 100")
        .fetch_one();
    let seen = tokio::time::timeout(Duration::from_secs(10), seen)
        .await
        .expect("no lock is left on the row")
        .unwrap();
    assert_eq!(seen, 1, "committed");
}

/// The server-side id that `kill` takes.
async fn session_id(db: &mut impl Executor) -> i32 {
    db.query_scalar("select cast(@@spid as int)")
        .fetch_one()
        .await
        .unwrap()
}

/// Unique per physical connection (session ids are reused after a disconnect).
async fn connection_id(db: &mut impl Executor) -> Uuid {
    db.query_scalar("select connection_id from sys.dm_exec_connections where session_id = @@spid")
        .fetch_one()
        .await
        .unwrap()
}

/// SQL Server's session isolation level: 1 = read uncommitted, 2 = read committed,
/// 4 = serializable, 5 = snapshot.
async fn isolation_level(db: &mut impl Executor) -> i16 {
    db.query_scalar(
        "select transaction_isolation_level from sys.dm_exec_sessions where session_id = @@spid",
    )
    .fetch_one()
    .await
    .unwrap()
}

/// Ignored by default: the SQL Server image is amd64-only (on Apple Silicon it needs Rosetta, not QEMU;
/// see AGENTS.md) and needs >= 2 GB RAM.
/// Run with `RUN_DOCKER_TESTS=1 cargo test -- --ignored`.
#[tokio::test]
#[ignore]
async fn sqlserver() {
    use sql_rs::sqlserver::{SqlServerConnection, SqlServerManager, SqlServerPool};

    if !docker_tests_enabled() {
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

    for mode in [BooleanMode::Native, BooleanMode::YesNo] {
        let mut conn = SqlServerConnection::connect(&url)
            .await
            .unwrap()
            .with_boolean_mode(mode);
        conn.update("drop table if exists item")
            .execute()
            .await
            .unwrap();
        scenario(&mut conn).await;
    }
    let pool: SqlServerPool = SqlServerPool::builder(SqlServerManager::new(&url))
        .max_size(1)
        .build()
        .unwrap();
    let mut other = SqlServerConnection::connect(&url).await.unwrap();
    pool_scenario(pool.clone(), &mut other).await;

    // Session settings from `init_sql` stick to the connection.
    let configured = SqlServerPool::builder(SqlServerManager::new(&url))
        .init_sql("set lock_timeout 1234")
        .build()
        .unwrap();
    let mut conn = configured.get().await.unwrap();
    let value: i32 = conn
        .query_scalar("select @@lock_timeout")
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(value, 1234);

    // The connection is reused, and a leaked serializable transaction does not leave
    // its isolation level behind for the next borrower.
    let (leaked_connection, leaked_session) = {
        let mut conn = pool.get().await.unwrap();
        let ids = (
            connection_id(&mut *conn).await,
            session_id(&mut *conn).await,
        );
        let options = TransactionOptions::new().isolation_level(IsolationLevel::Serializable);
        let mut tx = conn.begin_with(options).await.unwrap();
        assert_eq!(isolation_level(&mut tx).await, 4);
        std::mem::forget(tx);
        ids
    };
    {
        let mut conn = pool.get().await.unwrap();
        assert_eq!(connection_id(&mut *conn).await, leaked_connection, "reused");
        assert_eq!(isolation_level(&mut *conn).await, 2, "isolation restored");
    }

    // A transaction with its own isolation level puts back the level the session had,
    // including one set through `init_sql`.
    for (init, init_level) in [
        ("set transaction isolation level serializable", 4),
        ("set transaction isolation level read uncommitted", 1),
    ] {
        let configured = SqlServerPool::builder(SqlServerManager::new(&url))
            .init_sql(init)
            .max_size(1)
            .build()
            .unwrap();
        let mut conn = configured.get().await.unwrap();
        assert_eq!(isolation_level(&mut *conn).await, init_level);
        for (level, expected) in [
            (IsolationLevel::ReadCommitted, 2),
            (IsolationLevel::RepeatableRead, 3),
        ] {
            let mut tx = conn
                .begin_with(TransactionOptions::new().isolation_level(level))
                .await
                .unwrap();
            assert_eq!(isolation_level(&mut tx).await, expected);
            tx.commit().await.unwrap();
            assert_eq!(
                isolation_level(&mut *conn).await,
                init_level,
                "after commit"
            );
        }
        let tx = conn
            .begin_with(TransactionOptions::new().isolation_level(IsolationLevel::Serializable))
            .await
            .unwrap();
        tx.rollback().await.unwrap();
        assert_eq!(
            isolation_level(&mut *conn).await,
            init_level,
            "after rollback"
        );
        // A dropped guard restores it too, on the next statement.
        drop(
            conn.begin_with(
                TransactionOptions::new().isolation_level(IsolationLevel::ReadCommitted),
            )
            .await
            .unwrap(),
        );
        assert_eq!(isolation_level(&mut *conn).await, init_level, "after drop");
    }

    // Snapshot isolation needs a database that allows it.
    {
        let mut admin = SqlServerConnection::connect(&url).await.unwrap();
        admin.batch("create database sqlrs_snap").await.unwrap();
        admin
            .batch("alter database sqlrs_snap set allow_snapshot_isolation on")
            .await
            .unwrap();
        let snap_url = url.replace("Database=master", "Database=sqlrs_snap");
        let mut a = SqlServerConnection::connect(&snap_url).await.unwrap();
        let mut b = SqlServerConnection::connect(&snap_url).await.unwrap();
        a.batch("create table snap (id int primary key, v int); insert into snap values (1, 1)")
            .await
            .unwrap();
        let mut tx = a
            .begin_with(TransactionOptions::new().isolation_level(IsolationLevel::Snapshot))
            .await
            .unwrap();
        assert_eq!(isolation_level(&mut tx).await, 5);
        let v: i32 = tx
            .query_scalar("select v from snap where id = 1")
            .fetch_one()
            .await
            .unwrap();
        assert_eq!(v, 1);
        b.update("update snap set v = 2 where id = 1")
            .execute()
            .await
            .unwrap();
        let v: i32 = tx
            .query_scalar("select v from snap where id = 1")
            .fetch_one()
            .await
            .unwrap();
        assert_eq!(v, 1, "the snapshot does not see the later commit");
        tx.commit().await.unwrap();
        assert_eq!(isolation_level(&mut a).await, 2, "restored");
    }

    // A connection the server has killed fails the recycle probe and is replaced.
    let mut admin = SqlServerConnection::connect(&url).await.unwrap();
    admin
        .update(format!("kill {leaked_session}"))
        .execute()
        .await
        .unwrap();
    let mut conn = pool.get().await.unwrap();
    assert_ne!(
        connection_id(&mut *conn).await,
        leaked_connection,
        "replaced"
    );
}

#[tokio::test]
async fn postgres_tls() {
    use sql_rs::postgres::{PostgresConnection, PostgresManager, PostgresPool};
    use testcontainers::ImageExt;

    if !docker_tests_enabled() {
        eprintln!("skipping postgres_tls: set RUN_DOCKER_TESTS=1 to run");
        return;
    }
    // The Debian image ships a self-signed "snakeoil" certificate.
    let container = testcontainers_modules::postgres::Postgres::default()
        .with_tag("16")
        .with_cmd([
            "-c",
            "ssl=on",
            "-c",
            "ssl_cert_file=/etc/ssl/certs/ssl-cert-snakeoil.pem",
            "-c",
            "ssl_key_file=/etc/ssl/private/ssl-cert-snakeoil.key",
        ])
        .start()
        .await
        .expect("postgres container should start");
    let port = container.get_host_port_ipv4(5432).await.unwrap();
    let url = format!("host=localhost port={port} user=postgres password=postgres sslmode=require");

    // Accepting any certificate is only acceptable against this throwaway server.
    let tls = postgres_native_tls::MakeTlsConnector::new(
        native_tls::TlsConnector::builder()
            .danger_accept_invalid_certs(true)
            .build()
            .unwrap(),
    );
    const ENCRYPTED: &str = "select ssl from pg_stat_ssl where pid = pg_backend_pid()";

    let mut direct = PostgresConnection::connect_tls(&url, tls.clone())
        .await
        .unwrap();
    let encrypted: bool = direct.query_scalar(ENCRYPTED).fetch_one().await.unwrap();
    assert!(encrypted);

    let pool = PostgresPool::builder(PostgresManager::new(&url).with_tls(tls))
        .build()
        .unwrap();
    let mut pooled = pool.get().await.unwrap();
    let encrypted: bool = pooled.query_scalar(ENCRYPTED).fetch_one().await.unwrap();
    assert!(encrypted);

    // `sslmode=require` is not silently downgraded when no TLS connector is given.
    assert!(PostgresConnection::connect(&url).await.is_err());
}
