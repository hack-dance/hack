//! Label namespaces that Hack writes as resource ownership evidence.

/// Container, network and volume label namespaces that Hack writes to prove
/// which resources it owns. This mirrors `HACK_OWNERSHIP_LABEL_NAMESPACES` in
/// `src/lib/hack-ownership-labels.ts`, the source of truth;
/// `tests/hack-ownership-labels.test.ts` fails when the two lists differ.
///
/// Authored Compose declarations in these namespaces are ignored metadata and
/// never reach Engine resources. The native runtime generates its own labels
/// and verifies those independently; an authored declaration grants nothing.
pub(super) const HACK_OWNERSHIP_LABEL_NAMESPACES: [&str; 6] = [
    "io.hack-local.",
    "io.hack.native-config.",
    "io.hack.native-file.",
    "io.hack.storage-witness.",
    "io.hack.data-backup.",
    "io.hack.storage-copy.",
];

/// Whether `key` is inside a Hack ownership namespace or is a namespace root
/// without its trailing dot (for example `io.hack-local`).
pub(super) fn is_hack_ownership_label(key: &str) -> bool {
    HACK_OWNERSHIP_LABEL_NAMESPACES
        .iter()
        .any(|namespace| key.starts_with(namespace) || namespace.strip_suffix('.') == Some(key))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ownership_namespaces_and_roots_are_hack_ownership_labels() {
        for key in [
            "io.hack-local.owner",
            "io.hack-local",
            "io.hack.native-config.owner",
            "io.hack.native-config",
            "io.hack.native-file.token",
            "io.hack.native-file",
            "io.hack.storage-witness.carrier",
            "io.hack.storage-witness",
            "io.hack.data-backup.source",
            "io.hack.data-backup",
            "io.hack.storage-copy.owner",
            "io.hack.storage-copy",
        ] {
            assert!(is_hack_ownership_label(key), "{key}");
        }
    }

    #[test]
    fn near_miss_keys_are_not_hack_ownership_labels() {
        for key in [
            "io.hack",
            "io.hack.",
            "io.hacker.owner",
            "io.hack-localx.owner",
            "io.hack.native-configx",
            "io.hack.storage",
            "io.hack.custom",
            "example.io.hack-local.owner",
            "IO.HACK-LOCAL.OWNER",
        ] {
            assert!(!is_hack_ownership_label(key), "{key}");
        }
    }
}
