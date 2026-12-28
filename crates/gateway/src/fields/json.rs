//! Reading a body's JSON without building it into a tree: its top-level fields as they came, entry
//! counts, and nesting depth.

use std::fmt;
use std::marker::PhantomData;

use http::StatusCode;
use serde::Deserialize;
use serde::de::{Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde_json::Value;
use serde_json::error::Category;
use serde_json::value::RawValue;

use crate::refusal::Refusal;

/// Top-level fields a body may have: no client sends more, and each is held while it waits.
pub(crate) const MAX_FIELDS: usize = 128;
/// Entries a body's tools, an `allowed_tools` choice's tools, or Messages' system blocks may hold:
/// far past what clients send, `OpenAI`'s limit of 128 functions among them, and few enough that
/// what the gateway keeps of each, at most 32 bytes, stays far under the body's own size.
pub(crate) const MAX_ENTRIES: usize = 10_000;

/// The deepest a body's arrays and objects may nest, since deep nesting can exhaust an engine's
/// parser; real requests, tool schemas included, nest far less.
pub(crate) const MAX_DEPTH: usize = 64;

pub(crate) struct TopLevel<'a, const MOST: usize = MAX_FIELDS>(
    pub(crate) Result<Vec<(String, &'a RawValue)>, Refusal>,
);

impl<'de, const MOST: usize> Deserialize<'de> for TopLevel<'de, MOST> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Fields<const MOST: usize>;
        impl<'de, const MOST: usize> Visitor<'de> for Fields<MOST> {
            type Value = TopLevel<'de, MOST>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a JSON object")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut fields: Vec<(String, &'de RawValue)> = Vec::new();
                let mut refused = None;
                while let Some(key) = map.next_key::<String>()? {
                    if refused.is_some() {
                        map.next_value::<IgnoredAny>()?;
                    } else if fields.len() == MOST {
                        refused = Some(Refusal::new(
                            StatusCode::BAD_REQUEST,
                            "too_many_fields",
                            format!("a body has at most {MOST} fields"),
                        ));
                        map.next_value::<IgnoredAny>()?;
                    } else if fields.iter().any(|(k, _)| *k == key) {
                        refused = Some(
                            Refusal::new(
                                StatusCode::BAD_REQUEST,
                                "duplicate_field",
                                format!("{key} appears twice"),
                            )
                            .param(key.as_str()),
                        );
                        map.next_value::<IgnoredAny>()?;
                    } else {
                        fields.push((key, map.next_value()?));
                    }
                }
                Ok(TopLevel(refused.map_or(Ok(fields), Err)))
            }
        }
        deserializer.deserialize_map(Fields::<MOST>)
    }
}

pub(crate) fn top_level(body: &[u8]) -> Result<Vec<(String, &RawValue)>, Refusal> {
    match serde_json::from_slice::<TopLevel>(body) {
        Ok(TopLevel(fields)) => fields,
        Err(error) if error.classify() == Category::Data => Err(Refusal::new(
            StatusCode::BAD_REQUEST,
            "invalid_body",
            "the body is not a JSON object",
        )),
        Err(_) => Err(Refusal::new(
            StatusCode::BAD_REQUEST,
            "invalid_json",
            "the body is not valid JSON",
        )),
    }
}

/// Whether every item of a JSON array reads as `T` and is shaped as `Shaped` says, read one item at
/// a time, so a long array isn't built.
pub(crate) struct All<T>(pub(crate) bool, PhantomData<T>);

/// A part of a chat request that llama-server would log whole, as it refused it, unless shaped.
pub(crate) trait Shaped {
    fn shaped(&self) -> bool;
}

impl<'de, T: Deserialize<'de> + Shaped> Deserialize<'de> for All<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Items<T>(PhantomData<T>);
        impl<'de, T: Deserialize<'de> + Shaped> Visitor<'de> for Items<T> {
            type Value = All<T>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an array")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut items: A) -> Result<Self::Value, A::Error> {
                let mut all = true;
                while let Some(item) = items.next_element::<&'de RawValue>()? {
                    all &= serde_json::from_str::<T>(item.get()).is_ok_and(|item| item.shaped());
                }
                Ok(All(all, PhantomData))
            }
        }
        deserializer.deserialize_seq(Items(PhantomData))
    }
}

