//! Settling estimates for approximate, latency-compensated audition.

/// Target residual amplitude of a directly audible state (−60 dB).
pub(crate) const RESIDUAL: f64 = 0.001;

/// Number of updates required to reach a fraction of the initial state.
pub(crate) fn settling_steps(coefficient: f64, residual: f64) -> Option<u64> {
    if !(0.0..1.0).contains(&coefficient) {
        return None;
    }
    Some(if residual >= 1.0 {
        0
    } else if coefficient == 0.0 {
        1
    } else {
        (residual.ln() / coefficient.ln()).ceil() as u64
    })
}

pub(crate) fn phase_at(frame: u64, cycles_per_frame: f64) -> f64 {
    (frame as f64 * cycles_per_frame).fract()
}

#[cfg(test)]
mod tests {
    use crate::{
        AudioEffect, allpass::AllPass, chorus::Chorus, compressor::Compressor, delay::StereoDelay,
        eq::ParametricEq, limiter::Limiter, phaser::Phaser, reverb::Reverb, saturator::Saturator,
    };

    const RATE: u32 = 8_000;
    const OUTPUT_FRAMES: usize = 517;

    fn compare_window(mut construct: impl FnMut() -> Box<dyn AudioEffect>, tolerance: f32) {
        let mut cold = construct();
        let mut continuous = construct();
        let history = cold.audition_history().expect("prepared static history") as usize;
        assert!(history < RATE as usize * 4, "{}", cold.name());

        // A nonzero start between oscillator updates, between ring wraps,
        // and after enough loud input to exercise detector memory.
        let start = 17_191;
        let cursor = start + history;
        let latency = cold.latency_samples() as usize;
        let input_frames = cursor + latency + OUTPUT_FRAMES;
        let mut seed = 0xe1af_ab13_u32;
        let input: Vec<f32> = (0..input_frames * 2)
            .map(|i| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let noise = (seed >> 8) as f32 / 8_388_608.0 - 1.0;
                if (i / 2) % 3_743 < 2_819 {
                    noise * 1.25
                } else {
                    noise * 0.17
                }
            })
            .collect();
        let mut replay = input[start * 2..].to_vec();
        let mut reference = input;
        assert_eq!(
            oc_test_support::operations(|| cold.seek_audition(start as u64)),
            0
        );
        // Give the two paths different block boundaries.
        for block in replay.chunks_mut(74) {
            cold.process(block, RATE);
        }
        for block in reference.chunks_mut(254) {
            continuous.process(block, RATE);
        }

