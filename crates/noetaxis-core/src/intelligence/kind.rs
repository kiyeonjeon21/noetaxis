//! The coarse kind of a column, derived from its Arrow type.
//!
//! The mapping is documented on the [`intelligence`](super) module.

use std::fmt;

use arrow_schema::DataType;

/// The coarse kind of a column, which decides the statistics profiling reads and
/// which columns discovery may pair.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ColumnKind {
    /// Integers, floating-point numbers and decimals.
    Numeric,
    /// Dates, timestamps, times of day, durations and intervals.
    Date,
    /// Booleans.
    Boolean,
    /// Strings.
    Text,
    /// Everything else, such as binary, nested and dictionary types.
    Other,
}

impl ColumnKind {
    /// The kind of a column whose values have the Arrow type `data_type`.
    pub fn from_data_type(data_type: &DataType) -> Self {
        match data_type {
            DataType::Int8
            | DataType::Int16
            | DataType::Int32
            | DataType::Int64
            | DataType::UInt8
            | DataType::UInt16
            | DataType::UInt32
            | DataType::UInt64
            | DataType::Float16
            | DataType::Float32
            | DataType::Float64
            | DataType::Decimal32(..)
            | DataType::Decimal64(..)
            | DataType::Decimal128(..)
            | DataType::Decimal256(..) => Self::Numeric,
            DataType::Date32
            | DataType::Date64
            | DataType::Timestamp(..)
            | DataType::Time32(..)
            | DataType::Time64(..)
            | DataType::Duration(..)
            | DataType::Interval(..) => Self::Date,
            DataType::Boolean => Self::Boolean,
            DataType::Utf8 | DataType::LargeUtf8 | DataType::Utf8View => Self::Text,
            _ => Self::Other,
        }
    }

    /// The lowercase name of the kind: `numeric`, `date`, `boolean`, `text` or
    /// `other`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Numeric => "numeric",
            Self::Date => "date",
            Self::Boolean => "boolean",
            Self::Text => "text",
            Self::Other => "other",
        }
    }
}

impl fmt::Display for ColumnKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arrow_schema::{IntervalUnit, TimeUnit};

    #[test]
    fn arrow_types_map_to_kinds() {
        let cases = [
            (DataType::Int64, ColumnKind::Numeric),
            (DataType::Int32, ColumnKind::Numeric),
            (DataType::UInt8, ColumnKind::Numeric),
            (DataType::Float64, ColumnKind::Numeric),
            (DataType::Float32, ColumnKind::Numeric),
            (DataType::Decimal128(10, 2), ColumnKind::Numeric),
            (DataType::Decimal256(40, 0), ColumnKind::Numeric),
            (DataType::Utf8, ColumnKind::Text),
            (DataType::LargeUtf8, ColumnKind::Text),
            (DataType::Utf8View, ColumnKind::Text),
            (DataType::Boolean, ColumnKind::Boolean),
            (DataType::Date32, ColumnKind::Date),
            (DataType::Date64, ColumnKind::Date),
            (
                DataType::Timestamp(TimeUnit::Microsecond, None),
                ColumnKind::Date,
            ),
            (
                DataType::Timestamp(TimeUnit::Second, Some("UTC".into())),
                ColumnKind::Date,
            ),
            (DataType::Time64(TimeUnit::Microsecond), ColumnKind::Date),
            (
                DataType::Interval(IntervalUnit::MonthDayNano),
                ColumnKind::Date,
            ),
            (DataType::Binary, ColumnKind::Other),
            (DataType::Null, ColumnKind::Other),
        ];
        for (data_type, kind) in cases {
            assert_eq!(ColumnKind::from_data_type(&data_type), kind, "{data_type}");
        }
    }

    #[test]
    fn kinds_have_lowercase_names() {
        let names: Vec<&str> = [
            ColumnKind::Numeric,
            ColumnKind::Date,
            ColumnKind::Boolean,
            ColumnKind::Text,
            ColumnKind::Other,
        ]
        .into_iter()
        .map(ColumnKind::as_str)
        .collect();
        assert_eq!(names, ["numeric", "date", "boolean", "text", "other"]);
        assert_eq!(ColumnKind::Numeric.to_string(), "numeric");
    }
}
