//! Exact musical values and the shared unit vocabulary.
//!
//! Musical terms stay exact rationals and elapsed time stays an exact decimal
//! until a scheduling boundary turns them into `f64`. Nothing in this module
//! allocates on behalf of untrusted input beyond the short token strings the
//! callers already own.

use std::fmt;

use serde::{Deserialize, Serialize};

/// At most eight additive terms in one position expression.
pub const MAX_POSITION_TERMS: usize = 8;
/// Largest authored coefficient, integer part or rational numerator.
pub const MAX_COEFFICIENT: i128 = 1_000_000;
/// Authoring denominator limit for unit fractions and divisors.
pub const MAX_DENOMINATOR: i128 = 128;
/// Hard work bound for any authored rational denominator.
pub const MAX_PARSE_DENOMINATOR: i128 = 1_000_000;

#[derive(Clone, PartialEq, Eq)]
/// Why a unit or exact value could not be read.
pub struct UnitError {
    pub message: String,
}

impl UnitError {
    /// Build a unit error with a player-facing sentence.
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Debug for UnitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl fmt::Display for UnitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for UnitError {}

fn gcd(a: i128, b: i128) -> u128 {
    let mut a = a.unsigned_abs();
    let mut b = b.unsigned_abs();
    while b != 0 {
        let rest = a % b;
        a = b;
        b = rest;
    }
    a
}

fn cmp_positive_fraction(
    mut a_num: u128,
    mut a_den: u128,
    mut b_num: u128,
    mut b_den: u128,
) -> std::cmp::Ordering {
    let mut reverse = false;
    loop {
        let a_quotient = a_num / a_den;
        let b_quotient = b_num / b_den;
        if a_quotient != b_quotient {
            let order = a_quotient.cmp(&b_quotient);
            return if reverse { order.reverse() } else { order };
        }
        let a_rest = a_num % a_den;
        let b_rest = b_num % b_den;
        let order = match (a_rest == 0, b_rest == 0) {
            (true, true) => return std::cmp::Ordering::Equal,
            (true, false) => std::cmp::Ordering::Less,
            (false, true) => std::cmp::Ordering::Greater,
            (false, false) => {
                a_num = a_den;
                a_den = a_rest;
                b_num = b_den;
                b_den = b_rest;
                reverse = !reverse;
                continue;
            }
        };
        return if reverse { order.reverse() } else { order };
    }
}

fn pow10(scale: u32) -> Option<i128> {
    let mut value = 1_i128;
    for _ in 0..scale {
        value = value.checked_mul(10)?;
    }
    Some(value)
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
/// Exact signed rational number, always reduced with a positive denominator.
pub struct Rational {
    num: i128,
    den: i128,
}

impl<'de> Deserialize<'de> for Rational {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Components {
            num: i128,
            den: i128,
        }
        let input = Components::deserialize(deserializer)?;
        if input.num == i128::MIN || input.den <= 0 {
            return Err(serde::de::Error::custom("invalid rational components"));
        }
        Self::new(input.num, input.den).map_err(serde::de::Error::custom)
    }
}

impl fmt::Debug for Rational {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.num, self.den)
    }
}

impl fmt::Display for Rational {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.den == 1 {
            write!(f, "{}", self.num)
        } else {
            write!(f, "{}/{}", self.num, self.den)
        }
    }
}

impl PartialOrd for Rational {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Rational {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        match (self.num < 0, other.num < 0) {
            (true, false) => std::cmp::Ordering::Less,
            (false, true) => std::cmp::Ordering::Greater,
            (false, false) => cmp_positive_fraction(
                self.num.unsigned_abs(),
                self.den.unsigned_abs(),
                other.num.unsigned_abs(),
                other.den.unsigned_abs(),
            ),
            (true, true) => cmp_positive_fraction(
                self.num.unsigned_abs(),
                self.den.unsigned_abs(),
                other.num.unsigned_abs(),
                other.den.unsigned_abs(),
            )
            .reverse(),
        }
    }
}

