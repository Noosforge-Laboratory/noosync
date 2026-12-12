//! Short Authentication String used during pairing.
//!
//! Both peers export keying material from the *same* TLS 1.3 session
//! (RFC 5705 / RFC 8446 §7.5). The exporter secret is derived from the full
//! handshake transcript, which includes both certificates, so an active
//! man-in-the-middle (two separate TLS sessions) yields different codes on
//! each side. The users comparing the codes is what authenticates the pairing.

/// TLS exporter label. Changing it is a protocol break.
pub const PAIRING_SAS_LABEL: &[u8] = b"EXPORTER-noosync-pairing-sas-v1";

/// Number of exporter bytes consumed by [`pairing_code`].
pub const SAS_MATERIAL_LEN: usize = 8;

/// Render exporter output as a 6-digit code (`123 456`).
pub fn pairing_code(material: &[u8; SAS_MATERIAL_LEN]) -> String {
    let n = u64::from_be_bytes(*material) % 1_000_000;
    format!("{:03} {:03}", n / 1000, n % 1000)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn six_digits() {
        assert_eq!(pairing_code(&[0; 8]), "000 000");
        let c = pairing_code(&[0xff; 8]);
        assert_eq!(c.len(), 7);
        assert!(c.chars().filter(|c| c.is_ascii_digit()).count() == 6);
    }
}
