//! SQL Server parameter limit: finds the real maximum and checks `Dialect::max_parameters`.
//! Ignored by default (amd64-only image, see AGENTS.md); also needs `RUN_DOCKER_TESTS`.

use sql_rs::sqlserver::SqlServerConnection;
use sql_rs::{Array, Dialect, Error, Executor, TryStreamExt, Value};
use testcontainers::runners::AsyncRunner;

/// Runs `select count(*) where 1 in (@P1, ..., @Pn)` straight on the connection (the
/// public API would refuse a statement over the limit) and reports whether it worked.
async fn works_with(db: &mut SqlServerConnection, n: usize) -> bool {
    let placeholders: Vec<String> = (1..=n).map(|i| Dialect::SqlServer.placeholder(i)).collect();
    let sql = format!(
        "select count(*) from (select 1 as x) s where x in ({})",
        placeholders.join(", ")
    );
    let params = vec![Value::I32(1); n];
    match db.stream_rows(sql, params).try_collect::<Vec<_>>().await {
        Ok(rows) => rows.len() == 1,
        Err(e) => {
            eprintln!("{n} parameters: {e}");
            false
        }
    }
}

#[tokio::test]
#[ignore]
async fn sqlserver_parameter_limit() {
    if std::env::var("RUN_DOCKER_TESTS").is_err() {
        eprintln!("skipping sqlserver_parameter_limit: set RUN_DOCKER_TESTS=1 to run");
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

    // The largest count that works. @stmt and @params are parameters of
    // sp_executesql too, so this is expected to be 2,098 rather than 2,100.
    let mut max = 0;
    for n in 2_090..=2_102 {
        if works_with(&mut db, n).await {
            max = n;
        }
    }
    eprintln!("largest working parameter count: {max}");
    assert!(max > 0, "no probe worked");
    assert!(
        !works_with(&mut db, max + 1).await,
        "{} should fail",
        max + 1
    );
    assert_eq!(
        max,
        Dialect::SqlServer.max_parameters(),
        "Dialect::SqlServer.max_parameters() must equal the real limit"
    );

    // The public API accepts exactly the limit and rejects one more, before sending.
    let limit = Dialect::SqlServer.max_parameters();
    let n: i32 = db
        .query_scalar("select count(*) from (select 1 as x) s where x in (:ids)")
        .param("ids", vec![1_i32; limit])
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(n, 1);
    let err = db
        .query_scalar::<i32>("select count(*) from (select 1 as x) s where x in (:ids)")
        .param("ids", vec![1_i32; limit + 1])
        .fetch_one()
        .await
        .expect_err("over the limit");
    assert!(
        matches!(err, Error::TooManyParameters { count, limit: l } if count == limit + 1 && l == limit),
        "{err}"
    );

    // Arrays are PostgreSQL only.
    let err = db
        .query_scalar::<i32>("select 1 where 1 in (select value from string_split(:ids, ','))")
        .param("ids", Array(vec![1_i32]))
        .fetch_one()
        .await
        .expect_err("arrays are unsupported");
    assert!(matches!(err, Error::UnsupportedType(_)), "{err}");
}
