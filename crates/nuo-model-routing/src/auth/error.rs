//! Authentication error types and OAuth token endpoint error classification.

use std::fmt;

/// Errors arising from authentication and authorization flows.
pub enum AuthError {
    Transport(String),
    Authorization(String),
    /// Keep the response for grant classification only. It may echo credentials.
    TokenEndpoint {
        status: u16,
        body: String,
    },
    Decode(String),
    DeviceCode(String),
    Cancelled,
    Timeout,
}

impl fmt::Display for AuthError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AuthError::Transport(msg) => write!(f, "network error: {msg}"),
            AuthError::Authorization(msg) => write!(f, "authorization failed: {msg}"),
            AuthError::TokenEndpoint { status, .. } => {
                write!(f, "token endpoint returned HTTP {status}")
            }
            AuthError::Decode(msg) => write!(f, "could not parse response: {msg}"),
            AuthError::DeviceCode(msg) => write!(f, "device authorization: {msg}"),
            AuthError::Cancelled => write!(f, "login was cancelled"),
            AuthError::Timeout => write!(f, "login timed out"),
        }
    }
}

impl fmt::Debug for AuthError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Transport and callback details can contain URLs or authorization codes.
        match self {
            Self::Transport(_) => f.write_str("Transport"),
            Self::Authorization(_) => f.write_str("Authorization"),
            Self::Decode(_) => f.write_str("Decode"),
            Self::DeviceCode(_) => f.write_str("DeviceCode"),
            Self::TokenEndpoint { .. } | Self::Cancelled | Self::Timeout => {
                fmt::Display::fmt(self, f)
            }
        }
    }
}

impl std::error::Error for AuthError {}

pub fn token_error_code(body: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(body).ok()?;
    value
        .get("error")
        .and_then(|error| {
            error.as_str().or_else(|| {
                error
                    .get("code")
                    .or_else(|| error.get("type"))
                    .and_then(serde_json::Value::as_str)
            })
        })
        .or_else(|| value.get("code").and_then(serde_json::Value::as_str))
        .map(|code| code.trim().to_ascii_lowercase())
}

impl AuthError {
    /// Whether this error indicates an invalid/revoked refresh token on the identity provider.
    pub fn is_permanent_grant_error(&self) -> bool {
        match self {
            AuthError::TokenEndpoint { body, .. } => {
                let Some(code) = token_error_code(body) else {
                    return false;
                };
                matches!(
                    code.as_str(),
                    "invalid_grant"
                        | "token_revoked"
                        | "refresh_token_expired"
                        | "refresh_token_reused"
                        | "refresh_token_invalidated"
                )
            }
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::AuthError;

    #[test]
    fn grant_classification_keeps_the_response_out_of_diagnostics() {
        for (body, permanent) in [
            (
                r#"{"error":"invalid_grant","refresh_token":"sensitive"}"#,
                true,
            ),
            (
                r#"{"error":{"code":"temporarily_unavailable","message":"sensitive"}}"#,
                false,
            ),
            ("https://example.invalid/callback?code=sensitive", false),
        ] {
            let error = AuthError::TokenEndpoint {
                status: 400,
                body: body.into(),
            };
            assert_eq!(error.is_permanent_grant_error(), permanent);
            assert_eq!(error.to_string(), "token endpoint returned HTTP 400");
            assert_eq!(format!("{error:?}"), "token endpoint returned HTTP 400");
        }
    }
}
