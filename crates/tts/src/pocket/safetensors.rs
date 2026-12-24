//! Reads the voice states: a safetensors file (8-byte header length, JSON header, raw
//! little-endian data) with float16, bfloat16 or float32 tensors, widened to f32.

use std::collections::HashMap;

use serde_json::Value;

#[derive(Clone, Debug, PartialEq)]
pub struct Tensor {
    pub shape: Vec<usize>,
    pub data: Vec<f32>,
}

/// All tensors of a safetensors file by name.
pub fn read_tensors(bytes: &[u8]) -> Result<HashMap<String, Tensor>, String> {
    let head_len = bytes
        .get(..8)
        .map(|b| u64::from_le_bytes(b.try_into().unwrap_or_default()) as usize)
        .ok_or("safetensors: zu kurz")?;
    let body_start = 8usize
        .checked_add(head_len)
        .filter(|&e| e <= bytes.len())
        .ok_or("safetensors: Kopf zu lang")?;
    let header: Value =
        serde_json::from_slice(&bytes[8..body_start]).map_err(|e| format!("safetensors: {e}"))?;
    let body = &bytes[body_start..];
    let mut out = HashMap::new();
    for (name, info) in header.as_object().ok_or("safetensors: Kopf ist kein Objekt")? {
        if name == "__metadata__" {
            continue;
        }
        let dtype = info.get("dtype").and_then(Value::as_str).unwrap_or("");
        let shape: Vec<usize> = info
            .get("shape")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_u64).map(|d| d as usize).collect())
            .ok_or_else(|| format!("safetensors: {name} ohne Form"))?;
        let offsets: Vec<usize> = info
            .get("data_offsets")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_u64).map(|d| d as usize).collect())
            .unwrap_or_default();
        let [start, end] = offsets[..] else {
            return Err(format!("safetensors: {name} ohne Lage"));
        };
        let raw = body
            .get(start..end)
            .filter(|_| start <= end)
            .ok_or_else(|| format!("safetensors: {name} liegt außerhalb der Datei"))?;
        let count: usize = shape.iter().product();
        let data: Vec<f32> = match dtype {
            "F32" => raw
                .as_chunks::<4>()
                .0
                .iter()
                .map(|b| f32::from_le_bytes(*b))
                .collect(),
            "F16" => raw
                .as_chunks::<2>()
                .0
                .iter()
                .map(|b| f16_to_f32(u16::from_le_bytes(*b)))
                .collect(),
            "BF16" => raw
                .as_chunks::<2>()
                .0
                .iter()
                .map(|b| f32::from_bits((u16::from_le_bytes(*b) as u32) << 16))
                .collect(),
            other => return Err(format!("safetensors: {name} hat den Typ {other}")),
        };
        if data.len() != count {
            return Err(format!("safetensors: {name} passt nicht zu seiner Form"));
        }
        out.insert(name.clone(), Tensor { shape, data });
    }
    Ok(out)
}

/// IEEE 754 half precision to single precision, including subnormals, infinities and NaN.
pub fn f16_to_f32(h: u16) -> f32 {
    let sign = ((h >> 15) as u32) << 31;
    let exp = ((h >> 10) & 0x1f) as u32;
    let frac = (h & 0x3ff) as u32;
    let bits = match (exp, frac) {
        (0, 0) => sign,
        (0, _) => {
            // Subnormal: shift the fraction up until the leading bit is the implicit one.
            let mut e = 127 - 15 + 1;
            let mut f = frac;
            while f & 0x400 == 0 {
                f <<= 1;
                e -= 1;
            }
            sign | (e << 23) | ((f & 0x3ff) << 13)
        }
        (0x1f, _) => sign | 0x7f80_0000 | (frac << 13),
        _ => sign | ((exp + 127 - 15) << 23) | (frac << 13),
    };
    f32::from_bits(bits)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(header: &str, body: &[u8]) -> Vec<u8> {
        let mut out = (header.len() as u64).to_le_bytes().to_vec();
        out.extend_from_slice(header.as_bytes());
        out.extend_from_slice(body);
        out
    }

    #[test]
    fn half_floats_widen_exactly() {
        assert_eq!(f16_to_f32(0x3c00), 1.0);
        assert_eq!(f16_to_f32(0xc000), -2.0);
        assert_eq!(f16_to_f32(0x3555), 0.333_251_95);
        assert_eq!(f16_to_f32(0x0001), 5.960_464_5e-8);
        assert_eq!(f16_to_f32(0x7c00), f32::INFINITY);
        assert!(f16_to_f32(0x7e00).is_nan());
        assert_eq!(f16_to_f32(0x8000).to_bits(), (-0.0f32).to_bits());
    }

    #[test]
    fn reads_f16_and_f32_tensors() {
        let mut body = Vec::new();
        for h in [0x3c00u16, 0xc000] {
            body.extend_from_slice(&h.to_le_bytes());
        }
        body.extend_from_slice(&0.5f32.to_le_bytes());
        let header = r#"{"__metadata__":{"frames":"2"},"a":{"dtype":"F16","shape":[1,2],"data_offsets":[0,4]},"b":{"dtype":"F32","shape":[1],"data_offsets":[4,8]}}"#;
        let t = read_tensors(&file(header, &body)).unwrap();
        assert_eq!(t["a"], Tensor { shape: vec![1, 2], data: vec![1.0, -2.0] });
        assert_eq!(t["b"].data, [0.5]);
        let bad = r#"{"a":{"dtype":"F16","shape":[4],"data_offsets":[0,4]}}"#;
        assert!(read_tensors(&file(bad, &body)).is_err(), "shape needs 8 bytes");
        let outside = r#"{"a":{"dtype":"F32","shape":[1],"data_offsets":[4,99]}}"#;
        assert!(read_tensors(&file(outside, &body)).is_err());
        assert!(read_tensors(b"\xff\xff").is_err());
    }
}
