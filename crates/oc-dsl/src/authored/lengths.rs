//! Exact sums can exceed the bounds on a single input term. Keep only these
//! expressions, keyed by grammar and exact value so edits cannot reuse stale text.
use super::*;
use crate::{
    position::{self, PositionContext},
    units::{MAX_COEFFICIENT, MAX_PARSE_DENOMINATOR},
};
use std::collections::{BTreeMap, btree_map::Entry};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
enum Domain {
    Event,
    Musical,
    Elapsed,
}

// Input is a parsed ASCII length. Trim integer padding, preserving fractional
// leading zeroes and the distinction between a decimal point and unit dots.
fn compact_digits(token: &str) -> String {
    let mut text = String::new();
    let bytes = token.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if !bytes[i].is_ascii_digit() {
            text.push(char::from(bytes[i]));
            i += 1;
            continue;
        }
        let start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        let digits = &token[start..i];
        let decimal = start >= 2 && bytes[start - 1] == b'.' && bytes[start - 2].is_ascii_digit();
        let trimmed = if decimal {
            digits.trim_end_matches('0')
        } else {
            digits.trim_start_matches('0')
        };
        text.push_str(if trimmed.is_empty() { "0" } else { trimmed });
    }
    text
}

impl Domain {
    fn compact(self, q: Rational, token: &str) -> String {
        let reduced = compact_digits(token);
        // Parameters recognize elapsed values by their unit suffix. Rewrite
        // each divided unit in a parsed sum before comparing spellings, so
        // an offset or a snapshot cannot supply a shorter, ambiguous token.
        if self == Self::Elapsed && reduced.contains("s/") {
            let mut result = String::new();
            for part in reduced.split_inclusive(['+', '-']) {
                let term = part.trim_end_matches(['+', '-']);
                if let Some((unit @ ("s" | "ms"), divisor)) = term.split_once('/') {
                    result.push_str("1/");
                    result.push_str(divisor);
                    result.push_str(unit);
                } else {
                    result.push_str(term);
                }
                result.push_str(&part[term.len()..]);
            }
            return result;
        }
        // Unlike additive positions a tie can contain arbitrarily many
        // atoms. A single qN:M tuplet encodes the same reduced M/N ratio
        // in at most two i128 digit runs, even for a very long tie.
        const RATIO_WIDTH: usize = 2 * (i128::MAX.ilog10() as usize + 1) + 2;
        if self == Self::Event && reduced.len() > RATIO_WIDTH {
            return format!("q{}:{}", q.denominator(), q.numerator());
        }
        reduced
    }
}

#[derive(Default, Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "Vec<(Domain, String)>", into = "Vec<(Domain, String)>")]
pub struct LengthSpellings(BTreeMap<(Domain, Rational), String>);

type Wire = Vec<(Domain, String)>;

impl From<LengthSpellings> for Wire {
    fn from(table: LengthSpellings) -> Self {
        table
            .0
            .into_iter()
            .map(|((kind, _), token)| (kind, token))
            .collect()
    }
}
impl TryFrom<Wire> for LengthSpellings {
    type Error = &'static str;
    fn try_from(rows: Wire) -> Result<Self, Self::Error> {
        let mut table = Self::default();
        for (domain, text) in rows {
            let bad = "invalid length spelling";
            let before = table.0.len();
            match domain {
                Domain::Event => {
                    let length = position::parse_event_duration(&text).map_err(|_| bad)?;
                    table.remember_event(length.quarters, &text);
                }
                Domain::Musical | Domain::Elapsed => {
                    let p = position::parse_position(&text, PositionContext::Clip, None)
                        .map_err(|_| bad)?;
                    let exact = p.exact().ok_or(bad)?;
                    match domain {
                        Domain::Musical if !exact.has_time => {
                            table.remember_musical(exact.musical, &text)
                        }
                        Domain::Elapsed if !exact.has_musical => {
                            table.remember_seconds(exact.time, &text)
                        }
                        _ => return Err(bad),
                    }
                }
            }
            if before == table.0.len() {
                return Err(bad);
            }
        }
        Ok(table)
    }
}

