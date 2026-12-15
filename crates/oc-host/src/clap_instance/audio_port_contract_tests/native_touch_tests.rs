use super::*;

fn event(value: f64, flags: u32) -> clap_event_param_value {
    let mut event = param_event_to_clap(ParamEvent {
        id: 7,
        value,
        sample_offset: 0,
    });
    event.header.flags = flags;
    event
}

#[test]
fn native_automation_process_attributes_live_values_only_and_rejects_echoes() {
    use clap_sys::events::{CLAP_EVENT_DONT_RECORD, CLAP_EVENT_IS_LIVE};

    let mut instance = fake_instance(vec![2], vec![2]);
    // SAFETY: the fixture descriptor retains this allocation on its owning thread.
    let fake = unsafe { fake(instance.plugin) };
    let record = |instance: &mut ClapInstance, events| {
        *fake.process_edits.borrow_mut() = events;
        let mut output = [Vec::with_capacity(128)];
        instance
            .process_block_outputs_into(64, None, &[0], &mut output)
            .unwrap();
        assert_eq!(output[0].len(), 128);
    };
    record(&mut instance, vec![event(0.1, CLAP_EVENT_IS_LIVE)]);
    assert_eq!(instance.native_touch(), None, "editor is closed");

    instance.core.host.native_touches.open_editor();
    record(&mut instance, vec![event(0.2, 0)]);
    assert_eq!(instance.native_touch(), None, "unattributed process value");
    assert!(instance.queue_param_by_name("Gain", 0.4, 0));
    record(&mut instance, vec![event(0.4, CLAP_EVENT_IS_LIVE)]);
    assert_eq!(
        instance.native_touch(),
        None,
        "host write echoed by the plugin"
    );

    let mut voice = event(0.5, CLAP_EVENT_IS_LIVE);
    voice.note_id = 1;
    record(
        &mut instance,
        vec![
            event(0.65, CLAP_EVENT_IS_LIVE),
            voice,
            event(0.9, CLAP_EVENT_IS_LIVE | CLAP_EVENT_DONT_RECORD),
        ],
    );
    let first = instance.native_touch().unwrap();
    assert_eq!(first, (1, 7));
    assert_eq!(instance.native_touch_value(first), Some(0.65));
    record(&mut instance, vec![event(0.8, CLAP_EVENT_IS_LIVE); 129]);
    assert_eq!(
        instance.native_touch(),
        Some(first),
        "oversized output stream"
    );

    // SAFETY: the fake retained this native host descriptor for its lifetime.
    unsafe { host_gui_closed(fake.host.get(), false) };
    assert_eq!(instance.native_touch_value(first), None);
    instance.core.host.native_touches.open_editor();
    assert_eq!(instance.native_touch(), None);
    record(&mut instance, vec![event(0.8, CLAP_EVENT_IS_LIVE)]);
    assert_eq!(instance.native_touch(), Some((2, 7)));
    assert_eq!(instance.native_touch_value(first), None);

    // SAFETY: the fake retained this native host descriptor for its lifetime.
    unsafe {
        host_params_rescan(
            fake.host.get(),
            clap_sys::ext::params::CLAP_PARAM_RESCAN_ALL,
        )
    };
    instance.parameter_read_plan().execute_on_main().unwrap();
    record(&mut instance, vec![event(0.9, CLAP_EVENT_IS_LIVE)]);
    assert_eq!(
        instance.native_touch(),
        None,
        "shared inventory refresh must not admit stale prepared metadata"
    );
    instance.refresh_control_metadata().unwrap();
    record(&mut instance, vec![event(0.9, CLAP_EVENT_IS_LIVE)]);
    assert_eq!(instance.native_touch(), Some((3, 7)));
}

#[test]
fn native_automation_output_capture_uses_no_heap_ops() {
    use clap_sys::events::CLAP_EVENT_IS_LIVE;

    let instance = fake_instance(vec![2], vec![2]);
    instance.core.host.native_touches.open_editor();
    let value = event(0.7, CLAP_EVENT_IS_LIVE);
    let mut accepted = false;
    let operations = oc_test_support::operations(|| {
        let mut scratch = NativeParamOutput::for_process(
            &instance.core.host,
            &instance.param_cache.by_id,
            instance.prepared_parameter_revision,
            &[],
        );
        let output = scratch.events();
        // SAFETY: the host lends the stack callback context and event for this synchronous push.
        accepted = unsafe { output.try_push.unwrap()(&output, &value.header) };
        scratch.commit();
    });
    assert!(accepted);
    assert_eq!(operations, 0);
    assert_eq!(instance.native_touch_value((1, 7)), Some(0.7));
}

#[test]
fn native_automation_active_flush_and_effect_capture_share_one_receipt() {
    use clap_sys::events::CLAP_EVENT_IS_LIVE;

    let mut instance = fake_instance(vec![2], vec![2]);
    assert!(instance.begin_processing());
    instance.core.host.native_touches.open_editor();

    std::thread::scope(|scope| {
        scope
            .spawn(|| {
                // SAFETY: the fixture is moved to this exclusive processing role and remains live.
                let fake = unsafe { fake(instance.plugin) };
                fake.native_edits.borrow_mut().push(event(0.55, 0));
                instance.flush_params();
                assert_eq!(
                    instance.native_touch(),
                    None,
                    "flush was not requested by the editor"
                );

                fake.native_edits.borrow_mut().push(event(0.6, 0));
                // SAFETY: the instance retains this native host descriptor during the request.
                unsafe { host_params_request_flush(fake.host.get()) };
                instance.flush_params();
                assert_eq!(instance.native_touch_value((1, 7)), Some(0.6));

                fake.process_edits
                    .borrow_mut()
                    .push(event(0.75, CLAP_EVENT_IS_LIVE));
                assert_eq!(instance.process_effect_block(&[0.3; 128]).len(), 128);
                assert_eq!(instance.native_touch(), Some((2, 7)));
                assert_eq!(instance.native_touch_value((2, 7)), Some(0.75));
            })
            .join()
            .unwrap();
    });
}
