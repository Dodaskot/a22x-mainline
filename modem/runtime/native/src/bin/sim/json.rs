//! The collector stores at most 4096 bytes of ASCII labels, booleans,
//! counters and nested records. Reject duplicate keys, escaped content,
//! arrays and other types the collector never emits.
use std::fmt;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) enum Value {
    #[default]
    Null,
    Flag(bool),
    Count(u64),
    Text(String),
    Object(Vec<(String, Value)>),
}
impl From<&str> for Value {
    fn from(value: &str) -> Self {
        Self::Text(value.to_owned())
    }
}
impl From<String> for Value {
    fn from(value: String) -> Self {
        Self::Text(value)
    }
}
impl From<u64> for Value {
    fn from(value: u64) -> Self {
        Self::Count(value)
    }
}
impl From<bool> for Value {
    fn from(value: bool) -> Self {
        Self::Flag(value)
    }
}
impl From<&Value> for Value {
    fn from(value: &Value) -> Self {
        value.clone()
    }
}
macro_rules! object {
    ($($name:expr => $value:expr),+ $(,)?) => {
        Value::Object(vec![$(($name.to_owned(),Value::from($value))),+])
    };
}

impl Value {
    pub fn get(&self, key: &str) -> &Self {
        if let Self::Object(fields) = self {
            if let Some((_, v)) = fields.iter().find(|(k, _)| k == key) {
                return v;
            }
        }
        &Self::Null
    }
    pub fn text(&self, key: &str) -> Option<&str> {
        if let Self::Text(v) = self.get(key) {
            Some(v)
        } else {
            None
        }
    }
    pub fn number(&self, key: &str) -> Option<u64> {
        if let Self::Count(v) = self.get(key) {
            Some(*v)
        } else {
            None
        }
    }
    pub fn flag(&self, key: &str) -> bool {
        self.get(key) == &Self::Flag(true)
    }
    pub fn push(&mut self, key: &str, value: impl Into<Self>) {
        if let Self::Object(fields) = self {
            fields.push((key.to_owned(), value.into()));
        }
    }
    pub fn parse(raw: &[u8]) -> Option<Self> {
        struct Input<'a>(&'a [u8]);
        impl<'a> Input<'a> {
            fn skip(&mut self) {
                while self
                    .0
                    .first()
                    .is_some_and(|c| matches!(c, b' ' | b'\t' | b'\n' | b'\r'))
                {
                    self.0 = &self.0[1..];
                }
            }
            fn eat(&mut self, word: &[u8]) -> bool {
                if let Some(tail) = self.0.strip_prefix(word) {
                    self.0 = tail;
                    true
                } else {
                    false
                }
            }
            fn string(&mut self, allow_space: bool) -> Option<&'a str> {
                if !self.eat(b"\"") {
                    return None;
                }
                let length = self.0.iter().position(|&b| b == b'"')?;
                let value = &self.0[..length];
                if !value
                    .iter()
                    .all(|c| (c.is_ascii_graphic() && *c != b'\\') || (allow_space && *c == b' '))
                {
                    return None;
                }
                self.0 = &self.0[length + 1..];
                std::str::from_utf8(value).ok()
            }
            fn value(&mut self, depth: u8) -> Option<Value> {
                if depth > 5 {
                    return None;
                }
                self.skip();
                if self.eat(b"{") {
                    let mut fields = Vec::new();
                    self.skip();
                    if self.eat(b"}") {
                        return None;
                    }
                    loop {
                        self.skip();
                        let name = self.string(false)?;
                        if name.is_empty()
                            || fields.len() >= 32
                            || fields.iter().any(|(k, _)| k == name)
                        {
                            return None;
                        }
                        self.skip();
                        if !self.eat(b":") {
                            return None;
                        }
                        fields.push((name.to_owned(), self.value(depth + 1)?));
                        self.skip();
                        if self.eat(b"}") {
                            return Some(Value::Object(fields));
                        }
                        if !self.eat(b",") {
                            return None;
                        }
                    }
                }
                if self.eat(b"null") {
                    return Some(Value::Null);
                }
                if self.eat(b"true") {
                    return Some(Value::Flag(true));
                }
                if self.eat(b"false") {
                    return Some(Value::Flag(false));
                }
                if self.0.starts_with(b"\"") {
                    return Some(Value::from(self.string(true)?));
                }
                let n = self.0.iter().take_while(|c| c.is_ascii_digit()).count();
                if n == 0 || n > 20 || (n > 1 && self.0[0] == b'0') {
                    return None;
                }
                let digits = std::str::from_utf8(&self.0[..n]).ok()?;
                self.0 = &self.0[n..];
                Some(Value::Count(digits.parse().ok()?))
            }
        }
        if raw.len() > 4096 {
            return None;
        }
        let mut input = Input(raw);
        let result = input.value(0)?;
        input.skip();
        (input.0.is_empty() && matches!(result, Value::Object(_))).then_some(result)
    }
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Null => f.write_str("null"),
            Self::Flag(v) => write!(f, "{v}"),
            Self::Count(v) => write!(f, "{v}"),
            Self::Text(v) => write!(f, "{v:?}"),
            Self::Object(fields) => {
                f.write_str("{")?;
                for (i, (k, value)) in fields.iter().enumerate() {
                    if i != 0 {
                        f.write_str(",")?;
                    }
                    write!(f, "{k:?}:{value}")?;
                }
                f.write_str("}")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn legacy_uicc_printable_value_only() {
        let good = br#"{"last_success":{"report":{"note":"one two three four five six seven"}}}"#;
        assert_eq!(Value::parse(good).unwrap().to_string().as_bytes(), good);
        assert!(Value::parse(br#"{"a b":true}"#).is_none());
        for byte in 0u8..=255 {
            let mut input = *br#"{"a":"X"}"#;
            input[6] = byte;
            assert_eq!(
                Value::parse(&input).is_some(),
                (0x20..=0x7e).contains(&byte) && !matches!(byte, b'"' | b'\\'),
                "byte {byte}"
            );
        }
    }

    #[test]
    fn only_collector_records() {
        let value = object!("boot"=>"test","ns"=>u64::MAX,"nested"=>object!("atr"=>true,"none"=>Value::Null));
        assert_eq!(Value::parse(value.to_string().as_bytes()), Some(value));
        for bad in [
            r#"{"a":"text","a":true}"#,
            r#"{"a":0001}"#,
            r#"{"a":"\n"}"#,
            r#"{"a":null,}"#,
            r#"{"a":1}z"#,
            r#"{"a":[]}"#,
        ] {
            assert_eq!(Value::parse(bad.as_bytes()), None);
        }
    }
}
