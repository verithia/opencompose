//! Stage both parts next to their destination. A failed second install
//! restores the first one, including the case where it did not exist.
use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

#[cfg(unix)]
fn same_file(a: &fs::Metadata, b: &fs::Metadata) -> io::Result<bool> {
    use std::os::unix::fs::MetadataExt;
    Ok(a.dev() == b.dev() && a.ino() == b.ino())
}
#[cfg(not(unix))]
fn same_file(a: &fs::Metadata, b: &fs::Metadata) -> io::Result<bool> {
    // Without portable file IDs conservatively reject possible aliases.
    Ok(a.len() == b.len() && a.modified()? == b.modified()?)
}

struct Stage {
    target: PathBuf,
    dir: PathBuf,
    data: PathBuf,
    previous: Option<PathBuf>,
    retain: bool,
}

impl Stage {
    fn new(target: &Path, filename: &str, protected: &[&Path]) -> io::Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let name = target
            .file_name()
            .ok_or_else(|| io::Error::other("Expected an output filename"))?;
        let parent = target
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."))
            .canonicalize()?;
        let target = parent.join(name);
        let previous = match target.symlink_metadata() {
            Ok(meta) => {
                if !meta.is_file() || meta.permissions().readonly() {
                    return Err(io::Error::other(format!(
                        "Expected writable regular file: {}",
                        target.display()
                    )));
                }
                for source in protected {
                    if source.try_exists()? && same_file(&meta, &source.metadata()?)? {
                        return Err(io::Error::other(format!(
                            "Output aliases {}",
                            source.display()
                        )));
                    }
                }
                true
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => false,
            Err(e) => return Err(e),
        };
        let dir = parent.join(format!(
            ".oc-pair-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            fs::DirBuilder::new().mode(0o700).create(&dir)?;
        }
        #[cfg(not(unix))]
        fs::create_dir(&dir)?;
        let stage = Self {
            target,
            data: dir.join(filename),
            previous: previous.then(|| dir.join("previous")),
            dir,
            retain: false,
        };
        if let Some(saved) = &stage.previous {
            fs::hard_link(&stage.target, saved)?;
        }
        Ok(stage)
    }

    fn publish(&self) -> io::Result<()> {
        let data = fs::File::options().write(true).open(&self.data)?;
        data.sync_all()?;
        if let Some(saved) = &self.previous {
            let metadata = saved.metadata()?;
            if !same_file(&metadata, &self.target.symlink_metadata()?)? {
                return Err(io::Error::other(
                    "Pair destination changed during conversion",
                ));
            }
            fs::set_permissions(&self.data, metadata.permissions())?;
            let install = self.dir.join("install");
            fs::hard_link(&self.data, &install)?;
            fs::rename(install, &self.target)
        } else {
            fs::hard_link(&self.data, &self.target)
        }
    }

    fn restore(&self) -> io::Result<()> {
        if !same_file(&self.data.metadata()?, &self.target.symlink_metadata()?)? {
            return Err(io::Error::other("Pair destination changed during rollback"));
        }
        match &self.previous {
            Some(saved) => fs::rename(saved, &self.target),
            None => fs::remove_file(&self.target),
        }
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        if !self.retain {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }
}

pub(super) fn publish(
    input: &Path,
    font: &Path,
    project: &Path,
    audio: &Path,
    write: impl FnOnce(&Path, &Path) -> Result<(), String>,
) -> Result<(), String> {
    let mut first = Stage::new(project, "project.ocp", &[input, font])
        .map_err(|e| format!("Stage project: {e}"))?;
    let second = Stage::new(audio, "audio.wav", &[input, font, &first.target])
        .map_err(|e| format!("Stage WAV: {e}"))?;
    if first.target == second.target {
        return Err("Expected separate project and audio files".into());
    }
    write(&first.data, &second.data)?;
    first
        .publish()
        .map_err(|e| format!("Publish project: {e}"))?;
    if let Err(error) = second.publish() {
        if let Err(restore) = first.restore() {
            first.retain = true;
            return Err(format!(
                "Publish WAV: {error}. Restore project: {restore}. Recovery files: {}",
                first.dir.display()
            ));
        }
        return Err(format!("Publish WAV: {error}"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn paired_publication_preserves_inputs_and_rolls_back_late_failures() {
        let dir = std::env::temp_dir().join(format!(
            "oc-data-pair-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&dir).unwrap();
        let input = dir.join("source.mid");
        let ocp = dir.join("output.ocp");
        let wav = dir.join("output.wav");
        fs::write(&input, b"midi").unwrap();
        fs::write(&ocp, b"old project").unwrap();
        fs::write(&wav, b"old audio").unwrap();
        let write = |p: &Path, w: &Path| {
            fs::write(p, b"new project").unwrap();
            fs::write(w, b"new audio").unwrap();
            Ok(())
        };
        let run = |p: &Path, w: &Path| publish(&input, &input, p, w, write);
        assert!(run(&input, &wav).is_err());
        assert!(run(&ocp, &input).is_err());
        assert!(run(&ocp, &ocp).is_err());
        let alias = dir.join("alias.wav");
        fs::hard_link(&input, &alias).unwrap();
        assert!(run(&ocp, &alias).is_err());
        fs::remove_file(&alias).unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&input, &alias).unwrap();
            assert!(run(&ocp, &alias).is_err());
            assert!(alias.is_symlink());
            fs::remove_file(&alias).unwrap();
        }
        assert!(
            publish(&input, &input, &ocp, &wav, |p, w| {
                write(p, w)?;
                Err("synthetic render failed".into())
            })
            .is_err()
        );
        assert_eq!(fs::read(&ocp).unwrap(), b"old project");
        assert_eq!(fs::read(&wav).unwrap(), b"old audio");
        for project in [&ocp, &dir.join("absent.ocp")] {
            // The staged WAV disappears after writing but before installation.
            let result = publish(&input, &input, project, &wav, |p, w| {
                write(p, w)?;
                fs::remove_file(w).unwrap();
                Ok(())
            });
            assert!(result.is_err());
            assert_eq!(fs::read(&ocp).unwrap(), b"old project");
            assert!(!dir.join("absent.ocp").exists());
            assert_eq!(fs::read(&wav).unwrap(), b"old audio");
            assert_eq!(fs::read_dir(&dir).unwrap().count(), 3);
        }
        run(&ocp, &wav).unwrap();
        assert_eq!(fs::read(&ocp).unwrap(), b"new project");
        assert_eq!(fs::read(&wav).unwrap(), b"new audio");
        assert_eq!(fs::read(&input).unwrap(), b"midi");
        fs::remove_dir_all(dir).unwrap();
    }
}
