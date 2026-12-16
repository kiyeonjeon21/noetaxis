//! The binary wire format of the PostgreSQL types the connector maps, decoded by
//! hand.
//!
//! The driver always asks the server for results in the binary format, and
//! [`Raw`] hands out each value's bytes as they arrived.
//! The decoders here are pure functions of those bytes: they never panic, and a
//! value that is too short, malformed or has no exact Arrow value is an `Err`
//! holding the reason, which the caller turns into an
//! [`Error::Conversion`](crate::Error::Conversion) naming the column.
//!
//! The rules this code follows are documented on the [`postgres`](super)
//! module; the formats are those of the `*_send` functions of PostgreSQL.

use arrow_array::types::{IntervalMonthDayNano, IntervalMonthDayNanoType};
use tokio_postgres::types::{FromSql, Type};

/// Why a value could not be decoded.
pub(super) type Reason = String;

/// The result of a decoder.
pub(super) type Decoded<T> = std::result::Result<T, Reason>;

/// Microseconds from the PostgreSQL epoch, 2000-01-01, back to the Unix epoch.
const EPOCH_SHIFT_MICROS: i64 = 946_684_800_000_000;

/// Days from the PostgreSQL epoch, 2000-01-01, back to the Unix epoch.
const EPOCH_SHIFT_DAYS: i32 = 10_957;

/// Microseconds in a day; `time` is below this, or exactly this for `24:00:00`.
const MICROS_PER_DAY: i64 = 86_400_000_000;

/// The sign words of a `numeric`.
const NUMERIC_POSITIVE: u16 = 0x0000;
const NUMERIC_NEGATIVE: u16 = 0x4000;
const NUMERIC_NAN: u16 = 0xC000;
const NUMERIC_INFINITY: u16 = 0xD000;
const NUMERIC_NEGATIVE_INFINITY: u16 = 0xF000;

/// The bytes of one value as the server sent them, for every type.
///
/// SQL NULL is read through `Option<Raw>`.
pub(super) struct Raw<'a>(pub(super) &'a [u8]);

impl<'a> FromSql<'a> for Raw<'a> {
    fn from_sql(
        _: &Type,
        raw: &'a [u8],
    ) -> std::result::Result<Self, Box<dyn std::error::Error + Sync + Send>> {
        Ok(Self(raw))
    }

    fn accepts(_: &Type) -> bool {
        true
    }
}

/// Reads exactly `N` bytes.
fn exact<const N: usize>(raw: &[u8]) -> Decoded<[u8; N]> {
    <[u8; N]>::try_from(raw).map_err(|_| {
        format!(
            "the server sent {} bytes for a value of {N} bytes",
            raw.len()
        )
    })
}

/// A cursor over a value's bytes, for the formats made of several fields.
struct Reader<'a> {
    bytes: &'a [u8],
}

impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes }
    }

    fn take(&mut self, count: usize) -> Decoded<&'a [u8]> {
        if count > self.bytes.len() {
            return Err(format!(
                "the value ends after {} more bytes where {count} were expected",
                self.bytes.len()
            ));
        }
        let (taken, rest) = self.bytes.split_at(count);
        self.bytes = rest;
        Ok(taken)
    }

    fn i16(&mut self) -> Decoded<i16> {
        self.take(2).and_then(exact).map(i16::from_be_bytes)
    }

    fn u16(&mut self) -> Decoded<u16> {
        self.take(2).and_then(exact).map(u16::from_be_bytes)
    }

    fn i32(&mut self) -> Decoded<i32> {
        self.take(4).and_then(exact).map(i32::from_be_bytes)
    }

    fn u32(&mut self) -> Decoded<u32> {
        self.take(4).and_then(exact).map(u32::from_be_bytes)
    }

    fn i64(&mut self) -> Decoded<i64> {
        self.take(8).and_then(exact).map(i64::from_be_bytes)
    }

    fn finish(&self) -> Decoded<()> {
        if self.bytes.is_empty() {
            Ok(())
        } else {
            Err(format!(
                "the value has {} bytes more than its format holds",
                self.bytes.len()
            ))
        }
    }
}