impl Rational {
    /// Build a reduced rational. A zero denominator is refused.
    pub fn new(num: i128, den: i128) -> Result<Self, UnitError> {
        if den == 0 {
            return Err(UnitError::new("division by zero is not a position"));
        }
        let mut num = num;
        let mut den = den;
        if den < 0 {
            num = num.checked_neg().ok_or_else(overflow_value)?;
            den = den.checked_neg().ok_or_else(overflow_value)?;
        }
        let divisor = gcd(num, den);
        let divisor = if divisor == 0 { 1 } else { divisor as i128 };
        Ok(Self {
            num: num / divisor,
            den: den / divisor,
        })
    }

    /// An integer rational.
    pub fn from_i128(value: i128) -> Self {
        Self { num: value, den: 1 }
    }

    /// Zero.
    pub fn zero() -> Self {
        Self::from_i128(0)
    }

    /// Numerator of the reduced fraction.
    pub fn numerator(self) -> i128 {
        self.num
    }

    /// Denominator of the reduced fraction.
    pub fn denominator(self) -> i128 {
        self.den
    }

    /// Whether the value is zero.
    pub fn is_zero(self) -> bool {
        self.num == 0
    }

    /// Whether the value is strictly negative.
    pub fn is_negative(self) -> bool {
        self.num < 0
    }

    /// Whether the value is strictly positive.
    pub fn is_positive(self) -> bool {
        self.num > 0
    }

    /// Magnitude.
    pub fn abs(self) -> Result<Self, UnitError> {
        Self::new(self.num.checked_abs().ok_or_else(overflow_value)?, self.den)
    }

    /// Negation.
    pub fn checked_neg(self) -> Result<Self, UnitError> {
        Ok(Self {
            num: self.num.checked_neg().ok_or_else(overflow_value)?,
            den: self.den,
        })
    }

    /// Checked addition.
    pub fn checked_add(self, other: Self) -> Result<Self, UnitError> {
        let left = self.num.checked_mul(other.den).ok_or_else(overflow_value)?;
        let right = other.num.checked_mul(self.den).ok_or_else(overflow_value)?;
        let num = left.checked_add(right).ok_or_else(overflow_value)?;
        let den = self.den.checked_mul(other.den).ok_or_else(overflow_value)?;
        Self::new(num, den)
    }

    /// Checked subtraction.
    pub fn checked_sub(self, other: Self) -> Result<Self, UnitError> {
        self.checked_add(other.checked_neg()?)
    }

    /// Checked multiplication.
    pub fn checked_mul(self, other: Self) -> Result<Self, UnitError> {
        let num = self.num.checked_mul(other.num).ok_or_else(overflow_value)?;
        let den = self.den.checked_mul(other.den).ok_or_else(overflow_value)?;
        Self::new(num, den)
    }

    /// Checked division; a zero divisor is refused.
    pub fn checked_div(self, other: Self) -> Result<Self, UnitError> {
        if other.is_zero() {
            return Err(UnitError::new("division by zero is not a position"));
        }
        let num = self.num.checked_mul(other.den).ok_or_else(overflow_value)?;
        let den = self.den.checked_mul(other.num).ok_or_else(overflow_value)?;
        Self::new(num, den)
    }

    /// Convert to `f64` at the scheduling boundary.
    pub fn to_f64(self) -> f64 {
        self.num as f64 / self.den as f64
    }

    /// Nearest bounded rational for a finite `f64` (denominator <= `max_den`).
    ///
    /// Uses the float's decimal spelling only as the input to the continued
    /// fraction, then discards the decimal expansion in favor of the nearest
    /// rational with denominator <= `max_den`.
    pub fn from_f64_bounded(value: f64, max_den: i128) -> Option<Self> {
        if !value.is_finite() || max_den <= 0 {
            return None;
        }
        let negative = value.is_sign_negative();
        let magnitude = value.abs();
        if magnitude == 0.0 {
            return Some(Self::zero());
        }
        let decimal = Self::parse_decimal(&format!("{magnitude}"))
            .or_else(|_| Self::parse_decimal(&format!("{magnitude:.18}")))
            .ok()?;
        let bounded = decimal.limit_denominator(max_den)?;
        Some(if negative {
            bounded.checked_neg().ok()?
        } else {
            bounded
        })
    }

