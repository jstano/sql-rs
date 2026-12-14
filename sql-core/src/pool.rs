//! Connection pooling: a thin layer over [`bb8`] that reports errors as [`Error`],
//! runs session setup on new connections, and never leaves a returned connection sitting
//! in a transaction (which would hold its locks until the next borrower).

use crate::{
    BooleanMode, Dialect, Error, Executor, Result, RowStream, TxState, Value, reset_transaction,
};
use futures_util::future::BoxFuture;
use std::future::Future;
use std::ops::{Deref, DerefMut};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Default for the wait, create, recycle and rollback timeouts.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);
const DEFAULT_MAX_SIZE: u32 = 10;
const DEFAULT_IDLE_TIMEOUT: Duration = Duration::from_secs(10 * 60);
const DEFAULT_MAX_LIFETIME: Duration = Duration::from_secs(30 * 60);
/// How often idle and expired connections are looked for, at most.
const MAX_REAPER_INTERVAL: Duration = Duration::from_secs(30);
/// Stands in for "no timeout".
const FOREVER: Duration = Duration::from_secs(100 * 365 * 24 * 60 * 60);

/// Opens and checks the connections of a [`Pool`]. Backends implement this.
pub trait ConnectionManager: Send + Sync + 'static {
    type Connection: Executor + 'static;

    fn connect(&self) -> impl Future<Output = Result<Self::Connection>> + Send;

    /// Verifies that a connection is usable before it is handed out.
    fn check(&self, conn: &mut Self::Connection) -> impl Future<Output = Result<()>> + Send;

    /// A cheap, non-blocking test for a connection known to be dead.
    fn is_closed(&self, _conn: &mut Self::Connection) -> bool {
        false
    }
}

type Hook<C> = Box<dyn for<'c> Fn(&'c mut C) -> BoxFuture<'c, Result<()>> + Send + Sync>;
type LastError = Arc<Mutex<Option<String>>>;

/// Adapts a [`ConnectionManager`] to bb8, adding session setup and timeouts.
struct Adapter<M: ConnectionManager> {
    manager: M,
    init_sql: Vec<String>,
    after_connect: Option<Hook<M::Connection>>,
    create_timeout: Option<Duration>,
    recycle_timeout: Option<Duration>,
    /// Skip `check` for connections returned to the pool more recently than this.
    check_after_idle: Option<Duration>,
    /// bb8 does not pass connection errors on to `get`, so they are kept here.
    last_error: LastError,
}

async fn within<T>(limit: Option<Duration>, work: impl Future<Output = Result<T>>) -> Result<T> {
    match limit {
        Some(limit) => tokio::time::timeout(limit, work)
            .await
            .unwrap_or_else(|elapsed| Err(Error::driver(elapsed))),
        None => work.await,
    }
}

impl<M: ConnectionManager> Adapter<M> {
    async fn open(&self) -> Result<M::Connection> {
        let mut conn = self.manager.connect().await?;
        for sql in &self.init_sql {
            conn.batch(sql).await?;
        }
        if let Some(hook) = &self.after_connect {
            hook(&mut conn).await?;
        }
        Ok(conn)
    }

    fn record<T>(&self, result: &Result<T>) {
        *self.last_error.lock().expect("not poisoned") =
            result.as_ref().err().map(ToString::to_string);
    }
}

impl<M: ConnectionManager> bb8::ManageConnection for Adapter<M> {
    type Connection = M::Connection;
    type Error = Error;

    async fn connect(&self) -> Result<M::Connection> {
        // Boxed because driver connect futures can be large enough to overflow a
        // 2 MiB thread stack in debug builds when moved through several wrappers.
        let result = within(self.create_timeout, Box::pin(self.open())).await;
        self.record(&result);
        result
    }

    async fn is_valid(&self, conn: &mut M::Connection) -> Result<()> {
        let result = within(self.recycle_timeout, async {
            reset_transaction(conn).await?;
            // A connection the pool never saw returned has no idle time: check it.
            let recent = matches!(
                (self.check_after_idle, conn.tx_state().idle_for()),
                (Some(threshold), Some(idle)) if idle < threshold
            );
            if recent {
                Ok(())
            } else {
                self.manager.check(conn).await
            }
        })
        .await;
        self.record(&result);
        result
    }

