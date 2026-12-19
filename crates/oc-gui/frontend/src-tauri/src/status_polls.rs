//! Status polls do not add to the main thread's work.
//!
//! On macOS every request from the webview enters the application on the
//! main thread, where hosted plug-ins are also created, polled and destroyed.
//! No request is answered while a plug-in start holds that thread; the host
//! paces starts one per turn of the main loop (`oc_host::application_main`),
//! so requests are answered between two starts, and the panel's playhead runs
//! on its own clock meanwhile.
//!
//! A command without `async` would also run its body on the main thread. The
//! panel's status readers may wait for the document lock, and some retire
//! failed device streams. These operations run on the async runtime so the
//! main thread can return as soon as the request enters.

#[cfg(test)]
mod tests {
    /// The polled commands, by the file that defines them.
    const POLLED: &[(&str, &str)] = &[
        ("commands/transport.rs", "get_transport_state"),
        ("commands/transport.rs", "get_audio_io"),
        ("midi_live.rs", "get_midi_activity"),
        ("commands/project.rs", "get_undo_state"),
        ("commands/transport.rs", "project_build_progress"),
        ("commands/fx.rs", "meter_snapshot"),
    ];

    fn source(file: &str) -> &'static str {
        match file {
            "commands/transport.rs" => include_str!("commands/transport.rs"),
            "commands/fx.rs" => include_str!("commands/fx.rs"),
            "commands/project.rs" => include_str!("commands/project.rs"),
            "midi_live.rs" => include_str!("midi_live.rs"),
            other => panic!("no source registered for {other}"),
        }
    }

    #[test]
    fn every_polled_command_runs_off_the_main_thread() {
        for (file, name) in POLLED {
            let text = source(file);
            let definition = text
                .find(&format!("pub fn {name}("))
                .unwrap_or_else(|| panic!("{name} is not defined in {file}"));
            let attribute = ["#[tauri::command", "score_command! {"]
                .into_iter()
                .filter_map(|marker| text[..definition].rfind(marker))
                .max()
                .unwrap_or_else(|| panic!("{name} is not a command"));
            let between = &text[attribute..definition];
            assert!(
                between.starts_with("#[tauri::command(async)]")
                    || between.starts_with("score_command! {[(async)]"),
                "{name} in {file} runs on the main thread: {between}"
            );
            assert!(
                !between[1..].contains("#[tauri::command")
                    && !between[1..].contains("score_command! {"),
                "{name}: the attribute found belongs to another command"
            );
        }
    }
}