    /// Best rational approximation with denominator at most `max_den` via
    /// continued fractions. Used to keep generated float positions bounded.
    pub fn limit_denominator(self, max_den: i128) -> Option<Self> {
        if max_den <= 0 {
            return None;
        }
        if self.den <= max_den {
            return Some(self);
        }
        let negative = self.num < 0;
        let target = if negative {
            self.checked_neg().ok()?
        } else {
            self
        };
        let mut p0 = 0_i128;
        let mut q0 = 1_i128;
        let mut p1 = 1_i128;
        let mut q1 = 0_i128;
        let mut n = target.num;
        let mut d = target.den;
        while d != 0 {
            let a = n / d;
            let q2 = q0.checked_add(a.checked_mul(q1)?)?;
            if q2 > max_den {
                break;
            }
            let p2 = p0.checked_add(a.checked_mul(p1)?)?;
            p0 = p1;
            q0 = q1;
            p1 = p2;
            q1 = q2;
            let rest = n.checked_sub(a.checked_mul(d)?)?;
            n = d;
            d = rest;
        }
        if q1 == 0 {
            return None;
        }
        let k = max_den.checked_sub(q0)? / q1;
        let bound1 = Self::new(
            p0.checked_add(k.checked_mul(p1)?)?,
            q0.checked_add(k.checked_mul(q1)?)?,
        )
        .ok()?;
        let bound2 = Self::new(p1, q1).ok()?;
        let diff1 = bound1.checked_sub(target).ok()?.abs().ok()?;
        let diff2 = bound2.checked_sub(target).ok()?.abs().ok()?;
        let chosen = if diff2 <= diff1 { bound2 } else { bound1 };
        Some(if negative {
            chosen.checked_neg().ok()?
        } else {
            chosen
        })
    }

    /// Parse a plain decimal (`5`, `1.25`) into an exact rational.
    pub fn parse_decimal(text: &str) -> Result<Self, UnitError> {
        if text.is_empty() {
            return Err(UnitError::new("expected a number"));
        }
        let (whole, fraction) = match text.split_once('.') {
            Some((whole, fraction)) => (whole, Some(fraction)),
            None => (text, None),
        };
        if whole.is_empty() || !whole.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(UnitError::new(format!("invalid number `{text}`")));
        }
        if let Some(fraction) = fraction
            && (fraction.is_empty() || !fraction.bytes().all(|byte| byte.is_ascii_digit()))
        {
            return Err(UnitError::new(format!("invalid number `{text}`")));
        }
        let scale = fraction.map_or(0, str::len);
        if scale > 18 {
            return Err(UnitError::new("decimal precision is limited to 18 places"));
        }
        let whole = whole.parse::<i128>().map_err(|_| overflow_value())?;
        let fraction = match fraction {
            Some(digits) => digits.parse::<i128>().map_err(|_| overflow_value())?,
            None => 0,
        };
        let factor = pow10(scale as u32).ok_or_else(overflow_value)?;
        let num = whole
            .checked_mul(factor)
            .and_then(|value| value.checked_add(fraction))
            .ok_or_else(overflow_value)?;
        Self::new(num, factor)
    }

    /// Parse a plain nonnegative integer.
    pub fn parse_integer(text: &str) -> Result<Self, UnitError> {
        if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(UnitError::new(format!("invalid integer `{text}`")));
        }
        let value = text.parse::<i128>().map_err(|_| overflow_value())?;
        Ok(Self::from_i128(value))
    }

    /// Exact decimal string when the reduced denominator only has 2 and 5.
    pub fn to_exact_decimal(self) -> Option<ExactDecimal> {
        let mut den = self.den;
        let mut twos = 0_u32;
        let mut fives = 0_u32;
        while den % 2 == 0 {
            den /= 2;
            twos += 1;
        }
        while den % 5 == 0 {
            den /= 5;
            fives += 1;
        }
        if den != 1 {
            return None;
        }
        let scale = twos.max(fives);
        let mut mantissa = self.num;
        for _ in 0..(scale - twos) {
            mantissa = mantissa.checked_mul(2)?;
        }
        for _ in 0..(scale - fives) {
            mantissa = mantissa.checked_mul(5)?;
        }
        ExactDecimal::new(mantissa, scale)
    }

    /// Plain decimal text when exact in at most `places` decimal places.
    pub fn decimal_text_with_limit(self, places: u32) -> Option<String> {
        let decimal = self.to_exact_decimal()?;
        if decimal.scale > places {
            return None;
        }
        Some(decimal.to_plain_string())
    }
}

