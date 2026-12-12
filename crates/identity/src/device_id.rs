use std::fmt;
use std::str::FromStr;

const ALPHABET: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
/// Length of the canonical text form (32 bytes in unpadded base32).
pub const DEVICE_ID_TEXT_LEN: usize = 52;

/// Stable device identifier: BLAKE3 of the device certificate (DER).
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct DeviceId([u8; 32]);

impl DeviceId {
    pub fn from_certificate(cert_der: &[u8]) -> Self {
        Self(*blake3::hash(cert_der).as_bytes())
    }

    pub const fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// Short prefix for compact display. Not unique; never use for authorization.
    pub fn short(&self) -> String {
        self.to_string()[..8].to_string()
    }

    /// Text form grouped in blocks of four for human comparison.
    pub fn grouped(&self) -> String {
        let s = self.to_string();
        s.as_bytes()
            .chunks(4)
            .map(|c| String::from_utf8_lossy(c).into_owned())
            .collect::<Vec<_>>()
            .join("-")
    }
}

impl fmt::Display for DeviceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut out = String::with_capacity(DEVICE_ID_TEXT_LEN);
        let mut buffer: u32 = 0;
        let mut bits = 0;
        for &byte in &self.0 {
            buffer = (buffer << 8) | u32::from(byte);
            bits += 8;
            while bits >= 5 {
                bits -= 5;
                out.push(char::from(ALPHABET[((buffer >> bits) & 31) as usize]));
            }
        }
        if bits > 0 {
            out.push(char::from(ALPHABET[((buffer << (5 - bits)) & 31) as usize]));
        }
        f.write_str(&out)
    }
}

impl fmt::Debug for DeviceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "DeviceId({})", self.short())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid device ID: {0}")]
pub struct ParseDeviceIdError(&'static str);

impl FromStr for DeviceId {
    type Err = ParseDeviceIdError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let cleaned: Vec<u8> = s
            .bytes()
            .filter(|b| *b != b'-' && !b.is_ascii_whitespace())
            .map(|b| b.to_ascii_uppercase())
            .collect();
        if cleaned.len() != DEVICE_ID_TEXT_LEN {
            return Err(ParseDeviceIdError("wrong length"));
        }
        let mut out = [0u8; 32];
        let mut idx = 0;
        let mut buffer: u32 = 0;
        let mut bits = 0;
        for c in cleaned {
            let v = ALPHABET
                .iter()
                .position(|a| *a == c)
                .ok_or(ParseDeviceIdError("invalid character"))?;
            buffer = (buffer << 5) | v as u32;
            bits += 5;
            if bits >= 8 {
                bits -= 8;
                if idx < 32 {
                    out[idx] = ((buffer >> bits) & 0xff) as u8;
                    idx += 1;
                }
            }
        }
        if idx != 32 || (buffer & ((1 << bits) - 1)) != 0 {
            return Err(ParseDeviceIdError("non-canonical encoding"));
        }
        Ok(Self(out))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        for seed in 0u8..20 {
            let id = DeviceId::from_certificate(&[seed; 40]);
            let text = id.to_string();
            assert_eq!(text.len(), DEVICE_ID_TEXT_LEN);
            assert_eq!(text.parse::<DeviceId>().unwrap(), id);
            assert_eq!(id.grouped().parse::<DeviceId>().unwrap(), id);
            assert_eq!(text.to_lowercase().parse::<DeviceId>().unwrap(), id);
        }
    }

    #[test]
    fn rejects_garbage() {
        assert!("abc".parse::<DeviceId>().is_err());
        assert!("1".repeat(52).parse::<DeviceId>().is_err());
        // Last character carries 4 padding bits that must be zero.
        let mut s = DeviceId::from_bytes([0; 32]).to_string();
        s.pop();
        s.push('B');
        assert!(s.parse::<DeviceId>().is_err());
    }
}
