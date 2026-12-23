//! What is known about an answer besides its text: which service and
//! provider ran it, the tariff, and how it is shown under the answer.
//!
//! The pill and the client app's history both format through
//! [`describe`], so an answer reads the same in both places.

use pilotlight_core::i18n::{self, Lang};
use pilotlight_core::tr;

use crate::history::Usage;

/// Where a stored cost comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CostSource {
    /// The amount the service billed and reported (OpenRouter).
    Reported,
    /// Tokens times a tariff the user entered; the service reported no cost.
    Estimated,
}

impl CostSource {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            CostSource::Reported => "reported",
            CostSource::Estimated => "estimated",
        }
    }

    pub(crate) fn parse(s: &str) -> Option<Self> {
        match s {
            "reported" => Some(CostSource::Reported),
            "estimated" => Some(CostSource::Estimated),
            _ => None,
        }
    }
}

/// Where a tariff comes from. Prices are never hard-coded in the app: they
/// go stale without anyone noticing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TariffSource {
    /// OpenRouter's model list.
    Catalog,
    /// Entered by the user in the settings.
    User,
}

impl TariffSource {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            TariffSource::Catalog => "catalog",
            TariffSource::User => "user",
        }
    }

    pub(crate) fn parse(s: &str) -> Option<Self> {
        match s {
            "catalog" => Some(TariffSource::Catalog),
            "user" => Some(TariffSource::User),
            _ => None,
        }
    }
}

/// Prices in US dollars per million tokens.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tariff {
    pub input: f64,
    pub output: f64,
    /// Price of a prompt token read from the provider's cache, if it differs.
    pub cached_input: Option<f64>,
    pub source: TariffSource,
}

impl Tariff {
    /// Cost of an answer at this tariff; `None` without token counts.
    /// Cache writes are billed like input here: their surcharge differs per
    /// provider, and the app never asks for caching.
    pub fn estimate(&self, usage: &Usage) -> Option<f64> {
        let prompt = f64::from(usage.prompt_tokens?);
        let output = f64::from(usage.completion_tokens?);
        let cached = f64::from(usage.cached_tokens.unwrap_or(0)).min(prompt);
        let cached_price = self.cached_input.unwrap_or(self.input);
        Some(((prompt - cached) * self.input + cached * cached_price + output * self.output) / 1e6)
    }
}

/// Stored with each answer next to model and usage.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AnswerMeta {
    /// The service the request went to: "OpenRouter", "Anthropic", "Mistral".
    pub service: Option<String>,
    /// The upstream provider the service reports (OpenRouter: "DeepInfra").
    pub provider: Option<String>,
    pub tariff: Option<Tariff>,
}

/// Lines shown under an answer: model and cost always (tokens when the cost
/// is unknown), with `extended` also service, provider, tariff and every
/// token count. Empty when nothing is known, e.g. for old answers.
pub fn describe(
    model: Option<&str>,
    usage: &Usage,
    meta: &AnswerMeta,
    extended: bool,
) -> Vec<String> {
    let model = model.map(str::trim).filter(|m| !m.is_empty());
    let cost = usage.cost.map(|c| match usage.cost_source {
        Some(CostSource::Estimated) => format!("≈ {}", usd(c)),
        // Answers from before cost sources were stored all came from OpenRouter.
        Some(CostSource::Reported) | None => usd(c),
    });
    let tokens = usage.prompt_tokens.is_some() || usage.completion_tokens.is_some();
    let mut first: Vec<String> = model.map(str::to_string).into_iter().collect();
    match (&cost, tokens, extended) {
        (Some(c), _, _) => first.push(c.clone()),
        (None, true, false) => first.push(short_tokens(usage)),
        (None, true, true) => first.push(tr!("Kosten unbekannt", "Cost unknown").into()),
        (None, false, _) => {}
    }
    let mut lines = Vec::new();
    if !first.is_empty() {
        lines.push(first.join(" · "));
    }
    if !extended {
        return lines;
    }

    match (meta.service.as_deref(), meta.provider.as_deref()) {
        (Some(s), Some(p)) if s != p => {
            lines.push(tr!("Über {s} bei {p}", "Via {s} from {p}", s = s, p = p))
        }
        (Some(s), _) => lines.push(tr!("Über {s}", "Via {s}", s = s)),
        (None, Some(p)) => lines.push(tr!("Anbieter: {p}", "Provider: {p}", p = p)),
        (None, None) => {}
    }
    if let Some(t) = &meta.tariff {
        let mut parts = vec![
            tr!("{n} Eingabe", "{n} input", n = usd(t.input)),
            tr!("{n} Ausgabe", "{n} output", n = usd(t.output)),
        ];
        if let Some(c) = t.cached_input {
            parts.push(tr!("{n} Cache", "{n} cache", n = usd(c)));
        }
        let source = match t.source {
            TariffSource::Catalog => tr!("laut Modellliste", "from the model list"),
            TariffSource::User => tr!("eigene Angabe", "your entry"),
        };
        lines.push(tr!(
            "Tarif je Mio. Tokens: {parts} ({source})",
            "Price per million tokens: {parts} ({source})",
            parts = parts.join(" · "),
            source = source
        ));
    } else if cost.is_none() && tokens {
        lines.push(
            tr!(
                "Kein Tarif bekannt. Preise lassen sich in den Einstellungen eintragen.",
                "No price known. You can enter prices in the settings."
            )
            .into(),
        );
    }
    if tokens {
        let mut parts = Vec::new();
        if let Some(p) = usage.prompt_tokens {
            let mut s = tr!("{n} Eingabe", "{n} input", n = group(p));
            let mut of = Vec::new();
            if let Some(c) = usage.cached_tokens.filter(|&c| c > 0) {
                of.push(tr!("{n} aus dem Cache", "{n} from cache", n = group(c)));
            }
            if let Some(w) = usage.cache_write_tokens.filter(|&w| w > 0) {
                of.push(tr!("{n} in den Cache", "{n} to cache", n = group(w)));
            }
            if !of.is_empty() {
                s.push_str(&tr!(
                    " (davon {of})",
                    " (of which {of})",
                    of = of.join(", ")
                ));
            }
            parts.push(s);
        }
        if let Some(c) = usage.completion_tokens {
            let mut s = tr!("{n} Ausgabe", "{n} output", n = group(c));
            if let Some(r) = usage.reasoning_tokens.filter(|&r| r > 0) {
                s.push_str(&tr!(
                    " (davon {n} Denken)",
                    " (of which {n} reasoning)",
                    n = group(r)
                ));
            }
            parts.push(s);
        }
        lines.push(tr!(
            "Tokens: {parts}",
            "Tokens: {parts}",
            parts = parts.join(" · ")
        ));
    }
    lines
}

