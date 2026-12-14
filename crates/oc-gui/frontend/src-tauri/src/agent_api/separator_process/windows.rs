#[cfg(test)]
mod tests {
    use super::super::*;
    use oc_host::child_process::CommandSpec;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Instant;

    const ENTRY: &str = "agent_api::separator_process::windows::tests::separator_fixture";

    // Reuse the test binary for both processes. A cold start of two shell
    // interpreters can consume the entire startup budget on a hosted runner.
    fn fixture(root: &Path, role: &str) -> CommandSpec {
        let mut spec = CommandSpec::new(std::env::current_exe().unwrap());
        spec.args(["--exact", ENTRY, "--ignored", "--skip"])
            .arg(format!("separator-{role}={}", root.display()));
        spec
    }

    #[test]
    #[ignore = "subprocess fixture for separator_windows_stop_kills_the_descendant"]
    fn separator_fixture() {
        for arg in std::env::args() {
            if let Some(root) = arg.strip_prefix("separator-parent=") {
                let spec = fixture(Path::new(root), "worker");
                let status = std::process::Command::new(spec.get_program())
                    .args(spec.get_args())
                    .status()
                    .unwrap();
                assert!(status.success());
                return;
            }
            if let Some(root) = arg.strip_prefix("separator-worker=") {
                let root = PathBuf::from(root);
                std::fs::write(root.join("started"), b"ready").unwrap();
                std::thread::sleep(Duration::from_secs(2));
                std::fs::write(root.join("escaped"), b"late").unwrap();
                return;
            }
        }
    }

    #[test]
    fn separator_windows_stop_kills_the_descendant() {
        let dir = tempfile::Builder::new()
            .prefix("separator with spaces ")
            .tempdir()
            .unwrap();
        let command = fixture(dir.path(), "parent");
        let cancel = AtomicBool::new(false);
        std::thread::scope(|scope| {
            let running = scope.spawn(|| {
                run(
                    "test separator",
                    command,
                    Duration::from_secs(15),
                    Some(&cancel),
                )
            });
            let marker = dir.path().join("started");
            let deadline = Instant::now() + Duration::from_secs(10);
            while !marker.is_file() && !running.is_finished() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(20));
            }
            cancel.store(true, Ordering::Release);
            let result = running.join().unwrap();
            assert!(marker.is_file(), "descendant never started: {result:?}");
            assert_eq!(result.unwrap_err(), "separation cancelled");
        });
        std::thread::sleep(Duration::from_millis(2200));
        assert!(!dir.path().join("escaped").exists());
    }
}
