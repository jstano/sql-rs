//! Backend-agnostic core of sql-rs.
//!
//! A small async wrapper for PostgreSQL, SQL Server and SQLite: write SQL with `:name`
//! parameters, bind values by name, and map rows into your own types.
//!
//! ```ignore
//! let users: Vec<User> = conn
//!     .query::<User>("select id, name from users where status = :status and id in (:ids)")
//!     .param("status", "ACTIVE")
//!     .param("ids", vec![1_i64, 2, 3])
//!     .fetch_all()
//!     .await?;
//!
//! let mut tx = conn.begin().await?;
//! tx.update("delete from users where id = :id").param("id", 1_i64).execute().await?;
//! tx.commit().await?; // dropping `tx` instead rolls back
//! ```

mod bulk;
mod error;
mod executor;
mod from_row;
mod migrate;
mod named;
mod params;
mod pool;
mod row;
mod special;
mod statement;
mod trace;
mod transaction;
mod value;
#[cfg(feature = "json")]
mod value_json;
#[cfg(feature = "time")]
mod value_time;

pub use bulk::BulkInsert;
pub use error::{DatabaseError, DatabaseErrorKind, Error, Result};
pub use executor::{Dialect, Executor, RowStream};
pub use from_row::{ColumnPlan, FromRow};
pub use migrate::{
    DEFAULT_MIGRATION_TABLE, Migration, MigrationReport, MigrationState, MigrationStatus, Migrator,
};
pub use named::rewrite_named_parameters;
pub use params::{BooleanMode, IntoParams, Params};
pub use pool::{
    ConnectionManager, DEFAULT_TIMEOUT, Pool, PoolBuilder, PoolStatus, PooledConnection,
};
pub use row::{ColumnIndex, Row};
pub use special::{Interval, IpNetwork};
pub use statement::{Query, Update};
pub use trace::{set_slow_statement_threshold, slow_statement_threshold};
pub use transaction::{
    IsolationLevel, Transaction, TransactionOptions, TxState, reset_transaction,
};
pub use value::{Array, NullKind, Value, ValueType};
#[cfg(feature = "json")]
pub use value_json::Json;

pub use chrono;
pub use futures_util::future::BoxFuture;
pub use futures_util::{self, Stream, StreamExt, TryStreamExt};
pub use rust_decimal::Decimal;
pub use uuid::Uuid;

#[cfg(feature = "json")]
pub use serde_json;
#[cfg(feature = "time")]
pub use time;