fn short_tokens(usage: &Usage) -> String {
    match (usage.prompt_tokens, usage.completion_tokens) {
        (Some(p), Some(c)) => tr!(
            "{p} Tokens ein, {c} aus",
            "{p} tokens in, {c} out",
            p = group(p),
            c = group(c)
        ),
        (Some(p), None) => tr!("{p} Tokens ein", "{p} tokens in", p = group(p)),
        (None, Some(c)) => tr!("{c} Tokens aus", "{c} tokens out", c = group(c)),
        (None, None) => String::new(),
    }
}

/// US dollars with two significant digits for small amounts, in the notation
/// of the UI language: `0,0012 $` / `$0.0012`, `1,25 $` / `$1.25`.
pub fn usd(v: f64) -> String {
    let amount = if !v.is_finite() || v < 0.0 {
        "?".to_string()
    } else if v == 0.0 {
        "0".to_string()
    } else if v < 0.000_001 {
        return match i18n::lang() {
            Lang::De => "< 0,000001 $".into(),
            Lang::En => "< $0.000001".into(),
        };
    } else if v >= 1.0 {
        i18n::fixed(v, 2)
    } else {
        let decimals = ((-v.log10()).ceil() as usize + 1).clamp(2, 6);
        let mut s = format!("{v:.decimals$}");
        while s.ends_with('0') && s.len() > s.find('.').map_or(0, |d| d + 3) {
            s.pop();
        }
        i18n::decimal(&s)
    };
    match i18n::lang() {
        Lang::De => format!("{amount} $"),
        Lang::En => format!("${amount}"),
    }
}