/// `boolean`: one byte, nonzero for true.
pub(super) fn boolean(raw: &[u8]) -> Decoded<bool> {
    exact::<1>(raw).map(|[byte]| byte != 0)
}

/// `smallint`.
pub(super) fn int2(raw: &[u8]) -> Decoded<i16> {
    exact(raw).map(i16::from_be_bytes)
}

/// `integer`.
pub(super) fn int4(raw: &[u8]) -> Decoded<i32> {
    exact(raw).map(i32::from_be_bytes)
}

/// `bigint`.
pub(super) fn int8(raw: &[u8]) -> Decoded<i64> {
    exact(raw).map(i64::from_be_bytes)
}

/// `real`, including NaN and both infinities.
pub(super) fn float4(raw: &[u8]) -> Decoded<f32> {
    exact(raw).map(f32::from_be_bytes)
}

/// `double precision`, including NaN and both infinities.
pub(super) fn float8(raw: &[u8]) -> Decoded<f64> {
    exact(raw).map(f64::from_be_bytes)
}

/// `text`, `character varying`, `character`, `name`, `json` and the label of
/// an enum: the UTF-8 text itself.
pub(super) fn text(raw: &[u8]) -> Decoded<&str> {
    std::str::from_utf8(raw).map_err(|cause| format!("the text is not valid UTF-8: {cause}"))
}

/// `jsonb`: the format version 1, then the JSON text.
pub(super) fn jsonb(raw: &[u8]) -> Decoded<&str> {
    match raw.split_first() {
        Some((1, json)) => text(json),
        Some((version, _)) => Err(format!("the jsonb format version {version} is not 1")),
        None => Err("the jsonb value is empty".into()),
    }
}

/// `uuid`: sixteen bytes, as lowercase hyphenated text.
pub(super) fn uuid(raw: &[u8]) -> Decoded<String> {
    let bytes = exact::<16>(raw)?;
    let mut text = String::with_capacity(36);
    for (index, byte) in bytes.iter().enumerate() {
        if matches!(index, 4 | 6 | 8 | 10) {
            text.push('-');
        }
        text.push_str(&format!("{byte:02x}"));
    }
    Ok(text)
}

/// `date`, as days since the Unix epoch.
///
/// `infinity` and `-infinity` have no Arrow `Date32` value.
pub(super) fn date(raw: &[u8]) -> Decoded<i32> {
    match int4(raw)? {
        i32::MAX => Err("`infinity` has no Arrow Date32 value".into()),
        i32::MIN => Err("`-infinity` has no Arrow Date32 value".into()),
        days => days
            .checked_add(EPOCH_SHIFT_DAYS)
            .ok_or_else(|| "the date is out of the range of Arrow Date32".into()),
    }
}

/// `time without time zone`, as microseconds since midnight.
///
/// `24:00:00` has no Arrow `Time64` value.
pub(super) fn time(raw: &[u8]) -> Decoded<i64> {
    match int8(raw)? {
        MICROS_PER_DAY => Err("`24:00:00` has no Arrow Time64 value".into()),
        micros if (0..MICROS_PER_DAY).contains(&micros) => Ok(micros),
        micros => Err(format!("{micros} microseconds is not a time of day")),
    }
}

/// `timestamp` and `timestamp with time zone`, as microseconds since the Unix
/// epoch.
///
/// `infinity`, `-infinity` and a timestamp too late to shift to the Unix epoch
/// in 64 bits have no Arrow value.
pub(super) fn timestamp(raw: &[u8]) -> Decoded<i64> {
    match int8(raw)? {
        i64::MAX => Err("`infinity` has no Arrow Timestamp value".into()),
        i64::MIN => Err("`-infinity` has no Arrow Timestamp value".into()),
        micros => micros.checked_add(EPOCH_SHIFT_MICROS).ok_or_else(|| {
            "the timestamp is out of the range of microseconds since 1970 in 64 bits".into()
        }),
    }
}

