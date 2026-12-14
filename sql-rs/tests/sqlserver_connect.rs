//! SQL Server connection setup: a pool built from a `tiberius::Config`, and the AAD
//! token provider hook. Ignored by default (amd64-only image, see AGENTS.md); also
//! needs `RUN_DOCKER_TESTS`.
//!
//! Not covered here: named instances (SQL Browser, UDP 1434) and the Azure routing
//! redirect need a Windows SQL Server / Azure SQL; the Linux image offers neither.
//! The redirect loop and the config handling are unit-tested in `sql-sqlserver`.

use sql_rs::Executor;
use sql_rs::sqlserver::tiberius::{AuthMethod, Config, EncryptionLevel};
use sql_rs::sqlserver::{SqlServerConnection, SqlServerManager, SqlServerPool};
use testcontainers::runners::AsyncRunner;

#[tokio::test]
#[ignore]
async fn sqlserver_connect() {
    if std::env::var("RUN_DOCKER_TESTS").is_err() {
        eprintln!("skipping sqlserver_connect: set RUN_DOCKER_TESTS=1 to run");
        return;
    }
    let container = testcontainers_modules::mssql_server::MssqlServer::default()
        .with_accept_eula()
        .start()
        .await
        .expect("mssql container should start");
    let port = container.get_host_port_ipv4(1433).await.unwrap();

    let mut config = Config::new();
    config.host("localhost");
    config.port(port);
    config.authentication(AuthMethod::sql_server("sa", "yourStrong(!)Password"));
    config.trust_cert();
    config.encryption(EncryptionLevel::Required);

    // A pool built from a Config.
    let pool: SqlServerPool = SqlServerPool::builder(SqlServerManager::from_config(config.clone()))
        .max_size(2)
        .build()
        .unwrap();
    let mut db = pool.get().await.unwrap();
    let one: i32 = db.query_scalar("select 1").fetch_one().await.unwrap();
    assert_eq!(one, 1);
    drop(db);

    // The token provider runs for every new connection and replaces the
    // authentication; a SQL login is rejected by the server when the provider's token is
    // not an AAD one, which proves the provider was used.
    let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = calls.clone();
    let manager =
        SqlServerManager::from_config(config.clone()).with_aad_token_provider(move || {
            counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            async { Ok("not-a-real-token".to_string()) }
        });
    let pool = SqlServerPool::builder(manager)
        .max_size(1)
        .wait_timeout(std::time::Duration::from_secs(5))
        .build()
        .unwrap();
    assert!(
        pool.get().await.is_err(),
        "the server must reject the bogus token"
    );
    assert!(calls.load(std::sync::atomic::Ordering::SeqCst) >= 1);

    // One-shot connection with a static token takes the same path.
    assert!(
        SqlServerConnection::connect_with_aad_token(config, "not-a-real-token")
            .await
            .is_err()
    );
}
