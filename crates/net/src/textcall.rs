//! Tool requests a model writes into its answer instead of calling the tool:
//! the text protocol's `[[search: …]]`, and the JSON that small models
//! (Phi-4-mini through Foundry Local, for one) print when the server does not
//! turn it into a tool call, sometimes in a code fence, sometimes after a
//! sentence. Lines that may start such a request are held back until it is
//! clear, so the UI never shows them.

use serde_json::Value;

use crate::chat::ToolCall;

/// The longest request worth waiting for; anything longer is an answer.
const MAX_HELD: usize = 600;

enum Parse {
    Call(Vec<ToolCall>),
    NotCall,
    Incomplete,
}

pub(crate) struct Detector {
    /// Tools that exist; empty = detection off.
    names: Vec<String>,
    held: String,
    call: Option<Vec<ToolCall>>,
}

impl Detector {
    pub fn new(names: Vec<String>) -> Detector {
        Detector { names, held: String::new(), call: None }
    }

    /// Takes a delta; returns the text to show now. After a request, nothing
    /// more is shown: what follows is the model imagining the result.
    pub fn push(&mut self, delta: &str) -> String {
        if self.names.is_empty() {
            return delta.to_string();
        }
        if self.call.is_some() {
            return String::new();
        }
        self.held.push_str(delta);
        self.settle(false)
    }

    /// At the end of the stream: the rest to show.
    pub fn finish(&mut self) -> String {
        if self.names.is_empty() || self.call.is_some() {
            return String::new();
        }
        self.settle(true)
    }

    pub fn call(&self) -> Option<&Vec<ToolCall>> {
        self.call.as_ref()
    }

    fn settle(&mut self, end: bool) -> String {
        let mut out = String::new();
        loop {
            let Some(p) = candidate(&self.held) else {
                out.push_str(&std::mem::take(&mut self.held));
                return out;
            };
            out.push_str(&self.held[..p]);
            self.held.drain(..p);
            match parse(&self.held, &self.names) {
                Parse::Call(calls) => {
                    self.call = Some(calls);
                    return out;
                }
                Parse::Incomplete if !end && self.held.len() < MAX_HELD => return out,
                Parse::Incomplete | Parse::NotCall => {
                    // Not a request: show this line and look at the next.
                    let nl = self.held.find('\n').map_or(self.held.len(), |i| i + 1);
                    out.extend(self.held.drain(..nl));
                    if self.held.is_empty() {
                        return out;
                    }
                }
            }
        }
    }
}

/// The first line start from which a request may follow.
fn candidate(s: &str) -> Option<usize> {
    let mut start = 0;
    loop {
        let line = &s[start..];
        let t = line.trim_start_matches([' ', '\t']);
        let unfinished = !line.contains('\n');
        if (t.is_empty() && unfinished) || t.starts_with(['[', '{', '`', '<']) {
            return Some(start);
        }
        start += line.find('\n')? + 1;
    }
}

fn parse(s: &str, names: &[String]) -> Parse {
    let t = s.trim_start();
    if t.is_empty() {
        return Parse::Incomplete;
    }
    if t.starts_with("[[") || t == "[" {
        if !t.contains("]]") {
            return Parse::Incomplete;
        }
        return match parse_text_call(t) {
            Some(c) if names.contains(&c.name) => Parse::Call(vec![c]),
            _ => Parse::NotCall,
        };
    }
    let mut body = t;
    if t.starts_with('`') {
        if "```".starts_with(t) {
            return Parse::Incomplete;
        }
        let Some(rest) = t.strip_prefix("```") else { return Parse::NotCall };
        let Some(nl) = rest.find('\n') else { return Parse::Incomplete };
        let lang = rest[..nl].trim();
        if !(lang.is_empty() || lang.eq_ignore_ascii_case("json")) {
            return Parse::NotCall;
        }
        body = &rest[nl + 1..];
    }
    const TAG: &str = "<|tool_call|>";
    let b = body.trim_start();
    if b.starts_with('<') {
        if TAG.starts_with(b) {
            return Parse::Incomplete;
        }
        match b.strip_prefix(TAG) {
            Some(rest) => body = rest,
            None => return Parse::NotCall,
        }
    }
    let b = body.trim_start();
    if b.is_empty() {
        return Parse::Incomplete;
    }
    if !b.starts_with(['[', '{']) {
        return Parse::NotCall;
    }
    match serde_json::Deserializer::from_str(b).into_iter::<Value>().next() {
        Some(Ok(v)) => json_calls(&v, names).map_or(Parse::NotCall, Parse::Call),
        Some(Err(e)) if e.is_eof() => Parse::Incomplete,
        _ => Parse::NotCall,
    }
}

/// `{"name": …, "arguments"|"parameters": {…}}`, also inside `"function"`,
/// or a list of these; only for tools that exist.
fn json_calls(v: &Value, names: &[String]) -> Option<Vec<ToolCall>> {
    let one = |o: &Value| -> Option<ToolCall> {
        let o = o.get("function").filter(|f| f.is_object()).unwrap_or(o);
        let name = o.get("name")?.as_str()?;
        if !names.iter().any(|n| n == name) {
            return None;
        }
        let args = o.get("arguments").or_else(|| o.get("parameters")).cloned().unwrap_or_else(|| Value::Object(Default::default()));
        let arguments = match args {
            Value::String(s) => s,
            other => other.to_string(),
        };
        Some(ToolCall { id: String::new(), name: name.to_string(), arguments })
    };
    match v {
        Value::Array(a) if !a.is_empty() => a.iter().map(one).collect(),
        Value::Object(_) => one(v).map(|c| vec![c]),
        _ => None,
    }
}

