//! The runtime's view of its modules ([`emberwick_models::modules`]): whether one may
//! run, and how it shows up in `runtime.hello`, `runtime.status` and
//! `runtime.modules`.

use serde_json::{Value, json};

use emberwick_core::config::Config;
use emberwick_core::{app, tr};
use emberwick_models::State as PackageState;
use emberwick_models::modules::Module;
use emberwick_runtime_client::protocol::code;

use super::rpc::RpcError;
use super::service::{Service, State};

/// Where the models come from; names the runtime, not an app, because any program
/// may be the one asking.
pub fn install_hint() -> String {
    tr!(
        "Die Modelle lassen sich in {runtime} unter „Modelle“ herunterladen.",
        "You can download the models in {runtime} under \"Models\".",
        runtime = app::RUNTIME_DISPLAY_NAME
    )
}

/// The error of a call to a module that is switched off.
pub fn disabled(module: &Module) -> RpcError {
    RpcError::new(
        code::MODULE_DISABLED,
        tr!(
            "Das Modul „{name}“ ist in {runtime} ausgeschaltet.",
            "The module \"{name}\" is turned off in {runtime}.",
            name = module.name(),
            runtime = app::RUNTIME_DISPLAY_NAME
        ),
    )
    .with_data(json!({ "module": module.id }))
}

/// Settings as this build follows them (e.g. the speech engine it really has).
pub fn effective(cfg: &Config) -> Config {
    super::stt::effective(cfg)
}

/// Whether `module` may run now: enabled, ONNX Runtime present, models complete.
pub fn check(module: &Module, cfg: &Config) -> Result<(), RpcError> {
    let cfg = effective(cfg);
    if !module.enabled(&cfg) {
        return Err(disabled(module));
    }
    let missing = module.missing(&cfg, &emberwick_core::paths::models_dir());
    if !missing.is_empty() {
        return Err(RpcError::new(
            code::MODEL_MISSING,
            tr!(
                "Das Modul „{name}“ ist nicht installiert. {hint}",
                "The module \"{name}\" isn't installed. {hint}",
                name = module.name(),
                hint = install_hint()
            ),
        )
        .with_data(json!({
            "module": module.id,
            "missing": missing.iter().map(|(p, problems)| json!({
                "package": p.id,
                "name": p.name.get(),
                "problems": problems,
            })).collect::<Vec<_>>(),
        })));
    }
    let ort = emberwick_core::paths::ort_dll();
    // Modules that need no model (speech output with Windows' voices) work without
    // ONNX Runtime; speech output then leaves its local voices out.
    if !(module.required)(&cfg).is_empty() && !emberwick_core::files::is_file(&ort) {
        return Err(RpcError::unavailable(tr!(
            "ONNX Runtime fehlt ({path}). Bitte die App neu installieren.",
            "ONNX Runtime is missing ({path}). Please reinstall the app.",
            path = ort.display()
        ))
        .with_data(json!({ "module": module.id })));
    }
    Ok(())
}

/// One word for clients: `loaded`/`loading` win (the model is in memory, even if
/// the module was just switched off), then what keeps it from running.
pub fn state<E>(service: &Service<E>, check: &Result<(), RpcError>) -> &'static str {
    let snap = service.snapshot();
    if snap.state != State::Idle {
        return snap.state.as_str();
    }
    match check {
        Ok(()) => "idle",
        Err(e) if e.code == code::MODEL_MISSING => "not_installed",
        Err(e) if e.code == code::MODULE_DISABLED => "disabled",
        Err(_) => "unavailable",
    }
}

/// For `runtime.hello`: what a client needs to decide whether to use it.
pub fn summary<E>(service: &Service<E>, cfg: &Config) -> Value {
    let m = service.module;
    json!({
        "state": state(service, &check(m, cfg)),
        "methods": m.methods,
        "notifications": m.notifications,
    })
}