fn overflow_value() -> UnitError {
    UnitError::new("the position value is out of the supported exact range")
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
/// Exact signed decimal value, stored as `mantissa / 10^scale`.
pub struct ExactDecimal {
    mantissa: i128,
    scale: u32,
}

impl<'de> Deserialize<'de> for ExactDecimal {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Components {
            mantissa: i128,
            scale: u32,
        }
        let input = Components::deserialize(deserializer)?;
        if input.mantissa == i128::MIN {
            return Err(serde::de::Error::custom("invalid decimal mantissa"));
        }
        Self::new(input.mantissa, input.scale)
            .ok_or_else(|| serde::de::Error::custom("invalid decimal scale"))
    }
}

/// Preserve wide authored automation values on JSON boundaries that only
/// represent small integers as numbers. Legacy numeric inputs remain exact.
pub(crate) mod automation_decimal {
    use super::ExactDecimal;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Components {
        #[serde(default, deserialize_with = "present")]
        mantissa: Option<i128>,
        #[serde(default, deserialize_with = "present")]
        exact_mantissa: Option<String>,
        scale: u32,
    }

    fn present<'de, T: Deserialize<'de>, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<T>, D::Error> {
        T::deserialize(deserializer).map(Some)
    }

    pub(crate) fn serialize<S: Serializer>(
        value: &ExactDecimal,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        const MAX_SAFE_INTEGER: u128 = (1 << 53) - 1;
        if value.mantissa.unsigned_abs() <= MAX_SAFE_INTEGER {
            return value.serialize(serializer);
        }
        #[derive(Serialize)]
        struct Wide {
            exact_mantissa: String,
            scale: u32,
        }
        Wide {
            exact_mantissa: value.mantissa.to_string(),
            scale: value.scale,
        }
        .serialize(serializer)
    }

    pub(crate) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<ExactDecimal, D::Error> {
        let input = Components::deserialize(deserializer)?;
        let mantissa = match (input.mantissa, input.exact_mantissa) {
            (Some(mantissa), None) => Some(mantissa),
            (None, Some(mantissa)) => mantissa.parse::<i128>().ok(),
            _ => None,
        }
        .filter(|mantissa| *mantissa != i128::MIN)
        .ok_or_else(|| serde::de::Error::custom("invalid automation decimal mantissa"))?;
        ExactDecimal::new(mantissa, input.scale)
            .ok_or_else(|| serde::de::Error::custom("invalid decimal scale"))
    }
}

impl fmt::Debug for ExactDecimal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_plain_string())
    }
}

impl ExactDecimal {
    /// Build a reduced decimal; overlong precision is refused.
    pub fn new(mut mantissa: i128, mut scale: u32) -> Option<Self> {
        if scale > 18 {
            return None;
        }
        while scale > 0 && mantissa % 10 == 0 {
            mantissa /= 10;
            scale -= 1;
        }
        Some(Self { mantissa, scale })
    }

    /// Zero.
    pub fn zero() -> Self {
        Self {
            mantissa: 0,
            scale: 0,
        }
    }

    /// Parse a plain unsigned decimal.
    pub fn parse_decimal(text: &str) -> Result<Self, UnitError> {
        let rational = Rational::parse_decimal(text)?;
        rational
            .to_exact_decimal()
            .ok_or_else(|| UnitError::new(format!("`{text}` is not an exact decimal")))
    }

    /// Mantissa of the reduced decimal.
    pub fn mantissa(self) -> i128 {
        self.mantissa
    }

    /// Number of decimal places.
    pub fn scale(self) -> u32 {
        self.scale
    }

    /// Whether the value is zero.
    pub fn is_zero(self) -> bool {
        self.mantissa == 0
    }

    /// Whether the value is strictly negative.
    pub fn is_negative(self) -> bool {
        self.mantissa < 0
    }