    fn has_broken(&self, conn: &mut M::Connection) -> bool {
        // bb8 calls this when a connection comes back, which is when idling starts.
        conn.tx_state().mark_returned();
        conn.tx_state().is_dirty() || self.manager.is_closed(conn)
    }
}

/// How full a [`Pool`] is.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct PoolStatus {
    /// Connections currently open.
    pub size: u32,
    /// Open connections nobody is using.
    pub idle: u32,
    pub max_size: u32,
}

/// A connection pool. Cloning is cheap and shares the pool.
///
/// Requires a Tokio runtime with the time driver enabled (the `#[tokio::main]`
/// default).
pub struct Pool<M: ConnectionManager> {
    /// `None` once closed.
    inner: Arc<Mutex<Option<bb8::Pool<Adapter<M>>>>>,
    last_error: LastError,
    max_size: u32,
    rollback_timeout: Duration,
}

impl<M: ConnectionManager> Clone for Pool<M> {
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
            last_error: self.last_error.clone(),
            max_size: self.max_size,
            rollback_timeout: self.rollback_timeout,
        }
    }
}

impl<M: ConnectionManager> Pool<M> {
    pub fn builder(manager: M) -> PoolBuilder<M> {
        PoolBuilder {
            manager,
            max_size: DEFAULT_MAX_SIZE,
            min_idle: None,
            idle_timeout: Some(DEFAULT_IDLE_TIMEOUT),
            max_lifetime: Some(DEFAULT_MAX_LIFETIME),
            wait_timeout: Some(DEFAULT_TIMEOUT),
            create_timeout: Some(DEFAULT_TIMEOUT),
            recycle_timeout: Some(DEFAULT_TIMEOUT),
            rollback_timeout: DEFAULT_TIMEOUT,
            test_on_check_out: true,
            check_after_idle: None,
            init_sql: Vec::new(),
            after_connect: None,
        }
    }

    fn current(&self) -> Option<bb8::Pool<Adapter<M>>> {
        self.inner.lock().expect("not poisoned").clone()
    }

    /// Borrows a connection. The wait timeout covers waiting for a free slot as well
    /// as opening and checking a connection.
    pub async fn get(&self) -> Result<PooledConnection<M>> {
        let pool = self.current().ok_or(Error::PoolClosed)?;
        match pool.get_owned().await {
            Ok(conn) => Ok(PooledConnection {
                conn: Some(conn),
                rollback_timeout: self.rollback_timeout,
            }),
            Err(bb8::RunError::User(error)) => Err(error),
            Err(bb8::RunError::TimedOut) => Err(Error::PoolTimeout {
                last_error: self.last_error.lock().expect("not poisoned").clone(),
            }),
        }
    }

    pub fn status(&self) -> PoolStatus {
        let state = self.current().map(|pool| pool.state());
        PoolStatus {
            size: state.as_ref().map_or(0, |s| s.connections),
            idle: state.as_ref().map_or(0, |s| s.idle_connections),
            max_size: self.max_size,
        }
    }

    /// Closes the pool: later [`get`](Self::get) calls fail, and connections are closed
    /// once they are no longer borrowed.
    pub fn close(&self) {
        self.inner.lock().expect("not poisoned").take();
    }
}

/// Configures a [`Pool`].
///
/// | setting | default |
/// | --- | --- |
/// | `max_size` | 10 |
/// | `min_idle` | none |
/// | `idle_timeout` | 10 minutes |
/// | `max_lifetime` | 30 minutes |
/// | `wait_timeout`, `create_timeout`, `recycle_timeout`, `rollback_timeout` | 30 seconds |
/// | `test_on_check_out` | `true` |
/// | `check_after_idle` | none (check every checkout) |
#[must_use]
pub struct PoolBuilder<M: ConnectionManager> {
    manager: M,
    max_size: u32,
    min_idle: Option<u32>,
    idle_timeout: Option<Duration>,
    max_lifetime: Option<Duration>,
    wait_timeout: Option<Duration>,
    create_timeout: Option<Duration>,
    recycle_timeout: Option<Duration>,
    rollback_timeout: Duration,
    test_on_check_out: bool,
    check_after_idle: Option<Duration>,
    init_sql: Vec<String>,
    after_connect: Option<Hook<M::Connection>>,
}