/// For `runtime.status`.
pub fn status<E>(service: &Service<E>, cfg: &Config, engine: &str) -> Value {
    let m = service.module;
    let check = check(m, cfg);
    let cfg = effective(cfg);
    let models_dir = emberwick_core::paths::models_dir();
    let snap = service.snapshot();
    let mut v = json!({
        "name": m.name(),
        "state": state(service, &check),
        "installed": m.installed(&cfg, &models_dir),
        "enabled": m.enabled(&cfg),
        "loaded": snap.state == State::Loaded,
        "engine": engine,
        "active_requests": snap.requests,
        "idle_unload_s": snap.idle_unload.as_secs(),
        "last_load_ms": snap.load_ms,
        "packages": packages(m, &cfg),
    });
    if let Err(e) = check {
        v["problem"] = json!(e.message);
    }
    v
}

fn packages(m: &Module, cfg: &Config) -> Vec<Value> {
    let models_dir = emberwick_core::paths::models_dir();
    let required = (m.required)(cfg);
    m.packages
        .iter()
        .chain(m.uses)
        .filter_map(|id| emberwick_models::Package::by_id(id))
        .map(|p| {
            let scan = p.scan(&models_dir);
            json!({
                "id": p.id,
                "name": p.name.get(),
                "required": required.contains(&p.id),
                // Downloaded first, removed only with the last package that needs it.
                "requires": p.requires,
                // Another module's package: uninstalling this one leaves it.
                "shared": m.uses.contains(&p.id),
                "state": match scan.state {
                    PackageState::Complete => "complete",
                    PackageState::Missing => "missing",
                    PackageState::Incomplete => "incomplete",
                },
                "size": p.total_size(),
                "folder": models_dir.join(p.folder.replace('/', "\\")).display().to_string(),
                "problems": scan.problems,
            })
        })
        .collect()
}

/// For `runtime.modules`: the manifest, so apps can check their requirements and
/// an installer knows what belongs to a module.
pub fn manifest(m: &Module, cfg: &Config) -> Value {
    let cfg = effective(cfg);
    json!({
        "id": m.id,
        "name": { "de": m.name_de, "en": m.name_en },
        "description": { "de": m.description_de, "en": m.description_en },
        "methods": m.methods,
        "notifications": m.notifications,
        "installed": m.installed(&cfg, &emberwick_core::paths::models_dir()),
        "enabled": m.enabled(&cfg),
        "default_idle_unload_s": m.default_idle_s,
        "packages": packages(m, &cfg),
        "data": m
            .data_dirs(&emberwick_core::paths::data_dir())
            .iter()
            .map(|d| d.display().to_string())
            .collect::<Vec<_>>(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn a_disabled_module_says_so_before_anything_else() {
        let m = Module::by_id("ocr").unwrap();
        let mut cfg = Config::default();
        cfg.runtime.ocr.enabled = false;
        let e = check(m, &cfg).err().unwrap();
        assert_eq!(e.code, code::MODULE_DISABLED);
        assert!(e.message.contains("Texterkennung"));
        let s: Service<()> = Service::new(m, Duration::from_secs(60));
        assert_eq!(state(&s, &Err(e)), "disabled");
    }

    #[test]
    fn the_manifest_names_what_the_module_owns() {
        let m = Module::by_id("stt").unwrap();
        let v = manifest(m, &Config::default());
        assert_eq!(v["id"], "stt");
        assert_eq!(v["name"]["en"], "Speech recognition");
        assert_eq!(v["methods"][0], "stt.transcribe");
        let packages = v["packages"].as_array().unwrap();
        assert_eq!(packages.len(), 3);
        assert_eq!(packages.iter().filter(|p| p["required"] == true).count(), 2);
        assert_eq!(packages[1]["id"], "parakeet");
        assert_eq!(packages[1]["requires"], json!(["vad"]));
        assert!(v["data"][0].as_str().unwrap().ends_with(r"modules\stt"));
    }
}
