//! Sparse point offsets evaluated from the preceding global LFO sample.

use super::*;

pub const LFO_POINT_BUSES: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LfoPointAxis {
    Time,
    X,
    Y,
    Bend,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LfoPointAssignment {
    pub lane: u8,
    pub point: u16,
    pub axis: LfoPointAxis,
}

#[derive(Clone, Copy, Default)]
struct PointRoute {
    compiled: u8,
    authored: u8,
    bus: u8,
}

pub(super) struct LfoPointModulation {
    routes: [PointRoute; MAX_MOD_ROUTES],
    count: usize,
    source_mask: u64,
    lanes: u16,
    slew: [f64; MAX_MOD_ROUTES],
    offsets: [f64; LFO_POINT_BUSES],
}

impl Default for LfoPointModulation {
    fn default() -> Self {
        Self {
            routes: [PointRoute::default(); MAX_MOD_ROUTES],
            count: 0,
            source_mask: 0,
            lanes: 0,
            slew: [0.0; MAX_MOD_ROUTES],
            offsets: [0.0; LFO_POINT_BUSES],
        }
    }
}

impl LfoPointModulation {
    pub(super) fn clear_routes(&mut self) {
        self.count = 0;
        self.source_mask = 0;
        self.lanes = 0;
    }

    pub(super) fn reset(&mut self) {
        self.slew.fill(0.0);
        self.offsets.fill(0.0);
    }

    pub(super) fn is_active(&self) -> bool {
        self.count != 0
    }

    pub(super) fn moves_lane(&self, lane: usize) -> bool {
        self.lanes & (1 << lane) != 0
    }

    pub(super) fn add_route(
        &mut self,
        compiled: usize,
        authored: usize,
        bus: u8,
        lane: u8,
        sources: u64,
    ) {
        self.routes[self.count] = PointRoute {
            compiled: compiled as u8,
            authored: authored as u8,
            bus,
        };
        self.count += 1;
        self.source_mask |= sources;
        self.lanes |= 1 << lane;
    }

    fn update(&mut self, routes: &[CompiledModRoute], sources: &[f64; MOD_SOURCE_TABLE.len()]) {
        self.offsets.fill(0.0);
        for row in &self.routes[..self.count] {
            let group = RouteGroup {
                first: row.authored,
                len: 1,
            };
            let offset = group.value(&routes[row.compiled as usize], sources, &mut self.slew);
            self.offsets[row.bus as usize] += offset;
        }
    }

    pub(super) fn shape(
        &self,
        assignments: &[Option<LfoPointAssignment>; LFO_POINT_BUSES],
        lane: usize,
    ) -> PointOffsets {
        let mut offsets = PointOffsets::default();
        for (assignment, offset) in assignments.iter().zip(self.offsets) {
            if let Some(target) = assignment
                && usize::from(target.lane) == lane
                && offset != 0.0
                && offset.is_finite()
            {
                offsets.rows[offsets.count] = (target.point as usize, target.axis, offset);
                offsets.count += 1;
            }
        }
        offsets
    }
}

pub(super) struct PointOffsets {
    rows: [(usize, LfoPointAxis, f64); LFO_POINT_BUSES],
    count: usize,
}

impl Default for PointOffsets {
    fn default() -> Self {
        Self {
            rows: [(0, LfoPointAxis::Time, 0.0); LFO_POINT_BUSES],
            count: 0,
        }
    }
}

impl PointOffsets {
    pub(super) fn is_active(&self) -> bool {
        self.count != 0
    }

    fn get(&self, point: usize, axis: LfoPointAxis) -> f64 {
        self.rows[..self.count]
            .iter()
            .filter_map(|&(p, a, value)| (p == point && a == axis).then_some(value))
            .sum()
    }

    pub(super) fn time(&self, shape: &LfoShape, point: usize) -> f64 {
        let x = f64::from(shape.x[point]);
        let offset = self.get(point, LfoPointAxis::Time);
        if offset == 0.0 {
            return x;
        }
        // Midpoints constrain adjacent moving knots to their own intervals.
        // Equal authored times can share a boundary without reversing order.
        let lower = point
            .checked_sub(1)
            .map_or(0.0, |p| (x + f64::from(shape.x[p])) * 0.5);
        let upper = if point + 1 < shape.points {
            (x + f64::from(shape.x[point + 1])) * 0.5
        } else {
            1.0
        };
        (x + offset).clamp(lower, upper)
    }

    pub(super) fn bend(&self, shape: &LfoShape, point: usize) -> f64 {
        (f64::from(shape.curve[point]) + self.get(point, LfoPointAxis::Bend)).clamp(0.0, 1.0)
    }

    pub(super) fn coordinate(&self, shape: &LfoShape, point: usize, axis: LfoPointAxis) -> f64 {
        (f64::from(shape.y[point]) + self.get(point, axis)).clamp(0.0, 1.0)
    }
}

impl OpenSynth {
    pub(super) fn update_lfo_point_modulation(&mut self) {
        if self.lfo_point_modulation.is_active() {
            let sources = self.global_modulation_sources(self.lfo_point_modulation.source_mask);
            self.lfo_point_modulation
                .update(&self.compiled_mod_routes, &sources);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn route(bus: u8, source: ModSource, amount: f64) -> ModRoute {
        ModRoute {
            source,
            destination: ModDestination::LfoPointBus(bus),
            amount,
            ..Default::default()
        }
    }

    fn assignment(point: u16, axis: LfoPointAxis) -> Option<LfoPointAssignment> {
        Some(LfoPointAssignment {
            lane: 0,
            point,
            axis,
        })
    }

    fn audible_patch() -> SynthPatch {
        SynthPatch {
            lfo_rate: 10.0,
            lfo_sync: false,
            lfo_retrigger: false,
            lfo_pitch_cents: 150.0,
            oscillator_a_waveform: Waveform::Sine,
            oscillator_a_level: 0.5,
            oscillator_b_level: 0.0,
            filter_wet: 0.0,
            mod_routes: Vec::new(),
            ..Default::default()
        }
    }

    fn render(patch: SynthPatch) -> Vec<[f32; 2]> {
        let mut synth = OpenSynth::new(patch);
        synth.note_on(0, 60, 96);
        (0..2_048).map(|_| synth.next_stereo(8_000)).collect()
    }

    #[test]
    fn lfo_point_modulation_curve_matches_pcm_from_edited_time_value_and_bend() {
        let mut patch = audible_patch();
        patch.lfo_shape = Arc::new(LfoShape::from_points(
            &[0.0, 0.5, 0.5, 1.0],
            &[0.2, 0.75, 0.1, 0.2],
            &[0.5; 4],
        ));
        let original = render(patch.clone());
        patch.lfo_point_assignments[1] = assignment(1, LfoPointAxis::Time);
        patch.lfo_point_assignments[4] = assignment(1, LfoPointAxis::Y);
        patch.lfo_point_assignments[9] = assignment(0, LfoPointAxis::Bend);
        patch.macros[0] = 0.5;
        patch.mod_routes = vec![
            route(1, ModSource::Constant, 0.5),
            ModRoute {
                auxiliary: Some(ModSource::Macro1),
                ..route(4, ModSource::Constant, -0.5)
            },
            route(9, ModSource::Constant, 0.25),
        ];
        let actual = render(patch.clone());
        patch.mod_routes.clear();
        patch.lfo_point_assignments.fill(None);
        // The adjacent duplicate knot keeps a vertical edge and ordering.
        patch.lfo_shape = Arc::new(LfoShape::from_points(
            &[0.0, 0.5, 0.5, 1.0],
            &[0.2, 0.5, 0.1, 0.2],
            &[0.75, 0.5, 0.5, 0.5],
        ));
        assert_eq!(actual, render(patch));
        assert_ne!(actual, original);
    }

    #[test]
    fn lfo_point_modulation_path_reads_previous_coordinates_and_allocates_nothing() {
        let mut patch = audible_patch();
        patch.lfo_rate = 0.0;
        patch.lfo_shape_type = LfoShapeType::Path;
        patch.lfo_shape = Arc::new(LfoShape::from_points(&[0.0, 1.0], &[0.25, 0.5], &[]));
        patch.lfo_path_y[0] = Some(Arc::new(LfoShape::from_points(
            &[0.0, 1.0],
            &[0.5, 0.5],
            &[],
        )));
        patch.lfo_point_assignments[2] = assignment(0, LfoPointAxis::X);
        patch.lfo_point_assignments[3] = assignment(0, LfoPointAxis::Y);
        patch.mod_routes = vec![
            route(2, ModSource::LfoY, 0.5),
            route(3, ModSource::Lfo, 0.5),
        ];
        let mut synth = OpenSynth::new(patch);
        synth.note_on(0, 60, 96);
        let allocations = crate::test_alloc::operations(|| {
            let previous = (synth.lfo_runtime[0].output, synth.lfo_runtime[0].path_y);
            synth.next_stereo(8_000);
            assert_eq!(synth.lfo_runtime[0].output, 0.25 + previous.1 * 0.5);
            assert_eq!(synth.lfo_runtime[0].path_y, 0.5 + previous.0 * 0.5);
            synth.next_stereo(8_000);
            assert_eq!(synth.lfo_runtime[0].output, 0.625);
            assert_eq!(synth.lfo_runtime[0].path_y, 0.75);
        });
        assert_eq!(allocations, 0);
    }

    #[test]
    fn lfo_point_modulation_constructor_ignores_invalid_bus_and_active_point_bound() {
        let patch = audible_patch();
        let reference = render(patch.clone());
        let mut invalid = patch.clone();
        invalid.mod_routes = vec![route(u8::MAX, ModSource::Constant, 1.0)];
        assert!(invalid.validate_state().is_err());
        assert_eq!(render(invalid), reference);
        let mut invalid = patch;
        invalid.lfo_point_assignments[0] = assignment(3, LfoPointAxis::Y);
        invalid.mod_routes = vec![route(0, ModSource::Constant, 1.0)];
        assert!(invalid.validate_state().is_err());
        assert_eq!(render(invalid), reference);
    }

    #[test]
    fn lfo_point_modulation_seek_replays_path_feedback_history() {
        let mut patch = audible_patch();
        patch.lfo_shape_type = LfoShapeType::Path;
        patch.lfo_shape = Arc::new(LfoShape::from_points(&[0.0, 1.0], &[0.1, 0.5], &[]));
        patch.lfo_path_y[0] = Some(Arc::new(LfoShape::from_points(
            &[0.0, 1.0],
            &[0.5, 0.15],
            &[],
        )));
        patch.lfo_point_assignments[2] = assignment(0, LfoPointAxis::X);
        patch.lfo_point_assignments[3] = assignment(0, LfoPointAxis::Y);
        patch.mod_routes = vec![
            route(2, ModSource::LfoY, 0.75),
            route(3, ModSource::Lfo, -0.5),
        ];
        let note = MidiEvent {
            time_samples: 800,
            event: MidiMessage::NoteOn {
                channel: 0,
                note: 60,
                velocity: 96,
            },
            track_index: 0,
        };
        let events = [&note];
        let full = render_track_with_patch(&events, 3_200, 8_000, patch.clone(), 120.0);
        let window = 1_100..3_000;
        let seek = try_render_track_window_with_history(
            &events,
            window.clone(),
            8_000,
            patch.clone(),
            120.0,
            None,
            None,
        )
        .unwrap();
        let reference = &full[window.start * 2..window.end * 2];
        assert!(reference.iter().any(|sample| sample.abs() > 0.01));
        assert_eq!(seek, reference);
        assert!(
            try_render_note_window(&events, window, &patch, 8_000, 120.0, None, None,)
                .unwrap()
                .is_none()
        );
    }
}
