//! Token primitives: random secrets, sha256 storage hashes and JWT access tokens.
//!
//! * Refresh and API tokens are 256-bit random secrets. Only their sha256 is
//!   stored; because the secrets have full entropy a fast hash is sufficient
//!   (there is nothing to brute force).
//! * Access tokens are HS256 JWTs. The algorithm is pinned: tokens declaring
//!   `none`, `HS384`, `RS256`, ... are rejected, which closes algorithm
//!   confusion attacks.

use std::time::Duration;

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use jsonwebtoken::{
    Algorithm, DecodingKey, EncodingKey, Header, Validation, decode, encode, errors::ErrorKind,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use uuid::Uuid;

use crate::{
    error::{AuthError, Result},
    secret::SecretString,
};

/// Prefix of static API tokens.
pub const API_TOKEN_PREFIX: &str = "ochna_pat_";
/// Prefix of agent tokens (ADR-010).
pub const AGENT_TOKEN_PREFIX: &str = "ochna_agt_";
/// Prefix of refresh tokens (so leaked tokens are recognisable by scanners).
pub const REFRESH_TOKEN_PREFIX: &str = "ochna_rt_";
/// Minimum HMAC secret length in bytes.
pub const MIN_JWT_SECRET_BYTES: usize = 32;
/// Defensive bound on the size of a token we are willing to parse.
const MAX_TOKEN_LEN: usize = 8 * 1024;

/// 32 random bytes from the OS.
pub fn random_bytes_32() -> Result<[u8; 32]> {
    let mut buf = [0u8; 32];
    getrandom::fill(&mut buf).map_err(|e| AuthError::internal(format!("random source: {e}")))?;
    Ok(buf)
}

/// Fresh 256-bit secret, URL-safe base64 without padding (43 characters).
pub fn generate_secret() -> Result<String> {
    Ok(URL_SAFE_NO_PAD.encode(random_bytes_32()?))
}

pub fn generate_refresh_token() -> Result<SecretString> {
    Ok(SecretString::new(format!(
        "{REFRESH_TOKEN_PREFIX}{}",
        generate_secret()?
    )))
}

pub fn generate_api_token() -> Result<SecretString> {
    Ok(SecretString::new(format!(
        "{API_TOKEN_PREFIX}{}",
        generate_secret()?
    )))
}

pub fn generate_agent_token() -> Result<SecretString> {
    Ok(SecretString::new(format!(
        "{AGENT_TOKEN_PREFIX}{}",
        generate_secret()?
    )))
}

/// The 8 display characters of an agent token (after `ochna_agt_`).
pub fn agent_token_display_prefix(token: &str) -> String {
    token
        .strip_prefix(AGENT_TOKEN_PREFIX)
        .unwrap_or(token)
        .chars()
        .take(8)
        .collect()
}

/// sha256 of a token, as stored in the database.
pub fn hash_token(token: &str) -> [u8; 32] {
    Sha256::digest(token.as_bytes()).into()
}

/// Constant-time equality of two token hashes.
pub fn hashes_equal(a: &[u8], b: &[u8]) -> bool {
    a.ct_eq(b).into()
}

/// The 8 characters shown in token listings: the first 8 of the random part
/// (the fixed `ochna_pat_` prefix would carry no information).
pub fn api_token_display_prefix(token: &str) -> String {
    token
        .strip_prefix(API_TOKEN_PREFIX)
        .unwrap_or(token)
        .chars()
        .take(8)
        .collect()
}

/// Claims carried by an access token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccessClaims {
    /// User id.
    pub sub: Uuid,
    /// Role id, absent for users without a role.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<Uuid>,
    /// Role grants unrestricted access.
    pub admin: bool,
    /// Role may use the admin app.
    #[serde(default)]
    pub app: bool,
    /// Issued at (unix seconds).
    pub iat: u64,
    /// Expiry (unix seconds).
    pub exp: u64,
    /// Unique token id.
    pub jti: Uuid,
    /// Issuer.
    pub iss: String,
}

/// Signs and verifies access tokens.
#[derive(Clone)]
pub struct JwtCodec {
    encoding: EncodingKey,
    decoding: DecodingKey,
    issuer: String,
    ttl: Duration,
    leeway: Duration,
}

impl std::fmt::Debug for JwtCodec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JwtCodec")
            .field("issuer", &self.issuer)
            .field("ttl", &self.ttl)
            .finish_non_exhaustive()
    }
}

