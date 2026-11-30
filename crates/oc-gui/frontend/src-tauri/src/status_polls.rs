//! Status polls answer while the main thread is busy.
//!
//! A command without `async` runs where the webview delivers it, which on
//! macOS is the main thread. Hosted plug-ins are created, polled and destroyed
//! there too, and a plug-in can take a second or more to initialise. While it
//! does, a status poll queued behind it cannot answer, and the panel keeps
//! showing the cursor, meters and load count from before the wait: after an
//! Apply, the old document's cursor under the new one.
//!
//! The commands the panel polls many times a second only read shared state
//! under the document lock, so they run on the async runtime instead. Their
//! answers do not depend on which thread produces them.

#[cfg(test)]
mod tests {
    /// The polled commands, by the file that defines them.
    const POLLED: &[(&str, &str)] = &[
        ("commands/transport.rs", "get_transport_state"),
        ("commands/transport.rs", "project_build_progress"),
        ("commands/fx.rs", "meter_snapshot"),
    ];

    fn source(file: &str) -> &'static str {
        match file {
            "commands/transport.rs" => include_str!("commands/transport.rs"),
            "commands/fx.rs" => include_str!("commands/fx.rs"),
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
            let attribute = text[..definition]
                .rfind("#[tauri::command")
                .unwrap_or_else(|| panic!("{name} is not a command"));
            let between = &text[attribute..definition];
            assert!(
                between.starts_with("#[tauri::command(async)]"),
                "{name} in {file} runs on the main thread: {between}"
            );
            assert!(
                !between[1..].contains("#[tauri::command"),
                "{name}: the attribute found belongs to another command"
            );
        }
    }
}
