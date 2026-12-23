//! Shared by the setup program and its build tool `cts-pack`: the payload format
//! and the sparse package's manifest and version.

pub mod appx;
pub mod payload;

/// Payload names. `app/` goes to the install folder as is; `setup/` is only used
/// by the setup itself.
pub mod names {
    pub const APP_PREFIX: &str = "app/";
    pub const MSIX: &str = "setup/CircleToSearch.msix";
    pub const CERTIFICATE: &str = "setup/CircleToSearch.cer";

    /// Metadata keys of the payload index.
    pub const META_ARCH: &str = "arch";
    pub const META_APP_VERSION: &str = "app_version";
    pub const META_PACKAGE_VERSION: &str = "package_version";
}