fn now_secs() -> u64 {
    jsonwebtoken::get_current_timestamp()
}

impl JwtCodec {
    /// Rejects secrets shorter than [`MIN_JWT_SECRET_BYTES`] bytes.
    pub fn new(
        secret: &SecretString,
        issuer: impl Into<String>,
        ttl: Duration,
        leeway: Duration,
    ) -> Result<Self> {
        if secret.len() < MIN_JWT_SECRET_BYTES {
            return Err(AuthError::Config(format!(
                "JWT secret must be at least {MIN_JWT_SECRET_BYTES} bytes"
            )));
        }
        if ttl.is_zero() {
            return Err(AuthError::Config("access token ttl must be > 0".into()));
        }
        let key_err = |e: jsonwebtoken::errors::Error| AuthError::Config(format!("JWT key: {e}"));
        Ok(JwtCodec {
            encoding: EncodingKey::from_secret(secret.expose().as_bytes()).map_err(key_err)?,
            decoding: DecodingKey::from_secret(secret.expose().as_bytes()).map_err(key_err)?,
            issuer: issuer.into(),
            ttl,
            leeway,
        })
    }

    pub fn ttl(&self) -> Duration {
        self.ttl
    }

    /// Issue a token now. Returns the token and its claims.
    pub fn issue(
        &self,
        user_id: Uuid,
        role: Option<Uuid>,
        admin: bool,
        app: bool,
    ) -> Result<(String, AccessClaims)> {
        self.issue_at(user_id, role, admin, app, now_secs())
    }

    pub(crate) fn issue_at(
        &self,
        user_id: Uuid,
        role: Option<Uuid>,
        admin: bool,
        app: bool,
        iat: u64,
    ) -> Result<(String, AccessClaims)> {
        let claims = AccessClaims {
            sub: user_id,
            role,
            admin,
            app,
            iat,
            exp: iat + self.ttl.as_secs(),
            jti: Uuid::new_v4(),
            iss: self.issuer.clone(),
        };
        let token = encode(&Header::new(Algorithm::HS256), &claims, &self.encoding)
            .map_err(|e| AuthError::internal(format!("jwt encode: {e}")))?;
        Ok((token, claims))
    }