        let replay = &replay[(history + latency) * 2..];
        let reference = &reference[(cursor + latency) * 2..];
        assert_eq!(replay.len(), OUTPUT_FRAMES * 2);
        assert!(reference.iter().any(|x| x.abs() > 0.1));
        let error = replay
            .iter()
            .zip(reference)
            .map(|(actual, expected)| (actual - expected).abs())
            .fold(0.0_f32, f32::max);
        assert!(error <= tolerance, "{} window error {error}", cold.name());
    }

    fn settings(
        effect: impl AudioEffect + 'static,
        params: &[(&str, f64)],
    ) -> Box<dyn AudioEffect> {
        let mut effect = effect;
        for &(name, value) in params {
            effect.set_param(name, value);
        }
        Box::new(effect)
    }

    #[test]
    fn audition_windows_align_state_and_compensated_output() {
        compare_window(
            || settings(Chorus::new(RATE), &[("rate", 0.42), ("depth", 18.0)]),
            1e-6,
        );
        compare_window(
            || {
                settings(
                    Phaser::new(RATE),
                    &[("rate", 0.16), ("depth", 0.55), ("feedback", 0.38)],
                )
            },
            1e-5,
        );
        compare_window(
            || settings(Saturator::new(), &[("drive", 0.19), ("mix", 0.73)]),
            0.0,
        );
        compare_window(
            || {
                settings(
                    ParametricEq::new(RATE),
                    &[("low_gain", 6.0), ("gain", 3.0), ("high_gain", -3.0)],
                )
            },
            1e-4,
        );
        compare_window(
            || {
                settings(
                    StereoDelay::new(RATE),
                    &[
                        ("interpolate", 1.0),
                        ("time_l", 85.3),
                        ("time_r", 105.9),
                        ("mix", 0.22),
                    ],
                )
            },
            0.001,
        );
        compare_window(
            || {
                settings(
                    Reverb::new(RATE),
                    &[
                        ("decay_seconds", 0.8),
                        ("predelay", 32.0),
                        ("modulation", 87.0),
                        ("early_late", 25.0),
                        ("low_cut", 160.0),
                        ("high_cut", 3_500.0),
                    ],
                )
            },
            0.001,
        );
        compare_window(
            || {
                settings(
                    Compressor::new(RATE),
                    &[
                        ("lookahead", 8.0),
                        ("hold", 20.0),
                        ("detector", 1.0),
                        ("detector_hpf", 70.0),
                    ],
                )
            },
            0.002,
        );
        compare_window(
            || {
                settings(
                    Limiter::new(RATE),
                    &[("lookahead", 8.0), ("ceiling", -2.0), ("release", 100.0)],
                )
            },
            0.003,
        );
    }

    #[test]
    fn audition_history_tracks_the_prepared_signal_path() {
        let mut echo = StereoDelay::new(RATE);
        echo.set_param("time_l", 99.3);
        echo.set_param("time_r", 103.7);
        echo.set_param("feedback", 0.0);
        assert_eq!(echo.audition_history(), Some(829));
        echo.set_param("interpolate", 1.0);
        assert_eq!(echo.audition_history(), Some(830));
        // Including five taps leaves a geometric remainder below 0.001.
        // Four taps leave more. The initial tap is already in the five.
        echo.set_param("feedback", 0.25);
        echo.set_param("mix", 0.5);
        let history = echo.audition_history_parts().unwrap();
        assert_eq!(history.signal_frames, 830);
        assert_eq!(history.feedback_frames, 4 * 830);
        assert_eq!(echo.audition_history(), Some(5 * 830));
        echo.set_param("mix", 0.0);
        assert_eq!(echo.audition_history(), Some(0));

        let mut compressor = Compressor::new(RATE);
        let original = compressor.audition_history().unwrap();
        compressor.set_param("release", 240.0);
        assert!(compressor.audition_history().unwrap() > original);

        let mut limiter = Limiter::new(RATE);
        let auto = limiter.audition_history().unwrap();
        limiter.set_param("release_mode", 0.0);
        assert!(limiter.audition_history().unwrap() < auto);
        let true_peak = limiter.audition_history().unwrap();
        limiter.set_param("true_peak", 0.0);
        assert!(limiter.audition_history().unwrap() < true_peak);

        let mut chorus = Chorus::new(RATE);
        assert_eq!(chorus.audition_history(), Some(80));
        chorus.prepare_parameter("rate");
        assert_eq!(chorus.audition_history(), None);
        let mut phaser = Phaser::new(RATE);
        phaser.prepare_parameter("rate");
        assert_eq!(phaser.audition_history(), None);
        let mut reverb = Reverb::new(RATE);
        reverb.set_decay_seconds(f64::MAX);
        assert_eq!(reverb.audition_history(), None);
        assert_eq!(AllPass::default().audition_history(), None);
    }

    #[test]
    fn audition_limiter_keeps_release_from_a_peak_before_the_output_window() {
        let construct = || {
            settings(
                Limiter::new(RATE),
                &[
                    ("release_mode", 0.0),
                    ("release", 60.0),
                    ("true_peak", 0.0),
                    ("ceiling", -6.0),
                ],
            )
        };
        let mut continuous = construct();
        let mut cold = construct();
        let mut unwarmed = construct();
        let history = cold.audition_history().unwrap() as usize;
        let cursor = 2 * history;
        let latency = cold.latency_samples() as usize;
        let mut input = vec![0.4; 2 * (cursor + latency + OUTPUT_FRAMES)];
        input[(cursor - 320) * 2..(cursor - 110) * 2].fill(1.0);
        let mut cold_input = input[(cursor - history) * 2..].to_vec();
        let mut unwarmed_input = input[cursor * 2..].to_vec();
        cold.seek_audition((cursor - history) as u64);
        cold.process(&mut cold_input, RATE);
        unwarmed.process(&mut unwarmed_input, RATE);
        continuous.process(&mut input, RATE);

        let audible = &input[(cursor + latency) * 2..];
        assert!(audible[0] < 0.3);
        assert!((unwarmed_input[latency * 2] - audible[0]).abs() > 0.1);
        assert_eq!(&cold_input[(history + latency) * 2..], audible);
    }
}
