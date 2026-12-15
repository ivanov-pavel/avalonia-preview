use std::collections::HashMap;

#[derive(Debug, Clone)]
pub enum Bson {
    Double(f64),
    Str(String),
    Doc(Vec<(String, Bson)>),
    Array(Vec<Bson>),
    Binary(Vec<u8>),
    Bool(bool),
    Null,
    Int32(i32),
    Int64(i64),
}

pub fn doc(elems: Vec<(&str, Bson)>) -> Vec<u8> {
    let owned: Vec<(String, Bson)> = elems
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect();
    encode_doc(&owned)
}

fn encode_doc(elems: &[(String, Bson)]) -> Vec<u8> {
    let mut body = Vec::new();
    for (key, val) in elems {
        match val {
            Bson::Double(v) => {
                body.push(0x01);
                write_cstring(&mut body, key);
                body.extend_from_slice(&v.to_le_bytes());
            }
            Bson::Str(v) => {
                body.push(0x02);
                write_cstring(&mut body, key);
                let bytes = v.as_bytes();
                body.extend_from_slice(&((bytes.len() + 1) as i32).to_le_bytes());
                body.extend_from_slice(bytes);
                body.push(0);
            }
            Bson::Doc(children) => {
                body.push(0x03);
                write_cstring(&mut body, key);
                body.extend_from_slice(&encode_doc(children));
            }
            Bson::Array(items) => {
                body.push(0x04);
                write_cstring(&mut body, key);
                let children: Vec<(String, Bson)> = items
                    .iter()
                    .enumerate()
                    .map(|(i, v)| (i.to_string(), v.clone()))
                    .collect();
                body.extend_from_slice(&encode_doc(&children));
            }
            Bson::Binary(data) => {
                body.push(0x05);
                write_cstring(&mut body, key);
                body.extend_from_slice(&(data.len() as i32).to_le_bytes());
                body.push(0); // generic subtype
                body.extend_from_slice(data);
            }
            Bson::Bool(v) => {
                body.push(0x08);
                write_cstring(&mut body, key);
                body.push(if *v { 1 } else { 0 });
            }
            Bson::Null => {
                body.push(0x0A);
                write_cstring(&mut body, key);
            }
            Bson::Int32(v) => {
                body.push(0x10);
                write_cstring(&mut body, key);
                body.extend_from_slice(&v.to_le_bytes());
            }
            Bson::Int64(v) => {
                body.push(0x12);
                write_cstring(&mut body, key);
                body.extend_from_slice(&v.to_le_bytes());
            }
        }
    }
    let total = 4 + body.len() + 1;
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(&(total as i32).to_le_bytes());
    out.extend_from_slice(&body);
    out.push(0);
    out
}

fn write_cstring(out: &mut Vec<u8>, s: &str) {
    out.extend_from_slice(s.as_bytes());
    out.push(0);
}

#[derive(Debug, Clone)]
pub enum PValue {
    Double(f64),
    Str(String),
    Doc(HashMap<String, PValue>),
    Array(Vec<PValue>),
    Binary(Vec<u8>),
    Bool(bool),
    Null,
    Int32(i32),
    Int64(i64),
    Other,
}

impl PValue {
    pub fn as_str(&self) -> Option<&str> {
        match self {
            PValue::Str(s) => Some(s),
            _ => None,
        }
    }
    pub fn as_i32(&self) -> Option<i32> {
        match self {
            PValue::Int32(v) => Some(*v),
            PValue::Int64(v) => Some(*v as i32),
            PValue::Double(v) => Some(*v as i32),
            _ => None,
        }
    }
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            PValue::Int64(v) => Some(*v),
            PValue::Int32(v) => Some(*v as i64),
            PValue::Double(v) => Some(*v as i64),
            _ => None,
        }
    }
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            PValue::Double(v) => Some(*v),
            PValue::Int32(v) => Some(*v as f64),
            PValue::Int64(v) => Some(*v as f64),
            _ => None,
        }
    }
    pub fn as_doc(&self) -> Option<&HashMap<String, PValue>> {
        match self {
            PValue::Doc(d) => Some(d),
            _ => None,
        }
    }
    pub fn as_binary(&self) -> Option<&[u8]> {
        match self {
            PValue::Binary(b) => Some(b),
            _ => None,
        }
    }
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            PValue::Bool(b) => Some(*b),
            _ => None,
        }
    }
    pub fn get(&self, key: &str) -> Option<&PValue> {
        self.as_doc().and_then(|d| d.get(key))
    }
    pub fn is_null(&self) -> bool {
        matches!(self, PValue::Null)
    }
}

