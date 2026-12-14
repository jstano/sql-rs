//! PostgreSQL array columns, `interval`, `inet` and `cidr`. The PostgreSQL tests are
//! skipped unless `RUN_DOCKER_TESTS` is set; the SQLite one always runs.

use sql_rs::postgres::PostgresConnection;
use sql_rs::sqlite::SqliteConnection;
use sql_rs::{Array, Error, Executor, FromRow, Interval, IpNetwork, Uuid, Value, chrono};
use std::net::IpAddr;
use testcontainers::runners::AsyncRunner;

async fn start() -> Option<(
    testcontainers::ContainerAsync<testcontainers_modules::postgres::Postgres>,
    PostgresConnection,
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
    let db = PostgresConnection::connect(&url).await.unwrap();
    Some((container, db))
}

#[derive(Debug, FromRow, PartialEq)]
struct Arrays {
    ints: Array<i32>,
    names: Array<String>,
    maybe: Array<Option<i64>>,
    opt: Option<Array<Uuid>>,
}

#[tokio::test]
async fn array_columns() {
    let Some((_c, mut db)) = start().await else {
        return;
    };
    let uid = |n: u128| Uuid::from_u128(n);
    let row: Arrays = db
        .query(
            "select array[1,2,3] as ints, array['a','b'] as names, \
             array[1,null,3]::bigint[] as maybe, \
             array[:u1::uuid, :u2::uuid] as opt",
        )
        .param("u1", uid(1))
        .param("u2", uid(2))
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(
        row,
        Arrays {
            ints: Array(vec![1, 2, 3]),
            names: Array(vec!["a".into(), "b".into()]),
            maybe: Array(vec![Some(1), None, Some(3)]),
            opt: Some(Array(vec![uid(1), uid(2)])),
        }
    );

    // Empty, NULL and the raw Value form.
    let row: Arrays = db
        .query(
            "select '{}'::int4[] as ints, '{}'::text[] as names, '{}'::int8[] as maybe, \
             null::uuid[] as opt",
        )
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(row.ints.len() + row.names.len() + row.maybe.len(), 0);
    assert_eq!(row.opt, None);
    let v: Value = db
        .query_map("select array[1,null]::int4[]", |row| {
            Ok(row.value(0)?.clone())
        })
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(v, Value::Array(vec![Value::I32(1), Value::Null]));

    // Other element types, multi-dimensional arrays (nested) and arrays in a tuple.
    let (b, t, f, nested): (Array<bool>, Array<String>, Array<f64>, Array<Array<i32>>) = db
        .query("select array[true,false], array['x y', 'null', ''], array[1.5::float8], array[[1,2],[3,4]]")
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(b.0, [true, false]);
    assert_eq!(t.0, ["x y", "null", ""]);
    assert_eq!(f.0, [1.5]);
    assert_eq!(nested.0, [Array(vec![1, 2]), Array(vec![3, 4])]);

    // A NULL element needs Array<Option<T>>.
    let err = db
        .query_scalar::<Array<i32>>("select array[1, null]")
        .fetch_one()
        .await;
    assert!(matches!(err, Err(Error::Conversion { .. })), "{err:?}");

    // An array read back can be bound again, and bytea stays bytes.
    db.batch("create table a (id int, xs int4[], bs bytea)")
        .await
        .unwrap();
    db.update("insert into a values (1, :xs, :bs)")
        .param("xs", Array(vec![Some(7_i32), None]))
        .param("bs", vec![1_u8, 2, 3])
        .execute()
        .await
        .unwrap();
    let (xs, bs): (Array<Option<i32>>, Vec<u8>) =
        db.query("select xs, bs from a").fetch_one().await.unwrap();
    assert_eq!((xs.0, bs), (vec![Some(7), None], vec![1, 2, 3]));
}

#[tokio::test]
async fn interval_round_trips() {
    let Some((_c, mut db)) = start().await else {
        return;
    };
    db.batch("create table iv (id int, v interval)")
        .await
        .unwrap();
    let cases = [
        Interval::new(0, 0, 0),
        Interval::new(14, 3, 1_500_000),
        Interval::new(-2, -5, -7),
        Interval::new(1, -1, 86_400_000_000 * 2),
    ];
    for (id, i) in cases.into_iter().enumerate() {
        db.update("insert into iv values (:id, :v)")
            .param("id", id as i32)
            .param("v", i)
            .execute()
            .await
            .unwrap();
    }
    let read: Vec<Interval> = db
        .query_scalar("select v from iv order by id")
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(read, cases);

    // Parsed by the server, read by us; and bound, then interpreted by the server.
    let i: Interval = db
        .query_scalar("select interval '1 year 2 mons 3 days 04:05:06.789'")
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(
        i,
        Interval::new(14, 3, (4 * 3600 + 5 * 60 + 6) * 1_000_000 + 789_000)
    );
    let text: String = db
        .query_scalar("select (:v::interval)::text")
        .param("v", Interval::new(14, -3, -1_500_000))
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(text, "1 year 2 mons -3 days -00:00:01.5");

    // chrono::Duration, typed NULL, and an array of intervals.
    let d: chrono::Duration = db
        .query_scalar("select interval '2 days 1 second'")
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(
        d,
        chrono::Duration::hours(48) + chrono::Duration::seconds(1)
    );
    let months = db
        .query_scalar::<chrono::Duration>("select interval '1 month'")
        .fetch_one()
        .await;
    assert!(matches!(months, Err(Error::Conversion { .. })));
    let bound = Interval::try_from(chrono::Duration::milliseconds(-2500)).unwrap();
    let echoed: Interval = db
        .query_scalar("select :v::interval")
        .param("v", bound)
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(echoed, Interval::new(0, 0, -2_500_000));
    let none: Option<Interval> = db
        .query_scalar("select :v::interval")
        .param("v", None::<Interval>)
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(none, None);
    let arr: Array<Option<Interval>> = db
        .query_scalar("select :v::interval[]")
        .param("v", Array(vec![Some(bound), None]))
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(arr.0, [Some(bound), None]);
    // Wrong target type fails instead of being misread.
    assert!(
        db.query_scalar::<i64>("select :v::int8")
            .param("v", bound)
            .fetch_one()
            .await
            .is_err()
    );
}

