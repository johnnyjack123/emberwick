//! JSON-RPC 2.0 messages: parsing requests, building replies, reading parameters.

use serde_json::{Map, Value, json};

use cts_runtime_client::protocol::code;

/// A request, or a notification if `id` is `None`.
#[derive(Debug, Clone, PartialEq)]
pub struct Request {
    pub id: Option<Value>,
    pub method: String,
    pub params: Map<String, Value>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RpcError {
    pub code: i64,
    /// German: client programs may show it to their users as it is.
    pub message: String,
    pub data: Option<Value>,
}

impl RpcError {
    pub fn new(code: i64, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }

    pub fn with_data(mut self, data: Value) -> Self {
        self.data = Some(data);
        self
    }

    pub fn invalid_params(message: impl Into<String>) -> Self {
        Self::new(code::INVALID_PARAMS, message)
    }

    pub fn invalid_input(message: impl Into<String>) -> Self {
        Self::new(code::INVALID_INPUT, message)
    }

    pub fn failed(message: impl Into<String>) -> Self {
        Self::new(code::PROCESSING_FAILED, message)
    }

    pub fn unavailable(message: impl Into<String>) -> Self {
        Self::new(code::SERVICE_UNAVAILABLE, message)
    }
}

/// Parses one line. On failure, the id to answer with (`null` if unknown) and
/// the error.
pub fn parse(line: &[u8]) -> Result<Request, (Value, RpcError)> {
    let value: Value = serde_json::from_slice(line).map_err(|e| {
        (
            Value::Null,
            RpcError::new(code::PARSE_ERROR, format!("Ungültiges JSON: {e}")),
        )
    })?;
    let mut obj = match value {
        Value::Object(obj) => obj,
        Value::Array(_) => {
            return Err((
                Value::Null,
                RpcError::new(
                    code::INVALID_REQUEST,
                    "Stapelanfragen (JSON-Arrays) werden nicht unterstützt.",
                ),
            ));
        }
        _ => {
            return Err((
                Value::Null,
                RpcError::new(
                    code::INVALID_REQUEST,
                    "Eine Anfrage muss ein JSON-Objekt sein.",
                ),
            ));
        }
    };
    let id = obj.remove("id");
    if let Some(id) = &id
        && !(id.is_string() || id.is_number() || id.is_null())
    {
        return Err((
            Value::Null,
            RpcError::new(
                code::INVALID_REQUEST,
                "„id“ muss eine Zahl oder ein Text sein.",
            ),
        ));
    }
    let reply_id = id.clone().unwrap_or(Value::Null);
    if obj.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return Err((
            reply_id,
            RpcError::new(code::INVALID_REQUEST, "„jsonrpc“ muss \"2.0\" sein."),
        ));
    }
    let Some(Value::String(method)) = obj.remove("method") else {
        return Err((
            reply_id,
            RpcError::new(code::INVALID_REQUEST, "„method“ fehlt oder ist kein Text."),
        ));
    };
    let params = match obj.remove("params") {
        None | Some(Value::Null) => Map::new(),
        Some(Value::Object(p)) => p,
        Some(Value::Array(_)) => {
            return Err((
                reply_id,
                RpcError::invalid_params("Parameter bitte als Objekt mit Namen übergeben."),
            ));
        }
        Some(_) => {
            return Err((
                reply_id,
                RpcError::new(code::INVALID_REQUEST, "„params“ muss ein Objekt sein."),
            ));
        }
    };
    Ok(Request { id, method, params })
}

pub fn result(id: &Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

pub fn error(id: &Value, e: &RpcError) -> Value {
    let mut err = json!({ "code": e.code, "message": e.message });
    if let Some(data) = &e.data {
        err["data"] = data.clone();
    }
    json!({ "jsonrpc": "2.0", "id": id, "error": err })
}

pub fn notification(method: &str, params: Value) -> Value {
    json!({ "jsonrpc": "2.0", "method": method, "params": params })
}

/// Typed access to named parameters, with German errors that name the field.
pub struct Params<'a> {
    map: &'a Map<String, Value>,
    /// Prefix for nested objects, e.g. `image.`.
    prefix: String,
}

impl<'a> Params<'a> {
    pub fn new(map: &'a Map<String, Value>) -> Self {
        Self {
            map,
            prefix: String::new(),
        }
    }

    fn name(&self, key: &str) -> String {
        format!("{}{key}", self.prefix)
    }

    pub fn has(&self, key: &str) -> bool {
        self.map.get(key).is_some_and(|v| !v.is_null())
    }