/// `[[search: query]]` or `[[fetch: https://…]]` at the start of `text`, as
/// a call of `web_search` or `fetch_page`.
pub fn parse_text_call(text: &str) -> Option<ToolCall> {
    let t = text.trim_start().strip_prefix("[[")?;
    let (inner, _) = t.split_once("]]")?;
    let (verb, arg) = inner.split_once(':')?;
    let arg = arg.trim();
    if arg.is_empty() {
        return None;
    }
    let (name, args) = match verb.trim().to_ascii_lowercase().as_str() {
        "search" | "suche" => ("web_search", serde_json::json!({ "query": arg })),
        "fetch" | "open" | "lies" => ("fetch_page", serde_json::json!({ "url": arg })),
        _ => return None,
    };
    Some(ToolCall { id: String::new(), name: name.into(), arguments: args.to_string() })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names() -> Vec<String> {
        vec!["web_search".into(), "fetch_page".into()]
    }

    /// Feeds `text` in pieces of `size` bytes; returns what was shown and
    /// the request, if any.
    fn feed(text: &str, size: usize) -> (String, Option<Vec<ToolCall>>) {
        let mut d = Detector::new(names());
        let mut shown = String::new();
        let mut rest = text;
        while !rest.is_empty() {
            let mut n = size.min(rest.len());
            while !rest.is_char_boundary(n) {
                n += 1;
            }
            shown.push_str(&d.push(&rest[..n]));
            rest = &rest[n..];
        }
        shown.push_str(&d.finish());
        (shown, d.call().cloned())
    }

    fn query(calls: &[ToolCall]) -> String {
        let v: Value = serde_json::from_str(&calls[0].arguments).unwrap();
        format!("{}:{}", calls[0].name, v["query"].as_str().or(v["url"].as_str()).unwrap())
    }

    #[test]
    fn requests_in_every_shape_are_caught_and_never_shown() {
        for (text, shown) in [
            ("[[search: Einwohner Canberra]]", ""),
            ("  [[suche: Einwohner Canberra]] und dann", ""),
            (r#"[{"name":"web_search","parameters":{"query":"Einwohner Canberra"}}]"#, ""),
            ("```\n[{\"name\":\"web_search\",\"parameters\":{\"query\":\"Einwohner Canberra\"}}]\n```", ""),
            ("```json\n{\"name\": \"web_search\", \"arguments\": \"{\\\"query\\\": \\\"Einwohner Canberra\\\"}\"}\n```", ""),
            ("<|tool_call|>[{\"type\":\"function\",\"function\":{\"name\":\"web_search\",\"arguments\":{\"query\":\"Einwohner Canberra\"}}}]", ""),
            (
                "Ich werde die Informationen suchen.\n\n[{\"name\":\"web_search\",\"parameters\":{\"query\":\"Einwohner Canberra\"}}]\nErgebnis: 400 000",
                "Ich werde die Informationen suchen.\n\n",
            ),
        ] {
            for size in [1, 3, 7, 1000] {
                let (got, call) = feed(text, size);
                assert_eq!(got, shown, "{text:?} in pieces of {size}");
                let call = call.unwrap_or_else(|| panic!("no call in {text:?}"));
                assert_eq!(query(&call), "web_search:Einwohner Canberra");
            }
        }
    }

    #[test]
    fn answers_that_only_look_similar_are_shown_whole() {
        for text in [
            "[Canberra](https://de.wikipedia.org/wiki/Canberra) ist die Hauptstadt.",
            "Die Liste:\n[1] Canberra\n[2] Sydney",
            "```python\nprint(1)\n```\nFertig.",
            "```json\n{\"name\": \"Canberra\", \"einwohner\": 460000}\n```",
            "[[weather: morgen]] ist kein Werkzeug",
            "{\"name\":\"delete_files\",\"arguments\":{}}",
            "<b>fett</b> und `code`",
            "Text\n\n",
            "[",
        ] {
            for size in [1, 4, 1000] {
                let (got, call) = feed(text, size);
                assert_eq!(got, text, "pieces of {size}");
                assert!(call.is_none(), "{text:?}");
            }
        }
    }

    #[test]
    fn detection_off_passes_everything() {
        let mut d = Detector::new(Vec::new());
        assert_eq!(d.push("[[search: x]]"), "[[search: x]]");
        assert_eq!(d.finish(), "");
        assert!(d.call().is_none());
    }

    #[test]
    fn text_calls_name_known_verbs() {
        let c = parse_text_call("[[fetch: https://example.org/]] danke").unwrap();
        assert_eq!((c.name.as_str(), c.arguments.as_str()), ("fetch_page", r#"{"url":"https://example.org/"}"#));
        assert!(parse_text_call("Antwort: [[search: x]]").is_none());
        assert!(parse_text_call("[[search: ]]").is_none());
    }
}
