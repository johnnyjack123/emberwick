//! The module `llm`: the local language model for every program. Foundry Local serves it
//! (OpenAI-compatible chat completions on this computer); the runtime starts the server,
//! loads the model and says where to send the requests (`llm.endpoint`), so no program
//! needs Foundry's command line. Foundry holds the model, not the runtime, and stops by
//! itself after `[runtime.llm] idle_s` without requests (in whole minutes), so the runtime
//! exits meanwhile as usual.

use std::sync::{Mutex, PoisonError};

use emberwick_core::config::{Config, FOUNDRY_MODEL, FOUNDRY_PORT};
use emberwick_core::tr;
use emberwick_models::foundry::{self, FoundryCli, idle_minutes, listening};
use emberwick_models::modules::Module;
use emberwick_runtime_client::protocol::{code, method};
use serde_json::{Map, Value, json};

use super::rpc::{self, RpcError};
use super::server::Conn;
use super::{State, modules};

/// One start at a time: two programs asking at once would both start Foundry.
static STARTING: Mutex<()> = Mutex::new(());

fn module() -> &'static Module {
    Module::by_id("llm").expect("the manifest lists the language model")
}

/// Where Foundry Local answers chat completions.
pub fn base_url(port: u16) -> String {
    format!("http://127.0.0.1:{port}/v1")
}

/// `llm.endpoint`: Foundry runs and holds the model; the address and the model id to send
/// requests with. Steps that take a while (starting, loading) arrive as `llm.progress`.
/// `model` picks another model from Foundry's cache (alias or id); Phi-4-mini otherwise.
pub fn endpoint(conn: &Conn, state: &State, params: &Map<String, Value>) -> Result<Value, RpcError> {
    let model = model_param(params)?;
    let cfg = state.reload_config();
    modules::check(module(), &cfg)?;
    let idle = idle_minutes(cfg.runtime.llm.idle_s);
    let _one = STARTING.lock().unwrap_or_else(PoisonError::into_inner);
    let id = foundry::ensure(
        &FoundryCli,
        FOUNDRY_PORT,
        idle,
        &model,
        &|message| conn.send(&rpc::notification(method::LLM_PROGRESS, json!({ "message": message }))),
        // A client that went away does not need the model any more.
        &|| !conn.is_open(),
    )
    .map_err(error)?;
    Ok(json!({
        "base_url": base_url(FOUNDRY_PORT),
        "api": "openai-chat-completions",
        "model": id,
        "server": "foundry-local",
        "idle_unload_s": idle * 60,
    }))
}

/// The model to load: Foundry's aliases and ids are letters, digits and `.-_:`; anything
/// else, an option included, never reaches its command line.
fn model_param(params: &Map<String, Value>) -> Result<String, RpcError> {
    let model = match params.get("model") {
        None | Some(Value::Null) => return Ok(FOUNDRY_MODEL.to_string()),
        Some(Value::String(s)) => s.trim(),
        Some(_) => "",
    };
    let fits = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ':');
    if model.is_empty() || model.len() > 100 || model.starts_with('-') || !model.chars().all(fits) {
        return Err(RpcError::new(
            code::INVALID_PARAMS,
            tr!(
                "„model“ ist kein Modellname von Foundry Local.",
                "\"model\" isn't a Foundry Local model name."
            ),
        ));
    }
    Ok(model.to_string())
}

fn error(e: foundry::Error) -> RpcError {
    match e {
        foundry::Error::Missing(text) => {
            RpcError::new(code::MODEL_MISSING, text).with_data(json!({ "module": "llm" }))
        }
        foundry::Error::Failed(text) => RpcError::unavailable(text).with_data(json!({ "module": "llm" })),
        foundry::Error::Cancelled => RpcError::new(code::PROCESSING_FAILED, tr!("Abgebrochen.", "Cancelled.")),
    }
}

/// `disabled`, `idle` (Foundry Local does not run) or `running`. Whether Foundry holds the
/// model would take its command line, which `runtime.hello` must not wait for.
fn state(cfg: &Config, running: bool) -> &'static str {
    match (module().enabled(cfg), running) {
        (false, _) => "disabled",
        (true, false) => "idle",
        (true, true) => "running",
    }
}

/// For `runtime.hello`, like the other modules' summary.
pub fn summary(cfg: &Config) -> Value {
    let m = module();
    json!({
        "state": state(cfg, listening(FOUNDRY_PORT)),
        "methods": m.methods,
        "notifications": m.notifications,
    })
}

/// For `runtime.status`: one connection attempt on this computer, no command.
pub fn status(cfg: &Config) -> Value {
    let running = listening(FOUNDRY_PORT);
    json!({
        "name": module().name(),
        "state": state(cfg, running),
        "enabled": module().enabled(cfg),
        "server": "foundry-local",
        "base_url": base_url(FOUNDRY_PORT),
        "running": running,
        "idle_unload_s": idle_minutes(cfg.runtime.llm.idle_s) * 60,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_model_names_reach_foundry() {
        let p = |v: Value| model_param(v.as_object().unwrap());
        assert_eq!(p(json!({})).unwrap(), FOUNDRY_MODEL);
        assert_eq!(p(json!({"model": null})).unwrap(), FOUNDRY_MODEL);
        assert_eq!(p(json!({"model": " qwen2.5-0.5b "})).unwrap(), "qwen2.5-0.5b");
        assert_eq!(p(json!({"model": "Phi-4-mini-instruct-generic-gpu:5"})).unwrap(), "Phi-4-mini-instruct-generic-gpu:5");
        for bad in [json!({"model": "--help"}), json!({"model": "a b"}), json!({"model": ""}), json!({"model": 4}), json!({"model": "x&y"})] {
            assert_eq!(p(bad.clone()).unwrap_err().code, code::INVALID_PARAMS, "{bad}");
        }
    }

    #[test]
    fn what_is_missing_reaches_the_client_with_the_module() {
        let e = error(foundry::Error::Missing("„phi-4-mini“ ist nicht heruntergeladen.".into()));
        assert_eq!(e.code, code::MODEL_MISSING);
        assert_eq!(e.data, Some(json!({ "module": "llm" })));
        assert_eq!(error(foundry::Error::Failed("x".into())).code, code::SERVICE_UNAVAILABLE);
    }

    #[test]
    fn a_switched_off_module_starts_nothing() {
        let mut cfg = Config::default();
        cfg.runtime.llm.enabled = false;
        let e = modules::check(module(), &cfg).unwrap_err();
        assert_eq!(e.code, code::MODULE_DISABLED);
        assert!(e.message.contains("Sprachmodell"), "{}", e.message);
        cfg.runtime.llm.enabled = true;
        // Nothing of the runtime is missing: Foundry and the model are checked when asked.
        assert!(modules::check(module(), &cfg).is_ok());
        let s = status(&cfg);
        assert_eq!(s["enabled"], true);
        assert_eq!(state(&cfg, false), "idle");
        assert_eq!(state(&cfg, true), "running");
        cfg.runtime.llm.enabled = false;
        assert_eq!(state(&cfg, true), "disabled");
        cfg.runtime.llm.enabled = true;
        assert_eq!(s["base_url"], "http://127.0.0.1:5273/v1");
        assert_eq!(s["idle_unload_s"], 600);
    }
}
