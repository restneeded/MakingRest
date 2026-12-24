//! Typed value decoding and encoding, with endian handling.

use makingrest_wbcore::ids::{ValueType, parse_u64_any};
use makingrest_wbcore::{TypedFailure, WbResult};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// A decoded value plus how it looks to a person.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DecodedValue {
    pub ty: ValueType,
    pub value: Value,
    pub display: String,
    pub raw_hex: String,
    pub bytes_read: usize,
}

/// Decodes `bytes` as `ty`. Fixed-size types use the first `size` bytes and report a
/// `PartialRead` when fewer are present. Strings stop at the first NUL (or use all bytes).
pub fn decode(ty: ValueType, bytes: &[u8]) -> WbResult<DecodedValue> {
    let raw_hex = makingrest_wbcore::ids::hex(bytes);
    if let Some(size) = ty.fixed_size()
        && bytes.len() < size
    {
        return Err(TypedFailure::partial_read(size, bytes.len(), 0));
    }
    let (value, display) = match ty {
        ValueType::U8 => {
            let v = bytes[0];
            (json!(v), format!("{v} (0x{v:02x})"))
        }
        ValueType::I8 => {
            let v = bytes[0] as i8;
            (json!(v), format!("{v}"))
        }
        ValueType::U16 => {
            let v = u16::from_le_bytes([bytes[0], bytes[1]]);
            (json!(v), format!("{v} (0x{v:04x})"))
        }
        ValueType::I16 => {
            let v = i16::from_le_bytes([bytes[0], bytes[1]]);
            (json!(v), format!("{v}"))
        }
        ValueType::U32 => {
            let v = u32::from_le_bytes(bytes[..4].try_into().unwrap());
            (json!(v), format!("{v} (0x{v:08x})"))
        }
        ValueType::I32 => {
            let v = i32::from_le_bytes(bytes[..4].try_into().unwrap());
            (json!(v), format!("{v}"))
        }
        ValueType::U64 | ValueType::Ptr => {
            let v = u64::from_le_bytes(bytes[..8].try_into().unwrap());
            (json!(v), format!("{v} (0x{v:016x})"))
        }
        ValueType::I64 => {
            let v = i64::from_le_bytes(bytes[..8].try_into().unwrap());
            (json!(v), format!("{v}"))
        }
        ValueType::F32 => {
            let v = f32::from_le_bytes(bytes[..4].try_into().unwrap());
            let num = serde_json::Number::from_f64(v as f64)
                .map(Value::Number)
                .unwrap_or_else(|| Value::String(v.to_string()));
            (num, format!("{v}"))
        }
        ValueType::F64 => {
            let v = f64::from_le_bytes(bytes[..8].try_into().unwrap());
            let num = serde_json::Number::from_f64(v)
                .map(Value::Number)
                .unwrap_or_else(|| Value::String(v.to_string()));
            (num, format!("{v}"))
        }
        ValueType::Bool => {
            let v = bytes[0] != 0;
            (json!(v), v.to_string())
        }
        ValueType::Bytes => (json!(raw_hex), format!("{} bytes", bytes.len())),
        ValueType::CStr => {
            let end = bytes.iter().position(|b| *b == 0).unwrap_or(bytes.len());
            let text = String::from_utf8_lossy(&bytes[..end]).into_owned();
            (json!(text), text.clone())
        }
        ValueType::WStr => {
            let units: Vec<u16> = bytes
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| u16::from_le_bytes(*c))
                .take_while(|u| *u != 0)
                .collect();
            let text = String::from_utf16_lossy(&units);
            (json!(text), text.clone())
        }
    };
    let used = ty
        .fixed_size()
        .unwrap_or_else(|| match ty {
            ValueType::CStr => bytes
                .iter()
                .position(|b| *b == 0)
                .map(|i| i + 1)
                .unwrap_or(bytes.len()),
            ValueType::WStr => {
                let units = bytes.as_chunks::<2>().0.iter().position(|c| *c == [0, 0]);
                units.map(|i| (i + 1) * 2).unwrap_or(bytes.len())
            }
            ValueType::Bytes => bytes.len(),
            _ => bytes.len(),
        })
        .min(bytes.len());
    Ok(DecodedValue {
        ty,
        value,
        display,
        raw_hex,
        bytes_read: used,
    })
}

