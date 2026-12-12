//! Exact sums can exceed the bounds on a single input term. Keep only these
//! expressions, keyed by grammar and exact value so edits cannot reuse stale text.
use super::*;
use crate::{
    position::{self, PositionContext},
    units::{MAX_COEFFICIENT, MAX_PARSE_DENOMINATOR},
};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
enum Domain {
    Event,
    Musical,
    Elapsed,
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
    fn wide(q: Rational) -> bool {
        q.numerator() > MAX_COEFFICIENT || q.denominator() > MAX_PARSE_DENOMINATOR
    }
    fn remember(&mut self, domain: Domain, q: Rational, token: &str) {
        self.0
            .entry((domain, q))
            .or_insert_with(|| token.to_owned());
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
