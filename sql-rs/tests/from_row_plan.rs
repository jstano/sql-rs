//! `#[derive(FromRow)]` resolves columns once per query; checked against SQLite.
#![cfg(feature = "sqlite")]

use sql_rs::sqlite::SqliteConnection;
use sql_rs::{Executor, FromRow};

#[derive(Debug, PartialEq, FromRow)]
struct Item {
    id: i64,
    #[sql(rename = "item_name")]
    name: String,
    #[sql(skip)]
    extra: u8,
}

#[tokio::test]
async fn derive_uses_rename_skip_and_case_insensitive_columns() {
    let mut db = SqliteConnection::connect(":memory:").await.unwrap();
    let items: Vec<Item> = db
        .query("select 1 as ID, 'a' as Item_Name union all select 2, 'b' order by 1")
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(
        items,
        vec![
            Item {
                id: 1,
                name: "a".into(),
                extra: 0
            },
            Item {
                id: 2,
                name: "b".into(),
                extra: 0
            },
        ]
    );
}

#[tokio::test]
async fn derive_reports_missing_and_mismatched_columns() {
    let mut db = SqliteConnection::connect(":memory:").await.unwrap();
    let err = db
        .query::<Item>("select 1 as id")
        .fetch_all()
        .await
        .unwrap_err();
    assert!(
        matches!(err, sql_rs::Error::NoSuchColumn(ref n) if n == "item_name"),
        "{err}"
    );

    let err = db
        .query::<Item>("select 'x' as id, 'a' as item_name")
        .fetch_one()
        .await
        .unwrap_err();
    assert_eq!(
        err.to_string(),
        "cannot convert column \"id\" (Text) to i64"
    );
}
