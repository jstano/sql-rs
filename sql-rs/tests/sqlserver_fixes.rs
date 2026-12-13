//! SQL Server regression tests: transaction guard, row counts, multiple result sets.
//! Ignored by default (amd64-only image, see AGENTS.md); also needs `RUN_DOCKER_TESTS`.

use sql_rs::sqlserver::SqlServerConnection;
use sql_rs::{Decimal, Executor, Row, Uuid, chrono};
use testcontainers::runners::AsyncRunner;

#[tokio::test]
#[ignore]
async fn sqlserver_fixes() {
    if std::env::var("RUN_DOCKER_TESTS").is_err() {
        eprintln!("skipping sqlserver_fixes: set RUN_DOCKER_TESTS=1 to run");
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
    let mut db = SqlServerConnection::connect(&url).await.unwrap();

    // Bug 4: trigger counts are not added to the statement's count.
    db.batch("create table fx_audit (n int); create table fx_t (id int primary key, v int)")
        .await
        .unwrap();
    db.batch(
        "create trigger fx_trg on fx_t after insert, update as insert into fx_audit select 1 from inserted",
    )
    .await
    .unwrap();
    let n = db
        .update("insert into fx_t values (1, 1), (2, 2), (3, 3)")
        .execute()
        .await
        .unwrap();
    assert_eq!(n, 3, "insert count, not 3 + 3 from the trigger");
    let n = db
        .update("update fx_t set v = v + 1 where id <= 2")
        .execute()
        .await
        .unwrap();
    assert_eq!(n, 2);
    let n = db
        .update("delete from fx_t where id = 99")
        .execute()
        .await
        .unwrap();
    assert_eq!(n, 0);

    // Bug 5: every row carries the names of its own result set.
    let rows: Vec<(Vec<String>, usize)> = db
        .query_map(
            "select 1 as a, 2 as b, 3 as c; select 'x' as only",
            |row: &mut Row| Ok((row.columns().to_vec(), row.len())),
        )
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0], (vec!["a".into(), "b".into(), "c".into()], 3));
    assert_eq!(rows[1], (vec!["only".into()], 1));

    // Bug 2: after the server rolls the transaction back, statements fail instead of
    // autocommitting.
    let mut tx = db.begin().await.unwrap();
    tx.update("insert into fx_t values (10, 10)")
        .execute()
        .await
        .unwrap();
    tx.batch("rollback transaction").await.unwrap(); // server-side rollback, TxState unaware
    let err = tx
        .update("insert into fx_t values (11, 11)")
        .execute()
        .await;
    assert!(err.is_err(), "statement must not autocommit");
    drop(tx);
    let c: i32 = db
        .query_scalar("select count(*) from fx_t where id >= 10")
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(c, 0);

    // A healthy transaction still works, including generated keys.
    let mut tx = db.begin().await.unwrap();
    tx.update("insert into fx_t values (20, 20)")
        .execute()
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let c: i32 = db
        .query_scalar("select count(*) from fx_t where id = 20")
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(c, 1);

    // Bug 1: typed NULLs bind as their own type, so they go into non-text columns,
    // varbinary in particular.
    db.batch(
        "create table fx_nulls (id int primary key, vb_max varbinary(max), vb16 varbinary(16), \
         i int, bi bigint, b bit, d decimal(10, 2), f float, dt date, dt2 datetime2, \
         dto datetimeoffset, g uniqueidentifier, nv nvarchar(20), v varchar(20))",
    )
    .await
    .unwrap();
    let n = db
        .update(
            "insert into fx_nulls values (1, :vb_max, :vb16, :i, :bi, :b, :d, :f, :dt, :dt2, \
             :dto, :g, :nv, :v)",
        )
        .param("vb_max", None::<Vec<u8>>)
        .param("vb16", None::<&[u8]>)
        .param("i", None::<i32>)
        .param("bi", None::<i64>)
        .param("b", None::<bool>)
        .param("d", None::<Decimal>)
        .param("f", None::<f64>)
        .param("dt", None::<chrono::NaiveDate>)
        .param("dt2", None::<chrono::NaiveDateTime>)
        .param("dto", None::<chrono::DateTime<chrono::Utc>>)
        .param("g", None::<Uuid>)
        .param("nv", None::<String>)
        .param("v", None::<&str>)
        .execute()
        .await
        .unwrap();
    assert_eq!(n, 1);
    // Untyped NULLs (Value::Null) still convert to int and nvarchar.
    let n = db
        .update("insert into fx_nulls (id, i, nv) values (2, :i, :nv)")
        .param("i", sql_rs::Value::Null)
        .param("nv", sql_rs::Value::Null)
        .execute()
        .await
        .unwrap();
    assert_eq!(n, 1);

    macro_rules! assert_none {
        ($($col:literal: $ty:ty),* $(,)?) => {$(
            for id in [1, 2] {
                if id == 2 && !matches!($col, "i" | "nv") {
                    continue;
                }
                let v: Option<$ty> = db
                    .query_scalar(concat!("select ", $col, " from fx_nulls where id = :id"))
                    .param("id", id)
                    .fetch_one()
                    .await
                    .unwrap();
                assert_eq!(v, None, "column {} of row {}", $col, id);
            }
        )*};
    }
    assert_none! {
        "vb_max": Vec<u8>, "vb16": Vec<u8>, "i": i32, "bi": i64, "b": bool,
        "d": Decimal, "f": f64, "dt": chrono::NaiveDate, "dt2": chrono::NaiveDateTime,
        "dto": chrono::DateTime<chrono::Utc>, "g": Uuid, "nv": String, "v": String,
    }

    // Non-null values still round-trip through the same typed parameters.
    db.update("insert into fx_nulls (id, vb_max, i) values (3, :b, :i)")
        .param("b", Some(vec![1_u8, 2, 3]))
        .param("i", Some(7_i32))
        .execute()
        .await
        .unwrap();
    let (b, i): (Option<Vec<u8>>, Option<i32>) = db
        .query_map(
            "select vb_max, i from fx_nulls where id = 3",
            |r: &mut Row| Ok((r.take(0)?, r.take(1)?)),
        )
        .fetch_one()
        .await
        .unwrap();
    assert_eq!((b, i), (Some(vec![1, 2, 3]), Some(7)));
}