    /// Checked addition.
    pub fn checked_add(self, other: Self) -> Result<Self, UnitError> {
        let scale = self.scale.max(other.scale);
        let left = self
            .mantissa
            .checked_mul(pow10(scale - self.scale).ok_or_else(overflow_value)?)
            .ok_or_else(overflow_value)?;
        let right = other
            .mantissa
            .checked_mul(pow10(scale - other.scale).ok_or_else(overflow_value)?)
            .ok_or_else(overflow_value)?;
        let mantissa = left.checked_add(right).ok_or_else(overflow_value)?;
        Self::new(mantissa, scale).ok_or_else(overflow_value)
    }

    /// Checked subtraction.
    pub fn checked_sub(self, other: Self) -> Result<Self, UnitError> {
        self.checked_add(other.checked_neg()?)
    }

    /// Negation.
    pub fn checked_neg(self) -> Result<Self, UnitError> {
        let mantissa = self.mantissa.checked_neg().ok_or_else(overflow_value)?;
        Ok(Self {
            mantissa,
            scale: self.scale,
        })
    }

    /// Convert to an exact rational.
    pub fn to_rational(self) -> Result<Rational, UnitError> {
        let factor = pow10(self.scale).ok_or_else(overflow_value)?;
        Rational::new(self.mantissa, factor)
    }

    /// Convert to `f64` at the scheduling boundary.
    pub fn to_f64(self) -> f64 {
        self.mantissa as f64 / 10_f64.powi(self.scale as i32)
    }

    /// Plain decimal spelling with no trailing fractional zeros.
    pub fn to_plain_string(self) -> String {
        if self.scale == 0 {
            return self.mantissa.to_string();
        }
        let negative = self.mantissa < 0;
        let mut digits = self.mantissa.unsigned_abs().to_string();
        while digits.len() <= self.scale as usize {
            digits.insert(0, '0');
        }
        let split = digits.len() - self.scale as usize;
        let mut text = format!("{}.{}", &digits[..split], &digits[split..]);
        while text.ends_with('0') {
            text.pop();
        }
        if text.ends_with('.') {
            text.pop();
        }
        if negative {
            text.insert(0, '-');
        }
        text
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
/// One parsed musical length: exact quarters plus the authored spelling when
/// it is not representable by the legacy `Duration` fields.
pub struct LengthValue {
    /// Exact length in quarter notes.
    pub quarters: Rational,
    /// Canonical authored spellings for source edits; absent on GUI values.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authored: Option<String>,
}

impl LengthValue {
    /// Build a length value.
    pub fn new(quarters: Rational, authored: Option<String>) -> Self {
        Self { quarters, authored }
    }
}

/// The English ordinal suffix of `n` (`1st`, `2nd`, `3rd`, then `th`).
pub fn ordinal_suffix(n: u32) -> &'static str {
    if (11..=13).contains(&(n % 100)) {
        return "th";
    }
    match n % 10 {
        1 => "st",
        2 => "nd",
        3 => "rd",
        _ => "th",
    }
}

/// The canonical English ordinal spelling of `n`.
pub fn canonical_ordinal(n: u32) -> String {
    format!("{n}{}", ordinal_suffix(n))
}

/// Suggest the canonical spelling for a case-insensitive unit near miss.
pub fn near_miss_suggestion(token: &str) -> Option<&'static str> {
    match token {
        "db" | "DB" | "Db" => Some("dB"),
        "hz" | "HZ" | "Hz" => Some("Hz"),
        "khz" | "KHZ" | "Khz" => Some("kHz"),
        "lufs" | "Lufs" | "LUFS" => Some("LUFS"),
        "dbtp" | "DBTP" | "DbTp" | "dBTp" => Some("dBTP"),
        _ => None,
    }
}

/// One unit after its modifiers are peeled off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnitKind {
    /// Musical value of one such unit, in quarter notes.
    Musical(Rational),
    /// Elapsed time; one unit is one second or one millisecond.
    Seconds,
    /// Elapsed time in milliseconds.
    Milliseconds,
}

