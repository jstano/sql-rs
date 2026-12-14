//! SQL Server migration test with a `GO`-separated script. Ignored by default
//! (amd64-only image, see AGENTS.md); also needs `RUN_DOCKER_TESTS`.

use sql_rs::sqlserver::SqlServerConnection;
use sql_rs::{Executor, Migration, MigrationState, Migrator};
use testcontainers::runners::AsyncRunner;

#[tokio::test]
#[ignore]
async fn sqlserver_migrations() {
    if std::env::var("RUN_DOCKER_TESTS").is_err() {
        eprintln!("skipping sqlserver_migrations: set RUN_DOCKER_TESTS=1 to run");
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

    let migrator = Migrator::new(vec![
        Migration::new(
            1,
            "table and view",
            "create table mg_users (id int primary key, name nvarchar(50))\r\nGO\r\n\
             create view mg_names as select name from mg_users\r\ngo\r\n\
             insert into mg_users values (1, N'a')\r\n",
        ),
        Migration::new(2, "more", "insert into mg_users values (2, N'b')"),
    ]);
    let report = migrator.run(&mut db).await.unwrap();
    assert_eq!(report.applied.len(), 2);
    let names: i64 = db
        .query_scalar("select count(*) from mg_names")
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(names, 2);

    assert!(migrator.run(&mut db).await.unwrap().applied.is_empty());
    assert!(
        migrator
            .status(&mut db)
            .await
            .unwrap()
            .iter()
            .all(|s| s.state == MigrationState::Applied)
    );

    // Two migrators on two connections: both succeed, each version once.
    let racing = Migrator::new(vec![
        Migration::new(1, "a", "create table mg_r1 (id int)"),
        Migration::new(2, "b", "create table mg_r2 (id int)"),
    ])
    .table("mg_race_history");
    let mut a = SqlServerConnection::connect(&url).await.unwrap();
    let mut b = SqlServerConnection::connect(&url).await.unwrap();
    let (ra, rb) = tokio::join!(racing.run(&mut a), racing.run(&mut b));
    assert_eq!(ra.unwrap().applied.len() + rb.unwrap().applied.len(), 2);
}
