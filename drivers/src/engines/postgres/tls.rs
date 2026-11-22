use crate::Error;
use crate::engines::TlsMode;
use crate::params::Tls;
use rustls::ClientConfig;
use tokio_postgres::config::SslMode;
use tokio_postgres::tls::MakeTlsConnect;
use tokio_postgres_rustls::MakeRustlsConnect;

#[derive(Clone)]
pub struct Connector {
    inner: MakeRustlsConnect,
    server_name: Option<String>,
}

impl<S> MakeTlsConnect<S> for Connector
where
    MakeRustlsConnect: MakeTlsConnect<S>,
{
    type Stream = <MakeRustlsConnect as MakeTlsConnect<S>>::Stream;
    type TlsConnect = <MakeRustlsConnect as MakeTlsConnect<S>>::TlsConnect;
    type Error = <MakeRustlsConnect as MakeTlsConnect<S>>::Error;

    fn make_tls_connect(&mut self, domain: &str) -> Result<Self::TlsConnect, Self::Error> {
        let name: &str = self.server_name.as_deref().unwrap_or(domain);

        self.inner.make_tls_connect(name)
    }
}

pub fn ssl_mode(mode: TlsMode) -> SslMode {
    match mode {
        TlsMode::Disable => SslMode::Disable,
        TlsMode::Prefer => SslMode::Prefer,
        TlsMode::Require | TlsMode::VerifyCa | TlsMode::VerifyFull => SslMode::Require,
    }
}

pub fn connector(mode: TlsMode, tls: &Option<Tls>) -> Result<Connector, Error> {
    let config: ClientConfig = crate::engines::tls::config(mode, tls)?;
    let server_name: Option<String> = match tls {
        Some(tls) => tls.server_name.clone().filter(|name| !name.is_empty()),
        None => None,
    };

    Ok(Connector {
        inner: MakeRustlsConnect::new(config),
        server_name,
    })
}
