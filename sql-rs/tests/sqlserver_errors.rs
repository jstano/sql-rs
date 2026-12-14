//! SQL Server structured error tests. Ignored by default (amd64-only image, see
//! AGENTS.md); also needs `RUN_DOCKER_TESTS`.

use sql_rs::sqlserver::SqlServerConnection;
use sql_rs::{DatabaseErrorKind, Error, Executor};
use testcontainers::runners::AsyncRunner;

async fn fails(db: &mut impl Executor, sql: &str) -> Error {
    db.update(sql)
        .execute()
        .await
        .expect_err("statement should fail")
}

#[tokio::test]
#[ignore]
async fn sqlserver_errors() {
    if std::env::var("RUN_DOCKER_TESTS").is_err() {
        eprintln!("skipping sqlserver_errors: set RUN_DOCKER_TESTS=1 to run");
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
    db.batch(
        "create table er_parent (id int constraint PK_er_parent primary key, email nvarchar(50) constraint UQ_er_email unique);
         create table er_child (
            id int primary key,
            parent_id int constraint FK_er_child_parent foreign key references er_parent (id),
            name nvarchar(20) not null,
            qty int constraint CK_er_qty check (qty > 0)
         );
         insert into er_parent values (1, 'a@x');
         insert into er_child values (1, 1, 'n', 1)",
    )
    .await
    .unwrap();

    let err = fails(&mut db, "insert into er_parent values (1, 'b@x')").await;
    assert!(err.is_unique_violation(), "{err:?}");
    assert_eq!(err.code(), Some("2627"));
    assert_eq!(err.constraint(), Some("PK_er_parent"));
    assert_eq!(err.as_database_error().unwrap().number(), Some(2627));

    let err = fails(&mut db, "insert into er_parent values (2, 'a@x')").await;
    assert!(err.is_unique_violation(), "{err:?}");
    assert_eq!(err.constraint(), Some("UQ_er_email"));

    db.batch("create unique index ix_er_name on er_child (name)")
        .await
        .unwrap();
    let err = fails(&mut db, "insert into er_child values (2, 1, 'n', 1)").await;
    assert!(err.is_unique_violation(), "{err:?}");
    assert_eq!(err.code(), Some("2601"));
    assert_eq!(err.constraint(), Some("ix_er_name"));

    let err = fails(&mut db, "insert into er_child values (2, 99, 'm', 1)").await;
    assert!(err.is_foreign_key_violation(), "{err:?}");
    assert_eq!(err.constraint(), Some("FK_er_child_parent"));

    let err = fails(&mut db, "delete from er_parent where id = 1").await;
    assert!(err.is_foreign_key_violation(), "{err:?}");

    let err = fails(&mut db, "insert into er_child values (2, 1, 'm', 0)").await;
    let db_err = err.as_database_error().unwrap();
    assert_eq!(db_err.kind(), DatabaseErrorKind::CheckViolation);
    assert_eq!(db_err.constraint(), Some("CK_er_qty"));

    let err = fails(&mut db, "insert into er_child values (2, 1, null, 1)").await;
    assert_eq!(
        err.as_database_error().unwrap().kind(),
        DatabaseErrorKind::NotNullViolation
    );

    // Deadlock: each transaction locks one row, then asks for the other's.
    let mut other = SqlServerConnection::connect(&url).await.unwrap();
    db.update("insert into er_child values (11, 1, 'p', 1), (12, 1, 'q', 1)")
        .execute()
        .await
        .unwrap();
    let mut a = db.begin().await.unwrap();
    let mut b = other.begin().await.unwrap();
    a.update("update er_child set qty = 2 where id = 11")
        .execute()
        .await
        .unwrap();
    b.update("update er_child set qty = 2 where id = 12")
        .execute()
        .await
        .unwrap();
    let (ra, rb) = tokio::join!(
        a.update("update er_child set qty = 3 where id = 12")
            .execute(),
        b.update("update er_child set qty = 3 where id = 11")
            .execute(),
    );
    let victims: Vec<_> = [ra, rb].into_iter().filter_map(Result::err).collect();
    assert_eq!(victims.len(), 1, "exactly one deadlock victim: {victims:?}");
    assert!(victims[0].is_deadlock(), "{:?}", victims[0]);
    assert_eq!(victims[0].code(), Some("1205"));
}
