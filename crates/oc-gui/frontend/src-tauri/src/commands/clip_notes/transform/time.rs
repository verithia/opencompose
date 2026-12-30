//! Checked clip-relative transforms. Unlike the roll's individual drag targets,
//! these operate on whole written events, without rounding musical times to pixels.
use super::*;
use oc_dsl::units::UnitError;

fn precision(_: UnitError) -> Issue {
    Issue::refusal(
        "clip.position",
        "The result exceeds the supported time precision.",
    )
}

fn musical(text: &str) -> Result<Rational, Issue> {
    position(text)?
        .exact()
        .filter(|value| !value.anchored && !value.has_time && !value.musical.is_negative())
        .map(|value| value.musical)
        .ok_or_else(|| {
            Issue::refusal(
                "clip.position",
                "Use a nonnegative clip-local musical distance, such as 1/4q.",
            )
        })
}

/// Round to nearest with half ties toward the later beat, even for negative offsets.
pub(super) fn nearest(value: Rational) -> i128 {
    let (n, d) = (value.numerator(), value.denominator());
    n.div_euclid(d) + i128::from(n.rem_euclid(d) >= d - d / 2)
}

impl StagedEvent<'_> {
    fn written_gate(&self) -> Result<Rational, Issue> {
        self.edit
            .replacement
            .as_deref()
            .unwrap_or(self.original)
            .duration()
            .ok_or_else(target)
    }

    fn gate(&self) -> Result<Rational, Issue> {
        self.edit.duration.map_or_else(|| self.written_gate(), Ok)
    }

    fn set_gate(&mut self, duration: Rational) -> Result<(), Issue> {
        if !duration.is_positive() {
            return Err(Issue::refusal(
                "clip.duration",
                "The resulting gate must be positive. Reduce the gap.",
            ));
        }
        self.edit.duration = (duration != self.written_gate()?).then_some(duration);
        Ok(())
    }

    fn move_to(&mut self, onset: Rational) -> Result<(), Issue> {
        if onset.is_negative() {
            return Err(Issue::refusal(
                "clip.position",
                "A transformed note starts before the clip.",
            ));
        }
        self.onset = onset;
        Ok(())
    }
}

fn sounding<'a, 'b>(
    events: &'a mut [StagedEvent<'b>],
) -> impl Iterator<Item = &'a mut StagedEvent<'b>> {
    events.iter_mut().filter(|e| e.performance().is_some())
}

