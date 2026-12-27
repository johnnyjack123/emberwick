//! What an answer cost and who gave it.

use emberwick_core::config::{AiService, Provider};
use emberwick_net::Model;
use emberwick_store::{AnswerMeta, CostSource, Tariff, TariffSource, Usage};

/// A tariff from OpenRouter's model list; `None` for variable prices (router pseudo-models).
pub fn catalog_tariff(m: &Model) -> Option<Tariff> {
    let per_mtok = |s: &Option<String>| {
        let v: f64 = s.as_deref()?.trim().parse().ok()?;
        (v >= 0.0).then_some(v * 1e6)
    };
    Some(Tariff {
        input: per_mtok(&m.pricing.prompt)?,
        output: per_mtok(&m.pricing.completion)?,
        cached_input: per_mtok(&m.pricing.input_cache_read),
        source: TariffSource::Catalog,
    })
}

/// The tariff the user entered for the provider.
pub fn user_tariff(p: &Provider) -> Option<Tariff> {
    let (input, output, cached_input) = p.user_prices()?.parsed()?;
    Some(Tariff { input, output, cached_input, source: TariffSource::User })
}

/// Service, upstream provider and tariff of an answer. `listed` is OpenRouter's tariff
/// of the model that was asked for, if known; other services take the user's prices.
pub fn answer_meta(p: &Provider, service: &str, provider: Option<String>, listed: Option<Tariff>) -> AnswerMeta {
    let tariff = match p.kind {
        AiService::OpenRouter => listed,
        AiService::OpenAi | AiService::Anthropic => user_tariff(p),
    };
    AnswerMeta {
        service: Some(service.to_string()),
        provider: provider.filter(|p| !p.trim().is_empty()),
        tariff,
    }
}

/// Fills in an estimated cost when the service reported none but a tariff is known; a
/// reported cost is never replaced.
pub fn priced(mut usage: Usage, tariff: Option<&Tariff>) -> Usage {
    if usage.cost.is_none()
        && let Some(cost) = tariff.and_then(|t| t.estimate(&usage))
    {
        usage.cost = Some(cost);
        usage.cost_source = Some(CostSource::Estimated);
    }
    usage
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tariffs_come_from_the_list_or_the_user() {
        let models: Vec<Model> = serde_json::from_value(serde_json::json!([
            {"id": "a/b", "pricing": {"prompt": "0.000000034", "completion": "0.0000006"}},
            {"id": "openrouter/auto", "pricing": {"prompt": "-1", "completion": "-1"}},
        ]))
        .unwrap();
        let t = catalog_tariff(&models[0]).unwrap();
        assert!((t.input - 0.034).abs() < 1e-9 && (t.output - 0.6).abs() < 1e-9);
        assert_eq!((t.cached_input, t.source), (None, TariffSource::Catalog));
        assert_eq!(catalog_tariff(&models[1]), None, "variable prices");

        let mut cfg = Provider::default();
        assert_eq!(user_tariff(&cfg), None, "OpenRouter has no user prices");
        cfg.kind = AiService::Anthropic;
        assert_eq!(user_tariff(&cfg), None, "nothing entered");
        cfg.prices.input = "4".into();
        cfg.prices.output = "20,5".into();
        let t = user_tariff(&cfg).unwrap();
        assert_eq!((t.input, t.output, t.source), (4.0, 20.5, TariffSource::User));
    }

    #[test]
    fn costs_are_estimated_only_when_none_was_reported() {
        let tariff = Tariff { input: 4.0, output: 20.0, cached_input: Some(0.4), source: TariffSource::User };
        let usage =
            Usage { prompt_tokens: Some(1000), completion_tokens: Some(100), cached_tokens: Some(500), ..Usage::default() };
        let u = priced(usage, Some(&tariff));
        let want = (500.0 * 4.0 + 500.0 * 0.4 + 100.0 * 20.0) / 1e6;
        assert!((u.cost.unwrap() - want).abs() < 1e-12);
        assert_eq!(u.cost_source, Some(CostSource::Estimated));
        let reported = Usage { cost: Some(0.5), cost_source: Some(CostSource::Reported), ..usage };
        assert_eq!(priced(reported, Some(&tariff)), reported);
        assert_eq!(priced(usage, None), usage);
    }

    #[test]
    fn answers_carry_service_provider_and_the_right_tariff() {
        let mut cfg = Provider::default();
        let catalog = Tariff { input: 0.25, output: 1.0, cached_input: None, source: TariffSource::Catalog };
        let m = answer_meta(&cfg, "OpenRouter", Some("DeepInfra".into()), Some(catalog));
        assert_eq!(m.service.as_deref(), Some("OpenRouter"));
        assert_eq!(m.provider.as_deref(), Some("DeepInfra"));
        assert_eq!(m.tariff, Some(catalog));
        cfg.kind = AiService::Anthropic;
        let m = answer_meta(&cfg, "Anthropic", None, Some(catalog));
        assert_eq!(m.tariff, None, "the OpenRouter list does not price Anthropic");
        cfg.prices.input = "4".into();
        cfg.prices.output = "20".into();
        let m = answer_meta(&cfg, "Anthropic", None, None);
        assert_eq!(m.tariff.map(|t| t.source), Some(TariffSource::User));
    }
}
