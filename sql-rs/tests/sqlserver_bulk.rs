//! SQL Server bulk insert across chunks. Ignored by default (amd64-only image, see
//! AGENTS.md); also needs `RUN_DOCKER_TESTS`.

use sql_rs::sqlserver::SqlServerConnection;
use sql_rs::{Executor, params};
use testcontainers::runners::AsyncRunner;

#[tokio::test]
#[ignore]
async fn sqlserver_bulk_insert() {
    if std::env::var("RUN_DOCKER_TESTS").is_err() {
        eprintln!("skipping sqlserver_bulk_insert: set RUN_DOCKER_TESTS=1 to run");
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
    db.batch("create table bulk_t (id int primary key, name nvarchar(50) not null, note nvarchar(50) null, flag bit not null)")
        .await
        .unwrap();

    // 4 columns: 500 rows per statement (2,000 parameters), so 5,000 rows are ten
    // statements, all in one transaction.
    let rows = (0..5_000_i32).map(|id| {
        params! {
            "id" => id,
            "name" => format!("name {id}"),
            "note" => (id % 3 == 0).then(|| "x".to_string()),
            "flag" => id % 2 == 0,
        }
    });
    let n = db
        .bulk_insert("bulk_t")
        .columns(["id", "name", "note", "flag"])
        .rows(rows)
        .execute()
        .await
        .unwrap();
    assert_eq!(n, 5_000);
    let (count, notes, flags): (i32, i32, i32) = db
        .query(
            "select count(*), count(note), sum(cast(flag as int)) from bulk_t \
             where name = 'name ' + cast(id as varchar(20))",
        )
        .fetch_one()
        .await
        .unwrap();
    assert_eq!((count, notes, flags), (5_000, 1_667, 2_500));

    // One column: the 1,000-row limit of a `values` list applies, not the parameters.
    db.batch("create table bulk_one (id int primary key)")
        .await
        .unwrap();
    let n = db
        .bulk_insert("bulk_one")
        .columns(["id"])
        .rows((0..2_500_i32).map(|id| params! { "id" => id }))
        .execute()
        .await
        .unwrap();
    assert_eq!(n, 2_500);

    // A duplicate in the last chunk rolls back the earlier ones.
    let err = db
        .bulk_insert("bulk_one")
        .columns(["id"])
        .rows((10_000..12_000_i32).map(|id| params! { "id" => id }))
        .row(params! { "id" => 0_i32 })
        .execute()
        .await;
    assert!(err.is_err());
    let left: i32 = db
        .query_scalar("select count(*) from bulk_one")
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(left, 2_500);
}
