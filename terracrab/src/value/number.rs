//! Exact cty numbers.

use std::cmp::Ordering;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::str::FromStr;

use bigdecimal::{BigDecimal, ToPrimitive};
use rmpv::Value as Msgpack;
use serde::de::{self, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::{Error, NUMBER};

/// A number with cty's full precision, for values that don't fit `i64`, `u64` or `f64` without loss.
///
/// Numbers compare by value, so `1`, `1.0` and `1e0` are equal. [`Number::as_str`] keeps the digits as written.
///
/// ```
/// use terracrab::value::Number;
///
/// let big: Number = "18446744073709551617".parse()?;
/// assert_eq!(big.as_u64(), None);
/// assert_eq!("1e3".parse::<Number>()?, Number::from(1000));
/// # Ok::<(), terracrab::value::Error>(())
/// ```
///
/// With other serde formats it's a number when one represents it exactly, and a string otherwise.
#[derive(Clone)]
pub struct Number {
    text: String,
    value: BigDecimal,
}

impl Number {
    /// The digits as written, e.g. `"1e3"`.
    pub fn as_str(&self) -> &str {
        &self.text
    }

    /// The value as `i64`, if it's an integer in range.
    pub fn as_i64(&self) -> Option<i64> {
        self.value
            .is_integer()
            .then(|| self.value.to_i64())
            .flatten()
    }

    /// The value as `u64`, if it's an integer in range.
    pub fn as_u64(&self) -> Option<u64> {
        self.value
            .is_integer()
            .then(|| self.value.to_u64())
            .flatten()
    }

    /// The nearest `f64`, which may lose precision.
    pub fn to_f64(&self) -> f64 {
        self.value.to_f64().unwrap_or(f64::NAN)
    }

    /// The value as `f64`, if that's exact.
    fn as_exact_f64(&self) -> Option<f64> {
        let f = self.text.parse::<f64>().ok().filter(|f| f.is_finite())?;
        (Self::try_from(f).ok()? == *self).then_some(f)
    }

    /// Encodes like cty: an integer when one fits, otherwise the digits as a string.
    pub(super) fn wire(&self) -> Msgpack {
        if let Some(i) = self.as_i64() {
            Msgpack::from(i)
        } else if let Some(u) = self.as_u64() {
            Msgpack::from(u)
        } else {
            Msgpack::from(self.text.as_str())
        }
    }

    /// Reads any of the encodings cty uses for numbers: integers, floats and strings.
    pub(super) fn from_wire(raw: &Msgpack) -> Option<Self> {
        match raw {
            Msgpack::Integer(i) => i
                .as_i64()
                .map(Self::from)
                .or_else(|| i.as_u64().map(Self::from)),
            Msgpack::F32(f) => Self::try_from(f64::from(*f)).ok(),
            Msgpack::F64(f) => Self::try_from(*f).ok(),
            Msgpack::String(s) => s.as_str()?.parse().ok(),
            _ => None,
        }
    }
}

impl FromStr for Number {
    type Err = Error;

    fn from_str(text: &str) -> Result<Self, Error> {
        let value = BigDecimal::from_str(text)
            .map_err(|_| Error::message(format!("{text:?} isn't a number")))?;
        Ok(Self {
            text: text.to_owned(),
            value,
        })
    }
}

macro_rules! from_integer {
    ($($ty:ty),*) => {
        $(impl From<$ty> for Number {
            fn from(value: $ty) -> Self {
                Self {
                    text: value.to_string(),
                    value: BigDecimal::from(value),
                }
            }
        })*
    };
}

from_integer!(i8, i16, i32, i64, u8, u16, u32, u64);

/// Fails for NaN and infinities. Fractions keep the shortest digits that round trip, like cty: `0.1` is `"0.1"`.
impl TryFrom<f64> for Number {
    type Error = Error;

    fn try_from(value: f64) -> Result<Self, Error> {
        if !value.is_finite() {
            return Err(Error::message(format!("{value} isn't a number")));
        }
        format!("{value:?}").parse()
    }
}

impl PartialEq for Number {
    fn eq(&self, other: &Self) -> bool {
        self.value == other.value
    }
}

impl Eq for Number {}

impl PartialOrd for Number {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Number {
    fn cmp(&self, other: &Self) -> Ordering {
        self.value.cmp(&other.value)
    }
}

impl Hash for Number {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.value.normalized().hash(state);
    }
}

impl fmt::Display for Number {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text)
    }
}

impl fmt::Debug for Number {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Number").field(&self.text).finish()
    }
}

impl Serialize for Number {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        if !serializer.is_human_readable() {
            // Our serializer picks this up by name, other binary formats get the digits.
            return serializer.serialize_newtype_struct(NUMBER, &self.text);
        }
        if let Some(i) = self.as_i64() {
            serializer.serialize_i64(i)
        } else if let Some(u) = self.as_u64() {
            serializer.serialize_u64(u)
        } else if let Some(f) = self.as_exact_f64() {
            serializer.serialize_f64(f)
        } else {
            serializer.serialize_str(&self.text)
        }
    }
}

impl<'de> Deserialize<'de> for Number {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct NumberVisitor;

        impl<'de> Visitor<'de> for NumberVisitor {
            type Value = Number;

            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a number")
            }

            fn visit_i64<E: de::Error>(self, value: i64) -> Result<Number, E> {
                Ok(value.into())
            }

            fn visit_u64<E: de::Error>(self, value: u64) -> Result<Number, E> {
                Ok(value.into())
            }

            fn visit_f64<E: de::Error>(self, value: f64) -> Result<Number, E> {
                Number::try_from(value).map_err(E::custom)
            }

            fn visit_str<E: de::Error>(self, value: &str) -> Result<Number, E> {
                value.parse().map_err(E::custom)
            }

            fn visit_newtype_struct<D: Deserializer<'de>>(
                self,
                deserializer: D,
            ) -> Result<Number, D::Error> {
                deserializer.deserialize_any(self)
            }
        }

        deserializer.deserialize_newtype_struct(NUMBER, NumberVisitor)
    }
}