pub(super) fn quantize(
    events: &mut [StagedEvent<'_>],
    grid: &str,
    strength: u8,
) -> Result<(), Issue> {
    let grid = gate(grid)?;
    if strength > 100 {
        return Err(Issue::refusal(
            "clip.strength",
            "Use a strength from 0 to 100 percent.",
        ));
    }
    if strength == 0 {
        return Ok(());
    }
    let mix = Rational::new(i128::from(strength), 100).map_err(precision)?;
    for event in sounding(events) {
        let step = nearest(event.onset.checked_div(grid).map_err(precision)?);
        let delta = grid
            .checked_mul(Rational::from_i128(step))
            .and_then(|t| t.checked_sub(event.onset))
            .and_then(|t| t.checked_mul(mix))
            .map_err(precision)?;
        event.move_to(event.onset.checked_add(delta).map_err(precision)?)?;
    }
    Ok(())
}

pub(super) fn shift(events: &mut [StagedEvent<'_>], amount: &str) -> Result<(), Issue> {
    let offset = if let Some(magnitude) = amount.strip_prefix('-') {
        musical(magnitude)?.checked_neg().map_err(precision)?
    } else {
        musical(amount.strip_prefix('+').unwrap_or(amount))?
    };
    for event in sounding(events) {
        event.move_to(event.onset.checked_add(offset).map_err(precision)?)?;
    }
    Ok(())
}

pub(super) fn legato(events: &mut [StagedEvent<'_>], gap: &str) -> Result<(), Issue> {
    let gap = musical(gap)?;
    // Sort references only. Preserve written order and leave the final group untouched.
    let mut notes = sounding(events).collect::<Vec<_>>();
    notes.sort_unstable_by_key(|event| event.onset);
    let mut next = None;
    let mut previous = None;
    for note in notes.into_iter().rev() {
        if previous != Some(note.onset) {
            next = previous;
            previous = Some(note.onset);
        }
        if let Some(end) = next {
            let duration = end
                .checked_sub(note.onset)
                .and_then(|d| d.checked_sub(gap))
                .map_err(precision)?;
            note.set_gate(duration)?;
        }
    }
    Ok(())
}

pub(super) fn stretch(
    events: &mut [StagedEvent<'_>],
    anchor: &str,
    from: &str,
    to: &str,
) -> Result<(), Issue> {
    let anchor = musical(anchor)?;
    let factor = gate(to)?.checked_div(gate(from)?).map_err(precision)?;
    for note in sounding(events) {
        let onset = note
            .onset
            .checked_sub(anchor)
            .and_then(|t| t.checked_mul(factor))
            .and_then(|t| anchor.checked_add(t))
            .map_err(precision)?;
        note.move_to(onset)?;
        note.set_gate(note.gate()?.checked_mul(factor).map_err(precision)?)?;
    }
    Ok(())
}

pub(super) fn reverse(events: &mut [StagedEvent<'_>], start: &str, end: &str) -> Result<(), Issue> {
    let (start, end) = (musical(start)?, musical(end)?);
    if end <= start {
        return Err(Issue::refusal(
            "clip.position",
            "Supply a nonempty span for reversal.",
        ));
    }
    for note in sounding(events) {
        let release = note.onset.checked_add(note.gate()?).map_err(precision)?;
        if note.onset < start || release > end {
            return Err(Issue::refusal(
                "clip.scope",
                "The reversal span must contain each selected note including its release.",
            ));
        }
        note.move_to(
            end.checked_sub(release)
                .and_then(|t| start.checked_add(t))
                .map_err(precision)?,
        )?;
    }
    Ok(())
}

// Mulberry32 as in ClipRoll. Two draws per written event keep chords together.
// The signed fraction stays exact, including at a rounding tie.
struct Variation(u32);
impl Variation {
    fn draw(&mut self) -> Result<Rational, Issue> {
        self.0 = self.0.wrapping_add(0x6d2b_79f5);
        let t = (self.0 ^ (self.0 >> 15)).wrapping_mul(1 | self.0);
        let t = t.wrapping_add((t ^ (t >> 7)).wrapping_mul(61 | t)) ^ t;
        Rational::new(i128::from(t ^ (t >> 14)) - (1 << 31), 1 << 31).map_err(precision)
    }
}

pub(super) fn humanize(
    events: &mut [StagedEvent<'_>],
    seed: u32,
    timing: &str,
    velocity: u8,
    clamp: bool,
    default_velocity: u8,
) -> Result<(), Issue> {
    let timing = musical(timing)?;
    if !midi::is_seven_bit(velocity) {
        return Err(Issue::refusal(
            "clip.velocity",
            "Velocity deviation must be in 0–127.",
        ));
    }
    let mut random = Variation(seed);
    let ticks = Rational::from_i128(480);
    for event in sounding(events) {
        // Quantize only the variation. An off-grid original must survive zero jitter.
        let delta = random
            .draw()?
            .checked_mul(timing)
            .and_then(|t| t.checked_mul(ticks))
            .map_err(precision)?;
        let onset = Rational::from_i128(nearest(delta))
            .checked_div(ticks)
            .and_then(|t| event.onset.checked_add(t))
            .map_err(precision)?;
        if onset.is_negative() && clamp {
            event.clamped = true;
            event.move_to(Rational::zero())?
        } else {
            event.move_to(onset)?
        }
        let (_, current) = event.velocities(default_velocity).ok_or_else(target)?;
        let next = i128::from(current)
            + nearest(
                random
                    .draw()?
                    .checked_mul(Rational::from_i128(i128::from(velocity)))
                    .map_err(precision)?,
            );
        let bounded = next.clamp(1, i128::from(midi::SEVEN_BIT_MAX));
        if bounded != next && !clamp {
            return Err(Issue::refusal(
                "clip.velocity",
                "The variation would exceed 1–127. Reduce the spread or enable clamping.",
            ));
        }
        event.clamped |= bounded != next;
        if bounded != i128::from(current) {
            event.set_velocity(Some(bounded as u8));
        }
    }
    Ok(())
}