impl<M: ConnectionManager> PoolBuilder<M> {
    pub fn max_size(mut self, max_size: u32) -> Self {
        self.max_size = max_size;
        self
    }

    /// Keeps at least this many idle connections open, replacing them in the
    /// background.
    pub fn min_idle(mut self, min_idle: impl Into<Option<u32>>) -> Self {
        self.min_idle = min_idle.into();
        self
    }

    /// Closes connections that have been idle this long. `None` keeps them.
    pub fn idle_timeout(mut self, timeout: impl Into<Option<Duration>>) -> Self {
        self.idle_timeout = timeout.into();
        self
    }

    /// Replaces connections once they are this old. `None` keeps them.
    pub fn max_lifetime(mut self, lifetime: impl Into<Option<Duration>>) -> Self {
        self.max_lifetime = lifetime.into();
        self
    }

    /// How long [`Pool::get`] may take. `None` waits indefinitely.
    pub fn wait_timeout(mut self, timeout: impl Into<Option<Duration>>) -> Self {
        self.wait_timeout = timeout.into();
        self
    }

    /// Limit for opening a connection, including session setup.
    pub fn create_timeout(mut self, timeout: impl Into<Option<Duration>>) -> Self {
        self.create_timeout = timeout.into();
        self
    }

    /// Limit for checking a connection before it is handed out.
    pub fn recycle_timeout(mut self, timeout: impl Into<Option<Duration>>) -> Self {
        self.recycle_timeout = timeout.into();
        self
    }

    /// Whether [`ConnectionManager::check`] runs each time [`Pool::get`] hands out an
    /// idle connection (default `true`). On SQL Server the check is a `SELECT 1` round
    /// trip per `get`.
    ///
    /// Turning it off saves that round trip, but a connection whose socket died
    /// silently (a firewall dropping idle flows, a server restart) is handed out as if
    /// healthy and the first statement on it fails. Only a connection the driver
    /// already knows is closed ([`ConnectionManager::is_closed`]) is still discarded,
    /// and `max_lifetime` / `idle_timeout` bound how long a dead one can linger. A
    /// transaction left open by a returned connection is still rolled back or the
    /// connection discarded, with or without the check.
    pub fn test_on_check_out(mut self, test: bool) -> Self {
        self.test_on_check_out = test;
        self
    }

    /// Runs the check only for connections that have sat idle in the pool at least
    /// this long; ones returned more recently are handed out untested. `None` (the
    /// default) checks every checkout. Ignored when
    /// [`test_on_check_out`](Self::test_on_check_out) is `false`.
    ///
    /// A middle ground for busy pools: a hot connection saves the round trip, while one
    /// that idled long enough to be dropped by a middlebox is still verified. What you
    /// lose is the same as for `test_on_check_out(false)`, but only within the
    /// threshold: a socket that dies right after use is handed out untested.
    pub fn check_after_idle(mut self, idle: impl Into<Option<Duration>>) -> Self {
        self.check_after_idle = idle.into();
        self
    }

    /// Limit for rolling back a transaction left open on a returned connection; the
    /// connection is closed if it is exceeded.
    pub fn rollback_timeout(mut self, timeout: Duration) -> Self {
        self.rollback_timeout = timeout;
        self
    }

    /// SQL run on every new connection, such as `set search_path to app`. May be called
    /// repeatedly. Use this for `SET` statements: it runs them directly, whereas on SQL
    /// Server a `SET` issued through [`Executor::update`] does not outlive the call.
    pub fn init_sql(mut self, sql: impl Into<String>) -> Self {
        self.init_sql.push(sql.into());
        self
    }

