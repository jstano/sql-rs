//! PostgreSQL regression tests. Skipped unless `RUN_DOCKER_TESTS` is set.

use sql_rs::Executor;
use sql_rs::postgres::{PostgresConnection, PostgresManager, PostgresPool};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use testcontainers::runners::AsyncRunner;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

async fn start() -> Option<(
    testcontainers::ContainerAsync<testcontainers_modules::postgres::Postgres>,
    String,
)> {
    if std::env::var("RUN_DOCKER_TESTS").is_err() {
        eprintln!("skipping: set RUN_DOCKER_TESTS=1 to run");
        return None;
    }
    let container = testcontainers_modules::postgres::Postgres::default()
        .start()
        .await
        .expect("postgres container should start");
    let port = container.get_host_port_ipv4(5432).await.unwrap();
    let url = format!("host=localhost port={port} user=postgres password=postgres");
    Some((container, url))
}

async fn count(db: &mut impl Executor, table: &str) -> i64 {
    db.query_scalar(format!("select count(*) from {table}"))
        .fetch_one()
        .await
        .unwrap()
}

#[tokio::test]
async fn commit_of_an_aborted_transaction_fails() {
    let Some((_c, url)) = start().await else {
        return;
    };
    let mut db = PostgresConnection::connect(&url).await.unwrap();
    db.update("create table t (id int primary key)")
        .execute()
        .await
        .unwrap();

    let mut tx = db.begin().await.unwrap();
    tx.update("insert into t values (1)")
        .execute()
        .await
        .unwrap();
    // Swallow an error: the transaction is now aborted.
    assert!(
        tx.update("insert into t values (1)")
            .execute()
            .await
            .is_err()
    );
    let err = tx.commit().await.expect_err("commit must fail");
    assert!(
        err.to_string().contains("aborted") || format!("{err:?}").contains("aborted"),
        "{err:?}"
    );

    // The connection recovers and nothing was committed.
    assert_eq!(count(&mut db, "t").await, 0);
    let tx = db.begin().await.unwrap();
    tx.commit().await.unwrap();

    // A healthy transaction still commits.
    let mut tx = db.begin().await.unwrap();
    tx.update("insert into t values (2)")
        .execute()
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(count(&mut db, "t").await, 1);
}