pub fn decode_doc(data: &[u8]) -> Result<HashMap<String, PValue>, String> {
    if data.len() < 5 {
        return Err("BSON document too short".to_string());
    }
    let len = i32::from_le_bytes(data[0..4].try_into().unwrap()) as usize;
    if len < 5 || len > data.len() {
        return Err(format!("invalid BSON length {len} (available {})", data.len()));
    }
    let (doc, _) = parse_doc(&data[..len])?;
    Ok(doc)
}

fn parse_doc(data: &[u8]) -> Result<(HashMap<String, PValue>, usize), String> {
    if data.len() < 5 {
        return Err("BSON too short".to_string());
    }
    let len = i32::from_le_bytes(data[0..4].try_into().unwrap()) as usize;
    if len < 5 || len > data.len() {
        return Err("BSON invalid length".to_string());
    }
    let mut map = HashMap::new();
    let mut pos = 4usize;
    while pos < len {
        let ty = data[pos];
        pos += 1;
        if ty == 0 {
            break;
        }
        let key_end = memchr_zero(&data[pos..len]).ok_or("BSON key not terminated")?;
        let key = String::from_utf8_lossy(&data[pos..pos + key_end]).to_string();
        pos += key_end + 1;
        let (val, consumed) = parse_value(ty, &data[pos..len])?;
        pos += consumed;
        map.insert(key, val);
    }
    Ok((map, len))
}

fn memchr_zero(slice: &[u8]) -> Option<usize> {
    slice.iter().position(|&b| b == 0)
}

fn read_i32(data: &[u8]) -> Result<(i32, usize), String> {
    if data.len() < 4 {
        return Err("BSON truncated i32".to_string());
    }
    Ok((i32::from_le_bytes(data[0..4].try_into().unwrap()), 4))
}

fn parse_value(ty: u8, data: &[u8]) -> Result<(PValue, usize), String> {
    match ty {
        0x01 => {
            if data.len() < 8 {
                return Err("BSON truncated double".to_string());
            }
            Ok((
                PValue::Double(f64::from_le_bytes(data[0..8].try_into().unwrap())),
                8,
            ))
        }
        0x02 => {
            let (slen, mut used) = read_i32(data)?;
            if slen < 1 {
                return Err("BSON invalid string length".to_string());
            }
            let slen = slen as usize;
            if data.len() < used + slen {
                return Err("BSON truncated string".to_string());
            }
            let bytes = &data[used..used + slen - 1];
            used += slen;
            Ok((
                PValue::Str(String::from_utf8_lossy(bytes).to_string()),
                used,
            ))
        }
        0x03 | 0x04 => {
            let (doc, used) = parse_doc(data)?;
            if ty == 0x03 {
                Ok((PValue::Doc(doc), used))
            } else {
                let mut entries: Vec<(usize, PValue)> = doc
                    .into_iter()
                    .map(|(k, v)| (k.parse::<usize>().unwrap_or(usize::MAX), v))
                    .collect();
                entries.sort_by_key(|(i, _)| *i);
                Ok((
                    PValue::Array(entries.into_iter().map(|(_, v)| v).collect()),
                    used,
                ))
            }
        }
        0x05 => {
            let (blen, mut used) = read_i32(data)?;
            if blen < 0 {
                return Err("BSON invalid binary length".to_string());
            }
            let blen = blen as usize;
            if data.len() < used + 1 + blen {
                return Err("BSON truncated binary".to_string());
            }
            used += 1; // subtype
            let bytes = data[used..used + blen].to_vec();
            used += blen;
            Ok((PValue::Binary(bytes), used))
        }
        0x08 => {
            if data.is_empty() {
                return Err("BSON truncated bool".to_string());
            }
            Ok((PValue::Bool(data[0] != 0), 1))
        }
        0x0A => Ok((PValue::Null, 0)),
        0x10 => {
            let (v, used) = read_i32(data)?;
            Ok((PValue::Int32(v), used))
        }
        0x12 => {
            if data.len() < 8 {
                return Err("BSON truncated i64".to_string());
            }
            Ok((
                PValue::Int64(i64::from_le_bytes(data[0..8].try_into().unwrap())),
                8,
            ))
        }
        other => Err(format!("unsupported BSON type 0x{other:02x}")),
    }
}