/// `interval`: microseconds, days and months.
///
/// `infinity`, `-infinity` and an interval whose microseconds overflow 64-bit
/// nanoseconds have no Arrow `Interval(MonthDayNano)` value.
pub(super) fn interval(raw: &[u8]) -> Decoded<IntervalMonthDayNano> {
    let mut reader = Reader::new(raw);
    let micros = reader.i64()?;
    let days = reader.i32()?;
    let months = reader.i32()?;
    reader.finish()?;
    match (micros, days, months) {
        (i64::MAX, i32::MAX, i32::MAX) => {
            return Err("`infinity` has no Arrow Interval value".into());
        }
        (i64::MIN, i32::MIN, i32::MIN) => {
            return Err("`-infinity` has no Arrow Interval value".into());
        }
        _ => {}
    }
    let nanos = micros.checked_mul(1000).ok_or_else(|| {
        format!("{micros} microseconds overflow the 64-bit nanoseconds of an Arrow Interval")
    })?;
    Ok(IntervalMonthDayNanoType::make_value(months, days, nanos))
}

/// A decoded `numeric`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Numeric {
    NaN,
    Infinity,
    NegativeInfinity,
    Finite {
        negative: bool,
        /// The weight of the first digit: its value is `digit * 10000^weight`.
        weight: i16,
        /// The number of decimal digits after the point in the text form.
        dscale: u16,
        /// Base-10000 digits, each in `0..10000`.
        digits: Vec<i16>,
    },
}

/// `numeric`: digit count, weight, sign, display scale, then base-10000
/// digits.
pub(super) fn numeric(raw: &[u8]) -> Decoded<Numeric> {
    let mut reader = Reader::new(raw);
    let count = reader.i16()?;
    let weight = reader.i16()?;
    let sign = reader.u16()?;
    let dscale = reader.u16()?;
    let count = usize::try_from(count).map_err(|_| format!("the numeric has {count} digits"))?;
    let mut digits = Vec::with_capacity(count);
    for _ in 0..count {
        let digit = reader.i16()?;
        if !(0..10000).contains(&digit) {
            return Err(format!("the numeric digit {digit} is not in base 10000"));
        }
        digits.push(digit);
    }
    reader.finish()?;
    match sign {
        NUMERIC_NAN => Ok(Numeric::NaN),
        NUMERIC_INFINITY => Ok(Numeric::Infinity),
        NUMERIC_NEGATIVE_INFINITY => Ok(Numeric::NegativeInfinity),
        NUMERIC_POSITIVE | NUMERIC_NEGATIVE => Ok(Numeric::Finite {
            negative: sign == NUMERIC_NEGATIVE,
            weight,
            dscale,
            digits,
        }),
        other => Err(format!("the numeric sign {other:#06x} is not known")),
    }
}

impl Numeric {
    /// The text PostgreSQL prints for the value: `NaN`, `Infinity`,
    /// `-Infinity`, or the digits with exactly `dscale` digits after the point.
    pub(super) fn text(&self) -> String {
        let (negative, weight, dscale, digits) = match self {
            Self::NaN => return "NaN".into(),
            Self::Infinity => return "Infinity".into(),
            Self::NegativeInfinity => return "-Infinity".into(),
            Self::Finite {
                negative,
                weight,
                dscale,
                digits,
            } => (*negative, i32::from(*weight), usize::from(*dscale), digits),
        };
        // The digit group at `index`, counted from the first stored digit, which
        // has the weight `weight`; groups outside the stored ones are zero.
        let group = |index: i32| -> i16 {
            usize::try_from(index)
                .ok()
                .and_then(|index| digits.get(index))
                .copied()
                .unwrap_or(0)
        };
        let mut text = String::new();
        if negative {
            text.push('-');
        }
        if weight < 0 {
            text.push('0');
        } else {
            for index in 0..=weight {
                let digit = group(index);
                if index == 0 {
                    text.push_str(&digit.to_string());
                } else {
                    text.push_str(&format!("{digit:04}"));
                }
            }
        }
        if dscale > 0 {
            text.push('.');
            let mut fraction = String::with_capacity(dscale + 4);
            let mut index = weight + 1;
            while fraction.len() < dscale {
                fraction.push_str(&format!("{:04}", group(index)));
                index += 1;
            }
            fraction.truncate(dscale);
            text.push_str(&fraction);
        }
        text
    }