/// Encodes a text value as `ty` for `mem write`. Integers accept decimal or `0x` hex;
/// signed types accept a leading `-`; bytes take hex; strings add the terminator.
pub fn encode(ty: ValueType, text: &str) -> WbResult<Vec<u8>> {
    let t = if matches!(ty, ValueType::CStr | ValueType::WStr) {
        text
    } else {
        text.trim()
    };
    let invalid = |msg: String| {
        TypedFailure::invalid_argument(
            msg,
            format!("pass a value that fits {ty}, e.g. `mem write ... --type {ty} --value 42`"),
        )
    };
    match ty {
        ValueType::U8 => parse_unsigned(t, u8::MAX as u64)
            .map(|v| vec![v as u8])
            .ok_or_else(|| invalid(format!("`{t}` is not a u8"))),
        ValueType::U16 => parse_unsigned(t, u16::MAX as u64)
            .map(|v| (v as u16).to_le_bytes().to_vec())
            .ok_or_else(|| invalid(format!("`{t}` is not a u16"))),
        ValueType::U32 => parse_unsigned(t, u32::MAX as u64)
            .map(|v| (v as u32).to_le_bytes().to_vec())
            .ok_or_else(|| invalid(format!("`{t}` is not a u32"))),
        ValueType::U64 | ValueType::Ptr => parse_unsigned(t, u64::MAX)
            .map(|v| v.to_le_bytes().to_vec())
            .ok_or_else(|| invalid(format!("`{t}` is not a u64"))),
        ValueType::I8 => parse_signed(t, i8::MIN as i64, i8::MAX as i64)
            .map(|v| vec![v as i8 as u8])
            .ok_or_else(|| invalid(format!("`{t}` is not an i8"))),
        ValueType::I16 => parse_signed(t, i16::MIN as i64, i16::MAX as i64)
            .map(|v| (v as i16).to_le_bytes().to_vec())
            .ok_or_else(|| invalid(format!("`{t}` is not an i16"))),
        ValueType::I32 => parse_signed(t, i32::MIN as i64, i32::MAX as i64)
            .map(|v| (v as i32).to_le_bytes().to_vec())
            .ok_or_else(|| invalid(format!("`{t}` is not an i32"))),
        ValueType::I64 => parse_signed(t, i64::MIN, i64::MAX)
            .map(|v| v.to_le_bytes().to_vec())
            .ok_or_else(|| invalid(format!("`{t}` is not an i64"))),
        ValueType::F32 => t
            .parse::<f32>()
            .map(|v| v.to_le_bytes().to_vec())
            .map_err(|_| invalid(format!("`{t}` is not an f32"))),
        ValueType::F64 => t
            .parse::<f64>()
            .map(|v| v.to_le_bytes().to_vec())
            .map_err(|_| invalid(format!("`{t}` is not an f64"))),
        ValueType::Bool => match t.to_ascii_lowercase().as_str() {
            "true" | "1" | "yes" | "on" => Ok(vec![1]),
            "false" | "0" | "no" | "off" => Ok(vec![0]),
            _ => Err(invalid(format!("`{t}` is not a bool"))),
        },
        ValueType::Bytes => {
            makingrest_wbcore::ids::unhex(t).map_err(|e| invalid(format!("`{t}` is not hex: {e}")))
        }
        ValueType::CStr => {
            let mut out = t.as_bytes().to_vec();
            out.push(0);
            Ok(out)
        }
        ValueType::WStr => {
            let mut out = Vec::with_capacity(t.len() * 2 + 2);
            for u in t.encode_utf16() {
                out.extend_from_slice(&u.to_le_bytes());
            }
            out.extend_from_slice(&[0, 0]);
            Ok(out)
        }
    }
}

fn parse_unsigned(text: &str, max: u64) -> Option<u64> {
    parse_u64_any(text).ok().filter(|v| *v <= max)
}

fn parse_signed(text: &str, min: i64, max: i64) -> Option<i64> {
    let t = text.trim();
    let parsed = if let Some(rest) = t.strip_prefix('-') {
        parse_u64_any(rest).ok().map(|v| -(v as i128))
    } else {
        parse_u64_any(t).ok().map(|v| v as i128)
    }?;
    let parsed = i64::try_from(parsed).ok()?;
    (parsed >= min && parsed <= max).then_some(parsed)
}

