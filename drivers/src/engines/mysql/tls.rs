use crate::Error;
use crate::engines::TlsMode;
use crate::params::Tls;
use mysql_async::{ClientIdentity, SslOpts};
use rustls::RootCertStore;
use rustls::pki_types::CertificateDer;
use std::path::PathBuf;

pub fn ssl_opts(mode: TlsMode, tls: &Option<Tls>) -> Result<Option<SslOpts>, Error> {
    if mode == TlsMode::Disable {
        return Ok(None);
    }

    let (ca_file, cert_file, key_file, server_name) = match tls {
        Some(tls) => (
            tls.ca_file.clone(),
            tls.cert_file.clone(),
            tls.key_file.clone(),
            tls.server_name.clone().filter(|name| !name.is_empty()),
        ),
        None => (None, None, None, None),
    };

    let opts: SslOpts = SslOpts::default().with_danger_tls_hostname_override(server_name);
    let opts: SslOpts = match (cert_file, key_file) {
        (Some(cert_file), Some(key_file)) => opts.with_client_identity(Some(ClientIdentity::new(
            PathBuf::from(cert_file).into(),
            PathBuf::from(key_file).into(),
        ))),
        (None, None) => opts,
        _ => return Err("cert_file and key_file must be given together".into()),
    };

    let opts: SslOpts = match mode {
        TlsMode::Disable | TlsMode::Prefer | TlsMode::Require => {
            opts.with_danger_accept_invalid_certs(true)
        }
        TlsMode::VerifyCa => roots(opts, ca_file).with_danger_skip_domain_validation(true),
        TlsMode::VerifyFull => roots(opts, ca_file),
    };

    Ok(Some(opts))
}

fn roots(opts: SslOpts, ca_file: Option<String>) -> SslOpts {
    let opts: SslOpts = opts.with_disable_built_in_roots(true);
    match ca_file {
        Some(ca_file) => opts.with_root_certs(vec![PathBuf::from(ca_file).into()]),
        None => {
            let certs: Vec<CertificateDer<'static>> = rustls_native_certs::load_native_certs()
                .certs
                .into_iter()
                .filter(|cert| RootCertStore::empty().add(cert.clone()).is_ok())
                .collect();
            log::debug!("Loaded {} system root certificates", certs.len());

            opts.with_root_certs(certs.iter().map(|cert| cert.to_vec().into()).collect())
        }
    }
}
