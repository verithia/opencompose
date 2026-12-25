use super::*;

const RATE: u32 = 48_000;
const KEY: [f32; 9] = [0.2, -0.1, 0.3, -0.2, 0.4, -0.3, 0.5, -0.4, 0.99];
const FRAMES: usize = 11;

struct KeyEcho {
    require_full_key: bool,
    offsets: bool,
}

impl AudioEffect for KeyEcho {
    fn process(&mut self, buffer: &mut [f32], _: u32) {
        buffer.fill(-1.0);
    }

    fn process_with_context(&mut self, buffer: &mut [f32], context: AudioProcessContext<'_>) {
        if let AudioProcessInput::Sidechain(key) = context.input {
            if self.require_full_key {
                assert_eq!(buffer.len(), key.len());
            }
            buffer.fill(0.0);
            buffer[..key.len()].copy_from_slice(key);
        } else {
            self.process(buffer, context.sample_rate);
        }
    }

    fn supports_sidechain(&self) -> bool {
        true
    }

    fn max_block_frames(&self) -> u32 {
        3
    }

    fn supports_param_offsets(&self) -> bool {
        self.offsets
    }

    fn set_param(&mut self, _: &str, _: f64) {}

    fn get_param(&self, _: &str) -> Option<f64> {
        None
    }

    fn reset(&mut self) {}

    fn name(&self) -> &str {
        "key echo"
    }
}

#[test]
fn short_routed_key_stays_connected_through_transport_capacity_and_ramp_splits() {
    let project = oc_dsl::parse("@project\n  tempo: 120\n    @1:3 60\n").unwrap();
    let clock = Arc::new(oc_dsl::timing::ProjectClock::new(&project.properties).unwrap());
    let plain = PluginTransport::new(47_995, RATE, 120.0);
    let mapped = plain.clone().with_clock(clock);
    let mut fx = SidechainEffect::new(
        Box::new(KeyEcho {
            require_full_key: true,
            offsets: false,
        }),
        "key".into(),
    );
    fx.configure_sidechain_alignment(3, 1);
    fx.prepare_block(3).unwrap();
    let mut expected = [0.0; FRAMES * 2];
    expected[4..12].copy_from_slice(&KEY[..8]);
    let mut ramp = ParamRamp {
        effect: 0,
        name: "factor".into(),
        from: 1.0,
        to: 2.0,
        elapsed: 0,
        total: 9,
    };

    for transport in [None, Some(&plain), Some(&mapped)] {
        for fading in [false, true] {
            fx.reset();
            ramp.elapsed = 0;
            let mut output = [0.0; FRAMES * 2];
            let allocations = crate::test_alloc::operations(|| {
                if fading {
                    EffectChain::process_ramped(
                        &mut fx,
                        std::slice::from_mut(&mut ramp),
                        0,
                        &mut output,
                        EffectInputs {
                            key: Some(&KEY),
                            control: None,
                        },
                        RATE,
                        transport,
                    );
                } else {
                    process_effect_aligned(&mut fx, &mut output, Some(&KEY), RATE, transport);
                }
            });
            assert_eq!(allocations, 0);
            assert_eq!(output, expected);
        }
    }

    fx.reset();
    let mut output = [0.0; FRAMES * 2];
    process_effect_aligned(&mut fx, &mut output, None, RATE, Some(&mapped));
    assert_eq!(output, [-1.0; FRAMES * 2]);
    process_effect_aligned(&mut fx, &mut output, Some(&[]), RATE, Some(&mapped));
    assert_eq!(output, [0.0; FRAMES * 2]);
}

#[test]
fn short_key_keeps_its_prefix_in_automation_spans_and_event_chunks() {
    let project = oc_dsl::parse(
        "@project\n@bus out\n  effects:\n    - gain: factor=1\n  automation: fx1.factor {1:1=0, 2:1=1}\n",
    )
    .unwrap();
    let bus = &project.buses[0];
    for offsets in [false, true] {
        let compiled = effect_automation::compile(
            &bus.effects[0],
            &[&bus.automation[0]],
            &project.properties,
            RATE,
            "bus:out",
            0,
        )
        .unwrap();
        let mut fx = effect_automation::AutomatedEffect::new(
            Box::new(KeyEcho {
                require_full_key: false,
                offsets,
            }),
            compiled.lanes,
            RATE,
            None,
            compiled.clock,
        )
        .unwrap();
        fx.prepare_block(3).unwrap();
        let mut output = [0.0; FRAMES * 2];
        assert_eq!(
            crate::test_alloc::operations(|| {
                fx.process_with_sidechain(&mut output, &KEY, RATE, None);
            }),
            0
        );
        assert_eq!(&output[..8], &KEY[..8]);
        assert_eq!(&output[8..], &[0.0; FRAMES * 2 - 8]);
    }
}
