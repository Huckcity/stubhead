//! Offline licence keys for Stubhead.
//!
//! Format: `SBH1.<base64url(payload json)>.<base64url(ed25519 signature)>`.
//! The signature covers the decoded payload bytes. Verification is offline; the
//! public key is compiled in, the private key never ships.

use std::path::PathBuf;

use base64::Engine;
use ed25519_dalek::{Signature, Verifier, VerifyingKey};
use serde::{Deserialize, Serialize};

pub const PUBLIC_KEY_B64: &str = "csnQIU9hPfLW+Eu/i7YDNNzchSEWH6/U5FXYqXd/Cy0=";
pub const PREFIX: &str = "SBH1";
pub const BUY_URL: &str = "https://stubhead.com/#pricing";

#[derive(Debug, thiserror::Error)]
pub enum LicenceError {
    #[error("not a Stubhead licence key")]
    Prefix,
    #[error("malformed licence key")]
    Malformed,
    #[error("invalid signature")]
    Signature,
    #[error("licence is for {0}, not stubhead")]
    WrongProduct(String),
    #[error("licence expired on {0}")]
    Expired(String),
    #[error("licence not yet valid")]
    NotYetValid,
    #[error("{0}")]
    Json(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Tier {
    Pro,
    Team,
    Site,
}

impl Tier {
    pub fn as_str(self) -> &'static str {
        match self {
            Tier::Pro => "pro",
            Tier::Team => "team",
            Tier::Site => "site",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Licence {
    pub v: u32,
    pub product: String,
    pub tier: Tier,
    pub email: String,
    pub seats: u32,
    /// Unix seconds.
    pub iat: i64,
    /// Unix seconds; 0 means perpetual.
    pub exp: i64,
    #[serde(default)]
    pub order: String,
}

impl Licence {
    pub fn is_valid_at(&self, now: i64) -> Result<(), LicenceError> {
        if self.product != "stubhead" {
            return Err(LicenceError::WrongProduct(self.product.clone()));
        }
        if self.iat > now + 86400 {
            return Err(LicenceError::NotYetValid);
        }
        if self.exp != 0 && now > self.exp {
            return Err(LicenceError::Expired(self.exp.to_string()));
        }
        Ok(())
    }

    pub fn expiry_date(&self) -> String {
        if self.exp == 0 {
            return "perpetual".to_string();
        }
        // Civil date from unix seconds (Howard Hinnant's algorithm).
        let days = self.exp.div_euclid(86400);
        let z = days + 719_468;
        let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
        let doe = z - era * 146_097;
        let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
        let y = yoe + era * 400;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let d = doy - (153 * mp + 2) / 5 + 1;
        let m = if mp < 10 { mp + 3 } else { mp - 9 };
        let y = if m <= 2 { y + 1 } else { y };
        format!("{y:04}-{m:02}-{d:02}")
    }
}

fn b64() -> base64::engine::GeneralPurpose {
    base64::engine::general_purpose::URL_SAFE_NO_PAD
}

/// Verify a licence key string and return its claims.
pub fn verify(key: &str) -> Result<Licence, LicenceError> {
    verify_at(key, now_unix())
}

pub fn verify_at(key: &str, now: i64) -> Result<Licence, LicenceError> {
    let key = key.trim();
    let mut parts = key.split('.');
    if parts.next() != Some(PREFIX) {
        return Err(LicenceError::Prefix);
    }
    let payload_b64 = parts.next().ok_or(LicenceError::Malformed)?;
    let sig_b64 = parts.next().ok_or(LicenceError::Malformed)?;
    if parts.next().is_some() {
        return Err(LicenceError::Malformed);
    }
    let payload = b64()
        .decode(payload_b64)
        .map_err(|_| LicenceError::Malformed)?;
    let sig_bytes = b64().decode(sig_b64).map_err(|_| LicenceError::Malformed)?;
    let sig_arr: [u8; 64] = sig_bytes
        .as_slice()
        .try_into()
        .map_err(|_| LicenceError::Malformed)?;
    let pubkey_bytes: [u8; 32] = base64::engine::general_purpose::STANDARD
        .decode(PUBLIC_KEY_B64)
        .map_err(|_| LicenceError::Malformed)?
        .as_slice()
        .try_into()
        .map_err(|_| LicenceError::Malformed)?;
    let verifying_key =
        VerifyingKey::from_bytes(&pubkey_bytes).map_err(|_| LicenceError::Signature)?;
    let signature = Signature::from_bytes(&sig_arr);
    verifying_key
        .verify(&payload, &signature)
        .map_err(|_| LicenceError::Signature)?;
    let licence: Licence =
        serde_json::from_slice(&payload).map_err(|e| LicenceError::Json(e.to_string()))?;
    licence.is_valid_at(now)?;
    Ok(licence)
}

pub fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub fn licence_path() -> PathBuf {
    if let Ok(dir) = std::env::var("XDG_CONFIG_HOME") {
        PathBuf::from(dir).join("stubhead").join("licence")
    } else {
        let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
        PathBuf::from(home)
            .join(".config")
            .join("stubhead")
            .join("licence")
    }
}

/// The active licence: `$STUBHEAD_LICENCE` first, then the config file.
pub fn current() -> Option<Result<Licence, LicenceError>> {
    let raw = std::env::var("STUBHEAD_LICENCE")
        .ok()
        .filter(|s| !s.trim().is_empty());
    let raw = raw.or_else(|| std::fs::read_to_string(licence_path()).ok())?;
    Some(verify(&raw))
}

/// True when a valid licence is active (or the build is a development build that
/// has `$STUBHEAD_DEV=1` set).
pub fn is_licensed() -> bool {
    if std::env::var("STUBHEAD_DEV")
        .map(|v| v == "1")
        .unwrap_or(false)
    {
        return true;
    }
    matches!(current(), Some(Ok(_)))
}

pub fn activate(key: &str) -> Result<Licence, LicenceError> {
    let licence = verify(key)?;
    let path = licence_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    std::fs::write(&path, key.trim()).map_err(|_| LicenceError::Malformed)?;
    Ok(licence)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_garbage() {
        assert!(matches!(verify("nope"), Err(LicenceError::Prefix)));
        assert!(matches!(verify("SBH1.abc"), Err(LicenceError::Malformed)));
        assert!(matches!(
            verify("SBH1.!!!.!!!"),
            Err(LicenceError::Malformed)
        ));
    }

    #[test]
    fn expiry_format() {
        let licence = Licence {
            v: 1,
            product: "stubhead".into(),
            tier: Tier::Pro,
            email: "a@b.c".into(),
            seats: 1,
            iat: 0,
            exp: 1_798_761_600, // 2027-01-01 UTC
            order: String::new(),
        };
        assert_eq!(licence.expiry_date(), "2027-01-01");
    }
}