#[tokio::test]
async fn enum_domain_and_json_round_trip() {
    let Some((_c, url)) = start().await else {
        return;
    };
    let mut db = PostgresConnection::connect(&url).await.unwrap();
    for sql in [
        "create type mood as enum ('sad', 'ok')",
        "create domain name_d as text",
        "create domain pos as int check (value > 0)",
        "create table r (m mood, d name_d, p pos, j json, b jsonb, n name_d)",
    ] {
        db.update(sql).execute().await.unwrap();
    }
    db.update("insert into r values (:m, :d, :p, :j, :b, null)")
        .param("m", "ok")
        .param("d", "dom")
        .param("p", 5_i32)
        .param("j", r#"{"a": 1}"#)
        .param("b", r#"{"a":1}"#)
        .execute()
        .await
        .unwrap();

    let row: (String, String, i32, String, String, Option<String>) = db
        .query("select m, d, p, j, b, n from r")
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(
        row,
        (
            "ok".into(),
            "dom".into(),
            5,
            r#"{"a": 1}"#.into(),
            r#"{"a": 1}"#.into(), // jsonb normalises its text
            None
        )
    );
}

/// A TCP proxy that can silently drop the connections made so far: it keeps their
/// sockets open but stops forwarding, as a dead network path does. Connections made
/// afterwards work normally.
struct Proxy {
    port: u16,
    freeze_before: Arc<AtomicUsize>,
    accepted: Arc<AtomicUsize>,
}

impl Proxy {
    async fn start(target_port: u16) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let freeze_before = Arc::new(AtomicUsize::new(0));
        let accepted = Arc::new(AtomicUsize::new(0));
        let (fb, acc) = (freeze_before.clone(), accepted.clone());
        tokio::spawn(async move {
            loop {
                let Ok((client, _)) = listener.accept().await else {
                    return;
                };
                let id = acc.fetch_add(1, Ordering::SeqCst);
                let server = TcpStream::connect(("127.0.0.1", target_port))
                    .await
                    .unwrap();
                let (cr, cw) = client.into_split();
                let (sr, sw) = server.into_split();
                tokio::spawn(pump(cr, sw, id, fb.clone()));
                tokio::spawn(pump(sr, cw, id, fb.clone()));
            }
        });
        Self {
            port,
            freeze_before,
            accepted,
        }
    }

    /// Freezes every connection accepted so far.
    fn freeze_existing(&self) {
        self.freeze_before
            .store(self.accepted.load(Ordering::SeqCst), Ordering::SeqCst);
    }
}

async fn pump(
    mut from: impl AsyncRead + Unpin,
    mut to: impl AsyncWrite + Unpin,
    id: usize,
    freeze_before: Arc<AtomicUsize>,
) {
    let mut buf = [0u8; 8192];
    loop {
        match from.read(&mut buf).await {
            Ok(0) | Err(_) => {
                // Hold the other side open instead of propagating the close.
                if id < freeze_before.load(Ordering::SeqCst) {
                    std::future::pending::<()>().await;
                }
                return;
            }
            Ok(n) => {
                if id < freeze_before.load(Ordering::SeqCst) {
                    continue; // black hole: neither forwarded nor closed
                }
                if to.write_all(&buf[..n]).await.is_err() {
                    return;
                }
            }
        }
    }
}

#[tokio::test]
async fn pool_discards_a_silently_dead_connection() {
    let Some((_c, url)) = start().await else {
        return;
    };
    let real_port: u16 = url
        .split_whitespace()
        .find_map(|p| p.strip_prefix("port="))
        .unwrap()
        .parse()
        .unwrap();
    let proxy = Proxy::start(real_port).await;
    let proxied = format!(
        "host=127.0.0.1 port={} user=postgres password=postgres",
        proxy.port
    );
    let pool: PostgresPool = PostgresPool::builder(PostgresManager::new(&proxied))
        .max_size(1)
        .recycle_timeout(Duration::from_secs(1))
        .wait_timeout(Duration::from_secs(10))
        .build()
        .unwrap();

    let first: i32 = {
        let mut c = pool.get().await.unwrap();
        c.query_scalar("select pg_backend_pid()")
            .fetch_one()
            .await
            .unwrap()
    };

    // The network path dies without a FIN or RST: the idle client cannot tell.
    proxy.freeze_existing();
    tokio::time::sleep(Duration::from_millis(200)).await;

    // Without the liveness probe the dead connection is handed out and this hangs.
    let second = tokio::time::timeout(Duration::from_secs(4), async {
        let mut c = pool.get().await.unwrap();
        c.query_scalar::<i32>("select pg_backend_pid()")
            .fetch_one()
            .await
            .unwrap()
    })
    .await
    .expect("the pool handed out a dead connection");
    assert_ne!(first, second, "the dead connection must be replaced");
}

#[tokio::test]
async fn release_savepoint_of_an_aborted_transaction_fails() {
    let Some((_c, url)) = start().await else {
        return;
    };
    let mut db = PostgresConnection::connect(&url).await.unwrap();
    db.update("create table t (id int primary key)")
        .execute()
        .await
        .unwrap();

    let mut outer = db.begin().await.unwrap();
    outer
        .update("insert into t values (1)")
        .execute()
        .await
        .unwrap();
    let mut inner = outer.begin().await.unwrap();
    inner
        .update("insert into t values (2)")
        .execute()
        .await
        .unwrap();
    // A swallowed error aborts the whole transaction, savepoint included.
    assert!(
        inner
            .update("insert into t values (2)")
            .execute()
            .await
            .is_err()
    );
    // RELEASE SAVEPOINT is refused (25P02), so the failure is not lost.
    assert!(inner.commit().await.is_err());

    // The failed guard leaves a pending ROLLBACK TO the savepoint, which revives the
    // outer transaction with the work done before the savepoint intact.
    assert_eq!(count(&mut outer, "t").await, 1);
    outer.commit().await.unwrap();
    assert_eq!(count(&mut db, "t").await, 1);
}
