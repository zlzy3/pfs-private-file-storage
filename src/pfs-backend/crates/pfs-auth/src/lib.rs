//! pfs-auth：密码哈希、JWT 签发/校验、分享令牌（架构文档 5.2 / ADR-02 / SEC-1 / SEC-3）。
//! 不直接读写 users 表（通过 Repository）。

use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use rand_core::OsRng;
use argon2::{Algorithm, Argon2, Params, Version};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use chrono::{DateTime, Utc};
use jsonwebtoken::{decode, encode, DecodingKey, EncodingKey, Header, Validation};
use pfs_core::PfsError;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Argon2id 参数：m=19456 KiB, t=2, p=1（OWASP 推荐，3.1）。
fn argon2() -> Argon2<'static> {
    let params = Params::new(19456, 2, 1, None).expect("valid argon2 params");
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
}

/// 密码哈希（在 spawn_blocking 中调用，避免阻塞运行时）。
pub fn hash_password(password: &str) -> Result<String, PfsError> {
    let salt = SaltString::generate(&mut OsRng);
    argon2()
        .hash_password(password.as_bytes(), &salt)
        .map(|h| h.to_string())
        .map_err(|e| PfsError::Internal(format!("hash failed: {e}")))
}

/// 密码校验。哈希格式非法时返回 false（不泄露细节）。
pub fn verify_password(password: &str, hash: &str) -> bool {
    match PasswordHash::new(hash) {
        Ok(parsed) => argon2()
            .verify_password(password.as_bytes(), &parsed)
            .is_ok(),
        Err(_) => false,
    }
}

/// 密码强度策略（5.2）：长度 ≥ min_len，非纯数字，非用户名。
pub fn check_password_strength(password: &str, username: &str, min_len: usize) -> Result<(), PfsError> {
    if password.chars().count() < min_len {
        return Err(PfsError::BadRequest(format!(
            "password must be at least {min_len} characters"
        )));
    }
    if password.chars().all(|c| c.is_ascii_digit()) {
        return Err(PfsError::BadRequest(
            "password must not be all digits".into(),
        ));
    }
    if password.eq_ignore_ascii_case(username) {
        return Err(PfsError::BadRequest(
            "password must not equal username".into(),
        ));
    }
    Ok(())
}

// ---------- JWT ----------

/// JWT claims：只承载 sub / jti / iat / exp / tv，不承载 role（ADR-02 / SEC-1）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Claims {
    pub sub: i64,
    pub jti: String,
    pub iat: i64,
    pub exp: i64,
    pub tv: i64,
}

#[derive(Clone)]
pub struct JwtIssuer {
    secret: Vec<u8>,
    ttl_secs: i64,
}

impl JwtIssuer {
    pub fn new(secret: Vec<u8>, ttl_secs: i64) -> Result<Self, PfsError> {
        if secret.len() < 32 {
            return Err(PfsError::Internal(
                "jwt secret must be at least 32 bytes".into(),
            ));
        }
        Ok(JwtIssuer { secret, ttl_secs })
    }

    /// 签发令牌。now 由调用方注入。
    pub fn issue(&self, user_id: i64, token_version: i64, now: DateTime<Utc>) -> Result<(String, DateTime<Utc>), PfsError> {
        let exp = now + chrono::Duration::seconds(self.ttl_secs);
        let claims = Claims {
            sub: user_id,
            jti: random_token()?,
            iat: now.timestamp(),
            exp: exp.timestamp(),
            tv: token_version,
        };
        let token = encode(
            &Header::new(jsonwebtoken::Algorithm::HS256),
            &claims,
            &EncodingKey::from_secret(&self.secret),
        )
        .map_err(|e| PfsError::Internal(format!("jwt encode failed: {e}")))?;
        Ok((token, exp))
    }

    /// 校验签名与 exp（按调用方注入的 now），返回 claims。不校验 tv（由调用方查库比对）。
    pub fn verify_at(&self, token: &str, now: DateTime<Utc>) -> Result<Claims, PfsError> {
        let mut validation = Validation::new(jsonwebtoken::Algorithm::HS256);
        validation.leeway = 0;
        // exp 由下面的 now 判定，避免依赖系统时钟，便于测试与时间注入。
        validation.validate_exp = false;
        let data = decode::<Claims>(
            token,
            &DecodingKey::from_secret(&self.secret),
            &validation,
        )
        .map_err(|_| PfsError::Unauthorized("invalid token".into()))?;
        let claims = data.claims;
        if claims.exp <= now.timestamp() {
            return Err(PfsError::Unauthorized("token expired".into()));
        }
        Ok(claims)
    }