/// Thousands grouped in the UI language: `1.312` / `1,312`.
pub fn group(n: u32) -> String {
    i18n::int(u64::from(n))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn openrouter_usage() -> Usage {
        Usage {
            prompt_tokens: Some(1312),
            completion_tokens: Some(57),
            reasoning_tokens: Some(21),
            cached_tokens: Some(1024),
            cache_write_tokens: None,
            cost: Some(0.00020427),
            cost_source: Some(CostSource::Reported),
        }
    }

    #[test]
    fn dollars_are_german_and_short() {
        assert_eq!(usd(0.0012), "0,0012 $");
        assert_eq!(usd(0.00020427), "0,0002 $");
        assert_eq!(usd(0.000_247), "0,00025 $");
        assert_eq!(usd(0.0123), "0,012 $");
        assert_eq!(usd(0.27), "0,27 $");
        assert_eq!(usd(0.5), "0,50 $");
        assert_eq!(usd(1.254), "1,25 $");
        assert_eq!(usd(15.0), "15,00 $");
        assert_eq!(usd(0.0), "0 $");
        assert_eq!(usd(0.000_000_4), "< 0,000001 $");
        assert_eq!(group(1312), "1.312");
        assert_eq!(group(1_234_567), "1.234.567");
        assert_eq!(group(57), "57");
    }

    #[test]
    fn english_notation() {
        let _en = i18n::scoped(Lang::En);
        assert_eq!(usd(0.0012), "$0.0012");
        assert_eq!(usd(1.254), "$1.25");
        assert_eq!(usd(0.0), "$0");
        assert_eq!(usd(0.000_000_4), "< $0.000001");
        assert_eq!(group(1_234_567), "1,234,567");
        let meta = AnswerMeta {
            service: Some("OpenRouter".into()),
            provider: Some("DeepInfra".into()),
            tariff: Some(Tariff {
                input: 0.034,
                output: 0.6,
                cached_input: None,
                source: TariffSource::User,
            }),
        };
        let lines = describe(Some("m/x"), &openrouter_usage(), &meta, true);
        assert_eq!(
            lines,
            vec![
                "m/x · $0.0002",
                "Via OpenRouter from DeepInfra",
                "Price per million tokens: $0.034 input · $0.60 output (your entry)",
                "Tokens: 1,312 input (of which 1,024 from cache) · 57 output (of which 21 reasoning)",
            ]
        );
        let short = Usage {
            prompt_tokens: Some(1300),
            completion_tokens: Some(57),
            ..Usage::default()
        };
        assert_eq!(
            describe(None, &short, &AnswerMeta::default(), false),
            vec!["1,300 tokens in, 57 out"]
        );
    }

    #[test]
    fn basic_line_shows_model_and_cost() {
        let meta = AnswerMeta {
            service: Some("OpenRouter".into()),
            provider: Some("DeepInfra".into()),
            tariff: None,
        };
        let lines = describe(
            Some("deepseek/deepseek-v4.1-flash"),
            &openrouter_usage(),
            &meta,
            false,
        );
        assert_eq!(lines, vec!["deepseek/deepseek-v4.1-flash · 0,0002 $"]);
    }

    #[test]
    fn extended_lines_for_openrouter() {
        let meta = AnswerMeta {
            service: Some("OpenRouter".into()),
            provider: Some("DeepInfra".into()),
            tariff: Some(Tariff {
                input: 0.034,
                output: 0.6,
                cached_input: Some(0.0085),
                source: TariffSource::Catalog,
            }),
        };
        let lines = describe(
            Some("deepseek/deepseek-v4.1-flash"),
            &openrouter_usage(),
            &meta,
            true,
        );
        assert_eq!(
            lines,
            vec![
                "deepseek/deepseek-v4.1-flash · 0,0002 $",
                "Über OpenRouter bei DeepInfra",
                "Tarif je Mio. Tokens: 0,034 $ Eingabe · 0,60 $ Ausgabe · 0,0085 $ Cache (laut Modellliste)",
                "Tokens: 1.312 Eingabe (davon 1.024 aus dem Cache) · 57 Ausgabe (davon 21 Denken)",
            ]
        );
    }

    #[test]
    fn tokens_without_a_price() {
        let usage = Usage {
            prompt_tokens: Some(1300),
            completion_tokens: Some(57),
            ..Usage::default()
        };
        let meta = AnswerMeta {
            service: Some("Anthropic".into()),
            ..AnswerMeta::default()
        };
        assert_eq!(
            describe(Some("claude-opus-5-6"), &usage, &meta, false),
            vec!["claude-opus-5-6 · 1.300 Tokens ein, 57 aus"]
        );
        let ext = describe(Some("claude-opus-5-6"), &usage, &meta, true);
        assert_eq!(ext[0], "claude-opus-5-6 · Kosten unbekannt");
        assert_eq!(ext[1], "Über Anthropic");
        assert!(ext[2].contains("Einstellungen"));
        assert_eq!(ext[3], "Tokens: 1.300 Eingabe · 57 Ausgabe");
    }

    #[test]
    fn estimate_from_a_user_tariff() {
        let tariff = Tariff {
            input: 4.0,
            output: 20.0,
            cached_input: Some(0.4),
            source: TariffSource::User,
        };
        let usage = Usage {
            prompt_tokens: Some(1300),
            cached_tokens: Some(100),
            completion_tokens: Some(57),
            ..Usage::default()
        };
        let cost = tariff.estimate(&usage).unwrap();
        assert!((cost - (1200.0 * 4.0 + 100.0 * 0.4 + 57.0 * 20.0) / 1e6).abs() < 1e-12);
        let usage = Usage {
            cost: Some(cost),
            cost_source: Some(CostSource::Estimated),
            ..usage
        };
        let meta = AnswerMeta {
            service: Some("Anthropic".into()),
            tariff: Some(tariff),
            ..AnswerMeta::default()
        };
        let lines = describe(Some("claude-opus-5-6"), &usage, &meta, true);
        assert_eq!(lines[0], "claude-opus-5-6 · ≈ 0,006 $");
        assert!(lines[2].ends_with("(eigene Angabe)"), "{}", lines[2]);
        assert_eq!(tariff.estimate(&Usage::default()), None);
    }

    #[test]
    fn old_answers_show_what_they_have() {
        assert!(describe(None, &Usage::default(), &AnswerMeta::default(), true).is_empty());
        let old = Usage {
            cost: Some(0.0012),
            ..Usage::default()
        };
        assert_eq!(
            describe(Some("x/y"), &old, &AnswerMeta::default(), false),
            vec!["x/y · 0,0012 $"]
        );
        assert_eq!(
            describe(
                Some("x/y"),
                &Usage::default(),
                &AnswerMeta::default(),
                false
            ),
            vec!["x/y"]
        );
    }
}
