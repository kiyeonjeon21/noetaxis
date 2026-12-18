//! The output bounds of every tool result ([ADR 0033], [ADR 0038]).
//!
//! A successful result is one JSON object: the fields that say what it
//! answers, such as `source_id` and `revision`, one array of items, such as
//! `tables`, `relationships` or the `rows` of a query result, and the
//! boolean `truncated`.
//! Two caps bound it, the same for every tool:
//!
//! - the items cap, [`Caps::max_items`]: at most that many items, the first
//!   ones in the daemon's order;
//! - the bytes cap, [`Caps::max_bytes`]: the compact JSON text of the whole
//!   object, which is also the text content of the tool result, is at most
//!   that many bytes.
//!
//! [`bound`] keeps the longest prefix of the items within both caps, so it
//! drops whole items from the end and never cuts inside an item, a string or
//! a UTF-8 sequence, and the result is always valid JSON.
//! `truncated` is true exactly when it dropped an item.
//! A result whose fields alone, with no item, exceed the bytes cap is the
//! tool error `result_too_large` rather than an answer.
//! A row is one item, so a row is kept or dropped whole ([`bound_with`] for
//! a page whose next offset depends on the rows it keeps).
//! A result that answers one thing rather than a list, the outcome of
//! `propose_semantic_correction`, has no array of items: [`bound_fields`]
//! answers its fields with `truncated` false, as nothing can be dropped, or
//! `result_too_large` when they alone exceed the bytes cap.
//!
//! [ADR 0033]: ../../../../docs/decisions/0033-mcp-read-tools-and-output-bounds.md
//! [ADR 0038]: ../../../../docs/decisions/0038-mcp-query-tools.md

use serde_json::{Map, Value};

use super::error::{RESULT_TOO_LARGE, ToolError};

/// The default and highest items cap: `--max-items` may only lower it.
pub(crate) const DEFAULT_MAX_ITEMS: u64 = 200;

/// The default and highest bytes cap, 64 KiB: `--max-bytes` may only lower
/// it.
pub(crate) const DEFAULT_MAX_BYTES: u64 = 65_536;

/// The lowest bytes cap `--max-bytes` accepts, which leaves room for the
/// fields of every tool's result.
pub(crate) const MIN_MAX_BYTES: u64 = 256;

/// The name of the flag every result carries.
pub(crate) const TRUNCATED: &str = "truncated";

/// The caps of one server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Caps {
    /// The most items of a result.
    pub(crate) max_items: usize,
    /// The most bytes of a result's compact JSON text.
    pub(crate) max_bytes: usize,
}

impl Default for Caps {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_ITEMS, DEFAULT_MAX_BYTES)
    }
}

impl Caps {
    /// The caps of `max_items` items and `max_bytes` bytes, which the flags'
    /// parsers keep within their ranges.
    pub(crate) fn new(max_items: u64, max_bytes: u64) -> Self {
        Self {
            max_items: usize::try_from(max_items).unwrap_or(usize::MAX),
            max_bytes: usize::try_from(max_bytes).unwrap_or(usize::MAX),
        }
    }
}

/// The result of `fields` with the longest prefix of `items` under `field`
/// that fits `caps`, and `truncated`.
pub(crate) fn bound(
    fields: Map<String, Value>,
    field: &str,
    items: Vec<Value>,
    caps: Caps,
) -> Result<Value, ToolError> {
    bound_dropped(fields, field, items, false, caps)
}

/// [`bound`] for `items` that are already the first of a longer list when
/// `dropped` is true, so the result is `truncated` whatever else fits.
pub(crate) fn bound_dropped(
    fields: Map<String, Value>,
    field: &str,
    items: Vec<Value>,
    dropped: bool,
    caps: Caps,
) -> Result<Value, ToolError> {
    bound_with(field, items, dropped, caps, |_| fields.clone())
}