#[tokio::test]
async fn inet_and_cidr_round_trip() {
    let Some((_c, mut db)) = start().await else {
        return;
    };
    db.batch("create table n (id int, i inet, c cidr)")
        .await
        .unwrap();
    let net = |s: &str| s.parse::<IpNetwork>().unwrap();
    let rows = [
        ("10.1.2.3", "10.0.0.0/8"),
        ("192.168.1.5/24", "192.168.1.0/24"),
        ("2001:db8::1", "2001:db8::/32"),
        ("fe80::1/64", "::/0"),
    ];
    for (id, (i, c)) in rows.iter().enumerate() {
        db.update("insert into n values (:id, :i, :c)")
            .param("id", id as i32)
            .param("i", net(i))
            .param("c", net(c))
            .execute()
            .await
            .unwrap();
    }
    let read: Vec<(IpNetwork, IpNetwork)> = db
        .query("select i, c from n order by id")
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(
        read,
        rows.iter()
            .map(|(i, c)| (net(i), net(c)))
            .collect::<Vec<_>>()
    );
    // The server agrees on what was stored.
    let text: Vec<String> = db
        .query_scalar("select i::text || ' ' || c::text from n order by id")
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(
        text,
        [
            "10.1.2.3/32 10.0.0.0/8",
            "192.168.1.5/24 192.168.1.0/24",
            "2001:db8::1/128 2001:db8::/32",
            "fe80::1/64 ::/0"
        ]
    );

    // IpAddr binds and reads; a netmask makes it an error.
    let ip: IpAddr = "2001:db8::7".parse().unwrap();
    let echoed: IpAddr = db
        .query_scalar("select :v::inet")
        .param("v", ip)
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(echoed, ip);
    let masked = db
        .query_scalar::<IpAddr>("select i from n where id = 1")
        .fetch_one()
        .await;
    assert!(matches!(masked, Err(Error::Conversion { .. })));

    // Text still binds to inet/cidr (the server rejects bad cidr host bits).
    let found: i32 = db
        .query_scalar("select id from n where i = :v")
        .param("v", "10.1.2.3")
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(found, 0);
    assert!(
        db.update("insert into n values (9, null, :c)")
            .param("c", "10.0.0.1/8")
            .execute()
            .await
            .is_err()
    );
    assert!(
        db.query_scalar::<IpNetwork>("select :v::inet")
            .param("v", "not an address")
            .fetch_one()
            .await
            .is_err()
    );

    // Typed NULLs, arrays, and a wrong target type.
    let nulls: (Option<IpAddr>, Option<IpNetwork>) = db
        .query("select :a::inet, :b::cidr")
        .param("a", None::<IpAddr>)
        .param("b", None::<IpNetwork>)
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(nulls, (None, None));
    let arr: Array<IpNetwork> = db
        .query_scalar("select :v::cidr[]")
        .param("v", Array(vec![net("10.0.0.0/8"), net("::1/128")]))
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(arr.0, [net("10.0.0.0/8"), net("::1/128")]);
    assert!(
        db.query_scalar::<IpAddr>("select :v::text")
            .param("v", ip)
            .fetch_one()
            .await
            .is_err()
    );
}

#[tokio::test]
async fn sqlite_stores_ip_addresses_as_text() {
    let mut db = SqliteConnection::connect(":memory:").await.unwrap();
    db.batch("create table n (id integer, ip text)")
        .await
        .unwrap();
    let v4: IpAddr = "10.0.0.1".parse().unwrap();
    let v6: IpAddr = "2001:db8::1".parse().unwrap();
    let net: IpNetwork = "10.0.0.0/8".parse().unwrap();
    for (id, v) in [(1, Value::from(v4)), (2, v6.into()), (3, net.into())] {
        db.update("insert into n values (:id, :ip)")
            .param("id", id)
            .param("ip", v)
            .execute()
            .await
            .unwrap();
    }
    let text: Vec<String> = db
        .query_scalar("select ip from n order by id")
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(text, ["10.0.0.1", "2001:db8::1", "10.0.0.0/8"]);
    let a: Vec<IpAddr> = db
        .query_scalar("select ip from n where id < 3 order by id")
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(a, [v4, v6]);
    let n: IpNetwork = db
        .query_scalar("select ip from n where id = 3")
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(n, net);
    assert!(
        db.query_scalar::<IpAddr>("select ip from n where id = 3")
            .fetch_one()
            .await
            .is_err()
    );
    // Typed NULL, and intervals are not supported.
    db.update("insert into n values (4, :ip)")
        .param("ip", None::<IpAddr>)
        .execute()
        .await
        .unwrap();
    let none: Option<IpAddr> = db
        .query_scalar("select ip from n where id = 4")
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(none, None);
    let err = db
        .update("insert into n values (5, :ip)")
        .param("ip", Interval::new(1, 0, 0))
        .execute()
        .await;
    assert!(matches!(err, Err(Error::UnsupportedType(_))), "{err:?}");
}
