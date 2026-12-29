//! Server-owned implementation of the shared signature interfaces.
use super::{ProtocolError, Result};
use async_trait::async_trait;
use hmac::{Hmac, Mac};
pub use nuo_protocol::acp::signature::*;
use sha2::Sha256;

type HmacSha256 = Hmac<Sha256>;

/// Standard HMAC-SHA256 signer and verifier for zero-trust envelope exchange.
#[derive(Clone)]
pub struct HmacSigner {
    key_id: String,
    secret: Vec<u8>,
}

impl HmacSigner {
    pub fn new(key_id: impl Into<String>, secret: impl AsRef<[u8]>) -> Self {
        Self {
            key_id: key_id.into(),
            secret: secret.as_ref().to_vec(),
        }
    }
}

#[async_trait]
impl EnvelopeSigner for HmacSigner {
    fn key_id(&self) -> &str {
        &self.key_id
    }

    async fn sign(&self, canonical: &[u8]) -> Result<String> {
        let mut mac = HmacSha256::new_from_slice(&self.secret).map_err(|e| {
            ProtocolError::RoutingError(format!("HMAC key initialization failed: {e}"))
        })?;
        mac.update(canonical);
        let result = mac.finalize();
        Ok(hex::encode(result.into_bytes()))
    }
}

#[async_trait]
impl EnvelopeVerifier for HmacSigner {
    async fn verify(&self, key_id: &str, canonical: &[u8], signature: &str) -> Result<bool> {
        if key_id != self.key_id {
            return Ok(false);
        }
        let expected_bytes = match hex::decode(signature) {
            Ok(b) => b,
            Err(_) => return Ok(false),
        };
        let mut mac = match HmacSha256::new_from_slice(&self.secret) {
            Ok(m) => m,
            Err(_) => return Ok(false),
        };
        mac.update(canonical);
        Ok(mac.verify_slice(&expected_bytes).is_ok())
    }
}
