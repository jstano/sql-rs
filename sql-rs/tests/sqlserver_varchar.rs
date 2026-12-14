//! SQL Server `varchar` string binding (`with_unicode_strings(false)`).
//! Ignored by default (amd64-only image, see AGENTS.md); also needs `RUN_DOCKER_TESTS`.

use sql_rs::Executor;
use sql_rs::sqlserver::SqlServerConnection;
use testcontainers::runners::AsyncRunner;

/// The cached plan of the statement tagged with `marker`, as text.
async fn cached_plan(db: &mut impl Executor, marker: &str) -> String {
    let plans: Vec<String> = db
        .query_scalar(
            "select cast(qp.query_plan as nvarchar(max)) \
             from sys.dm_exec_cached_plans cp \
             cross apply sys.dm_exec_sql_text(cp.plan_handle) st \
             cross apply sys.dm_exec_query_plan(cp.plan_handle) qp \
             where st.text like :pattern and st.text not like '%dm_exec_cached_plans%' \
             and qp.query_plan is not null",
        )
        .param("pattern", format!("%{marker}%"))
        .fetch_all()
        .await
        .unwrap();
    assert!(!plans.is_empty(), "no cached plan for {marker}");
    plans.join("\n")
}

#[tokio::test]
#[ignore]
async fn sqlserver_varchar() {
    if std::env::var("RUN_DOCKER_TESTS").is_err() {
        eprintln!("skipping sqlserver_varchar: set RUN_DOCKER_TESTS=1 to run");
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

    let mut db = SqlServerConnection::connect(&url)
        .await
        .unwrap()
        .with_unicode_strings(false);
    db.batch(
        "create table vc_t (id int primary key, code varchar(40) not null, note nvarchar(40) null); \
         create index vc_t_code on vc_t (code)",
    )
    .await
    .unwrap();
    // Enough rows that a scan is clearly worse than a seek.
    db.batch(
        "insert into vc_t (id, code) \
         select top (5000) row_number() over (order by (select 1)), concat('code', row_number() over (order by (select 1))) \
         from sys.all_columns a cross join sys.all_columns b",
    )
    .await
    .unwrap();

    // varchar round trip, including a string over 8000 bytes (varchar(max) cast).
    let n = db
        .update("insert into vc_t (id, code, note) values (:id, :code, :note)")
        .param("id", 10_000)
        .param("code", "abc")
        .param("note", "plain")
        .execute()
        .await
        .unwrap();
    assert_eq!(n, 1);
    let got: Option<String> = db
        .query_scalar("select code from vc_t where code = :code")
        .param("code", "abc")
        .fetch_optional()
        .await
        .unwrap();
    assert_eq!(got.as_deref(), Some("abc"));
    let long = "x".repeat(9000);
    db.batch("create table vc_long (v varchar(max))")
        .await
        .unwrap();
    db.update("insert into vc_long values (:v)")
        .param("v", long.clone())
        .execute()
        .await
        .unwrap();
    let back: String = db
        .query_scalar("select v from vc_long")
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(back, long);
    // Typed NULL text and a repeated parameter still work.
    db.update("insert into vc_t (id, code, note) values (:id, :c, :note)")
        .param("id", 10_001)
        .param("c", "dup")
        .param("note", None::<String>)
        .execute()
        .await
        .unwrap();
    let c: i32 = db
        .query_scalar("select count(*) from vc_t where code = :c or code = :c")
        .param("c", "dup")
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(c, 1);
    // Inside a transaction (guard prefix + rewrite).
    let mut tx = db.begin().await.unwrap();
    let got: Option<i32> = tx
        .query_scalar("select id from vc_t where code = :code")
        .param("code", "abc")
        .fetch_optional()
        .await
        .unwrap();
    assert_eq!(got, Some(10_000));
    tx.commit().await.unwrap();

    // The seek: the varchar parameter does not convert the indexed column.
    let _: Vec<i32> = db
        .query_scalar("select id from vc_t where code = :code /*vc_marker_on*/")
        .param("code", "code42")
        .fetch_all()
        .await
        .unwrap();
    let plan = cached_plan(&mut db, "vc_marker_on").await;
    assert!(plan.contains("Index Seek"), "expected a seek: {plan}");
    assert!(
        !plan.contains("CONVERT_IMPLICIT"),
        "the column must not be converted: {plan}"
    );

    // Default (nvarchar) connection: still correct, and the column gets converted.
    let mut db = SqlServerConnection::connect(&url).await.unwrap();
    let got: Option<String> = db
        .query_scalar("select code from vc_t where code = :code /*vc_marker_off*/")
        .param("code", "abc")
        .fetch_optional()
        .await
        .unwrap();
    assert_eq!(got.as_deref(), Some("abc"));
    let plan = cached_plan(&mut db, "vc_marker_off").await;
    eprintln!(
        "nvarchar plan has CONVERT_IMPLICIT: {}",
        plan.contains("CONVERT_IMPLICIT")
    );
    // Unicode survives only with nvarchar.
    db.batch("create table vc_u (n nvarchar(20))")
        .await
        .unwrap();
    db.update("insert into vc_u values (:n)")
        .param("n", "日本語")
        .execute()
        .await
        .unwrap();
    let n: String = db
        .query_scalar("select n from vc_u")
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(n, "日本語");
}
