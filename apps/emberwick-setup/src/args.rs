//! Command line of the setup.
//!
//! ```text
//! emberwick-setup.exe                                   interactive install or update
//! emberwick-setup.exe --silent [--copilot-key yes|no] [--models keine|ocr|assistent|suche|fotos] [--[no-]autostart]
//! emberwick-setup.exe --dry-run --target <dir> [...]    unpacks into <dir>, only logs system changes
//! uninstall.exe --uninstall [--silent] [--delete-data]
//! emberwick-setup.exe --trust-certificate               elevated helper, started by the setup itself
//! ```
//!
//! `--models-dir <dir>` (dry run only) downloads models there instead of only
//! checking the real folder; `--for <s>` closes the dialog after s seconds.
//! The dialog downloads no models unless `--models` names some: the app offers them
//! next to the feature that needs them.

use std::path::PathBuf;

use emberwick_core::tr;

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
    /// Text recognition, needed to select text in the screen search.
    Ocr,
    /// Plus speech recognition (voice activity detection and Parakeet) and the
    /// wake word's feature models, which use the same voice activity detection:
    /// what the assistant needs. Once called `alle`, which it never was.
    Assistant,
    /// Plus the embedding model the note search finds notes by meaning with
    /// (EmbeddingGemma, under the Gemma Terms of Use).
    Search,
    /// Plus the photo model of the photo search (SigLIP 2, Apache 2.0).
    Photos,
}

impl Models {
    /// Package ids of `emberwick_models::PACKAGES`.
    pub fn packages(self) -> &'static [&'static str] {
        // The assistant reads aloud with George by default, and an answer may switch
        // between German and English sentence by sentence, so both voice packages come along.
        const ASSISTANT: [&str; 7] =
            ["ocr", "vad", "parakeet", "wakeword", "tts-pocket-mimi", "tts-pocket-de", "tts-pocket-en"];
        const SEARCH: [&str; 8] = [
            "ocr", "vad", "parakeet", "wakeword", "tts-pocket-mimi", "tts-pocket-de", "tts-pocket-en", "embed-gemma",
        ];
        const PHOTOS: [&str; 9] = [
            "ocr", "vad", "parakeet", "wakeword", "tts-pocket-mimi", "tts-pocket-de", "tts-pocket-en", "embed-gemma",
            "photos",
        ];
        match self {
            Models::None => &[],
            Models::Ocr => &["ocr"],
            Models::Assistant => &ASSISTANT,
            Models::Search => &SEARCH,
            Models::Photos => &PHOTOS,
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
        it.next().ok_or_else(|| {
            tr!(
                "{name} braucht einen Wert",
                "{name} needs a value",
                name = name
            )
        })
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
                    other => {
                        return Err(tr!(
                            "--copilot-key: „{other}“ (yes, no oder auto)",
                            "--copilot-key: \"{other}\" (yes, no or auto)",
                            other = other
                        ));
                    }
                }
            }
            "--models" => {
                a.models = Some(match value(&mut it, "--models")?.to_lowercase().as_str() {
                    "none" | "keine" => Models::None,
                    "ocr" | "text" => Models::Ocr,
                    // `all`/`alle` were the old names of this choice.
                    "assistant" | "assistent" | "all" | "alle" => Models::Assistant,
                    "search" | "suche" => Models::Search,
                    "photos" | "fotos" => Models::Photos,
                    other => {
                        return Err(tr!(
                            "--models: „{other}“ (keine, ocr, assistent, suche oder fotos)",
                            "--models: \"{other}\" (none, ocr, assistant, search or photos)",
                            other = other
                        ));
                    }
                })
            }
            "--for" => {
                a.close_after = Some(
                    value(&mut it, "--for")?
                        .parse()
                        .map_err(|_| tr!("--for braucht Sekunden", "--for needs seconds"))?,
                )
            }
            // Read by `emberwick_core::i18n::from_args`.
            emberwick_core::i18n::ARG_LANG => {
                let code = value(&mut it, emberwick_core::i18n::ARG_LANG)?;
                if emberwick_core::i18n::Lang::from_code(&code).is_none() {
                    return Err(tr!(
                        "--lang: „{code}“ (de oder en)",
                        "--lang: \"{code}\" (de or en)",
                        code = code
                    ));
                }
            }
            other => {
                return Err(tr!(
                    "Unbekannter Parameter „{other}“",
                    "Unknown parameter \"{other}\"",
                    other = other
                ));
            }
        }
    }
    if a.dry_run && a.target.is_none() {
        return Err(tr!(
            "--dry-run braucht --target <Ordner>, damit nichts außerhalb landet",
            "--dry-run needs --target <folder>, so nothing ends up outside it"
        )
        .into());
    }
    if a.target.is_some() && !a.dry_run {
        return Err(tr!(
            "--target gibt es nur zusammen mit --dry-run",
            "--target only works with --dry-run"
        )
        .into());
    }
    if a.models_dir.is_some() && !a.dry_run {
        return Err(tr!(
            "--models-dir gibt es nur zusammen mit --dry-run",
            "--models-dir only works with --dry-run"
        )
        .into());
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
            "assistent",
            "--no-autostart",
        ])
        .unwrap();
        assert!(a.silent);
        assert_eq!(a.autostart, Some(false));
        assert_eq!(a.copilot_key, Some(true));
        assert_eq!(a.models, Some(Models::Assistant));
        // The old spelling still works in scripts.
        for old in ["alle", "all", "Assistant"] {
            let models = p(&["--models", old]).unwrap().models;
            assert_eq!(models, Some(Models::Assistant), "{old}");
        }
        assert_eq!(
            p(&["--copilot-key", "Nein"]).unwrap().copilot_key,
            Some(false)
        );
        assert_eq!(p(&["--copilot-key", "auto"]).unwrap().copilot_key, None);
        assert!(p(&["--copilot-key", "vielleicht"]).is_err());
        assert!(p(&["--models"]).is_err());
        assert_eq!(p(&["--models", "Suche"]).unwrap().models, Some(Models::Search));
        assert_eq!(p(&["--models", "fotos"]).unwrap().models, Some(Models::Photos));
        assert_eq!(p(&["--models", "photos"]).unwrap().models, Some(Models::Photos));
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
        for m in [Models::None, Models::Ocr, Models::Assistant, Models::Search, Models::Photos] {
            for id in m.packages() {
                let pkg = emberwick_models::Package::by_id(id);
                assert!(pkg.is_some(), "{id}");
                assert!(pkg.is_some_and(|p| p.published), "{id}");
            }
        }
        // Only the search choice downloads a model under extra terms.
        let with_terms = |m: Models| {
            m.packages()
                .iter()
                .any(|id| emberwick_models::Package::by_id(id).is_some_and(|p| p.terms.is_some()))
        };
        assert!(with_terms(Models::Search) && with_terms(Models::Photos));
        assert!(!with_terms(Models::Assistant) && !with_terms(Models::Ocr));
        // The wake word needs the voice activity detection it comes with.
        for m in [Models::Assistant, Models::Search] {
            assert!(m.packages().contains(&"wakeword") && m.packages().contains(&"vad"));
        }
    }
}