/// Parses comma-separated offsets, each decimal or `0x` hex.
pub fn parse_path_offsets(text: &str) -> WbResult<Vec<u64>> {
    let mut out = Vec::new();
    for part in text.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        out.push(parse_u64_any(part).map_err(|e| {
            TypedFailure::invalid_argument(e, "write offsets as a comma list such as 0x10,0x18")
        })?);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_and_encodes_every_scalar() {
        let v = decode(ValueType::U32, &0x12345678u32.to_le_bytes()).unwrap();
        assert_eq!(v.value, json!(0x12345678u32));
        assert_eq!(
            encode(ValueType::U32, "0x12345678").unwrap(),
            0x12345678u32.to_le_bytes()
        );
        assert_eq!(encode(ValueType::U32, "42").unwrap(), 42u32.to_le_bytes());

        let negative = decode(ValueType::I32, &(-5i32).to_le_bytes()).unwrap();
        assert_eq!(negative.value, json!(-5));
        assert_eq!(encode(ValueType::I32, "-5").unwrap(), (-5i32).to_le_bytes());

        let f = decode(ValueType::F32, &12.5f32.to_le_bytes()).unwrap();
        assert_eq!(f.value, json!(12.5));
        assert_eq!(
            encode(ValueType::F32, "12.5").unwrap(),
            12.5f32.to_le_bytes()
        );

        let t = decode(ValueType::Bool, &[1]).unwrap();
        assert_eq!(t.value, json!(true));
        assert_eq!(encode(ValueType::Bool, "true").unwrap(), vec![1]);

        let p = decode(ValueType::Ptr, &0x140001000u64.to_le_bytes()).unwrap();
        assert_eq!(p.value, json!(0x140001000u64));
    }

    #[test]
    fn strings_stop_at_the_terminator() {
        let s = decode(ValueType::CStr, b"hello\0junk").unwrap();
        assert_eq!(s.value, json!("hello"));
        assert_eq!(s.bytes_read, 6);
        let mut wide = Vec::new();
        for u in "hi".encode_utf16() {
            wide.extend_from_slice(&u.to_le_bytes());
        }
        wide.extend_from_slice(&[0, 0, 9, 0]);
        let w = decode(ValueType::WStr, &wide).unwrap();
        assert_eq!(w.value, json!("hi"));
        assert_eq!(decode(ValueType::WStr, &wide).unwrap().bytes_read, 6);
    }

    #[test]
    fn signed_boundaries_encode_and_decode() {
        for value in [i64::MIN, i64::MAX] {
            let encoded = encode(ValueType::I64, &value.to_string()).unwrap();
            assert_eq!(encoded, value.to_le_bytes());
            assert_eq!(
                decode(ValueType::I64, &encoded).unwrap().value,
                json!(value)
            );
        }
        assert!(encode(ValueType::I64, "-9223372036854775809").is_err());
        assert!(encode(ValueType::I64, "9223372036854775808").is_err());
    }

    #[test]
    fn strings_preserve_intentional_surrounding_whitespace() {
        let text = " \t padded value \r\n";
        for ty in [ValueType::CStr, ValueType::WStr] {
            let encoded = encode(ty, text).unwrap();
            let decoded = decode(ty, &encoded).unwrap();
            assert_eq!(decoded.value, json!(text));
        }
    }

    #[test]
    fn short_reads_are_typed_partial_reads() {
        let err = decode(ValueType::U64, &[1, 2, 3]).unwrap_err();
        assert_eq!(err.code, "PartialRead");
    }

    #[test]
    fn bytes_round_trip_hex() {
        let encoded = encode(ValueType::Bytes, "de ad be ef").unwrap();
        assert_eq!(encoded, vec![0xde, 0xad, 0xbe, 0xef]);
        let decoded = decode(ValueType::Bytes, &encoded).unwrap();
        assert_eq!(decoded.raw_hex, "deadbeef");
    }

    #[test]
    fn offsets_parse() {
        assert_eq!(parse_path_offsets("0x10, 24,0x8").unwrap(), vec![16, 24, 8]);
        assert!(parse_path_offsets("nope").is_err());
    }
}
