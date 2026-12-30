use super::{Address, Issue, MatchMode, PlacementId, Root, Selector, TimeRestriction};

use oc_dsl::authored::lowering::contributions::{OutputTap, TapPoint};
use std::num::NonZeroUsize;

const MAX_SELECTOR_BYTES: usize = 4096;

/// An isolated pass becomes a placement. Instrument names survive copying,
/// while numeric instrument identities and the old pass number do not.
#[derive(Default)]
pub(crate) struct PlacementReadback {
    instrument: Option<String>,
    time: Option<TimeRestriction>,
}

impl PlacementReadback {
    pub(crate) fn bind(self, id: PlacementId) -> Option<String> {
        let mut selector = format!("placement({})", id.0);
        if let Some(name) = self.instrument {
            let quoted = serde_json::to_string(&name).ok()?;
            selector.push_str(&format!(".instrument({quoted})"));
        }
        match self.time {
            Some(TimeRestriction::Range { start, end, mode }) => {
                let suffix = if mode == MatchMode::Overlap {
                    ",overlap"
                } else {
                    ""
                };
                selector.push_str(&format!(".range({start},{end}{suffix})"));
            }
            Some(TimeRestriction::Section(name)) => {
                let quoted = serde_json::to_string(&name).ok()?;
                selector.push_str(&format!(".section({quoted})"));
            }
            None => {}
        }
        (selector.len() <= MAX_SELECTOR_BYTES).then_some(selector)
    }
}

impl Selector {
    pub(crate) fn into_placement_readback(self, instrument: Option<&str>) -> PlacementReadback {
        PlacementReadback {
            instrument: instrument.map(str::to_owned),
            time: self.time,
        }
    }

    pub(crate) fn is_full_mix(&self) -> bool {
        matches!(self.root, Root::Project)
    }

    pub(crate) fn is_complete_stage(&self) -> bool {
        self.pass.is_none()
            && self.time.is_none()
            && matches!(self.root, Root::Bus(_) | Root::Placement(_))
    }

    pub(crate) fn project_range_bounds(self) -> Option<(String, String)> {
        match (self.root, self.time) {
            (Root::Project, Some(TimeRestriction::Range { start, end, .. })) => Some((start, end)),
            _ => None,
        }
    }

    pub(crate) fn parse(input: &str) -> Result<Self, Issue> {
        let (selector, tap) = Self::parse_signal(input)?;
        if tap.is_some() {
            return Err(syntax("A signal tap cannot select an editable object."));
        }
        Ok(selector)
    }

    pub(crate) fn parse_signal(input: &str) -> Result<(Self, Option<OutputTap>), Issue> {
        let mut port = None;
        let mut tap = None;
        if input.len() > MAX_SELECTOR_BYTES {
            return Err(super::limit());
        }
        let mut steps = Steps(input.trim());
        let (name, args) = steps
            .next()?
            .ok_or_else(|| syntax("Expected a selector root."))?;
        let root = match (name, args.as_deref()) {
            ("project", None) => Root::Project,
            ("header", None) => Root::Header,
            ("marker" | "section", Some([arg])) => {
                let Address::Name(value) = address(arg)? else {
                    return Err(syntax(
                        "Markers and sections require a name. Quote numeric names.",
                    ));
                };
                if name == "marker" {
                    Root::Marker(value)
                } else {
                    Root::Section(value)
                }
            }
            ("preset", Some([arg])) => Root::Preset(address(arg)?),
            ("bus", Some([arg])) => Root::Bus(address(arg)?),
            ("clip", Some([arg])) => Root::Clip(address(arg)?),
            ("track", Some([arg])) => Root::Track(address(arg)?),
            ("placement", Some([arg])) => Root::Placement(address(arg)?),
            _ => {
                return Err(syntax(
                    "Expected project, header, section(name), marker(name), clip(name or ID), track(name or ID), preset(name or ID), bus(name or ID), or placement(name or ID).",
                ));
            }
        };
        let mut selector = Selector {
            root,
            pass: None,
            instrument: None,
            time: None,
        };
        while let Some((name, args)) = steps.next()? {
            if matches!(
                selector.root,
                Root::Header | Root::Marker(_) | Root::Section(_)
            ) {
                return Err(syntax(
                    "Form declarations take no steps. Use project.section(name) for the musical interval.",
                ));
            }
            let args = args
                .as_deref()
                .ok_or_else(|| syntax("Expected arguments after the selector step."))?;
            if selector.time.is_some() {
                return Err(syntax(
                    "A range or section must be the final selector step.",
                ));
            }
            if tap.is_some() && !matches!(name, "range" | "section") {
                return Err(syntax("Only a range or section can follow a signal tap."));
            }
            if port.is_some() && tap.is_none() && name != "tap" {
                return Err(syntax("Follow out(...) with a signal tap."));
            }
            match (name, args) {
                ("out", [arg])
                    if matches!(selector.root, Root::Placement(_))
                        && selector.instrument.is_some() =>
                {
                    port = Some(
                        oc_dsl::address::OutputSelector::parse_argument(arg)
                            .map_err(|_| syntax("Choose main, out2 or a unique output name."))?,
                    );
                }
                ("tap", [arg])
                    if matches!(
                        selector.root,
                        Root::Placement(_) | Root::Track(_) | Root::Bus(_)
                    ) =>
                {
                    let point = match *arg {
                        "source" => TapPoint::Source,
                        "post_fx" => TapPoint::PostFx,
                        token => TapPoint::AfterInsert(
                            token
                                .strip_prefix("fx")
                                .and_then(numeric)
                                .and_then(|value| usize::try_from(value).ok())
                                .and_then(NonZeroUsize::new)
                                .ok_or_else(|| {
                                    syntax("Choose tap(source), tap(fx1) or tap(post_fx).")
                                })?,
                        ),
                    };
                    tap = Some(OutputTap {
                        point,
                        port: port.take(),
                    });
                }
                ("pass", [arg])
                    if matches!(selector.root, Root::Placement(_))
                        && selector.pass.is_none()
                        && selector.instrument.is_none() =>
                {
                    let value = numeric(arg)
                        .and_then(|id| u32::try_from(id).ok())
                        .filter(|id| *id > 0)
                        .ok_or_else(|| syntax("A pass must be a positive, one-based integer."))?;
                    selector.pass = Some(value);
                }
                ("instrument", [arg])
                    if matches!(selector.root, Root::Clip(_) | Root::Placement(_))
                        && selector.instrument.is_none() =>
                {
                    selector.instrument = Some(address(arg)?);
                }
                ("instrument", [_]) if matches!(selector.root, Root::Track(_)) => {
                    return Err(syntax(
                        "Select the instrument on clip(id) or placement(id). Use track(name).range(start,end) for the whole track.",
                    ));
                }
                ("range", [start, end] | [start, end, _]) => {
                    let mode = match args.get(2).copied() {
                        None | Some("onset") => MatchMode::Onset,
                        Some("overlap") => MatchMode::Overlap,
                        _ => return Err(syntax("Range matching mode must be onset or overlap.")),
                    };
                    selector.time = Some(TimeRestriction::Range {
                        start: (*start).to_owned(),
                        end: (*end).to_owned(),
                        mode,
                    });
                }
                ("section", [arg]) if !matches!(selector.root, Root::Clip(_)) => {
                    let Address::Name(name) = address(arg)? else {
                        return Err(syntax("A section is identified by its name."));
                    };
                    selector.time = Some(TimeRestriction::Section(name));
                }
                _ => {
                    return Err(syntax(
                        "This selector step or its arguments are invalid for the target.",
                    ));
                }
            }
        }
        if port.is_some() && tap.is_none() {
            return Err(syntax("Follow out(...) with a signal tap."));
        }
        Ok((selector, tap))
    }
}

