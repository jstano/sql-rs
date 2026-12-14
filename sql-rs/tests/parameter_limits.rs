//! The per-statement parameter limit and array parameters on SQLite (needs no Docker).

use sql_rs::sqlite::SqliteConnection;
use sql_rs::{Array, Dialect, Error, Executor};

#[tokio::test]
async fn sqlite_parameter_limit_and_arrays() {
    let mut db = SqliteConnection::connect(":memory:").await.unwrap();
    let limit = Dialect::Sqlite.max_parameters();

    // The limit matches the bundled library: a statement with exactly `limit`
    // placeholders runs, and one more is rejected before it is sent.
    let at_limit: Vec<i64> = (0..limit as i64).collect();
    let n: i64 = db
        .query_scalar("select count(*) from (select 1 where 5 in (:ids))")
        .param("ids", at_limit.clone())
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(n, 1);

    let mut over = at_limit;
    over.push(0);
    let err = db
        .query_scalar::<i64>("select count(*) from (select 1 where 5 in (:ids))")
        .param("ids", over.clone())
        .fetch_one()
        .await
        .expect_err("over the limit");
    assert!(
        matches!(err, Error::TooManyParameters { count, limit: l } if count == limit + 1 && l == limit),
        "{err}"
    );

    // Updates, batches and returning-key inserts go through the same check.
    db.batch("create table t (id integer primary key, v int)")
        .await
        .unwrap();
    let err = db
        .update("delete from t where id in (:ids)")
        .param("ids", over.clone())
        .execute()
        .await
        .expect_err("update over the limit");
    assert!(matches!(err, Error::TooManyParameters { .. }));
    let err = db
        .update("delete from t where id in (:ids)")
        .execute_batch([[("ids", vec![1_i64]), ("ids", over)]])
        .await
        .expect_err("batch over the limit");
    assert!(matches!(err, Error::TooManyParameters { .. }));

    // Arrays are PostgreSQL only.
    let err = db
        .query_scalar::<i64>(
            "select count(*) from t where id in (select value from json_each(:ids))",
        )
        .param("ids", Array(vec![1_i64, 2]))
        .fetch_one()
        .await
        .expect_err("arrays are unsupported");
    assert!(matches!(err, Error::UnsupportedType(_)), "{err}");
    assert!(err.to_string().contains("PostgreSQL"));
}
