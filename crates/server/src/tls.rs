//! TLS configuration for `aidb start --tls-cert --tls-key`

use std::fs::File;
use std::io::BufReader;
use std::path::Path;

use tokio_rustls::rustls;

/// Load a TLS server configuration from a PEM certificate chain and a PEM private key
pub fn load_tls_config(
    cert_path: &Path,
    key_path: &Path,
) -> Result<rustls::ServerConfig, Box<dyn std::error::Error>> {
    // Load certificate chain
    let cert_file = File::open(cert_path)
        .map_err(|e| format!("Cannot open TLS certificate {}: {}", cert_path.display(), e))?;
    let mut cert_reader = BufReader::new(cert_file);
    let certs: Vec<_> = rustls_pemfile::certs(&mut cert_reader)
        .filter_map(|r| r.ok())
        .collect();

    if certs.is_empty() {
        return Err("No certificates found in certificate file".into());
    }

    // Load private key
    let key_file = File::open(key_path)
        .map_err(|e| format!("Cannot open TLS key {}: {}", key_path.display(), e))?;
    let mut key_reader = BufReader::new(key_file);

    let key =
        rustls_pemfile::private_key(&mut key_reader)?.ok_or("No private key found in key file")?;

    // Build TLS config with an explicit crypto provider (aws-lc-rs, rustls' default) and the
    // safe default protocol versions, rather than whatever process-wide provider is installed
    let provider = std::sync::Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let config = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .with_no_client_auth()
        .with_single_cert(certs, key)?;

    Ok(config)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn test_missing_files_are_reported() {
        let dir = TempDir::new().unwrap();
        let err =
            load_tls_config(&dir.path().join("cert.pem"), &dir.path().join("key.pem")).unwrap_err();
        assert!(
            err.to_string().contains("Cannot open TLS certificate"),
            "{}",
            err
        );
    }

    #[test]
    fn test_files_without_pem_blocks_are_rejected() {
        let dir = TempDir::new().unwrap();
        let cert = dir.path().join("cert.pem");
        let key = dir.path().join("key.pem");
        std::fs::write(&cert, "not a certificate").unwrap();
        std::fs::write(&key, "not a key").unwrap();
        let err = load_tls_config(&cert, &key).unwrap_err();
        assert!(err.to_string().contains("No certificates"), "{}", err);
    }
}
