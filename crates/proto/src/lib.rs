//! Minimal protobuf wire helpers shared by the Bilibili and Kuaishou connectors:
//! varint/LEN decoding, a `fields` iterator, and encoders for varint/LEN fields.

#[derive(Debug, Clone, PartialEq)]
pub enum PbVal {
    Varint(u64),
    Bytes(Vec<u8>),
}

pub fn read_varint(data: &[u8], i: &mut usize) -> Option<u64> {
    let mut res = 0u64;
    let mut shift = 0u32;
    loop {
        let b = *data.get(*i)?;
        *i += 1;
        res |= ((b & 0x7f) as u64) << shift;
        if b & 0x80 == 0 {
            return Some(res);
        }
        shift += 7;
        if shift >= 64 {
            return None;
        }
    }
}

/// Decode a protobuf message's top-level fields. Unknown/invalid wire types stop
/// decoding (mirrors the original hand-rolled parsers).
pub fn pb_fields(data: &[u8]) -> Vec<(u64, u8, PbVal)> {
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < data.len() {
        let tag = match read_varint(data, &mut i) {
            Some(t) => t,
            None => break,
        };
        let field = tag >> 3;
        let wt = (tag & 7) as u8;
        let val = match wt {
            0 => match read_varint(data, &mut i) {
                Some(v) => PbVal::Varint(v),
                None => break,
            },
            2 => {
                let ln = match read_varint(data, &mut i) {
                    Some(l) => l as usize,
                    None => break,
                };
                if i + ln > data.len() {
                    break;
                }
                let b = data[i..i + ln].to_vec();
                i += ln;
                PbVal::Bytes(b)
            }
            5 => {
                if i + 4 > data.len() {
                    break;
                }
                let b = data[i..i + 4].to_vec();
                i += 4;
                PbVal::Bytes(b)
            }
            1 => {
                if i + 8 > data.len() {
                    break;
                }
                let b = data[i..i + 8].to_vec();
                i += 8;
                PbVal::Bytes(b)
            }
            _ => break,
        };
        out.push((field, wt, val));
    }
    out
}

pub fn put_varint(out: &mut Vec<u8>, mut n: u64) {
    loop {
        let mut b = (n & 0x7f) as u8;
        n >>= 7;
        if n != 0 {
            b |= 0x80;
        }
        out.push(b);
        if n == 0 {
            break;
        }
    }
}

pub fn field_varint(out: &mut Vec<u8>, field: u64, n: u64) {
    put_varint(out, field << 3);
    put_varint(out, n);
}

pub fn field_bytes(out: &mut Vec<u8>, field: u64, bytes: &[u8]) {
    put_varint(out, (field << 3) | 2);
    put_varint(out, bytes.len() as u64);
    out.extend_from_slice(bytes);
}

pub fn field_string(out: &mut Vec<u8>, field: u64, s: &str) {
    field_bytes(out, field, s.as_bytes());
}

/// First LEN field with number `want`.
pub fn first_bytes(fields: Vec<(u64, u8, PbVal)>, want: u64) -> Option<Vec<u8>> {
    fields.into_iter().find_map(|(f, _, v)| {
        if f == want {
            if let PbVal::Bytes(b) = v {
                return Some(b);
            }
        }
        None
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_varint_and_len() {
        let mut buf = Vec::new();
        field_varint(&mut buf, 1, 300);
        field_string(&mut buf, 2, "hi");
        field_bytes(&mut buf, 3, &[1, 2, 3]);
        let fields = pb_fields(&buf);
        assert_eq!(fields[0], (1, 0, PbVal::Varint(300)));
        assert_eq!(first_bytes(fields.clone(), 2), Some(b"hi".to_vec()));
        assert_eq!(first_bytes(fields, 3), Some(vec![1, 2, 3]));
    }

    #[test]
    fn truncated_input_stops_cleanly() {
        assert!(pb_fields(&[]).is_empty());
        assert!(pb_fields(&[0x12, 0x05, b'a']).is_empty()); // LEN beyond end
    }
}