/// [`bound_dropped`] for a result some of whose fields depend on how many
/// items it keeps, such as the offset of the next page: `fields_of(kept)`
/// are the fields of the result that keeps the first `kept` items, and the
/// longest prefix whose whole result fits is kept.
pub(crate) fn bound_with(
    field: &str,
    mut items: Vec<Value>,
    dropped: bool,
    caps: Caps,
    fields_of: impl Fn(usize) -> Map<String, Value>,
) -> Result<Value, ToolError> {
    let mut truncated = dropped;
    if items.len() > caps.max_items {
        items.truncate(caps.max_items);
        truncated = true;
    }
    // The result with no item and `truncated` true is the smallest it can
    // be; each kept item adds its own text, and a comma after the first, and
    // `false` is one byte longer than `true`. The fields must fit with
    // either, so that an answer with no item is never refused.
    let skeleton_of = |kept: usize| {
        let mut fields = fields_of(kept);
        fields.insert(field.to_owned(), Value::Array(Vec::new()));
        fields.insert(TRUNCATED.to_owned(), Value::Bool(true));
        json_len(&Value::Object(fields))
    };
    let skeleton = skeleton_of(0)?;
    if skeleton + 1 > caps.max_bytes {
        return Err(ToolError::new(
            RESULT_TOO_LARGE,
            format!(
                "the result without any of its {field} is {skeleton} bytes, more than the \
                 bytes cap of {} bytes",
                caps.max_bytes
            ),
        ));
    }
    let sizes = items.iter().map(json_len).collect::<Result<Vec<_>, _>>()?;
    let all = items.len();
    let size_of = |kept: usize, truncated: bool| -> Result<usize, ToolError> {
        let items: usize = sizes[..kept].iter().sum();
        Ok(skeleton_of(kept)? + items + kept.saturating_sub(1) + usize::from(!truncated))
    };
    let mut kept = all;
    while kept > 0 && size_of(kept, truncated || kept < all)? > caps.max_bytes {
        kept -= 1;
    }
    if kept < all {
        truncated = true;
        items.truncate(kept);
    }
    let mut fields = fields_of(kept);
    fields.insert(field.to_owned(), Value::Array(items));
    fields.insert(TRUNCATED.to_owned(), Value::Bool(truncated));
    let result = Value::Object(fields);
    let size = json_len(&result)?;
    if size > caps.max_bytes {
        return Err(ToolError::internal(format!(
            "the bounded result is {size} bytes, more than the bytes cap of {} bytes",
            caps.max_bytes
        )));
    }
    Ok(result)
}

/// The result of `fields` alone, without an array of items, and `truncated`
/// false; `result_too_large` when its text exceeds the bytes cap of `caps`.
pub(crate) fn bound_fields(mut fields: Map<String, Value>, caps: Caps) -> Result<Value, ToolError> {
    fields.insert(TRUNCATED.to_owned(), Value::Bool(false));
    let result = Value::Object(fields);
    let size = json_len(&result)?;
    if size > caps.max_bytes {
        return Err(ToolError::new(
            RESULT_TOO_LARGE,
            format!(
                "the result is {size} bytes, more than the bytes cap of {} bytes",
                caps.max_bytes
            ),
        ));
    }
    Ok(result)
}

