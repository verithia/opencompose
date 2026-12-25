//! Resolve note selection while preparing the bank, with shared velocity runs
//! for adjacent keys whose zones do not change.

use std::collections::BTreeSet;

use super::font::{Error, Zone};
use super::voice::MAX_VOICES;

pub(super) const INDEX_BYTES: usize = 64 * 1024 * 1024;
const KEYS: usize = 128;

#[derive(Debug)]
pub(super) struct NoteIndex {
    key_group: [u8; KEYS],
    groups: Box<[Box<[VelocityRun]>]>,
}

#[derive(Debug)]
pub(super) struct VelocityRun {
    first: u8,
    last: u8,
    pub(super) zones: Box<[usize]>,
    /// True if this layer alone fills the voice pool and drops earlier zones.
    pub(super) overflow: bool,
}

impl VelocityRun {
    pub(super) fn centre(&self) -> u8 {
        ((u16::from(self.first) + u16::from(self.last)) / 2) as u8
    }
}

impl NoteIndex {
    pub(super) fn prepare(zones: &[Zone], remaining: &mut usize) -> Result<Self, Error> {
        charge(remaining, size_of::<Self>())?;
        let mut boundaries = 1_u128;
        for zone in zones.iter().filter(|zone| zone.key_low < 128) {
            boundaries |= 1 << zone.key_low;
            if zone.key_high < 127 {
                boundaries |= 1 << (zone.key_high + 1);
            }
        }
        let mut key_group = [0; KEYS];
        let mut groups = Vec::new();
        for (key, group) in key_group.iter_mut().enumerate() {
            if boundaries & (1 << key) != 0 {
                charge(remaining, size_of::<Box<[VelocityRun]>>())?;
                groups.push(Self::velocity_runs(zones, key as u8, remaining)?);
            }
            *group = (groups.len() - 1) as u8;
        }
        Ok(Self {
            key_group,
            groups: groups.into_boxed_slice(),
        })
    }

    fn velocity_runs(
        zones: &[Zone],
        key: u8,
        remaining: &mut usize,
    ) -> Result<Box<[VelocityRun]>, Error> {
        let mut starts: [Vec<usize>; KEYS] = std::array::from_fn(|_| Vec::new());
        let mut ends: [Vec<usize>; KEYS] = std::array::from_fn(|_| Vec::new());
        for (index, zone) in zones.iter().enumerate() {
            if !(zone.key_low..=zone.key_high).contains(&key)
                || zone.vel_high == 0
                || zone.vel_low >= 128
            {
                continue;
            }
            starts[usize::from(zone.vel_low.max(1))].push(index);
            if zone.vel_high < 127 {
                ends[usize::from(zone.vel_high + 1)].push(index);
            }
        }
        let mut active = BTreeSet::new();
        let mut runs = Vec::new();
        let mut first = 1;
        for velocity in 1..KEYS {
            if starts[velocity].is_empty() && ends[velocity].is_empty() {
                continue;
            }
            push_run(&mut runs, first, velocity as u8 - 1, &active, remaining)?;
            for index in &ends[velocity] {
                active.remove(index);
            }
            active.extend(starts[velocity].iter().copied());
            first = velocity as u8;
        }
        push_run(&mut runs, first, 127, &active, remaining)?;
        Ok(runs.into_boxed_slice())
    }

    pub(super) fn runs(&self, key: u8) -> &[VelocityRun] {
        &self.groups[usize::from(self.key_group[usize::from(key)])]
    }

    pub(super) fn matching(runs: &[VelocityRun], velocity: u8) -> &[usize] {
        let index = runs.partition_point(|run| run.last < velocity);
        runs.get(index)
            .filter(|run| run.first <= velocity)
            .map_or(&[], |run| run.zones.as_ref())
    }
}

fn push_run(
    runs: &mut Vec<VelocityRun>,
    first: u8,
    last: u8,
    active: &BTreeSet<usize>,
    remaining: &mut usize,
) -> Result<(), Error> {
    if active.is_empty() {
        return Ok(());
    }
    let kept = active.len().min(MAX_VOICES);
    charge(
        remaining,
        size_of::<VelocityRun>() + kept * size_of::<usize>(),
    )?;
    // A denser hard onset replaces its earliest voices with the later zones.
    let mut zones: Vec<_> = active.iter().rev().take(kept).copied().collect();
    zones.reverse();
    runs.push(VelocityRun {
        first,
        last,
        zones: zones.into_boxed_slice(),
        overflow: active.len() > MAX_VOICES,
    });
    Ok(())
}

fn charge(remaining: &mut usize, bytes: usize) -> Result<(), Error> {
    *remaining = remaining
        .checked_sub(bytes)
        .ok_or(Error::NoteIndexLimit { limit: INDEX_BYTES })?;
    Ok(())
}