    /// Runs `hook` on every new connection, after any [`init_sql`](Self::init_sql).
    /// An error discards the connection.
    ///
    /// ```ignore
    /// builder.after_connect(|conn| Box::pin(async move {
    ///     conn.update("insert into session_log default values").execute().await?;
    ///     Ok(())
    /// }))
    /// ```
    pub fn after_connect<F>(mut self, hook: F) -> Self
    where
        F: for<'c> Fn(&'c mut M::Connection) -> BoxFuture<'c, Result<()>> + Send + Sync + 'static,
    {
        self.after_connect = Some(Box::new(hook));
        self
    }

    /// Creates the pool without waiting for any connection; `min_idle` connections are
    /// opened in the background. Must be called within a Tokio runtime.
    pub fn build(self) -> Result<Pool<M>> {
        let invalid = Error::InvalidPoolConfig;
        if self.max_size == 0 {
            return Err(invalid("max_size must be at least 1"));
        }
        if self.min_idle.is_some_and(|min| min > self.max_size) {
            return Err(invalid("min_idle must not exceed max_size"));
        }
        let durations = [
            self.idle_timeout,
            self.max_lifetime,
            self.wait_timeout,
            self.create_timeout,
            self.recycle_timeout,
            Some(self.rollback_timeout),
            self.check_after_idle,
        ];
        if durations.into_iter().flatten().any(|d| d.is_zero()) {
            return Err(invalid("timeouts and lifetimes must be greater than zero"));
        }
        if tokio::runtime::Handle::try_current().is_err() {
            return Err(invalid("a pool must be built within a Tokio runtime"));
        }

        let reaper_rate = [self.idle_timeout, self.max_lifetime]
            .into_iter()
            .flatten()
            .fold(MAX_REAPER_INTERVAL, Duration::min);
        let last_error = LastError::default();
        let adapter = Adapter {
            manager: self.manager,
            init_sql: self.init_sql,
            after_connect: self.after_connect,
            create_timeout: self.create_timeout,
            recycle_timeout: self.recycle_timeout,
            check_after_idle: self.check_after_idle,
            last_error: last_error.clone(),
        };
        let pool = bb8::Pool::builder()
            .max_size(self.max_size)
            .min_idle(self.min_idle)
            .idle_timeout(self.idle_timeout)
            .max_lifetime(self.max_lifetime)
            .test_on_check_out(self.test_on_check_out)
            .connection_timeout(self.wait_timeout.unwrap_or(FOREVER))
            .reaper_rate(reaper_rate)
            .build_unchecked(adapter);

        Ok(Pool {
            inner: Arc::new(Mutex::new(Some(pool))),
            last_error,
            max_size: self.max_size,
            rollback_timeout: self.rollback_timeout,
        })
    }
}

/// A borrowed connection; it is an [`Executor`] and goes back to the pool on drop.
///
/// If it is dropped while a transaction is still open, the rollback is sent right away
/// from a spawned task and the connection is returned afterwards. If that fails, or no
/// runtime is available, the connection is closed instead.
pub struct PooledConnection<M: ConnectionManager> {
    /// `None` only during drop.
    conn: Option<bb8::PooledConnection<'static, Adapter<M>>>,
    rollback_timeout: Duration,
}

impl<M: ConnectionManager> Deref for PooledConnection<M> {
    type Target = M::Connection;

    fn deref(&self) -> &M::Connection {
        self.conn.as_ref().expect("present until drop")
    }
}

impl<M: ConnectionManager> DerefMut for PooledConnection<M> {
    fn deref_mut(&mut self) -> &mut M::Connection {
        self.conn.as_mut().expect("present until drop")
    }
}

impl<M: ConnectionManager> Drop for PooledConnection<M> {
    fn drop(&mut self) {
        let Some(mut conn) = self.conn.take() else {
            return;
        };
        if !conn.tx_state().is_dirty() {
            return; // dropping `conn` returns it to the pool
        }
        // Either way, `has_broken` discards the connection if it is still dirty when
        // `conn` is dropped.
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            let limit = self.rollback_timeout;
            runtime.spawn(async move {
                let _ = tokio::time::timeout(limit, reset_transaction(&mut *conn)).await;
            });
        }
    }
}

impl<M: ConnectionManager> Executor for PooledConnection<M> {
    fn dialect(&self) -> Dialect {
        (**self).dialect()
    }

    fn boolean_mode(&self) -> BooleanMode {
        (**self).boolean_mode()
    }