/// An entry of a Messages API list, which Lemonade drops, saying only that it did, unless it's an
/// object; then it's read as `T`.
pub(crate) struct Entry<'a, T>(pub(crate) &'a RawValue, PhantomData<T>);

impl<'de, T> Deserialize<'de> for Entry<'de, T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(Entry(<&RawValue>::deserialize(deserializer)?, PhantomData))
    }
}

impl<'a, T: Deserialize<'a> + Shaped> Shaped for Entry<'a, T> {
    fn shaped(&self) -> bool {
        !self.0.get().starts_with('{')
            || serde_json::from_str::<T>(self.0.get()).is_ok_and(|entry| entry.shaped())
    }
}

/// Refuses JSON whose arrays and objects nest deeper than `MAX_DEPTH`, read byte by byte, so a
/// body of any depth takes no more than its scan; invalid JSON is left to the parser.
pub fn within_depth(body: &[u8]) -> Result<(), Refusal> {
    let (mut depth, mut in_string, mut escaped) = (0usize, false, false);
    for byte in body {
        if in_string {
            match (escaped, byte) {
                (true, _) => escaped = false,
                (false, b'\\') => escaped = true,
                (false, b'"') => in_string = false,
                _ => {}
            }
            continue;
        }
        match byte {
            b'"' => in_string = true,
            b'[' | b'{' => {
                depth += 1;
                if depth > MAX_DEPTH {
                    return Err(Refusal::new(
                        StatusCode::BAD_REQUEST,
                        "nesting_too_deep",
                        format!("the body nests arrays and objects more than {MAX_DEPTH} deep"),
                    ));
                }
            }
            b']' | b'}' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    Ok(())
}

/// How many entries a JSON array holds, counted without keeping any.
pub(crate) struct Entries(pub(crate) usize);

impl<'de> Deserialize<'de> for Entries {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Counted;
        impl<'de> Visitor<'de> for Counted {
            type Value = Entries;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an array")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut entries: A) -> Result<Self::Value, A::Error> {
                let mut count = 0;
                while entries.next_element::<IgnoredAny>()?.is_some() {
                    count += 1;
                }
                Ok(Entries(count))
            }
        }
        deserializer.deserialize_seq(Counted)
    }
}

/// An object of `fields` as they came in, but with the value `set` gives each field it names, in
/// place, or without the field where that's `None`, and the rest of `set` after them.
pub(crate) fn object(fields: &[(String, &RawValue)], set: &[(&str, Option<String>)]) -> String {
    // Sized for what's written, not what came in: a large value replaced or left out would
    // otherwise stay allocated behind a short body.
    let size = fields
        .iter()
        .filter(|(k, _)| !set.iter().any(|(name, _)| name == k))
        .map(|(k, v)| k.len() + v.get().len() + 4)
        .chain(
            set.iter()
                .filter_map(|(k, raw)| Some(k.len() + raw.as_ref()?.len() + 4)),
        )
        .sum::<usize>();
    let mut out = String::with_capacity(size + 128);
    out.push('{');
    for (key, value) in fields {
        let value = match set.iter().find(|(name, _)| name == key) {
            Some((_, None)) => continue,
            Some((_, Some(raw))) => raw.as_str(),
            None => value.get(),
        };
        out.push_str(&Value::String(key.clone()).to_string());
        out.push(':');
        out.push_str(value);
        out.push(',');
    }
    for (key, raw) in set.iter().filter_map(|(name, raw)| {
        let raw = raw.as_ref()?;
        (!fields.iter().any(|(k, _)| k == name)).then_some((name, raw))
    }) {
        out.push_str(&Value::String((*key).to_owned()).to_string());
        out.push(':');
        out.push_str(raw);
        out.push(',');
    }
    if out.ends_with(',') {
        out.pop();
    }
    out.push('}');
    out
}
