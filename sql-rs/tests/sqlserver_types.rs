//! SQL Server type tests: `money` / `smallmoney` read as `Decimal`, and `xml`.
//! Ignored by default (amd64-only image, see AGENTS.md); also needs `RUN_DOCKER_TESTS`.

use sql_rs::sqlserver::SqlServerConnection;
use sql_rs::{Decimal, Executor};
use testcontainers::runners::AsyncRunner;

fn dec(s: &str) -> Decimal {
    s.parse().unwrap()
}

#[tokio::test]
#[ignore]
async fn sqlserver_types() {
    if std::env::var("RUN_DOCKER_TESTS").is_err() {
        eprintln!("skipping sqlserver_types: set RUN_DOCKER_TESTS=1 to run");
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

    // money / smallmoney, nullable (MONEYN) and NOT NULL (fixed length) columns.
    db.batch(
        "create table ty_money (id int primary key, m money null, s smallmoney null, \
         mn money not null default 0, sn smallmoney not null default 0)",
    )
    .await
    .unwrap();
    db.batch(
        "insert into ty_money (id, m, s, mn, sn) values \
         (1, 0.0001, 0.0001, 0.0001, 0.0001), \
         (2, 1.1, 1.1, 1.1, 1.1), \
         (3, -1.1, -1.1, -1.1, -1.1), \
         (4, 922337203685477.5807, 214748.3647, 922337203685477.5807, 214748.3647), \
         (5, -922337203685477.5808, -214748.3648, -922337203685477.5808, -214748.3648), \
         (6, null, null, 0, 0)",
    )
    .await
    .unwrap();

    // Exact (below 2^51 scaled; smallmoney always).
    for (id, m, s) in [
        (1, "0.0001", "0.0001"),
        (2, "1.1", "1.1"),
        (3, "-1.1", "-1.1"),
    ] {
        let got: Decimal = db
            .query_scalar("select m from ty_money where id = :id")
            .param("id", id)
            .fetch_one()
            .await
            .unwrap();
        assert_eq!(got, dec(m), "money id {id}");
        let got: Decimal = db
            .query_scalar("select mn from ty_money where id = :id")
            .param("id", id)
            .fetch_one()
            .await
            .unwrap();
        assert_eq!(got, dec(m), "not null money id {id}");
        for col in ["s", "sn"] {
            let got: Decimal = db
                .query_scalar(format!("select {col} from ty_money where id = :id"))
                .param("id", id)
                .fetch_one()
                .await
                .unwrap();
            assert_eq!(got, dec(s), "smallmoney {col} id {id}");
        }
    }

    // smallmoney extremes are exact.
    let hi: Decimal = db
        .query_scalar("select s from ty_money where id = 4")
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(hi, dec("214748.3647"));
    let lo: Decimal = db
        .query_scalar("select s from ty_money where id = 5")
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(lo, dec("-214748.3648"));

    // money extremes: tiberius decodes through f64, so only the nearest f64 comes back.
    for (id, exact) in [(4, "922337203685477.5807"), (5, "-922337203685477.5808")] {
        let got: Decimal = db
            .query_scalar("select m from ty_money where id = :id")
            .param("id", id)
            .fetch_one()
            .await
            .unwrap();
        assert!(
            (got - dec(exact)).abs() < Decimal::ONE,
            "money extreme id {id}: {got}"
        );
    }

    // The row value is a Decimal now, but reading it as f64 still works.
    let f: f64 = db
        .query_scalar("select m from ty_money where id = 2")
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(f, 1.1);

    // NULL money / smallmoney.
    let m: Option<Decimal> = db
        .query_scalar("select m from ty_money where id = 6")
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(m, None);
    let s: Option<Decimal> = db
        .query_scalar("select s from ty_money where id = 6")
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(s, None);

    // A Decimal binds to a money column and reads back unchanged.
    db.update("insert into ty_money (id, m, s) values (7, :m, :s)")
        .param("m", dec("12345.6789"))
        .param("s", dec("-9.0001"))
        .execute()
        .await
        .unwrap();
    let (m, s): (Decimal, Decimal) = db
        .query("select m, s from ty_money where id = 7")
        .fetch_one()
        .await
        .unwrap();
    assert_eq!((m, s), (dec("12345.6789"), dec("-9.0001")));

    // xml: text binds to an xml column (implicit nvarchar -> xml) and reads back as text.
    db.batch("create table ty_xml (id int primary key, x xml null)")
        .await
        .unwrap();
    let doc = "<doc><name>Zoë 日本語</name><n v=\"1\"/></doc>";
    db.update("insert into ty_xml (id, x) values (1, :x)")
        .param("x", doc)
        .execute()
        .await
        .unwrap();
    db.update("insert into ty_xml (id, x) values (2, :x)")
        .param("x", None::<String>)
        .execute()
        .await
        .unwrap();
    let got: String = db
        .query_scalar("select x from ty_xml where id = 1")
        .fetch_one()
        .await
        .unwrap();
    assert!(got.contains("Zoë 日本語"), "{got}");
    assert!(got.starts_with("<doc>"), "{got}");
    let none: Option<String> = db
        .query_scalar("select x from ty_xml where id = 2")
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(none, None);
    // A server-built xml value (FOR XML / cast) reads too.
    let built: String = db
        .query_scalar("select cast('<a>b</a>' as xml)")
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(built, "<a>b</a>");
}