    /// Verify signature (HS256 only), expiry, issuer and required claims.
    pub fn verify(&self, token: &str) -> Result<AccessClaims> {
        if token.len() > MAX_TOKEN_LEN {
            return Err(AuthError::TokenInvalid);
        }
        let mut validation = Validation::new(Algorithm::HS256);
        validation.leeway = self.leeway.as_secs();
        validation.validate_exp = true;
        validation.validate_nbf = false;
        validation.validate_aud = false;
        validation.set_issuer(&[self.issuer.as_str()]);
        validation.set_required_spec_claims(&["exp", "sub", "iss", "iat"]);
        match decode::<AccessClaims>(token, &self.decoding, &validation) {
            Ok(data) => Ok(data.claims),
            Err(e) => Err(match e.kind() {
                ErrorKind::ExpiredSignature => AuthError::TokenExpired,
                _ => AuthError::TokenInvalid,
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secret() -> SecretString {
        SecretString::new("0123456789abcdef0123456789abcdef-test-secret")
    }

    fn codec() -> JwtCodec {
        JwtCodec::new(&secret(), "ochna", Duration::from_secs(900), Duration::ZERO).unwrap()
    }

    fn b64(v: &serde_json::Value) -> String {
        URL_SAFE_NO_PAD.encode(v.to_string())
    }

    #[test]
    fn short_secrets_are_rejected() {
        let short = SecretString::new("x".repeat(31));
        let r = JwtCodec::new(&short, "ochna", Duration::from_secs(60), Duration::ZERO);
        assert!(matches!(r, Err(AuthError::Config(_))));
        let ok = SecretString::new("x".repeat(32));
        assert!(JwtCodec::new(&ok, "ochna", Duration::from_secs(60), Duration::ZERO).is_ok());
    }

    #[test]
    fn issue_and_verify_round_trip() {
        let c = codec();
        let (uid, rid) = (Uuid::new_v4(), Uuid::new_v4());
        let (tok, claims) = c.issue(uid, Some(rid), true, true).unwrap();
        let back = c.verify(&tok).unwrap();
        assert_eq!(back, claims);
        assert_eq!(back.sub, uid);
        assert_eq!(back.role, Some(rid));
        assert!(back.admin && back.app);
        assert_eq!(back.exp - back.iat, 900);
        // jti is unique per token
        let (_, c2) = c.issue(uid, Some(rid), true, true).unwrap();
        assert_ne!(claims.jti, c2.jti);
    }

    #[test]
    fn role_may_be_absent() {
        let c = codec();
        let (tok, _) = c.issue(Uuid::new_v4(), None, false, false).unwrap();
        assert_eq!(c.verify(&tok).unwrap().role, None);
    }

    #[test]
    fn expired_token_is_token_expired() {
        let c = codec();
        let (tok, _) = c
            .issue_at(Uuid::new_v4(), None, false, false, now_secs() - 1000)
            .unwrap();
        assert!(matches!(c.verify(&tok), Err(AuthError::TokenExpired)));
    }

    #[test]
    fn leeway_is_honoured() {
        let c = JwtCodec::new(
            &secret(),
            "ochna",
            Duration::from_secs(10),
            Duration::from_secs(30),
        )
        .unwrap();
        let (tok, _) = c
            .issue_at(Uuid::new_v4(), None, false, false, now_secs() - 20)
            .unwrap();
        assert!(c.verify(&tok).is_ok());
    }

    #[test]
    fn tampered_payload_is_rejected() {
        let c = codec();
        let (tok, claims) = c.issue(Uuid::new_v4(), None, false, false).unwrap();
        let parts: Vec<&str> = tok.split('.').collect();
        let mut forged = serde_json::to_value(&claims).unwrap();
        forged["admin"] = serde_json::json!(true);
        let forged_tok = format!("{}.{}.{}", parts[0], b64(&forged), parts[2]);
        assert!(matches!(
            c.verify(&forged_tok),
            Err(AuthError::TokenInvalid)
        ));
    }

    #[test]
    fn tampered_signature_is_rejected() {
        let c = codec();
        let (tok, _) = c.issue(Uuid::new_v4(), None, false, false).unwrap();
        let mut bytes = tok.into_bytes();
        let last = bytes.len() - 1;
        bytes[last] = if bytes[last] == b'A' { b'B' } else { b'A' };
        let bad = String::from_utf8(bytes).unwrap();
        assert!(matches!(c.verify(&bad), Err(AuthError::TokenInvalid)));
    }

    #[test]
    fn wrong_secret_is_rejected() {
        let other = JwtCodec::new(
            &SecretString::new("ffffffffffffffffffffffffffffffff-other"),
            "ochna",
            Duration::from_secs(900),
            Duration::ZERO,
        )
        .unwrap();
        let (tok, _) = other.issue(Uuid::new_v4(), None, true, true).unwrap();
        assert!(matches!(codec().verify(&tok), Err(AuthError::TokenInvalid)));
    }

    #[test]
    fn alg_none_is_rejected() {
        let c = codec();
        let claims = serde_json::json!({
            "sub": Uuid::new_v4(), "admin": true, "app": true, "iat": now_secs(),
            "exp": now_secs() + 900, "jti": Uuid::new_v4(), "iss": "ochna"
        });
        let header = b64(&serde_json::json!({"alg": "none", "typ": "JWT"}));
        for sig in ["", "AAAA"] {
            let tok = format!("{header}.{}.{sig}", b64(&claims));
            assert!(
                matches!(c.verify(&tok), Err(AuthError::TokenInvalid)),
                "{tok}"
            );
        }
        // case variants some libraries accepted historically
        for alg in ["None", "NONE", "nOnE"] {
            let header = b64(&serde_json::json!({"alg": alg, "typ": "JWT"}));
            let tok = format!("{header}.{}.", b64(&claims));
            assert!(matches!(c.verify(&tok), Err(AuthError::TokenInvalid)));
        }
    }

    #[test]
    fn wrong_hmac_algorithm_is_rejected() {
        // Validly signed with the right secret, but HS512 / HS384.
        let c = codec();
        let claims = AccessClaims {
            sub: Uuid::new_v4(),
            role: None,
            admin: true,
            app: true,
            iat: now_secs(),
            exp: now_secs() + 900,
            jti: Uuid::new_v4(),
            iss: "ochna".into(),
        };
        let key = EncodingKey::from_secret(secret().expose().as_bytes()).unwrap();
        for alg in [Algorithm::HS384, Algorithm::HS512] {
            let tok = encode(&Header::new(alg), &claims, &key).unwrap();
            assert!(
                matches!(c.verify(&tok), Err(AuthError::TokenInvalid)),
                "{alg:?}"
            );
        }
        // sanity: the same claims with HS256 verify
        let ok = encode(&Header::new(Algorithm::HS256), &claims, &key).unwrap();
        assert!(c.verify(&ok).is_ok());
    }

    #[test]
    fn asymmetric_algorithm_confusion_is_rejected() {
        // Header claims RS256 and the "signature" is an HMAC of the public
        // material; the pinned algorithm must reject it before verification.
        let c = codec();
        let claims = serde_json::json!({
            "sub": Uuid::new_v4(), "admin": true, "iat": now_secs(),
            "exp": now_secs() + 900, "jti": Uuid::new_v4(), "iss": "ochna"
        });
        let header = b64(&serde_json::json!({"alg": "RS256", "typ": "JWT"}));
        let tok = format!(
            "{header}.{}.{}",
            b64(&claims),
            URL_SAFE_NO_PAD.encode("sig")
        );
        assert!(matches!(c.verify(&tok), Err(AuthError::TokenInvalid)));
    }

    #[test]
    fn wrong_issuer_and_missing_claims_are_rejected() {
        let c = codec();
        let key = EncodingKey::from_secret(secret().expose().as_bytes()).unwrap();
        let h = Header::new(Algorithm::HS256);
        let wrong_iss = serde_json::json!({
            "sub": Uuid::new_v4(), "admin": false, "iat": now_secs(),
            "exp": now_secs() + 900, "jti": Uuid::new_v4(), "iss": "evil"
        });
        assert!(matches!(
            c.verify(&encode(&h, &wrong_iss, &key).unwrap()),
            Err(AuthError::TokenInvalid)
        ));
        let no_exp = serde_json::json!({
            "sub": Uuid::new_v4(), "admin": false, "iat": now_secs(),
            "jti": Uuid::new_v4(), "iss": "ochna"
        });
        assert!(matches!(
            c.verify(&encode(&h, &no_exp, &key).unwrap()),
            Err(AuthError::TokenInvalid)
        ));
        let no_sub = serde_json::json!({
            "admin": false, "iat": now_secs(), "exp": now_secs() + 900,
            "jti": Uuid::new_v4(), "iss": "ochna"
        });
        assert!(matches!(
            c.verify(&encode(&h, &no_sub, &key).unwrap()),
            Err(AuthError::TokenInvalid)
        ));
    }

    #[test]
    fn garbage_is_rejected() {
        let c = codec();
        for g in [
            "",
            "a",
            "a.b",
            "a.b.c",
            "....",
            "ochna_pat_x",
            &"a".repeat(10_000),
        ] {
            assert!(
                matches!(c.verify(g), Err(AuthError::TokenInvalid)),
                "{g:.20}"
            );
        }
    }

    #[test]
    fn secrets_are_random_and_well_formed() {
        let a = generate_refresh_token().unwrap();
        let b = generate_refresh_token().unwrap();
        assert_ne!(a, b);
        assert!(a.expose().starts_with(REFRESH_TOKEN_PREFIX));
        let body = a.expose().strip_prefix(REFRESH_TOKEN_PREFIX).unwrap();
        assert_eq!(body.len(), 43); // 256 bits, base64url no padding
        let api = generate_api_token().unwrap();
        assert!(api.expose().starts_with("ochna_pat_"));
        assert_eq!(api_token_display_prefix(api.expose()).len(), 8);
        assert!(
            api.expose()
                .contains(&api_token_display_prefix(api.expose()))
        );
    }

    #[test]
    fn token_hash_is_deterministic_sha256() {
        assert_eq!(hash_token("abc"), hash_token("abc"));
        assert_ne!(hash_token("abc"), hash_token("abd"));
        // sha256("abc")
        assert_eq!(
            hash_token("abc")[..4],
            [0xba, 0x78, 0x16, 0xbf],
            "sha256 test vector"
        );
        assert!(hashes_equal(&hash_token("abc"), &hash_token("abc")));
        assert!(!hashes_equal(&hash_token("abc"), &hash_token("abd")));
        assert!(!hashes_equal(&hash_token("abc"), &[0u8; 5]));
    }
}