    /// The unscaled value of an Arrow `Decimal128(precision, scale)` holding the
    /// value exactly.
    ///
    /// NaN, the infinities, a value with nonzero digits beyond `scale` and a
    /// value with more than `precision` significant digits have none.
    pub(super) fn decimal(&self, precision: u8, scale: i8) -> Decoded<i128> {
        let target = format!("Decimal128({precision}, {scale})");
        let scale = usize::try_from(scale).map_err(|_| format!("{target} has a negative scale"))?;
        match self {
            Self::NaN => return Err(format!("NaN has no {target} value")),
            Self::Infinity => return Err(format!("Infinity has no {target} value")),
            Self::NegativeInfinity => return Err(format!("-Infinity has no {target} value")),
            Self::Finite { .. } => {}
        }
        let text = self.text();
        let (negative, unsigned) = match text.strip_prefix('-') {
            Some(unsigned) => (true, unsigned),
            None => (false, text.as_str()),
        };
        let (whole, fraction) = unsigned.split_once('.').unwrap_or((unsigned, ""));
        let (kept, dropped) = fraction.split_at(fraction.len().min(scale));
        if dropped.bytes().any(|digit| digit != b'0') {
            return Err(format!(
                "{text} has more than {scale} digits after the point, which {target} cannot hold"
            ));
        }
        let mut unscaled = format!("{whole}{kept}");
        unscaled.extend(std::iter::repeat_n('0', scale - kept.len()));
        let significant = unscaled.trim_start_matches('0');
        if significant.len() > usize::from(precision) {
            return Err(format!(
                "{text} has more than {precision} significant digits, which {target} cannot hold"
            ));
        }
        let mut value: i128 = 0;
        for digit in significant.bytes() {
            value = value
                .checked_mul(10)
                .and_then(|value| value.checked_add(i128::from(digit - b'0')))
                .ok_or_else(|| format!("{text} does not fit in {target}"))?;
        }
        Ok(if negative { -value } else { value })
    }
}

