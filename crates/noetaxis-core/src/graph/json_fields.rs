//! The JSON readers that [`datactx`](super::datactx) and
//! [`portable`](super::portable) share: each refuses with
//! [`Error::Config`] whose field is the JSON path at fault.

use serde_json::{Map, Value};

use crate::error::{Error, Result};

/// The fields of a JSON object.
pub(super) type Fields = Map<String, Value>;

/// The JSON value of `text`, refused at `$` when it is not valid JSON.
pub(super) fn document(text: &str) -> Result<Value> {
    serde_json::from_str(text).map_err(|error| Error::config("$", format!("invalid JSON: {error}")))
}

/// The value of the required field `name` of the object at `path`.
pub(super) fn required<'a>(fields: &'a Fields, path: &str, name: &str) -> Result<&'a Value> {
    fields
        .get(name)
        .ok_or_else(|| Error::config(path, format!("missing required key \"{name}\"")))
}

pub(super) fn array<'a>(fields: &'a Fields, path: &str, name: &str) -> Result<&'a [Value]> {
    let value = required(fields, path, name)?;
    value
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| expected(&format!("{path}.{name}"), "an array", value))
}

pub(super) fn string(fields: &Fields, path: &str, name: &str) -> Result<String> {
    let value = required(fields, path, name)?;
    value
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| expected(&format!("{path}.{name}"), "a string", value))
}

pub(super) fn number(fields: &Fields, path: &str, name: &str) -> Result<f64> {
    let value = required(fields, path, name)?;
    value
        .as_f64()
        .ok_or_else(|| expected(&format!("{path}.{name}"), "a number", value))
}

/// The error for `found` at `path` where `what` was expected.
pub(super) fn expected(path: &str, what: &str, found: &Value) -> Error {
    Error::config(path, format!("expected {what}, found {}", describe(found)))
}

/// A short description of a JSON value for an error message.
pub(super) fn describe(value: &Value) -> String {
    match value {
        Value::Array(_) => "an array".to_owned(),
        Value::Object(_) => "an object".to_owned(),
        scalar => scalar.to_string(),
    }
}