type Step<'a> = (&'a str, Option<Vec<&'a str>>);
struct Steps<'a>(&'a str);

impl<'a> Steps<'a> {
    fn next(&mut self) -> Result<Option<Step<'a>>, Issue> {
        if self.0.is_empty() {
            return Ok(None);
        }
        let len = self.0.bytes().take_while(u8::is_ascii_lowercase).count();
        if len == 0 {
            return Err(syntax("Expected a selector step."));
        }
        let (name, rest) = self.0.split_at(len);
        self.0 = rest.trim_start();
        let args = if let Some(args) = self.0.strip_prefix('(') {
            let (args, rest) = arguments(args)?;
            self.0 = rest.trim_start();
            Some(args)
        } else {
            None
        };
        if !self.0.is_empty() {
            self.0 = self
                .0
                .strip_prefix('.')
                .map(str::trim_start)
                .filter(|tail| !tail.is_empty())
                .ok_or_else(|| syntax("Expected a period followed by a selector step."))?;
        }
        Ok(Some((name, args)))
    }
}

fn arguments(input: &str) -> Result<(Vec<&str>, &str), Issue> {
    let mut args = Vec::with_capacity(3);
    let mut start = 0;
    let mut quoted = false;
    let mut escaped = false;
    for (index, ch) in input.char_indices() {
        if quoted {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                quoted = false;
            }
            continue;
        }
        match ch {
            '"' => quoted = true,
            '(' => return Err(syntax("Nested selector arguments are invalid.")),
            ',' | ')' => {
                let arg = input[start..index].trim();
                if arg.is_empty() || args.len() == 3 {
                    return Err(syntax("Invalid selector arguments."));
                }
                args.push(arg);
                if ch == ')' {
                    return Ok((args, &input[index + 1..]));
                }
                start = index + 1;
            }
            _ => {}
        }
    }
    Err(syntax("Unclosed selector arguments."))
}

fn numeric(value: &str) -> Option<u64> {
    value
        .bytes()
        .all(|byte| byte.is_ascii_digit())
        .then(|| value.parse().ok())
        .flatten()
}

fn address(value: &str) -> Result<Address, Issue> {
    if value.starts_with('"') {
        let name: String = serde_json::from_str(value)
            .map_err(|_| syntax("Use JSON string escaping in a quoted selector name."))?;
        if name.is_empty() || name.chars().any(char::is_control) {
            return Err(syntax("Expected a nonempty selector name."));
        }
        return Ok(Address::Name(name));
    }
    if value.bytes().all(|byte| byte.is_ascii_digit()) {
        return numeric(value)
            .filter(|id| *id > 0)
            .map(Address::Id)
            .ok_or_else(|| syntax("Expected a positive numeric identity."));
    }
    let mut bytes = value.bytes();
    if bytes
        .next()
        .is_some_and(|byte| byte.is_ascii_alphabetic() || byte == b'_')
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    {
        return Ok(Address::Name(value.to_owned()));
    }
    Err(syntax(
        "Quote selector names that contain spaces or punctuation.",
    ))
}

fn syntax(message: &'static str) -> Issue {
    Issue::refusal("clip.selector_syntax", message)
}