/// The length in bytes of `value`'s compact JSON text.
pub(crate) fn json_len(value: &Value) -> Result<usize, ToolError> {
    serde_json::to_vec(value)
        .map(|text| text.len())
        .map_err(ToolError::internal)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn fields() -> Map<String, Value> {
        let Value::Object(fields) = json!({"source_id": "src_x", "revision": 3}) else {
            unreachable!()
        };
        fields
    }

    fn items(count: usize) -> Vec<Value> {
        (0..count)
            .map(|index| json!({"name": format!("table_{index}"), "note": "é😀\"\\"}))
            .collect()
    }

    fn caps(max_items: u64, max_bytes: u64) -> Caps {
        Caps::new(max_items, max_bytes)
    }

    #[test]
    fn a_small_answer_is_whole_and_not_truncated() {
        let result = bound(fields(), "tables", items(3), Caps::default()).unwrap();
        assert_eq!(result["truncated"], json!(false));
        assert_eq!(result["tables"], Value::Array(items(3)));
        assert_eq!(result["source_id"], json!("src_x"));
        assert_eq!(result["revision"], json!(3));
    }

    #[test]
    fn the_items_cap_keeps_the_first_items() {
        let result = bound(fields(), "tables", items(5), caps(2, DEFAULT_MAX_BYTES)).unwrap();
        assert_eq!(result["truncated"], json!(true));
        assert_eq!(result["tables"], Value::Array(items(2)));
        let exact = bound(fields(), "tables", items(2), caps(2, DEFAULT_MAX_BYTES)).unwrap();
        assert_eq!(exact["truncated"], json!(false));
    }

    #[test]
    fn items_dropped_before_bounding_still_truncate_the_result() {
        let result = bound_dropped(fields(), "results", items(2), true, Caps::default()).unwrap();
        assert_eq!(result["truncated"], json!(true));
        assert_eq!(result["results"], Value::Array(items(2)));
    }

    #[test]
    fn the_bytes_cap_keeps_the_longest_prefix_that_fits_at_every_size() {
        let all = items(12);
        let whole =
            json_len(&bound(fields(), "tables", all.clone(), Caps::default()).unwrap()).unwrap();
        let empty =
            json_len(&bound(fields(), "tables", Vec::new(), Caps::default()).unwrap()).unwrap();
        for max_bytes in empty - 3..=whole + 2 {
            let cap = caps(DEFAULT_MAX_ITEMS, max_bytes as u64);
            let result = bound(fields(), "tables", all.clone(), cap);
            // Below the size of the fields alone with `truncated: false`, the
            // result is refused rather than answered without its flag.
            if max_bytes < empty {
                assert_eq!(result.unwrap_err().code(), RESULT_TOO_LARGE);
                continue;
            }
            let result = result.unwrap();
            let text = serde_json::to_string(&result).unwrap();
            assert!(text.len() <= max_bytes, "{max_bytes}: {text}");
            let kept = result["tables"].as_array().unwrap().len();
            assert_eq!(result["tables"], Value::Array(all[..kept].to_vec()));
            assert_eq!(result["truncated"], json!(kept < all.len()), "{max_bytes}");
            // One more item would not have fit.
            if kept < all.len() {
                let mut longer = result.clone();
                longer["tables"] = Value::Array(all[..=kept].to_vec());
                longer["truncated"] = json!(kept + 1 < all.len());
                assert!(
                    serde_json::to_string(&longer).unwrap().len() > max_bytes,
                    "{max_bytes}: {kept} items"
                );
            }
            // The text parses back to the same value.
            assert_eq!(serde_json::from_str::<Value>(&text).unwrap(), result);
        }
    }

    #[test]
    fn fields_that_alone_exceed_the_bytes_cap_are_result_too_large() {
        let mut large = fields();
        large.insert("table".to_owned(), json!("x".repeat(400)));
        let error = bound(large, "columns", items(1), caps(10, MIN_MAX_BYTES)).unwrap_err();
        assert_eq!(error.code(), RESULT_TOO_LARGE);
        assert!(error.message().contains("256 bytes"), "{error:?}");
    }

    #[test]
    fn an_answer_with_no_item_fits_whenever_its_fields_fit() {
        let empty =
            json_len(&bound(fields(), "tables", Vec::new(), Caps::default()).unwrap()).unwrap();
        let cap = caps(DEFAULT_MAX_ITEMS, empty as u64);
        let result = bound(fields(), "tables", Vec::new(), cap).unwrap();
        assert_eq!(result["truncated"], json!(false));
        let error = bound(fields(), "tables", Vec::new(), caps(10, empty as u64 - 1)).unwrap_err();
        assert_eq!(error.code(), RESULT_TOO_LARGE);
    }

    #[test]
    fn an_item_larger_than_the_cap_is_dropped_whole() {
        let huge = vec![json!({"name": "y".repeat(1000)}), json!({"name": "z"})];
        let result = bound(fields(), "tables", huge, caps(10, MIN_MAX_BYTES)).unwrap();
        assert_eq!(result["tables"], json!([]));
        assert_eq!(result["truncated"], json!(true));
    }

    #[test]
    fn fields_that_depend_on_the_kept_items_are_bounded_with_them_at_every_size() {
        // Rows of text with multi-byte characters, and a next offset that is
        // null when every row is kept and a number otherwise.
        let rows: Vec<Value> = (0..9)
            .map(|index| json!([index, format!("é😀 row {index}"), null]))
            .collect();
        let fields_of = |kept: usize| {
            let mut fields = fields();
            let next = if kept < 9 {
                json!(1_000_000 + kept)
            } else {
                Value::Null
            };
            fields.insert("next_offset".to_owned(), next);
            fields
        };
        let whole =
            json_len(&bound_with("rows", rows.clone(), false, Caps::default(), fields_of).unwrap())
                .unwrap();
        for max_bytes in MIN_MAX_BYTES as usize..=whole + 2 {
            let cap = caps(DEFAULT_MAX_ITEMS, max_bytes as u64);
            let result = bound_with("rows", rows.clone(), false, cap, fields_of).unwrap();
            let text = serde_json::to_string(&result).unwrap();
            assert!(text.len() <= max_bytes, "{max_bytes}: {text}");
            let kept = result["rows"].as_array().unwrap().len();
            assert_eq!(result["rows"], Value::Array(rows[..kept].to_vec()));
            assert_eq!(result["truncated"], json!(kept < rows.len()), "{max_bytes}");
            assert_eq!(result["next_offset"], fields_of(kept)["next_offset"]);
            // One more row, with its own next offset, would not have fit.
            if kept < rows.len() {
                let mut longer = fields_of(kept + 1);
                longer.insert("rows".to_owned(), Value::Array(rows[..=kept].to_vec()));
                longer.insert("truncated".to_owned(), json!(kept + 1 < rows.len()));
                assert!(
                    json_len(&Value::Object(longer)).unwrap() > max_bytes,
                    "{max_bytes}: {kept} rows"
                );
            }
            assert_eq!(serde_json::from_str::<Value>(&text).unwrap(), result);
        }
    }

    #[test]
    fn a_result_without_items_is_whole_or_result_too_large() {
        let result = bound_fields(fields(), Caps::default()).unwrap();
        assert_eq!(
            result,
            json!({"source_id": "src_x", "revision": 3, "truncated": false})
        );
        let size = json_len(&result).unwrap();
        let exact = bound_fields(fields(), caps(1, size as u64)).unwrap();
        assert_eq!(exact, result);
        let error = bound_fields(fields(), caps(1, size as u64 - 1)).unwrap_err();
        assert_eq!(error.code(), RESULT_TOO_LARGE);
        assert!(
            error.message().contains(&format!("{size} bytes")),
            "{error:?}"
        );
    }

    #[test]
    fn caps_default_to_the_highest_values() {
        assert_eq!(
            Caps::default(),
            Caps {
                max_items: 200,
                max_bytes: 65_536
            }
        );
    }
}
