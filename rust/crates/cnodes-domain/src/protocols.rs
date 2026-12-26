//! Central protocol registry. Adding a protocol updates this one table instead of
//! scattered parser, selector and phone-serializer whitelists.

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProtocolKind {
    Vless,
    Vmess,
    Trojan,
    Ss,
    Hysteria2,
    Tuic,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProtocolSpec {
    pub kind: ProtocolKind,
    pub name: &'static str,
    pub phone_supported: bool,
    pub base_rank: u8,
}

pub const PROTOCOLS: &[ProtocolSpec] = &[
    ProtocolSpec {
        kind: ProtocolKind::Hysteria2,
        name: "hysteria2",
        phone_supported: true,
        base_rank: 0,
    },
    ProtocolSpec {
        kind: ProtocolKind::Tuic,
        name: "tuic",
        phone_supported: false,
        base_rank: 0,
    },
    ProtocolSpec {
        kind: ProtocolKind::Vless,
        name: "vless",
        phone_supported: true,
        base_rank: 1,
    },
    ProtocolSpec {
        kind: ProtocolKind::Trojan,
        name: "trojan",
        phone_supported: true,
        base_rank: 2,
    },
    ProtocolSpec {
        kind: ProtocolKind::Ss,
        name: "ss",
        phone_supported: true,
        base_rank: 3,
    },
    ProtocolSpec {
        kind: ProtocolKind::Vmess,
        name: "vmess",
        phone_supported: true,
        base_rank: 4,
    },
];

pub fn find(name: &str) -> Option<&'static ProtocolSpec> {
    PROTOCOLS.iter().find(|spec| spec.name == name)
}

pub fn names() -> impl Iterator<Item = &'static str> {
    PROTOCOLS.iter().map(|spec| spec.name)
}

pub fn phone_supported(kind: &str) -> bool {
    find(kind).is_some_and(|spec| spec.phone_supported)
}

pub fn base_rank(kind: &str) -> Option<u8> {
    find(kind).map(|spec| spec.base_rank)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn registry_is_unique_and_covers_all_six_protocols() {
        let unique: HashSet<_> = names().collect();
        assert_eq!(unique.len(), 6);
        assert_eq!(PROTOCOLS.len(), 6);
        assert_eq!(PROTOCOLS.iter().filter(|s| s.phone_supported).count(), 5);
        for spec in PROTOCOLS {
            assert_eq!(find(spec.name), Some(spec));
            assert_eq!(base_rank(spec.name), Some(spec.base_rank));
            assert_eq!(phone_supported(spec.name), spec.phone_supported);
        }
        assert!(find("unknown").is_none());
    }
}
