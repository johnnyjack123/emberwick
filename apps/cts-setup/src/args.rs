//! Command line of the setup.
//!
//! ```text
//! cts-setup.exe                                   interactive install or update
//! cts-setup.exe --silent [--copilot-key yes|no] [--models keine|ocr|alle] [--[no-]autostart]
//! cts-setup.exe --dry-run --target <dir> [...]    unpacks into <dir>, only logs system changes
//! uninstall.exe --uninstall [--silent] [--delete-data]
//! cts-setup.exe --trust-certificate               elevated helper, started by the setup itself
//! ```
//!
//! `--models-dir <dir>` (dry run only) downloads models there instead of only
//! checking the real folder; `--for <s>` closes the dialog after s seconds.

use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Install,
    Uninstall,
    /// Elevated helper: trust the certificate in the payload, nothing else.
    TrustCertificate,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Models {
    None,
    /// Text recognition, needed to select text in Circle to Search.
    Ocr,
    /// Plus speech recognition (voice activity detection and Parakeet).
    All,
}

impl Models {
    /// Package ids of `cts_models::PACKAGES`.
    pub fn packages(self) -> &'static [&'static str] {
        match self {
            Models::None => &[],
            Models::Ocr => &["ocr"],
            Models::All => &["ocr", "vad", "parakeet"],
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Args {
    pub mode: Mode,
    pub silent: bool,
    pub dry_run: bool,
    pub target: Option<PathBuf>,
    pub copilot_key: Option<bool>,
    pub models: Option<Models>,
    /// `None`: keep what the config says (on for a first install).
    pub autostart: Option<bool>,
    pub models_dir: Option<PathBuf>,
    pub delete_data: bool,
    pub close_after: Option<u32>,
}

impl Default for Args {
    fn default() -> Self {
        Args {
            mode: Mode::Install,
            silent: false,
            dry_run: false,
            target: None,
            copilot_key: None,
            models: None,
            autostart: None,
            models_dir: None,
            delete_data: false,
            close_after: None,
        }
    }
}

/// The argument this setup passes to its elevated copy.
pub const TRUST_CERTIFICATE: &str = "--trust-certificate";

pub fn parse(args: impl IntoIterator<Item = String>) -> Result<Args, String> {
    let mut a = Args::default();
    let mut it = args.into_iter();
    let value = |it: &mut dyn Iterator<Item = String>, name: &str| {
        it.next()
            .ok_or_else(|| format!("{name} braucht einen Wert"))
    };
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--uninstall" => a.mode = Mode::Uninstall,
            TRUST_CERTIFICATE => a.mode = Mode::TrustCertificate,
            "--silent" => a.silent = true,
            "--dry-run" => a.dry_run = true,
            "--autostart" => a.autostart = Some(true),
            "--no-autostart" => a.autostart = Some(false),
            "--delete-data" => a.delete_data = true,
            "--target" => a.target = Some(PathBuf::from(value(&mut it, "--target")?)),
            "--models-dir" => a.models_dir = Some(PathBuf::from(value(&mut it, "--models-dir")?)),
            "--copilot-key" => {
                a.copilot_key = match value(&mut it, "--copilot-key")?.to_lowercase().as_str() {
                    "yes" | "ja" => Some(true),
                    "no" | "nein" => Some(false),
                    "auto" => None,
                    other => return Err(format!("--copilot-key: „{other}“ (yes, no oder auto)")),
                }
            }
            "--models" => {
                a.models = Some(match value(&mut it, "--models")?.to_lowercase().as_str() {
                    "none" | "keine" => Models::None,
                    "ocr" | "text" => Models::Ocr,
                    "all" | "alle" => Models::All,
                    other => return Err(format!("--models: „{other}“ (keine, ocr oder alle)")),
                })
            }
            "--for" => {
                a.close_after = Some(
                    value(&mut it, "--for")?
                        .parse()
                        .map_err(|_| "--for braucht Sekunden")?,
                )
            }
            other => return Err(format!("Unbekannter Parameter „{other}“")),
        }
    }
    if a.dry_run && a.target.is_none() {
        return Err("--dry-run braucht --target <Ordner>, damit nichts außerhalb landet".into());
    }
    if a.target.is_some() && !a.dry_run {
        return Err("--target gibt es nur zusammen mit --dry-run".into());
    }
    if a.models_dir.is_some() && !a.dry_run {
        return Err("--models-dir gibt es nur zusammen mit --dry-run".into());
    }
    if a.mode == Mode::TrustCertificate && (a.dry_run || a.silent) {
        return Err(format!("{TRUST_CERTIFICATE} steht allein"));
    }
    Ok(a)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(args: &[&str]) -> Result<Args, String> {
        parse(args.iter().map(|s| s.to_string()))
    }

    #[test]
    fn plain_start_is_an_interactive_install() {
        assert_eq!(p(&[]).unwrap(), Args::default());
        assert_eq!(Args::default().autostart, None);
        assert_eq!(p(&["--autostart"]).unwrap().autostart, Some(true));
    }

    #[test]
    fn silent_install_options() {
        let a = p(&[
            "--silent",
            "--copilot-key",
            "yes",
            "--models",
            "alle",
            "--no-autostart",
        ])
        .unwrap();
        assert!(a.silent);
        assert_eq!(a.autostart, Some(false));
        assert_eq!(a.copilot_key, Some(true));
        assert_eq!(a.models, Some(Models::All));
        assert_eq!(
            p(&["--copilot-key", "Nein"]).unwrap().copilot_key,
            Some(false)
        );
        assert_eq!(p(&["--copilot-key", "auto"]).unwrap().copilot_key, None);
        assert!(p(&["--copilot-key", "vielleicht"]).is_err());
        assert!(p(&["--models"]).is_err());
    }

    #[test]
    fn dry_runs_need_a_target_and_targets_need_a_dry_run() {
        assert!(p(&["--dry-run"]).is_err());
        assert!(p(&["--target", "x"]).is_err());
        assert!(p(&["--models-dir", "m"]).is_err());
        let a = p(&[
            "--dry-run",
            "--target",
            r"C:\tmp\x",
            "--models-dir",
            r"C:\tmp\m",
        ])
        .unwrap();
        assert!(a.dry_run);
        assert_eq!(a.target, Some(PathBuf::from(r"C:\tmp\x")));
    }

    #[test]
    fn modes() {
        assert_eq!(
            p(&["--uninstall", "--delete-data"]).unwrap().mode,
            Mode::Uninstall
        );
        assert_eq!(
            p(&[TRUST_CERTIFICATE]).unwrap().mode,
            Mode::TrustCertificate
        );
        assert!(p(&[TRUST_CERTIFICATE, "--silent"]).is_err());
        assert!(p(&["--bogus"]).is_err());
    }

    #[test]
    fn model_choices_name_catalog_packages() {
        for m in [Models::None, Models::Ocr, Models::All] {
            for id in m.packages() {
                assert!(cts_models::Package::by_id(id).is_some(), "{id}");
            }
        }
    }
}
