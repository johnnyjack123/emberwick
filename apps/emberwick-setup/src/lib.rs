//! Shared by the setup program and its build tool `emberwick-pack`: the payload format,
//! the sparse package's manifest and version, and its registration (which the CI
//! check drives through `emberwick-pack`).

pub mod appx;
pub mod package;
pub mod payload;

/// Payload names. `app/` goes to the install folder as is; `setup/` is only used
/// by the setup itself.
pub mod names {
    pub const APP_PREFIX: &str = "app/";
    pub const MSIX: &str = "setup/Emberwick.msix";
    pub const CERTIFICATE: &str = "setup/Emberwick.cer";

    /// Metadata keys of the payload index.
    pub const META_ARCH: &str = "arch";
    pub const META_APP_VERSION: &str = "app_version";
    pub const META_PACKAGE_VERSION: &str = "package_version";
}

/// Whether the setup carries the signed package for the Copilot key. Builds
/// without the signing certificate (CI without its secrets) leave it out; such
/// a setup offers the hotkey instead.
pub fn carries_package(index: &payload::Index) -> bool {
    index.entry(names::MSIX).is_some() && index.entry(names::CERTIFICATE).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;
    use payload::{Entry, Index};

    #[test]
    fn package_needs_msix_and_certificate() {
        let entry = |name: &str| Entry {
            name: name.into(),
            size: 0,
            packed: 0,
            sha256: [0; 32],
        };
        let mut index = Index {
            meta: Vec::new(),
            entries: vec![entry("app/emberwick.exe")],
        };
        assert!(!carries_package(&index));
        index.entries.push(entry(names::MSIX));
        assert!(!carries_package(&index));
        index.entries.push(entry(names::CERTIFICATE));
        assert!(carries_package(&index));
    }
}