impl LengthSpellings {
    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    pub(super) fn supports_musical(&self, q: Rational) -> bool {
        !Self::wide(q) || self.0.contains_key(&(Domain::Musical, q))
    }
    pub(super) fn supports_event(&self, q: Rational) -> bool {
        !Self::wide(q) || self.0.contains_key(&(Domain::Event, q))
    }
    pub(super) fn supports_seconds(&self, t: ExactDecimal) -> bool {
        let Ok(q) = t.to_rational().and_then(|q| q.abs()) else {
            return false;
        };
        (q <= Rational::from_i128(MAX_COEFFICIENT) && q.denominator() <= MAX_PARSE_DENOMINATOR)
            || self.0.contains_key(&(Domain::Elapsed, q))
    }
    /// A plain decimal time value can be written without a position sum.
    pub(super) fn supports_exact_seconds(t: ExactDecimal) -> bool {
        t.to_rational()
            .and_then(Rational::abs)
            .is_ok_and(|q| q <= Rational::from_i128(MAX_COEFFICIENT))
    }
    pub(super) fn wide(q: Rational) -> bool {
        q.numerator() > MAX_COEFFICIENT || q.denominator() > MAX_PARSE_DENOMINATOR
    }
    fn remember(&mut self, domain: Domain, q: Rational, token: &str) {
        let candidate = domain.compact(q, token);
        match self.0.entry((domain, q)) {
            Entry::Vacant(entry) => {
                entry.insert(candidate);
            }
            Entry::Occupied(mut entry) => {
                let current = entry.get();
                if (candidate.len(), &candidate) < (current.len(), current) {
                    entry.insert(candidate);
                }
            }
        }
    }
    pub(super) fn merge(&mut self, other: &Self) {
        for (&(domain, q), candidate) in &other.0 {
            match self.0.entry((domain, q)) {
                Entry::Vacant(entry) => {
                    entry.insert(candidate.clone());
                }
                Entry::Occupied(mut entry) => {
                    let current = entry.get();
                    if (candidate.len(), candidate) < (current.len(), current) {
                        entry.insert(candidate.clone());
                    }
                }
            }
        }
    }
    pub(super) fn remember_event(&mut self, q: Rational, token: &str) {
        if Self::wide(q) {
            self.remember(Domain::Event, q, token);
        }
    }
    pub(super) fn remember_musical(&mut self, q: Rational, token: &str) {
        if Self::wide(q) {
            self.remember(Domain::Musical, q, token);
        }
    }
    pub(super) fn remember_seconds(&mut self, t: ExactDecimal, token: &str) {
        if let Ok(q) = t.to_rational()
            && (q > Rational::from_i128(MAX_COEFFICIENT) || q.denominator() > MAX_PARSE_DENOMINATOR)
        {
            // A sign in a signed-time field applies to the entire magnitude.
            // Rotate negative leading terms behind the first positive term,
            // keeping the same bounded sum in both source and clip grammars.
            let token = token.strip_prefix('+').unwrap_or(token);
            if token.starts_with('-') {
                if let Some((negative, positive)) = token.split_once('+') {
                    self.remember(Domain::Elapsed, q, &format!("{positive}{negative}"));
                }
            } else {
                self.remember(Domain::Elapsed, q, token);
            }
        }
    }
    pub(super) fn event(&self, q: Rational) -> String {
        self.0
            .get(&(Domain::Event, q))
            .cloned()
            .unwrap_or_else(|| format!("{q}q"))
    }
    pub(super) fn musical(&self, q: Rational) -> String {
        self.0
            .get(&(Domain::Musical, q))
            .cloned()
            .unwrap_or_else(|| format!("{q}q"))
    }
    pub(super) fn seconds(&self, t: ExactDecimal) -> String {
        if let Ok(q) = t.to_rational()
            && let Some(token) = self.0.get(&(Domain::Elapsed, q))
        {
            return token.clone();
        }
        format!("{}s", t.to_plain_string())
    }

    pub(super) fn signed_seconds(&self, t: ExactDecimal) -> String {
        if t.is_negative() {
            return match t.checked_neg() {
                Ok(magnitude) => format!("-{}", self.seconds(magnitude)),
                Err(_) => format!("{}s", t.to_plain_string()),
            };
        }
        let magnitude = self.seconds(t);
        if magnitude.starts_with(|c: char| c.is_ascii_digit()) {
            magnitude
        } else {
            format!("+{magnitude}")
        }
    }
}
