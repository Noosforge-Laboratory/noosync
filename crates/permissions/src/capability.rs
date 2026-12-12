use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

/// Independent permissions that can be granted to a trusted device.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Capability {
    Input,
    Clipboard,
    Transfer,
    Filesystem,
    Screen,
    Remote,
    Audio,
    Power,
    Plugin,
    Automation,
}

impl Capability {
    pub const ALL: [Capability; 10] = [
        Self::Input,
        Self::Clipboard,
        Self::Transfer,
        Self::Filesystem,
        Self::Screen,
        Self::Remote,
        Self::Audio,
        Self::Power,
        Self::Plugin,
        Self::Automation,
    ];

    pub const fn bit(self) -> u32 {
        1 << (self as u32)
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::Input => "INPUT",
            Self::Clipboard => "CLIPBOARD",
            Self::Transfer => "TRANSFER",
            Self::Filesystem => "FILESYSTEM",
            Self::Screen => "SCREEN",
            Self::Remote => "REMOTE",
            Self::Audio => "AUDIO",
            Self::Power => "POWER",
            Self::Plugin => "PLUGIN",
            Self::Automation => "AUTOMATION",
        }
    }
}

impl fmt::Display for Capability {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

impl FromStr for Capability {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|c| c.name().eq_ignore_ascii_case(s))
            .ok_or_else(|| format!("unknown capability {s:?}"))
    }
}

/// A set of capabilities stored as a bitmask.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub struct CapabilitySet(u32);

impl CapabilitySet {
    const MASK: u32 = (1 << Capability::ALL.len()) - 1;

    pub const fn empty() -> Self {
        Self(0)
    }

    /// Capabilities granted by default after pairing: file transfer only.
    pub const fn default_after_pairing() -> Self {
        Self(Capability::Transfer.bit())
    }

    /// Unknown bits are dropped so a corrupt value can never grant extra rights.
    pub const fn from_bits(bits: u32) -> Self {
        Self(bits & Self::MASK)
    }

    pub const fn bits(self) -> u32 {
        self.0
    }

    pub const fn contains(self, cap: Capability) -> bool {
        self.0 & cap.bit() != 0
    }

    pub fn insert(&mut self, cap: Capability) {
        self.0 |= cap.bit();
    }

    pub fn remove(&mut self, cap: Capability) {
        self.0 &= !cap.bit();
    }

    pub fn iter(self) -> impl Iterator<Item = Capability> {
        Capability::ALL
            .into_iter()
            .filter(move |c| self.contains(*c))
    }
}

impl FromIterator<Capability> for CapabilitySet {
    fn from_iter<T: IntoIterator<Item = Capability>>(iter: T) -> Self {
        let mut s = Self::empty();
        for c in iter {
            s.insert(c);
        }
        s
    }
}

impl Serialize for CapabilitySet {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_seq(self.iter())
    }
}

impl<'de> Deserialize<'de> for CapabilitySet {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let v = Vec::<Capability>::deserialize(d)?;
        Ok(v.into_iter().collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capabilities_are_independent() {
        let set = CapabilitySet::default_after_pairing();
        assert!(set.contains(Capability::Transfer));
        for c in Capability::ALL {
            if c != Capability::Transfer {
                assert!(!set.contains(c), "{c} must not be granted by default");
            }
        }
    }

    #[test]
    fn unknown_bits_are_masked() {
        let s = CapabilitySet::from_bits(u32::MAX);
        assert_eq!(s.iter().count(), Capability::ALL.len());
        assert_eq!(s.bits() & !CapabilitySet::MASK, 0);
    }

    #[test]
    fn parse_names() {
        for c in Capability::ALL {
            assert_eq!(c.name().to_lowercase().parse::<Capability>().unwrap(), c);
        }
        assert!("ROOT".parse::<Capability>().is_err());
    }
}
