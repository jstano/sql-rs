use rusqlite::Connection;
use sql_core::{Error, Result};
use std::path::PathBuf;
use tokio::sync::{mpsc, oneshot};

/// Prepared statements kept per connection (rusqlite's default is 16).
pub(crate) const STATEMENT_CACHE: usize = 100;

type Job = Box<dyn FnOnce(&mut Connection) + Send>;

/// The thread that owns a `rusqlite::Connection`. It closes the database and exits once
/// this handle is dropped.
pub(crate) struct Worker {
    jobs: mpsc::UnboundedSender<Job>,
}

pub(crate) fn gone() -> Error {
    Error::driver(std::io::Error::other(
        "the SQLite connection thread stopped",
    ))
}

impl Worker {
    pub(crate) async fn spawn(path: PathBuf) -> Result<Self> {
        let (jobs, mut queue) = mpsc::unbounded_channel::<Job>();
        let (opened, open_result) = oneshot::channel();
        std::thread::Builder::new()
            .name("sql-rs-sqlite".into())
            .spawn(move || {
                let mut conn = match Connection::open(path) {
                    Ok(conn) => conn,
                    Err(error) => {
                        let _ = opened.send(Err(Error::driver(error)));
                        return;
                    }
                };
                conn.set_prepared_statement_cache_capacity(STATEMENT_CACHE);
                let _ = opened.send(Ok(()));
                while let Some(job) = queue.blocking_recv() {
                    job(&mut conn);
                }
            })
            .map_err(Error::driver)?;
        open_result.await.map_err(|_| gone())??;
        Ok(Self { jobs })
    }

    pub(crate) fn is_closed(&self) -> bool {
        self.jobs.is_closed()
    }

    /// Queues `job` without waiting for it.
    pub(crate) fn send(&self, job: impl FnOnce(&mut Connection) + Send + 'static) -> Result<()> {
        self.jobs.send(Box::new(job)).map_err(|_| gone())
    }

    pub(crate) async fn call<T: Send + 'static>(
        &self,
        job: impl FnOnce(&mut Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let (reply, result) = oneshot::channel();
        self.send(move |conn| {
            let _ = reply.send(job(conn));
        })?;
        result.await.map_err(|_| gone())?
    }
}