/// Parse a unit token without a count or dots. Ordinals use English suffixes;
/// the general `th` spelling is accepted for any N and normalized by callers.
pub fn parse_unit(token: &str) -> Result<UnitKind, UnitError> {
    match token {
        "w" => return Ok(UnitKind::Musical(Rational::from_i128(4))),
        "h" => return Ok(UnitKind::Musical(Rational::from_i128(2))),
        "q" => return Ok(UnitKind::Musical(Rational::from_i128(1))),
        "s" => return Ok(UnitKind::Seconds),
        "ms" => return Ok(UnitKind::Milliseconds),
        _ => {}
    }
    let digit_len = token
        .bytes()
        .take_while(|byte| byte.is_ascii_digit())
        .count();
    if digit_len > 0 {
        let digits = &token[..digit_len];
        let suffix = &token[digit_len..];
        if !suffix.is_empty() {
            if !suffix.bytes().all(|byte| byte.is_ascii_alphabetic()) {
                return Err(UnitError::new(format!("unknown unit `{token}`")));
            }
            let n = digits
                .parse::<u32>()
                .map_err(|_| UnitError::new(format!("unknown unit `{token}`")))?;
            if n == 0 || n > MAX_DENOMINATOR as u32 {
                return Err(UnitError::new(format!(
                    "ordinal unit `{token}` must be 1..=128"
                )));
            }
            if suffix != ordinal_suffix(n) && suffix != "th" {
                let canonical = canonical_ordinal(n);
                return Err(UnitError::new(format!(
                    "unknown unit `{token}`; write `{canonical}`"
                )));
            }
            let den = i128::from(n);
            let quarters = Rational::new(4, den)?;
            return Ok(UnitKind::Musical(quarters));
        }
    }
    if let Some(suggestion) = near_miss_suggestion(token)
        && suggestion != token
    {
        return Err(UnitError::new(format!(
            "unknown unit `{token}`; write `{suggestion}`"
        )));
    }
    if token.eq_ignore_ascii_case("bpm") {
        return Err(UnitError::new(
            "tempo is a bare quarters-per-minute number; omit `bpm`",
        ));
    }
    Err(UnitError::new(format!("unknown unit `{token}`")))
}

/// Apply zero, one or two augmentation dots to a musical value.
pub fn dotted(value: Rational, dots: u8) -> Result<Rational, UnitError> {
    let factor = match dots {
        0 => Rational::from_i128(1),
        1 => Rational::new(3, 2)?,
        2 => Rational::new(7, 4)?,
        _ => return Err(UnitError::new("a unit has at most two dots")),
    };
    value.checked_mul(factor)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordinals_and_rationals_are_exact() {
        assert_eq!(canonical_ordinal(1), "1st");
        assert_eq!(canonical_ordinal(2), "2nd");
        assert_eq!(canonical_ordinal(3), "3rd");
        assert_eq!(canonical_ordinal(4), "4th");
        assert_eq!(canonical_ordinal(11), "11th");
        assert_eq!(canonical_ordinal(21), "21st");
        assert_eq!(canonical_ordinal(32), "32nd");
        let UnitKind::Musical(value) = parse_unit("12th").unwrap() else {
            panic!("musical unit expected");
        };
        assert_eq!(value, Rational::new(1, 3).unwrap());
        for (general, canonical) in [("32th", "32nd"), ("2th", "2nd"), ("21th", "21st")] {
            let UnitKind::Musical(general_value) = parse_unit(general).unwrap() else {
                panic!("musical unit expected");
            };
            let UnitKind::Musical(canonical_value) = parse_unit(canonical).unwrap() else {
                panic!("musical unit expected");
            };
            assert_eq!(
                general_value, canonical_value,
                "{general} accepts as {canonical}"
            );
        }
        let wrong = parse_unit("32nds").unwrap_err().to_string();
        assert!(wrong.contains("32nd"), "{wrong}");
        assert_eq!(
            Rational::parse_decimal("1.25")
                .unwrap()
                .to_exact_decimal()
                .unwrap()
                .to_plain_string(),
            "1.25"
        );
        assert_eq!(
            Rational::new(16, 3).unwrap().to_exact_decimal(),
            None,
            "a third is not a terminating decimal"
        );
    }

    #[test]
    fn decimal_arithmetic_keeps_scale_exact() {
        let seconds = ExactDecimal::parse_decimal("1.5").unwrap();
        let millis = ExactDecimal::new(250, 3).unwrap();
        let total = seconds.checked_add(millis).unwrap();
        assert_eq!(total.to_plain_string(), "1.75");
    }

    #[test]
    fn bounded_float_approximation_and_self_suggestion_guard() {
        assert_eq!(
            Rational::from_f64_bounded(487.0 / 997.0, 1_000_000),
            Some(Rational::new(487, 997).unwrap())
        );
        assert_eq!(
            Rational::from_f64_bounded(123.0 / 480.0, 1_000_000),
            Some(Rational::new(41, 160).unwrap())
        );
        assert_eq!(
            Rational::from_f64_bounded(0.123456789, 1_000_000),
            Some(Rational::new(10, 81).unwrap())
        );
        assert_eq!(
            Rational::from_f64_bounded(1e-20, 1_000_000),
            Some(Rational::zero())
        );
        assert_eq!(Rational::from_f64_bounded(f64::NAN, 1_000_000), None);
        assert_eq!(Rational::from_f64_bounded(f64::INFINITY, 1_000_000), None);
        let error = parse_unit("Hz").unwrap_err().to_string();
        assert_eq!(error, "unknown unit `Hz`");
        assert!(Rational::new(1, 3).unwrap() < Rational::new(2, 5).unwrap());
        let most_negative = Rational::new(i128::MIN, 1).unwrap();
        assert!(most_negative < Rational::zero());
        assert_eq!(
            Rational::new(i128::MIN, 2).unwrap().numerator(),
            i128::MIN / 2
        );
    }
}

