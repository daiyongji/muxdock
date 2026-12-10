//! Background project execution, independent of every desktop client.

mod actions;
pub mod config;
mod execution;
pub mod service;
pub mod store;
mod transcript;
mod transport;
mod uploads;

/// Select the process-wide Rustls provider before the first relay connection.
///
/// AWS-LC with the `prefer-post-quantum` feature offers the hybrid
/// X25519MLKEM768 key exchange first; ring has no ML-KEM (ADR-0270).
pub fn install_tls_crypto_provider() {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod tls_tests {
    #![allow(clippy::unwrap_used)]

    #[test]
    fn relay_tls_prefers_hybrid_post_quantum_key_exchange() {
        super::install_tls_crypto_provider();
        let provider = rustls::crypto::CryptoProvider::get_default().unwrap();
        let groups: Vec<_> = provider
            .kx_groups
            .iter()
            .map(|group| group.name())
            .collect();
        assert_eq!(
            groups.first(),
            Some(&rustls::NamedGroup::X25519MLKEM768),
            "offered {groups:?}"
        );
    }
}
