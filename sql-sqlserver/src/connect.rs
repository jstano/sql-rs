//! Opening a connection: SQL Browser lookup for named instances, and following
//! the routing redirect that Azure SQL answers a login with.

use std::pin::Pin;
use tiberius::error::Error as TdsError;
use tiberius::{Client, Config, SqlBrowser};
use tokio::net::TcpStream;
use tokio_util::compat::{Compat, TokioAsyncWriteCompatExt};

/// How many routing redirects are followed before the error is returned. Azure
/// SQL redirects once; a loop between servers must not spin forever.
pub(crate) const MAX_REDIRECTS: usize = 2;

/// Calls `connect` and, when the server answers with a routing redirect, calls it
/// again against the host and port it names, up to [`MAX_REDIRECTS`] times. The
/// second argument is `true` for those redirected attempts.
pub(crate) async fn follow_routing<T, F, Fut>(
    mut config: Config,
    mut connect: F,
) -> Result<T, TdsError>
where
    F: FnMut(Config, bool) -> Fut,
    Fut: Future<Output = Result<T, TdsError>>,
{
    let mut redirects = 0;
    loop {
        match connect(config.clone(), redirects > 0).await {
            Err(TdsError::Routing { host, port }) if redirects < MAX_REDIRECTS => {
                redirects += 1;
                config.host(host);
                config.port(port);
            }
            other => return other,
        }
    }
}

/// One attempt. A first attempt goes through SQL Browser (tiberius sends a UDP
/// request to port 1434, or to the config's port if one is set) when the config
/// has an instance name, and is a plain TCP connect otherwise. A redirected attempt
/// names the final host and port, so it never looks an instance up.
async fn dial(config: Config, redirected: bool) -> Result<Client<Compat<TcpStream>>, TdsError> {
    let tcp = if redirected {
        let tcp = TcpStream::connect(config.get_addr()).await?;
        tcp.set_nodelay(true)?;
        tcp
    } else {
        TcpStream::connect_named(&config).await?
    };
    Client::connect(config, tcp.compat_write()).await
}

type Dial = Pin<Box<dyn Future<Output = Result<Client<Compat<TcpStream>>, TdsError>> + Send>>;

/// Connects over TCP. Boxed so the large tiberius connect future stays off the
/// caller's stack (see AGENTS.md).
pub(crate) fn connect_tcp(config: Config) -> Dial {
    Box::pin(follow_routing(config, |config, redirected| {
        Box::pin(dial(config, redirected)) as Dial
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn routing(host: &str, port: u16) -> TdsError {
        TdsError::Routing {
            host: host.into(),
            port,
        }
    }

    #[tokio::test]
    async fn follows_a_routing_redirect_once() {
        let calls = Mutex::new(Vec::new());
        let mut config = Config::new();
        config.host("gateway.example");
        let result = follow_routing(config, |config, redirected| {
            let first = {
                let mut calls = calls.lock().unwrap();
                calls.push((config.get_addr(), redirected));
                calls.len() == 1
            };
            async move {
                if first {
                    Err(routing("node7.example", 11002))
                } else {
                    Ok(42)
                }
            }
        })
        .await
        .unwrap();
        assert_eq!(result, 42);
        assert_eq!(
            *calls.lock().unwrap(),
            vec![
                ("gateway.example:1433".to_string(), false),
                ("node7.example:11002".to_string(), true)
            ]
        );
    }

    #[tokio::test]
    async fn gives_up_after_the_redirect_bound() {
        let attempts = Mutex::new(0);
        let err = follow_routing(Config::new(), |_, _| {
            *attempts.lock().unwrap() += 1;
            async { Err::<(), _>(routing("loop.example", 1433)) }
        })
        .await
        .unwrap_err();
        assert!(matches!(err, TdsError::Routing { .. }));
        assert_eq!(*attempts.lock().unwrap(), MAX_REDIRECTS + 1);
    }

    #[tokio::test]
    async fn other_errors_are_not_retried() {
        let attempts = Mutex::new(0);
        let err = follow_routing(Config::new(), |_, _| {
            *attempts.lock().unwrap() += 1;
            async { Err::<(), _>(TdsError::Protocol("boom".into())) }
        })
        .await
        .unwrap_err();
        assert!(matches!(err, TdsError::Protocol(_)));
        assert_eq!(*attempts.lock().unwrap(), 1);
    }

    #[tokio::test]
    async fn success_is_not_retried() {
        let attempts = Mutex::new(0);
        let redirected = follow_routing(Config::new(), |_, redirected| {
            *attempts.lock().unwrap() += 1;
            async move { Ok::<_, TdsError>(redirected) }
        })
        .await
        .unwrap();
        assert!(!redirected);
        assert_eq!(*attempts.lock().unwrap(), 1);
    }

    #[test]
    fn ado_instance_name_reaches_the_config() {
        let config =
            Config::from_ado_string("Server=tcp:db.example\\SQLEXPRESS;User Id=u;Password=p")
                .unwrap();
        assert!(format!("{config:?}").contains("SQLEXPRESS"));
        // SQL Browser's UDP port is the address of a named instance.
        assert_eq!(config.get_addr(), "db.example:1434");
    }
}