    pub fn object(&self, key: &str) -> Result<Params<'a>, RpcError> {
        match self.map.get(key) {
            Some(Value::Object(map)) => Ok(Params {
                map,
                prefix: format!("{}.", self.name(key)),
            }),
            None | Some(Value::Null) => Err(RpcError::invalid_params(format!(
                "Parameter „{}“ fehlt.",
                self.name(key)
            ))),
            Some(_) => Err(RpcError::invalid_params(format!(
                "Parameter „{}“ muss ein Objekt sein.",
                self.name(key)
            ))),
        }
    }

    pub fn str(&self, key: &str) -> Result<Option<&'a str>, RpcError> {
        match self.map.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(s)) => Ok(Some(s)),
            Some(_) => Err(RpcError::invalid_params(format!(
                "Parameter „{}“ muss ein Text sein.",
                self.name(key)
            ))),
        }
    }

    pub fn bool(&self, key: &str) -> Result<Option<bool>, RpcError> {
        match self.map.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::Bool(b)) => Ok(Some(*b)),
            Some(_) => Err(RpcError::invalid_params(format!(
                "Parameter „{}“ muss true oder false sein.",
                self.name(key)
            ))),
        }
    }

    /// An integer within `range`.
    pub fn u32(
        &self,
        key: &str,
        range: std::ops::RangeInclusive<u32>,
    ) -> Result<Option<u32>, RpcError> {
        let Some(v) = self.map.get(key).filter(|v| !v.is_null()) else {
            return Ok(None);
        };
        match v.as_u64() {
            Some(n) if n >= *range.start() as u64 && n <= *range.end() as u64 => Ok(Some(n as u32)),
            _ => Err(RpcError::invalid_params(format!(
                "Parameter „{}“ muss eine ganze Zahl von {} bis {} sein.",
                self.name(key),
                range.start(),
                range.end()
            ))),
        }
    }

    /// A positive number within `range`.
    pub fn f32(
        &self,
        key: &str,
        range: std::ops::RangeInclusive<f32>,
    ) -> Result<Option<f32>, RpcError> {
        let Some(v) = self.map.get(key).filter(|v| !v.is_null()) else {
            return Ok(None);
        };
        match v.as_f64() {
            Some(n) if range.contains(&(n as f32)) => Ok(Some(n as f32)),
            _ => Err(RpcError::invalid_params(format!(
                "Parameter „{}“ muss eine Zahl von {} bis {} sein.",
                self.name(key),
                range.start(),
                range.end()
            ))),
        }
    }

    /// Exactly one of `keys` must be present; returns it.
    pub fn one_of(&self, keys: &[&'static str]) -> Result<&'static str, RpcError> {
        let present: Vec<&'static str> = keys.iter().copied().filter(|k| self.has(k)).collect();
        match present.as_slice() {
            [one] => Ok(one),
            _ => Err(RpcError::invalid_params(format!(
                "„{}“ braucht genau eines von: {}.",
                self.prefix.trim_end_matches('.'),
                keys.join(", ")
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_str(s: &str) -> Result<Request, (Value, RpcError)> {
        parse(s.as_bytes())
    }

    #[test]
    fn requests_and_notifications_parse() {
        let r = parse_str(r#"{"jsonrpc":"2.0","id":7,"method":"runtime.status"}"#).unwrap();
        assert_eq!(
            (r.id, r.method.as_str(), r.params.len()),
            (Some(json!(7)), "runtime.status", 0)
        );
        let r = parse_str(r#"{"jsonrpc":"2.0","id":"a","method":"m","params":{"x":1}}"#).unwrap();
        assert_eq!(r.params["x"], 1);
        let n = parse_str(r#"{"jsonrpc":"2.0","method":"m"}"#).unwrap();
        assert_eq!(n.id, None, "notification");
    }

    #[test]
    fn malformed_requests_get_standard_codes() {
        let code_of = |s: &str| parse_str(s).unwrap_err().1.code;
        assert_eq!(code_of("{nope"), code::PARSE_ERROR);
        assert_eq!(code_of("[1,2]"), code::INVALID_REQUEST);
        assert_eq!(code_of("42"), code::INVALID_REQUEST);
        assert_eq!(
            code_of(r#"{"jsonrpc":"1.0","id":1,"method":"m"}"#),
            code::INVALID_REQUEST
        );
        assert_eq!(
            code_of(r#"{"jsonrpc":"2.0","id":1}"#),
            code::INVALID_REQUEST
        );
        assert_eq!(
            code_of(r#"{"jsonrpc":"2.0","id":{},"method":"m"}"#),
            code::INVALID_REQUEST
        );
        assert_eq!(
            code_of(r#"{"jsonrpc":"2.0","id":1,"method":"m","params":[1]}"#),
            code::INVALID_PARAMS
        );
        // The id survives when the rest is broken, so the client can match the error.
        let (id, _) = parse_str(r#"{"jsonrpc":"2.0","id":"x7","method":5}"#).unwrap_err();
        assert_eq!(id, json!("x7"));
    }

    #[test]
    fn replies_follow_json_rpc() {
        assert_eq!(
            result(&json!(1), json!({"a":1})),
            json!({"jsonrpc":"2.0","id":1,"result":{"a":1}})
        );
        let e = RpcError::new(code::MODEL_MISSING, "fehlt").with_data(json!({"service":"ocr"}));
        assert_eq!(
            error(&Value::Null, &e),
            json!({"jsonrpc":"2.0","id":null,"error":{"code":-32001,"message":"fehlt","data":{"service":"ocr"}}})
        );
        assert_eq!(
            notification("stt.segment", json!({})),
            json!({"jsonrpc":"2.0","method":"stt.segment","params":{}})
        );
    }

    #[test]
    fn params_explain_what_is_wrong() {
        let map = json!({"image": {"path": 5, "width": 0, "a": "x", "b": "y"}, "flag": "yes"});
        let map = map.as_object().unwrap();
        let p = Params::new(map);
        assert!(
            p.object("missing")
                .err()
                .unwrap()
                .message
                .contains("„missing“ fehlt")
        );
        let image = p.object("image").unwrap();
        assert!(
            image
                .str("path")
                .unwrap_err()
                .message
                .contains("„image.path“")
        );
        assert!(
            image
                .u32("width", 1..=10)
                .unwrap_err()
                .message
                .contains("von 1 bis 10")
        );
        assert!(p.bool("flag").is_err());
        assert_eq!(image.one_of(&["a", "c"]).unwrap(), "a");
        assert!(
            image
                .one_of(&["a", "b"])
                .unwrap_err()
                .message
                .contains("genau eines")
        );
        assert!(image.one_of(&["c", "d"]).is_err());
    }
}
