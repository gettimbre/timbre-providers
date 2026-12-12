//! rustls 0.23 picks its process-wide crypto provider from crate features only
//! when exactly one backend is compiled in. ureq brings aws-lc-rs and the
//! librespot stack (reqwest, hyper-rustls) brings ring, so librespot's
//! `ClientConfig::builder()` panics unless a default is installed first.

pub(crate) fn install_crypto_provider() {
    // Err only means a provider is already installed.
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
}

#[cfg(test)]
mod tests {
    use super::install_crypto_provider;

    #[test]
    fn default_client_config_builds_after_install() {
        install_crypto_provider();
        install_crypto_provider();
        assert!(rustls::crypto::CryptoProvider::get_default().is_some());
        let _config = rustls::ClientConfig::builder()
            .with_root_certificates(rustls::RootCertStore::empty())
            .with_no_client_auth();
    }
}