/// The elements of a one-dimensional array whose elements have the type
/// `element_oid`, each `None` for a NULL element.
///
/// An empty array of any dimension is empty; an array with more than one
/// dimension or a lower bound other than 1 has no Arrow `List` value.
pub(super) fn array(raw: &[u8], element_oid: u32) -> Decoded<Vec<Option<&[u8]>>> {
    let mut reader = Reader::new(raw);
    let dimensions = reader.i32()?;
    let _has_nulls = reader.i32()?;
    let oid = reader.u32()?;
    if oid != element_oid {
        return Err(format!(
            "the array holds elements of the type oid {oid}, not {element_oid}"
        ));
    }
    let length = match dimensions {
        0 => {
            reader.finish()?;
            return Ok(Vec::new());
        }
        1 => {
            let length = reader.i32()?;
            let lower = reader.i32()?;
            if lower != 1 {
                return Err(format!(
                    "the array's lower bound is {lower}, and only arrays starting at 1 map to an \
                     Arrow List"
                ));
            }
            usize::try_from(length).map_err(|_| format!("the array has the length {length}"))?
        }
        dimensions if dimensions > 1 => {
            return Err(format!(
                "the array has {dimensions} dimensions, and only one-dimensional arrays map to \
                 an Arrow List"
            ));
        }
        dimensions => return Err(format!("the array has {dimensions} dimensions")),
    };
    // Every element takes at least its 4-byte length, which bounds the
    // allocation by the bytes actually received.
    let mut elements = Vec::with_capacity(length.min(raw.len() / 4));
    for _ in 0..length {
        let size = reader.i32()?;
        elements.push(match size {
            -1 => None,
            size => {
                let size = usize::try_from(size)
                    .map_err(|_| format!("an array element has the length {size}"))?;
                Some(reader.take(size)?)
            }
        });
    }
    reader.finish()?;
    Ok(elements)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The wire bytes of a numeric.
    fn numeric_bytes(weight: i16, sign: u16, dscale: u16, digits: &[i16]) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend((digits.len() as i16).to_be_bytes());
        bytes.extend(weight.to_be_bytes());
        bytes.extend(sign.to_be_bytes());
        bytes.extend(dscale.to_be_bytes());
        for digit in digits {
            bytes.extend(digit.to_be_bytes());
        }
        bytes
    }

    fn numeric_text(weight: i16, sign: u16, dscale: u16, digits: &[i16]) -> String {
        numeric(&numeric_bytes(weight, sign, dscale, digits))
            .unwrap()
            .text()
    }

    #[test]
    fn numeric_text_matches_postgresql() {
        assert_eq!(numeric_text(0, NUMERIC_POSITIVE, 0, &[]), "0");
        assert_eq!(numeric_text(0, NUMERIC_POSITIVE, 2, &[]), "0.00");
        assert_eq!(numeric_text(0, NUMERIC_POSITIVE, 2, &[49, 9000]), "49.90");
        assert_eq!(numeric_text(0, NUMERIC_POSITIVE, 2, &[189]), "189.00");
        assert_eq!(numeric_text(0, NUMERIC_NEGATIVE, 1, &[0, 5000]), "-0.5");
        // A leading zero group is implied by a negative weight.
        assert_eq!(numeric_text(-1, NUMERIC_POSITIVE, 4, &[1]), "0.0001");
        assert_eq!(numeric_text(-2, NUMERIC_POSITIVE, 6, &[12]), "0.000000");
        assert_eq!(numeric_text(-2, NUMERIC_POSITIVE, 8, &[12]), "0.00000012");
        // Trailing zero groups are implied by the weight.
        assert_eq!(numeric_text(1, NUMERIC_POSITIVE, 0, &[1]), "10000");
        assert_eq!(
            numeric_text(2, NUMERIC_NEGATIVE, 0, &[12, 3]),
            "-1200030000"
        );
        // Inner groups keep their leading zeros, the first one does not.
        assert_eq!(
            numeric_text(1, NUMERIC_POSITIVE, 3, &[7, 5, 120]),
            "70005.012"
        );
        // The display scale pads beyond the stored digits.
        assert_eq!(
            numeric_text(0, NUMERIC_POSITIVE, 10, &[3, 1415]),
            "3.1415000000"
        );
        assert_eq!(numeric_text(0, NUMERIC_NAN, 0, &[]), "NaN");
        assert_eq!(numeric_text(0, NUMERIC_INFINITY, 0, &[]), "Infinity");
        assert_eq!(
            numeric_text(0, NUMERIC_NEGATIVE_INFINITY, 0, &[]),
            "-Infinity"
        );
    }

    #[test]
    fn numeric_decimal_is_exact_or_refused() {
        let decode = |weight, sign, dscale, digits: &[i16], precision, scale| {
            numeric(&numeric_bytes(weight, sign, dscale, digits))
                .unwrap()
                .decimal(precision, scale)
        };
        assert_eq!(decode(0, NUMERIC_POSITIVE, 2, &[49, 9000], 10, 2), Ok(4990));
        assert_eq!(decode(0, NUMERIC_NEGATIVE, 2, &[189], 10, 2), Ok(-18900));
        assert_eq!(decode(0, NUMERIC_POSITIVE, 0, &[], 10, 2), Ok(0));
        // Fewer stored decimals than the scale pad with zeros.
        assert_eq!(decode(0, NUMERIC_POSITIVE, 0, &[7], 5, 3), Ok(7000));
        // Zeros beyond the scale are dropped, other digits are refused.
        assert_eq!(decode(0, NUMERIC_POSITIVE, 4, &[1, 5000], 5, 1), Ok(15));
        assert!(decode(0, NUMERIC_POSITIVE, 4, &[1, 5001], 5, 1).is_err());
        // 38 nines fit Decimal128(38, 0); 39 digits do not fit 38.
        let nines = [99, 9999, 9999, 9999, 9999, 9999, 9999, 9999, 9999, 9999];
        assert_eq!(
            decode(9, NUMERIC_POSITIVE, 0, &nines, 38, 0),
            Ok(10_i128.pow(38) - 1)
        );
        assert!(
            decode(
                9,
                NUMERIC_POSITIVE,
                0,
                &[999, 9999, 9999, 9999, 9999, 9999, 9999, 9999, 9999, 9999],
                38,
                0
            )
            .is_err()
        );
        assert!(decode(1, NUMERIC_POSITIVE, 0, &[1], 4, 0).is_err());
        for sign in [NUMERIC_NAN, NUMERIC_INFINITY, NUMERIC_NEGATIVE_INFINITY] {
            let refused = decode(0, sign, 0, &[], 10, 2).unwrap_err();
            assert!(refused.contains("Decimal128(10, 2)"), "{refused}");
        }
    }

    #[test]
    fn malformed_numerics_are_refused() {
        assert!(numeric(&[]).is_err());
        assert!(numeric(&[0, 1, 0, 0, 0, 0, 0]).is_err());
        // One digit announced, none sent.
        assert!(numeric(&numeric_bytes(0, NUMERIC_POSITIVE, 0, &[1])[..8]).is_err());
        let mut short = numeric_bytes(0, NUMERIC_POSITIVE, 0, &[1]);
        short.pop();
        assert!(numeric(&short).is_err());
        assert!(numeric(&numeric_bytes(0, NUMERIC_POSITIVE, 0, &[10000])).is_err());
        assert!(numeric(&numeric_bytes(0, NUMERIC_POSITIVE, 0, &[-1])).is_err());
        assert!(numeric(&numeric_bytes(0, 0x1234, 0, &[])).is_err());
        let mut negative_count = numeric_bytes(0, NUMERIC_POSITIVE, 0, &[]);
        negative_count[..2].copy_from_slice(&(-1_i16).to_be_bytes());
        assert!(numeric(&negative_count).is_err());
        let mut trailing = numeric_bytes(0, NUMERIC_POSITIVE, 0, &[1]);
        trailing.push(0);
        assert!(numeric(&trailing).is_err());
    }

    #[test]
    fn fixed_size_values_need_their_exact_length() {
        assert_eq!(boolean(&[1]), Ok(true));
        assert_eq!(boolean(&[0]), Ok(false));
        assert!(boolean(&[]).is_err());
        assert_eq!(int2(&[0xff, 0xfe]), Ok(-2));
        assert!(int2(&[0]).is_err());
        assert_eq!(int4(&[0, 0, 1, 0]), Ok(256));
        assert!(int4(&[0, 0, 1]).is_err());
        assert_eq!(int8(&7_i64.to_be_bytes()), Ok(7));
        assert!(int8(&[0; 9]).is_err());
        assert_eq!(float4(&1.5_f32.to_be_bytes()), Ok(1.5));
        assert!(float4(&f32::NAN.to_be_bytes()).unwrap().is_nan());
        assert_eq!(
            float8(&f64::NEG_INFINITY.to_be_bytes()),
            Ok(f64::NEG_INFINITY)
        );
        assert!(float8(&[0; 4]).is_err());
    }

    #[test]
    fn texts_json_and_uuids() {
        assert_eq!(text(b"caf\xc3\xa9"), Ok("caf\u{e9}"));
        assert!(text(b"\xff").is_err());
        assert_eq!(jsonb(b"\x01{\"a\": 1}"), Ok("{\"a\": 1}"));
        assert!(jsonb(b"\x02{}").is_err());
        assert!(jsonb(b"").is_err());
        let bytes: Vec<u8> = (0x10..0x20).collect();
        assert_eq!(
            uuid(&bytes).as_deref(),
            Ok("10111213-1415-1617-1819-1a1b1c1d1e1f")
        );
        assert!(uuid(&bytes[1..]).is_err());
    }

    #[test]
    fn dates_times_and_timestamps_shift_to_the_unix_epoch() {
        assert_eq!(date(&0_i32.to_be_bytes()), Ok(10_957));
        assert_eq!(date(&(-10_957_i32).to_be_bytes()), Ok(0));
        assert!(
            date(&i32::MAX.to_be_bytes())
                .unwrap_err()
                .contains("`infinity`")
        );
        assert!(
            date(&i32::MIN.to_be_bytes())
                .unwrap_err()
                .contains("`-infinity`")
        );
        assert!(date(&[0; 3]).is_err());

        assert_eq!(time(&0_i64.to_be_bytes()), Ok(0));
        assert_eq!(
            time(&(MICROS_PER_DAY - 1).to_be_bytes()),
            Ok(MICROS_PER_DAY - 1)
        );
        assert!(
            time(&MICROS_PER_DAY.to_be_bytes())
                .unwrap_err()
                .contains("24:00:00")
        );
        assert!(time(&(-1_i64).to_be_bytes()).is_err());

        assert_eq!(timestamp(&0_i64.to_be_bytes()), Ok(EPOCH_SHIFT_MICROS));
        assert!(
            timestamp(&i64::MAX.to_be_bytes())
                .unwrap_err()
                .contains("`infinity`")
        );
        assert!(
            timestamp(&i64::MIN.to_be_bytes())
                .unwrap_err()
                .contains("`-infinity`")
        );
        assert!(timestamp(&(i64::MAX - 1).to_be_bytes()).is_err());
    }

    fn interval_bytes(micros: i64, days: i32, months: i32) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend(micros.to_be_bytes());
        bytes.extend(days.to_be_bytes());
        bytes.extend(months.to_be_bytes());
        bytes
    }

    #[test]
    fn intervals_are_exact_or_refused() {
        assert_eq!(
            interval(&interval_bytes(1_500_000, 3, 14)),
            Ok(IntervalMonthDayNanoType::make_value(14, 3, 1_500_000_000))
        );
        assert_eq!(
            interval(&interval_bytes(-1, -2, -3)),
            Ok(IntervalMonthDayNanoType::make_value(-3, -2, -1000))
        );
        assert!(interval(&interval_bytes(i64::MAX / 1000 + 1, 0, 0)).is_err());
        assert!(
            interval(&interval_bytes(i64::MAX, i32::MAX, i32::MAX))
                .unwrap_err()
                .contains("`infinity`")
        );
        assert!(
            interval(&interval_bytes(i64::MIN, i32::MIN, i32::MIN))
                .unwrap_err()
                .contains("`-infinity`")
        );
        assert!(interval(&interval_bytes(0, 0, 0)[..15]).is_err());
    }

    /// The wire bytes of an array of int4 elements.
    fn array_bytes(dimensions: &[(i32, i32)], elements: &[Option<i32>]) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend((dimensions.len() as i32).to_be_bytes());
        bytes.extend(i32::from(elements.contains(&None)).to_be_bytes());
        bytes.extend(23_u32.to_be_bytes());
        for (length, lower) in dimensions {
            bytes.extend(length.to_be_bytes());
            bytes.extend(lower.to_be_bytes());
        }
        for element in elements {
            match element {
                Some(value) => {
                    bytes.extend(4_i32.to_be_bytes());
                    bytes.extend(value.to_be_bytes());
                }
                None => bytes.extend((-1_i32).to_be_bytes()),
            }
        }
        bytes
    }

    #[test]
    fn one_dimensional_arrays_starting_at_one_are_read() {
        let bytes = array_bytes(&[(3, 1)], &[Some(1), None, Some(3)]);
        let elements = array(&bytes, 23).unwrap();
        let values: Vec<Option<i32>> = elements
            .iter()
            .map(|element| element.map(|raw| int4(raw).unwrap()))
            .collect();
        assert_eq!(values, [Some(1), None, Some(3)]);
        assert_eq!(array(&array_bytes(&[], &[]), 23), Ok(Vec::new()));
    }

    #[test]
    fn other_arrays_are_refused() {
        let flat = array_bytes(&[(2, 1)], &[Some(1), Some(2)]);
        assert!(array(&flat, 25).unwrap_err().contains("oid 23"));
        let two = array_bytes(&[(2, 1), (1, 1)], &[Some(1), Some(2)]);
        assert!(array(&two, 23).unwrap_err().contains("2 dimensions"));
        let zero_based = array_bytes(&[(2, 0)], &[Some(1), Some(2)]);
        assert!(
            array(&zero_based, 23)
                .unwrap_err()
                .contains("lower bound is 0")
        );
        assert!(array(&flat[..flat.len() - 1], 23).is_err());
        let mut long = flat.clone();
        long.push(0);
        assert!(array(&long, 23).is_err());
        let mut huge = array_bytes(&[(i32::MAX, 1)], &[]);
        assert!(array(&huge, 23).is_err());
        huge.truncate(8);
        assert!(array(&huge, 23).is_err());
        assert!(array(&array_bytes(&[(-1, 1)], &[]), 23).is_err());
    }
}
