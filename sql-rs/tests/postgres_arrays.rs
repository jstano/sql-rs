//! PostgreSQL array parameters (`= any(:ids)`) and the parameter limit.
//! Skipped unless `RUN_DOCKER_TESTS` is set.

use sql_rs::postgres::PostgresConnection;
use sql_rs::{Array, Dialect, Error, Executor, Uuid};
use testcontainers::runners::AsyncRunner;

#[tokio::test]
async fn array_parameters() {
    if std::env::var("RUN_DOCKER_TESTS").is_err() {
        eprintln!("skipping: set RUN_DOCKER_TESTS=1 to run");
        return;
    }
    let container = testcontainers_modules::postgres::Postgres::default()
        .start()
        .await
        .expect("postgres container should start");
    let port = container.get_host_port_ipv4(5432).await.unwrap();
    let url = format!("host=localhost port={port} user=postgres password=postgres");
    let mut db = PostgresConnection::connect(&url).await.unwrap();

    db.batch(
        "create table t (id int primary key, big bigint, small smallint, name text, \
         label varchar(20), uid uuid, ok boolean, price numeric(10,2))",
    )
    .await
    .unwrap();
    let uid = |n: u128| Uuid::from_u128(n);
    for n in 1..=5_i32 {
        db.update("insert into t values (:id, :big, :small, :name, :label, :uid, :ok, :price)")
            .param("id", n)
            .param("big", i64::from(n) * 10_000_000_000)
            .param("small", n as i16)
            .param("name", format!("n{n}"))
            .param("label", format!("l{n}"))
            .param("uid", uid(n as u128))
            .param("ok", n % 2 == 0)
            .param("price", sql_rs::Decimal::new(n as i64 * 100, 2))
            .execute()
            .await
            .unwrap();
    }

    async fn ids(
        db: &mut impl Executor,
        column: &str,
        value: impl Into<sql_rs::Value>,
    ) -> Vec<i32> {
        db.query_scalar(format!(
            "select id from t where {column} = any(:v) order by id"
        ))
        .param("v", value)
        .fetch_all()
        .await
        .unwrap()
    }

    // Each Rust type adapts to the column's array type.
    assert_eq!(ids(&mut db, "id", Array(vec![2_i32, 4, 9])).await, [2, 4]);
    assert_eq!(ids(&mut db, "id", Array(vec![3_i64])).await, [3]);
    assert_eq!(
        ids(
            &mut db,
            "big",
            Array(vec![10_000_000_000_i64, 30_000_000_000])
        )
        .await,
        [1, 3]
    );
    assert_eq!(
        ids(&mut db, "big", Array(vec![20_000_000_000_i64])).await,
        [2]
    );
    assert_eq!(ids(&mut db, "small", Array(vec![1_i32, 5])).await, [1, 5]);
    assert_eq!(
        ids(&mut db, "name", Array(vec!["n1", "n5", "zz"])).await,
        [1, 5]
    );
    assert_eq!(
        ids(&mut db, "name", Array(vec!["n2".to_string()])).await,
        [2]
    );
    assert_eq!(ids(&mut db, "label", Array(vec!["l3", "l4"])).await, [3, 4]);
    assert_eq!(
        ids(&mut db, "uid", Array(vec![uid(2), uid(3), uid(99)])).await,
        [2, 3]
    );
    // Text that parses as a uuid binds to uuid[] too.
    assert_eq!(
        ids(&mut db, "uid", Array(vec![uid(4).to_string()])).await,
        [4]
    );
    assert_eq!(ids(&mut db, "ok", Array(vec![true])).await, [2, 4]);
    assert_eq!(
        ids(&mut db, "price", Array(vec![sql_rs::Decimal::new(300, 2)])).await,
        [3]
    );

    // An empty array is valid and matches nothing (an empty list is an error).
    assert_eq!(
        ids(&mut db, "id", Array::<i32>(vec![])).await,
        Vec::<i32>::new()
    );
    assert_eq!(
        ids(&mut db, "name", Array::<String>(vec![])).await,
        Vec::<i32>::new()
    );
    let empty_list = db
        .query_scalar::<i32>("select id from t where id in (:v)")
        .param("v", Vec::<i32>::new())
        .fetch_all()
        .await;
    assert!(matches!(empty_list, Err(Error::EmptyCollection(_))));

    // NULL elements are allowed (and never match `=`); a NULL array matches nothing.
    assert_eq!(
        ids(&mut db, "id", Array(vec![Some(1_i32), None, Some(2)])).await,
        [1, 2]
    );
    assert_eq!(
        ids(&mut db, "id", None::<Array<i32>>).await,
        Vec::<i32>::new()
    );

    // The same array can be used twice, and next to ordinary parameters.
    let twice: Vec<i32> = db
        .query_scalar("select id from t where id = any(:v) and id + 1 = any(:v) and name <> :skip")
        .param("v", Array(vec![1_i32, 2]))
        .param("skip", "n9")
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(twice, [1]);

    // Wrong element types fail instead of being misread.
    let wrong = db
        .query_scalar::<i32>("select id from t where id = any(:v)")
        .param("v", Array(vec!["not a number"]))
        .fetch_all()
        .await;
    assert!(wrong.is_err());

    // 70,000 elements: an array is one parameter, a list is over the limit.
    let many: Vec<i32> = (1..=70_000).collect();
    let n: i64 = db
        .query_scalar("select count(*) from generate_series(1, 70000) g where g = any(:ids)")
        .param("ids", Array(many.clone()))
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(n, 70_000);
    let err = db
        .query_scalar::<i64>("select count(*) from generate_series(1, 70000) g where g in (:ids)")
        .param("ids", many)
        .fetch_one()
        .await
        .expect_err("a list over the limit must fail");
    assert!(
        matches!(
            err,
            Error::TooManyParameters {
                count: 70_000,
                limit: 65_535
            }
        ),
        "{err}"
    );
    assert!(err.to_string().contains("array"));

    // Exactly at the limit still works.
    let limit = Dialect::Postgres.max_parameters();
    let n: i64 = db
        .query_scalar("select count(*) from generate_series(1, 65535) g where g in (:ids)")
        .param("ids", (1..=limit as i32).collect::<Vec<_>>())
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(n, limit as i64);

    // Batches and transactions go through the same check.
    let mut tx = db.begin().await.unwrap();
    let batch = tx
        .update("delete from t where id in (:ids)")
        .execute_batch([[("ids", vec![0_i32; limit + 1])]])
        .await;
    assert!(matches!(batch, Err(Error::TooManyParameters { .. })));
    tx.rollback().await.unwrap();
}