    fn tx_state(&mut self) -> &mut TxState {
        (**self).tx_state()
    }

    fn stream_rows(&mut self, sql: String, params: Vec<Value>) -> RowStream<'_> {
        (**self).stream_rows(sql, params)
    }

    fn run(&mut self, sql: String, params: Vec<Value>) -> impl Future<Output = Result<u64>> + Send {
        (**self).run(sql, params)
    }

    fn batch(&mut self, sql: &str) -> impl Future<Output = Result<()>> + Send {
        (**self).batch(sql)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    #[derive(Default, Clone)]
    struct Log {
        sql: Arc<Mutex<Vec<String>>>,
        created: Arc<AtomicUsize>,
        fail_connect: Arc<AtomicBool>,
        fail_rollback: Arc<AtomicBool>,
        hang_rollback: Arc<AtomicBool>,
        hang_begin: Arc<AtomicBool>,
        fail_checks: Arc<AtomicUsize>,
        checks: Arc<AtomicUsize>,
    }

    impl Log {
        fn sql(&self) -> Vec<String> {
            self.sql.lock().unwrap().clone()
        }
        fn checks(&self) -> usize {
            self.checks.load(Ordering::SeqCst)
        }
        fn created(&self) -> usize {
            self.created.load(Ordering::SeqCst)
        }
    }

    struct Fake {
        log: Log,
        tx: TxState,
    }

    impl Executor for Fake {
        fn dialect(&self) -> Dialect {
            Dialect::Postgres
        }
        fn tx_state(&mut self) -> &mut TxState {
            &mut self.tx
        }
        fn stream_rows(&mut self, _: String, _: Vec<Value>) -> RowStream<'_> {
            Box::pin(futures_util::stream::empty())
        }
        async fn run(&mut self, _: String, _: Vec<Value>) -> Result<u64> {
            Ok(0)
        }
        async fn batch(&mut self, sql: &str) -> Result<()> {
            if sql == "ROLLBACK" {
                if self.log.fail_rollback.load(Ordering::SeqCst) {
                    return Err(Error::NoRows);
                }
                if self.log.hang_rollback.load(Ordering::SeqCst) {
                    std::future::pending::<()>().await;
                }
            }
            self.log.sql.lock().unwrap().push(sql.to_string());
            // Hangs after "sending", as a server that is slow to reply does.
            if sql == "BEGIN" && self.log.hang_begin.load(Ordering::SeqCst) {
                std::future::pending::<()>().await;
            }
            Ok(())
        }
    }

    struct FakeManager(Log);

    impl ConnectionManager for FakeManager {
        type Connection = Fake;

        async fn connect(&self) -> Result<Fake> {
            if self.0.fail_connect.load(Ordering::SeqCst) {
                return Err(Error::UnsupportedType("bad password".into()));
            }
            self.0.created.fetch_add(1, Ordering::SeqCst);
            Ok(Fake {
                log: self.0.clone(),
                tx: TxState::default(),
            })
        }

        async fn check(&self, _: &mut Fake) -> Result<()> {
            self.0.checks.fetch_add(1, Ordering::SeqCst);
            let failing =
                self.0
                    .fail_checks
                    .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1));
            if failing.is_ok() {
                return Err(Error::NoRows);
            }
            Ok(())
        }
    }

    const SHORT: Duration = Duration::from_millis(100);

    fn builder(log: &Log) -> PoolBuilder<FakeManager> {
        Pool::builder(FakeManager(log.clone()))
            .max_size(1)
            .wait_timeout(SHORT)
    }

    async fn pause() {
        tokio::time::sleep(SHORT * 4).await;
    }

    /// Returns a connection to the pool with a transaction still open.
    async fn leak_transaction(pool: &Pool<FakeManager>) {
        let mut conn = pool.get().await.unwrap();
        let tx = conn.begin().await.unwrap();
        drop(tx);
    }

    #[tokio::test]
    async fn returning_an_open_transaction_rolls_back_immediately() {
        let log = Log::default();
        let pool = builder(&log).build().unwrap();
        leak_transaction(&pool).await;
        pause().await; // no further borrow of the pool

        assert_eq!(log.sql(), ["BEGIN", "ROLLBACK"]);
        let _conn = pool.get().await.unwrap();
        assert_eq!(log.created(), 1, "connection reused");
    }

    #[tokio::test]
    async fn failed_rollback_discards_the_connection() {
        let log = Log::default();
        log.fail_rollback.store(true, Ordering::SeqCst);
        let pool = builder(&log).build().unwrap();
        leak_transaction(&pool).await;

        let _conn = pool.get().await.unwrap();
        assert_eq!(log.created(), 2, "replaced");
    }

    #[tokio::test]
    async fn hanging_rollback_discards_the_connection() {
        let log = Log::default();
        log.hang_rollback.store(true, Ordering::SeqCst);
        let pool = builder(&log).rollback_timeout(SHORT).build().unwrap();
        leak_transaction(&pool).await;
        pause().await;

        let _conn = pool.get().await.unwrap();
        assert_eq!(log.created(), 2, "replaced");
    }

    async fn cancel_begin(conn: &mut impl Executor) {
        let begin = tokio::time::timeout(SHORT, conn.begin()).await;
        assert!(begin.is_err(), "timed out");
    }

    #[tokio::test]
    async fn cancelled_begin_is_rolled_back_before_the_next_statement() {
        let log = Log::default();
        log.hang_begin.store(true, Ordering::SeqCst);
        let pool = builder(&log).build().unwrap();
        let mut conn = pool.get().await.unwrap();
        cancel_begin(&mut *conn).await;

        conn.update("delete from t").execute().await.unwrap();
        assert_eq!(log.sql(), ["BEGIN", "ROLLBACK"]);
    }

    #[tokio::test]
    async fn returning_a_cancelled_begin_rolls_back_immediately() {
        let log = Log::default();
        log.hang_begin.store(true, Ordering::SeqCst);
        let pool = builder(&log).build().unwrap();
        let mut conn = pool.get().await.unwrap();
        cancel_begin(&mut *conn).await;
        drop(conn);
        pause().await;

        assert_eq!(log.sql(), ["BEGIN", "ROLLBACK"]);
    }

    #[tokio::test]
    async fn returning_an_idle_connection_sends_nothing() {
        let log = Log::default();
        let pool = builder(&log).build().unwrap();
        drop(pool.get().await.unwrap());
        pause().await;
        assert!(log.sql().is_empty());
        assert_eq!(
            pool.status(),
            PoolStatus {
                size: 1,
                idle: 1,
                max_size: 1
            }
        );
    }

    #[tokio::test]
    async fn exhausted_and_closed_pools_return_errors() {
        let pool = builder(&Log::default()).build().unwrap();
        let held = pool.get().await.unwrap();
        assert!(matches!(
            pool.get().await,
            Err(Error::PoolTimeout { last_error: None })
        ));
        drop(held);
        pool.close();
        assert!(matches!(pool.get().await, Err(Error::PoolClosed)));
    }

    #[tokio::test]
    async fn connection_errors_are_reported_with_the_timeout() {
        let log = Log::default();
        log.fail_connect.store(true, Ordering::SeqCst);
        let pool = builder(&log).build().unwrap();

        let error = pool.get().await.err().unwrap();
        assert!(error.to_string().contains("bad password"), "{error}");
    }

    #[tokio::test]
    async fn session_setup_runs_once_per_connection() {
        let log = Log::default();
        let pool = builder(&log)
            .init_sql("set a")
            .init_sql("set b")
            .after_connect(|conn| Box::pin(async move { conn.batch("hook").await }))
            .build()
            .unwrap();
        drop(pool.get().await.unwrap());
        drop(pool.get().await.unwrap());
        assert_eq!(log.sql(), ["set a", "set b", "hook"]);
    }

    #[tokio::test]
    async fn old_connections_are_replaced() {
        let log = Log::default();
        let pool = builder(&log).max_lifetime(SHORT).build().unwrap();
        drop(pool.get().await.unwrap());
        pause().await;
        drop(pool.get().await.unwrap());
        assert_eq!(log.created(), 2);
    }

    #[tokio::test]
    async fn idle_connections_are_closed() {
        let log = Log::default();
        let pool = builder(&log).idle_timeout(SHORT).build().unwrap();
        drop(pool.get().await.unwrap());
        assert_eq!(pool.status().size, 1);
        pause().await; // nothing borrows: the background task does this
        assert_eq!(pool.status().size, 0);
    }

    #[tokio::test]
    async fn min_idle_connections_are_opened_in_the_background() {
        let log = Log::default();
        let pool = builder(&log).max_size(3).min_idle(2).build().unwrap();
        pause().await;
        assert_eq!(pool.status().idle, 2);
        assert_eq!(log.created(), 2);
    }

    #[tokio::test]
    async fn impossible_settings_are_rejected() {
        let log = Log::default();
        for bad in [
            builder(&log).max_size(0),
            builder(&log).min_idle(2),
            builder(&log).idle_timeout(Duration::ZERO),
        ] {
            assert!(matches!(bad.build(), Err(Error::InvalidPoolConfig(_))));
        }
    }

    #[tokio::test]
    async fn check_runs_on_every_checkout_by_default() {
        let log = Log::default();
        let pool = builder(&log).build().unwrap();
        for _ in 0..3 {
            drop(pool.get().await.unwrap());
        }
        // bb8 also checks a connection it has just opened.
        assert_eq!(log.created(), 1);
        assert_eq!(log.checks(), 3);
    }

    #[tokio::test]
    async fn check_is_skipped_when_disabled() {
        let log = Log::default();
        let pool = builder(&log).test_on_check_out(false).build().unwrap();
        for _ in 0..3 {
            drop(pool.get().await.unwrap());
        }
        assert_eq!(log.checks(), 0);
        assert_eq!(log.created(), 1);
    }

    #[tokio::test]
    async fn failing_check_replaces_the_connection_only_when_enabled() {
        let log = Log::default();
        let pool = builder(&log).build().unwrap();
        drop(pool.get().await.unwrap());
        log.fail_checks.store(1, Ordering::SeqCst);
        // The idle connection fails its check, so a new one is opened and checked.
        drop(pool.get().await.unwrap());
        assert_eq!(log.created(), 2);

        let log = Log::default();
        let pool = builder(&log).test_on_check_out(false).build().unwrap();
        drop(pool.get().await.unwrap());
        log.fail_checks.store(1, Ordering::SeqCst);
        drop(pool.get().await.unwrap());
        assert_eq!(log.created(), 1, "dead connection handed out unchecked");
        assert_eq!(log.checks(), 0);
    }

    #[tokio::test]
    async fn check_after_idle_skips_recently_used_connections() {
        let log = Log::default();
        let idle = SHORT * 3;
        let pool = builder(&log).check_after_idle(idle).build().unwrap();
        drop(pool.get().await.unwrap());
        drop(pool.get().await.unwrap());
        // Only the brand-new connection, which was never returned, is checked.
        assert_eq!(log.checks(), 1, "returned just now");

        tokio::time::sleep(idle + SHORT).await;
        drop(pool.get().await.unwrap());
        assert_eq!(log.checks(), 2, "idle long enough");

        // Using it again restarts the idle clock.
        drop(pool.get().await.unwrap());
        assert_eq!(log.checks(), 2);
    }

    #[tokio::test]
    async fn check_after_idle_still_replaces_a_stale_dead_connection() {
        let log = Log::default();
        let idle = SHORT;
        let pool = builder(&log).check_after_idle(idle).build().unwrap();
        drop(pool.get().await.unwrap());
        log.fail_checks.store(1, Ordering::SeqCst);
        tokio::time::sleep(idle * 2).await;
        drop(pool.get().await.unwrap());
        assert_eq!(log.created(), 2);
    }

    #[tokio::test]
    async fn disabled_check_still_rolls_back_leaked_transactions() {
        let log = Log::default();
        let pool = builder(&log).test_on_check_out(false).build().unwrap();
        leak_transaction(&pool).await;
        pause().await;
        let _conn = pool.get().await.unwrap();
        assert_eq!(log.sql(), ["BEGIN", "ROLLBACK"]);
        assert_eq!(log.created(), 1);
    }
}