#[test]
fn authored_seconds_json_preserves_wide_mantissas() {
    use crate::authored::Value;
    use serde_json::{from_str, json, to_value};

    let narrow = Value::Seconds(ExactDecimal::new(123, 18).unwrap());
    assert_eq!(
        to_value(&narrow).unwrap(),
        json!({"Seconds": {"mantissa": 123, "scale": 18}})
    );
    let mantissa = 111_234_567_890_123_456_789i128;
    let wide = Value::Seconds(ExactDecimal::new(mantissa, 18).unwrap());
    let serialized = to_value(&wide).unwrap();
    assert_eq!(
        serialized,
        json!({"Seconds": {"exact_mantissa": mantissa.to_string(), "scale": 18}})
    );
    assert_eq!(serde_json::from_value::<Value>(serialized).unwrap(), wide);
    assert_eq!(
        from_str::<Value>(&format!(
            r#"{{"Seconds":{{"mantissa":{mantissa},"scale":18}}}}"#
        ))
        .unwrap(),
        wide
    );
    for invalid in [
        r#"{"Seconds":{"exact_mantissa":"1.0","scale":18}}"#,
        r#"{"Seconds":{"exact_mantissa":"1","mantissa":1,"scale":18}}"#,
        r#"{"Seconds":{"exact_mantissa":"1","mantissa":null,"scale":18}}"#,
        r#"{"Seconds":{"exact_mantissa":"1","scale":19}}"#,
        r#"{"Seconds":{"scale":18}}"#,
    ] {
        assert!(from_str::<Value>(invalid).is_err(), "{invalid}");
    }
}

#[test]
fn checked_exact_json_components() {
    use serde_json::from_str;
    assert_eq!(
        from_str::<Rational>(r#"{"num":2,"den":4}"#).unwrap(),
        Rational::new(1, 2).unwrap()
    );
    for den in [0, -1, i128::MIN] {
        assert!(from_str::<Rational>(&format!(r#"{{"num":1,"den":{den}}}"#)).is_err());
    }
    let min = i128::MIN;
    assert!(from_str::<Rational>(&format!(r#"{{"num":{min},"den":1}}"#)).is_err());
    assert!(from_str::<ExactDecimal>(&format!(r#"{{"mantissa":{min},"scale":1}}"#)).is_err());
    assert!(from_str::<ExactDecimal>(r#"{"mantissa":1,"scale":4294967295}"#).is_err());
    assert_eq!(
        from_str::<ExactDecimal>(r#"{"mantissa":10,"scale":2}"#).unwrap(),
        ExactDecimal::new(1, 1).unwrap()
    );
}
