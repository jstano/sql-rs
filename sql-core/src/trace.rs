//! Statement logging through the `tracing` crate.
//!
//! Every statement ends in one event with the target `sql_rs`: `debug!` normally,
//! `warn!` when it took at least the slow-statement threshold. The fields are `kind`,
//! `sql` (after `:name` rewriting), `params` (the *number* of parameters, never their
//! values, which may be secrets), `rows` (returned or affected), `elapsed_ms` and, for
//! a failure, `error`.
//!
//! Nothing is allocated or timed when neither level is enabled for the target.

use crate::{Error, Result};
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tracing::Level;

const TARGET: &str = "sql_rs";
const DISABLED: u64 = u64::MAX;

static SLOW_NANOS: AtomicU64 = AtomicU64::new(1_000_000_000);

/// Sets the process-wide threshold from which a statement is logged at `warn` instead
/// of `debug`. `None` turns slow-statement warnings off. The default is one second.
pub fn set_slow_statement_threshold(threshold: Option<Duration>) {
    let nanos = threshold.map_or(DISABLED, |d| {
        u64::try_from(d.as_nanos())
            .unwrap_or(DISABLED - 1)
            .min(DISABLED - 1)
    });
    SLOW_NANOS.store(nanos, Ordering::Relaxed);
}

/// The current slow-statement threshold (see [`set_slow_statement_threshold`]).
pub fn slow_statement_threshold() -> Option<Duration> {
    match SLOW_NANOS.load(Ordering::Relaxed) {
        DISABLED => None,
        nanos => Some(Duration::from_nanos(nanos)),
    }
}

enum State {
    Pending,
    Done,
    Failed(String),
}

struct Inner {
    kind: &'static str,
    sql: String,
    params: usize,
    start: Instant,
    rows: u64,
    state: State,
}

/// Times one statement and logs it when dropped, so a future or stream that is dropped
/// early is logged too. Inert (and free) when the target's logging is off.
pub(crate) struct Tracker(Option<Inner>);

impl Tracker {
    pub(crate) fn start(kind: &'static str, sql: &str, params: usize) -> Self {
        if !(tracing::enabled!(target: TARGET, Level::DEBUG)
            || tracing::enabled!(target: TARGET, Level::WARN))
        {
            return Self(None);
        }
        Self(Some(Inner {
            kind,
            sql: sql.to_owned(),
            params,
            start: Instant::now(),
            rows: 0,
            state: State::Pending,
        }))
    }

    pub(crate) fn row(&mut self) {
        if let Some(inner) = &mut self.0 {
            inner.rows += 1;
        }
    }

    pub(crate) fn set_rows(&mut self, rows: u64) {
        if let Some(inner) = &mut self.0 {
            inner.rows = rows;
        }
    }

    pub(crate) fn done(&mut self) {
        if let Some(inner) = &mut self.0 {
            inner.state = State::Done;
        }
    }

    /// Records the outcome of a statement that returns a row count.
    pub(crate) fn record_count(&mut self, result: &Result<u64>) {
        match result {
            Ok(rows) => {
                self.set_rows(*rows);
                self.done();
            }
            Err(e) => self.failed(e),
        }
    }

    pub(crate) fn failed(&mut self, error: &Error) {
        if let Some(inner) = &mut self.0 {
            inner.state = State::Failed(error.to_string());
        }
    }
}

impl Drop for Tracker {
    fn drop(&mut self) {
        let Some(inner) = self.0.take() else { return };
        let elapsed = inner.start.elapsed();
        let slow = slow_statement_threshold().is_some_and(|t| elapsed >= t);
        let (message, error) = match &inner.state {
            State::Pending => ("statement dropped before it finished", None),
            State::Done if slow => ("slow statement", None),
            State::Done => ("statement", None),
            State::Failed(e) if slow => ("slow statement failed", Some(e.as_str())),
            State::Failed(e) => ("statement failed", Some(e.as_str())),
        };
        macro_rules! emit {
            ($level:ident) => {
                tracing::$level!(
                    target: TARGET,
                    kind = inner.kind,
                    sql = inner.sql.as_str(),
                    params = inner.params,
                    rows = inner.rows,
                    elapsed_ms = elapsed.as_secs_f64() * 1000.0,
                    error = error,
                    "{message}"
                )
            };
        }
        if slow {
            emit!(warn);
        } else {
            emit!(debug);
        }
    }
}

/// Runs `fut`, a statement that returns a row count, under a [`Tracker`].
pub(crate) async fn traced_count(
    kind: &'static str,
    sql: &str,
    params: usize,
    fut: impl Future<Output = Result<u64>>,
) -> Result<u64> {
    let mut tracker = Tracker::start(kind, sql, params);
    let result = fut.await;
    tracker.record_count(&result);
    result
}

/// Runs `fut`, a parameterless statement without a row count, under a [`Tracker`].
///
/// Callers pass the backend future boxed: in debug builds every wrapper layer keeps its
/// own copy of an inline future, and SQL Server's are large enough for that to overflow a
/// 2 MiB stack in `begin`.
pub(crate) async fn traced(
    kind: &'static str,
    sql: &str,
    fut: impl Future<Output = Result<()>>,
) -> Result<()> {
    let mut tracker = Tracker::start(kind, sql, 0);
    let result = fut.await;
    match &result {
        Ok(()) => tracker.done(),
        Err(e) => tracker.failed(e),
    }
    result
}
