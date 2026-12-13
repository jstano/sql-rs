//! SQL Server backend for sql-rs, built on `tiberius`.

mod convert;
mod pool;

use futures_util::TryStreamExt;
use futures_util::io::{AsyncRead, AsyncWrite};
use sql_core::{BooleanMode, Dialect, Error, Executor, Result, Row, RowStream, TxState, Value};
use std::sync::Arc;
use tiberius::{AuthMethod, Client, Config, EncryptionLevel, Query};
use tokio::net::TcpStream;
use tokio_util::compat::{Compat, TokioAsyncWriteCompatExt};

pub use pool::{SqlServerManager, SqlServerPool};
pub use tiberius;

/// A single SQL Server connection.
pub struct SqlServerConnection<S: AsyncRead + AsyncWrite + Unpin + Send = Compat<TcpStream>> {
    client: Client<S>,
    boolean_mode: BooleanMode,
    tx: TxState,
}

impl<S: AsyncRead + AsyncWrite + Unpin + Send> SqlServerConnection<S> {
    /// Wraps an existing tiberius client.
    pub fn new(client: Client<S>) -> Self {
        Self {
            client,
            boolean_mode: BooleanMode::Native,
            tx: TxState::default(),
        }
    }

    pub fn with_boolean_mode(mut self, boolean_mode: BooleanMode) -> Self {
        self.boolean_mode = boolean_mode;
        self
    }

    pub fn client(&mut self) -> &mut Client<S> {
        &mut self.client
    }
}

impl SqlServerConnection {
    /// Connects over TCP using an ADO.NET connection string, e.g.
    /// `Server=tcp:localhost,1433;User Id=sa;Password=...;TrustServerCertificate=true`.
    pub async fn connect(ado_string: &str) -> Result<Self> {
        let config = Config::from_ado_string(ado_string).map_err(Error::driver)?;
        Self::connect_with(config).await
    }

    pub async fn connect_with(config: Config) -> Result<Self> {
        let tcp = TcpStream::connect(config.get_addr())
            .await
            .map_err(Error::driver)?;
        tcp.set_nodelay(true).map_err(Error::driver)?;
        let client = Client::connect(config, tcp.compat_write())
            .await
            .map_err(Error::driver)?;
        Ok(Self::new(client))
    }

    /// Convenience config for the common host/user/password case.
    pub fn config(
        host: &str,
        port: u16,
        user: &str,
        password: &str,
        trust_certificate: bool,
    ) -> Config {
        let mut config = Config::new();
        config.host(host);
        config.port(port);
        config.authentication(AuthMethod::sql_server(user, password));
        if trust_certificate {
            config.trust_cert();
        }
        config.encryption(EncryptionLevel::Required);
        config
    }
}

fn bind_all<'a>(sql: String, params: &[Value]) -> Result<Query<'a>> {
    let mut query = Query::new(sql);
    for param in params {
        convert::bind(&mut query, param)?;
    }
    Ok(query)
}

impl<S: AsyncRead + AsyncWrite + Unpin + Send> Executor for SqlServerConnection<S> {
    fn dialect(&self) -> Dialect {
        Dialect::SqlServer
    }

    fn boolean_mode(&self) -> BooleanMode {
        self.boolean_mode
    }

    fn tx_state(&mut self) -> &mut TxState {
        &mut self.tx
    }

    fn stream_rows(&mut self, sql: String, params: Vec<Value>) -> RowStream<'_> {
        let client = &mut self.client;
        Box::pin(async_stream::try_stream! {
            let query = bind_all(sql, &params)?;
            let stream = query
                .query(client)
                .await
                .map_err(Error::driver)?
                .into_row_stream();
            futures_util::pin_mut!(stream);

            let mut columns: Option<Arc<[String]>> = None;
            while let Some(row) = stream.try_next().await.map_err(Error::driver)? {
                let columns = columns
                    .get_or_insert_with(|| row.columns().iter().map(|c| c.name().to_string()).collect())
                    .clone();
                yield Row::new(columns, convert::read_row(row)?);
            }
        })
    }

    async fn run(&mut self, sql: String, params: Vec<Value>) -> Result<u64> {
        let result = bind_all(sql, &params)?
            .execute(&mut self.client)
            .await
            .map_err(Error::driver)?;
        Ok(result.total())
    }

    async fn batch(&mut self, sql: &str) -> Result<()> {
        self.client
            .simple_query(sql)
            .await
            .map_err(Error::driver)?
            .into_results()
            .await
            .map_err(Error::driver)?;
        Ok(())
    }
}
