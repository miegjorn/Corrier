//! Bearer authentication for Farga calls (same contract as `caissa_core::farga_auth`).
//!
//! Farga compares `Authorization: Bearer <token>` against its own write token. The token is read
//! from the `FARGA_AUTH_TOKEN` env var, which the chart fills from a k8s Secret with `secretKeyRef`
//! (`optional: true`, so a pod starts fine while Farga is still in `FARGA_AUTH_MODE=off`). No env
//! var means no header and requests go out exactly as before.
//!
//! The token is never logged and never written to disk. `reqwest` marks the header sensitive, so
//! it is redacted from `Debug` output.

/// Environment variable carrying the Farga token.
pub const ENV_TOKEN: &str = "FARGA_AUTH_TOKEN";

/// Name and key of the k8s Secret holding the token (shared with Caissa's minter).
pub const SECRET_NAME: &str = "farga-write-token";
pub const SECRET_KEY: &str = "token";

/// The configured token, if the env var is set to a non-blank value.
pub fn token() -> Option<String> {
    clean(std::env::var(ENV_TOKEN).ok().as_deref())
}

fn clean(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim).filter(|t| !t.is_empty()).map(str::to_string)
}

/// Attach `Authorization: Bearer <token>` to a Farga request when a token is configured.
pub fn authorize(req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
    authorize_with(req, token().as_deref())
}

fn authorize_with(req: reqwest::RequestBuilder, token: Option<&str>) -> reqwest::RequestBuilder {
    match clean(token) {
        Some(t) => req.bearer_auth(t),
        None => req,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn built(token: Option<&str>) -> reqwest::Request {
        let client = reqwest::Client::new();
        authorize_with(client.get("http://farga.invalid/kv/routing/x"), token)
            .build()
            .unwrap()
    }

    #[test]
    fn no_token_adds_no_header() {
        assert!(built(None).headers().get("authorization").is_none());
    }

    #[test]
    fn blank_token_adds_no_header() {
        assert!(built(Some("")).headers().get("authorization").is_none());
        assert!(built(Some("  \n")).headers().get("authorization").is_none());
    }

    #[test]
    fn token_becomes_bearer_header_and_is_sensitive() {
        let req = built(Some("s3cret-value"));
        let h = req.headers().get("authorization").expect("authorization header");
        assert_eq!(h.to_str().unwrap(), "Bearer s3cret-value");
        assert!(h.is_sensitive(), "header must be marked sensitive");
        assert!(!format!("{req:?}").contains("s3cret-value"), "token leaked into Debug output");
    }

    #[test]
    fn token_is_trimmed() {
        assert_eq!(
            built(Some("abc\n")).headers().get("authorization").unwrap().to_str().unwrap(),
            "Bearer abc"
        );
    }
}