    /// 校验签名与 exp（使用系统当前时间）。
    pub fn verify(&self, token: &str) -> Result<Claims, PfsError> {
        self.verify_at(token, Utc::now())
    }
}

// ---------- 分享令牌 ----------

/// 32 字节 CSPRNG → Base64URL 无填充（43 字符）。
pub fn random_token() -> Result<String, PfsError> {
    let mut buf = [0u8; 32];
    getrandom::getrandom(&mut buf)
        .map_err(|e| PfsError::Internal(format!("csprng failed: {e}")))?;
    Ok(URL_SAFE_NO_PAD.encode(buf))
}

/// sha256(token) 十六进制小写（库中只存摘要，SEC-3）。
pub fn hash_token(token: &str) -> String {
    let mut h = Sha256::new();
    h.update(token.as_bytes());
    hex(&h.finalize())
}

fn hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn password_hash_roundtrip() {
        let h = hash_password("correct horse battery").unwrap();
        assert!(h.starts_with("$argon2id$"));
        assert!(verify_password("correct horse battery", &h));
        assert!(!verify_password("wrong password", &h));
        assert!(!verify_password("x", "not-a-hash"));
    }

    #[test]
    fn password_strength_rules() {
        assert!(check_password_strength("abcdefghij", "alice", 10).is_ok());
        assert!(check_password_strength("short", "alice", 10).is_err());
        assert!(check_password_strength("1234567890", "alice", 10).is_err());
        assert!(check_password_strength("alice", "alice", 4).is_err());
        assert!(check_password_strength("ALICE", "alice", 4).is_err());
    }

    #[test]
    fn jwt_roundtrip_and_no_role_claim() {
        let now = Utc.with_ymd_and_hms(2026, 12, 31, 0, 0, 0).unwrap();
        let issuer = JwtIssuer::new(vec![7u8; 32], 3600).unwrap();
        let (token, exp) = issuer.issue(42, 3, now).unwrap();
        assert_eq!(exp, now + chrono::Duration::seconds(3600));
        let claims = issuer.verify_at(&token, now).unwrap();
        assert_eq!(claims.sub, 42);
        assert_eq!(claims.tv, 3);
        assert_eq!(claims.iat, now.timestamp());
        // payload 中不得出现 role 字段
        let payload = token.split('.').nth(1).unwrap();
        let raw = URL_SAFE_NO_PAD.decode(payload).unwrap();
        let v: serde_json::Value = serde_json::from_slice(&raw).unwrap();
        assert!(v.get("role").is_none());
        assert_eq!(v["sub"], 42);
    }

    #[test]
    fn jwt_rejects_tampered_and_expired() {
        let now = Utc.with_ymd_and_hms(2026, 12, 31, 0, 0, 0).unwrap();
        let issuer = JwtIssuer::new(vec![7u8; 32], 60).unwrap();
        let (token, _) = issuer.issue(1, 1, now).unwrap();
        // 篡改签名
        let mut bad = token.clone();
        bad.push('x');
        assert!(issuer.verify(&bad).is_err());
        // 过期：按注入时间判定（不依赖系统时钟）
        let (tok, exp) = issuer.issue(1, 1, now).unwrap();
        assert!(issuer.verify_at(&tok, now).is_ok());
        assert!(issuer.verify_at(&tok, exp - chrono::Duration::seconds(1)).is_ok());
        assert!(issuer.verify_at(&tok, exp).is_err());
        assert!(issuer.verify_at(&tok, exp + chrono::Duration::seconds(1)).is_err());
        // 不同密钥
        let other = JwtIssuer::new(vec![9u8; 32], 60).unwrap();
        assert!(other.verify(&token).is_err());
    }

    #[test]
    fn jwt_secret_min_length() {
        assert!(JwtIssuer::new(vec![1u8; 31], 60).is_err());
        assert!(JwtIssuer::new(vec![1u8; 32], 60).is_ok());
    }

    #[test]
    fn share_token_is_43_chars_and_hash_differs() {
        let t = random_token().unwrap();
        assert_eq!(t.len(), 43);
        assert!(!t.contains('='));
        let h = hash_token(&t);
        assert_eq!(h.len(), 64);
        assert_ne!(h, t);
        assert_ne!(random_token().unwrap(), t);
    }
}
