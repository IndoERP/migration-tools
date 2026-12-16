//! Check object keys before Value's last-write-wins conversion can collapse
//! two allocations into a single apparently correct percentage.
use serde::{
    Deserialize, Deserializer,
    de::{Error, MapAccess, SeqAccess, Visitor},
};
use std::collections::HashSet;

struct Distinct;
impl<'de> Deserialize<'de> for Distinct {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_any(Distinct)
    }
}
impl<'de> Visitor<'de> for Distinct {
    type Value = Distinct;
    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("JSON without duplicate keys")
    }
    fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self, M::Error> {
        let mut keys = HashSet::new();
        while let Some(key) = map.next_key::<String>()? {
            if !keys.insert(key) {
                return Err(M::Error::custom("Duplicate key"));
            }
            map.next_value::<Self>()?;
        }
        Ok(self)
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self, A::Error> {
        while seq.next_element::<Self>()?.is_some() {}
        Ok(self)
    }
    fn visit_str<E>(self, _: &str) -> Result<Self, E> {
        Ok(self)
    }
    fn visit_bool<E>(self, _: bool) -> Result<Self, E> {
        Ok(self)
    }
    fn visit_unit<E>(self) -> Result<Self, E> {
        Ok(self)
    }
    fn visit_f64<E>(self, _: f64) -> Result<Self, E> {
        Ok(self)
    }
    fn visit_i64<E>(self, _: i64) -> Result<Self, E> {
        Ok(self)
    }
    fn visit_u64<E>(self, _: u64) -> Result<Self, E> {
        Ok(self)
    }
}

pub fn parse(bytes: &[u8]) -> Result<serde_json::Value, String> {
    serde_json::from_slice::<Distinct>(bytes)
        .and_then(|_| serde_json::from_slice(bytes))
        .map_err(|_| "Invalid report JSON or repeated object key.".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_duplicate_accounts_before_parsing_financial_values() {
        assert!(parse(br#"[{"distribution":{"1":"20","\u0031":"100"}}]"#).is_err());
        let data = parse(br#"[{"1":99.999999999999999999},{"1":-2},null,true]"#).unwrap();
        assert_eq!(data[0]["1"].to_string(), "99.999999999999999999");
    }
}
