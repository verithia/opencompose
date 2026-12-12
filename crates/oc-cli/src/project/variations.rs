//! Publish a complete set of generated projects. Keep staged files and
//! originals on the destination filesystem without retaining N documents.
use anyhow::{Context, Result, bail, ensure};
use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

pub(super) fn write(
    input: &Path,
    output: &Path,
    slug: &str,
    count: u32,
    variation: impl Fn(u32) -> Result<String>,
) -> Result<()> {
    let batch = Batch::prepare(input, output, slug, count)?;
    for i in 0..count {
        let mut file = fs::File::create_new(batch.staged(i))?;
        file.write_all(variation(i)?.as_bytes())?;
        if batch.original(i).try_exists()? {
            file.set_permissions(fs::metadata(batch.original(i))?.permissions())?;
        }
        file.sync_all()?;
    }
    batch.publish()
}

struct Batch<'a> {
    dir: PathBuf,
    stage: tempfile::TempDir,
    slug: &'a str,
    count: u32,
}
impl<'a> Batch<'a> {
    fn target(&self, i: u32) -> PathBuf {
        self.dir.join(format!("{}-{i:03}.ocp", self.slug))
    }
    fn staged(&self, i: u32) -> PathBuf {
        self.stage.path().join(format!("new-{i}"))
    }
    fn original(&self, i: u32) -> PathBuf {
        self.stage.path().join(format!("original-{i}"))
    }

    fn prepare(input: &Path, output: &Path, slug: &'a str, count: u32) -> Result<Self> {
        let source = input.canonicalize()?;
        fs::create_dir_all(output)?;
        let dir = output.canonicalize()?;
        let stage = tempfile::Builder::new()
            .prefix(".ocp-variations-")
            .tempdir_in(&dir)?;
        let batch = Self {
            dir,
            stage,
            slug,
            count,
        };
        for i in 0..count {
            let target = batch.target(i);
            let metadata = match target.symlink_metadata() {
                Ok(metadata) => metadata,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e.into()),
            };
            ensure!(
                metadata.is_file() && !metadata.permissions().readonly(),
                "Expected a writable regular file at {}",
                target.display()
            );
            ensure!(
                !aliases(&source, &target)?,
                "Variation {} would replace the input project",
                target.display()
            );
            // Keep the old inode available until every publication succeeds.
            fs::hard_link(&target, batch.original(i))
                .with_context(|| format!("Cannot preserve {}", target.display()))?;
        }
        Ok(batch)
    }

    fn install(&self, i: u32) -> Result<()> {
        let path = self.target(i);
        if self.original(i).try_exists()? {
            ensure!(
                path.symlink_metadata()?.is_file() && same_file(&path, &self.original(i))?,
                "Destination changed: {}",
                path.display()
            );
            let installation = self.stage.path().join("install");
            fs::hard_link(self.staged(i), &installation)?;
            fs::rename(installation, path)?;
        } else {
            // A new file arriving after preflight must not be replaced.
            fs::hard_link(self.staged(i), path)?;
        }
        Ok(())
    }

    fn undo(&self, i: u32) -> Result<()> {
        let path = self.target(i);
        ensure!(
            path.symlink_metadata()?.is_file() && same_file(&path, &self.staged(i))?,
            "Destination changed during rollback"
        );
        if self.original(i).try_exists()? {
            fs::rename(self.original(i), path)?;
        } else {
            fs::remove_file(path)?;
        }
        Ok(())
    }

    fn publish(self) -> Result<()> {
        for i in 0..self.count {
            if let Err(error) = self.install(i) {
                let mut failed = None;
                for prior in (0..i).rev() {
                    if let Err(restore) = self.undo(prior) {
                        failed = Some(restore);
                    }
                }
                if let Some(restore) = failed {
                    let recovery = self.stage.keep();
                    bail!(
                        "Publication failed ({error}), rollback failed ({restore}). Originals retained in {}",
                        recovery.display()
                    );
                }
                return Err(error)
                    .with_context(|| format!("Cannot publish {}", self.target(i).display()));
            }
        }
        Ok(())
    }
}

fn aliases(source: &Path, target: &Path) -> io::Result<bool> {
    Ok(target.canonicalize()? == source || same_file(source, target)?)
}

#[cfg(unix)]
fn same_file(left: &Path, right: &Path) -> io::Result<bool> {
    use std::os::unix::fs::MetadataExt;
    let (a, b) = (left.metadata()?, right.metadata()?);
    Ok(a.dev() == b.dev() && a.ino() == b.ino())
}

#[cfg(not(unix))]
fn same_file(left: &Path, right: &Path) -> io::Result<bool> {
    let (a, b) = (left.metadata()?, right.metadata()?);
    // Without portable inode IDs treat identical timestamps and content
    // conservatively as aliases. Hash in chunks to bound temporary memory.
    Ok(a.len() == b.len()
        && a.modified()? == b.modified()?
        && crate::sha256_file(left)? == crate::sha256_file(right)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn late_publication_failure_restores_replacements_and_removes_new_files() {
        let temp = tempfile::tempdir().unwrap();
        let input = temp.path().join("input.ocp");
        fs::write(&input, b"source").unwrap();
        let existing = temp.path().join("sound-000.ocp");
        fs::write(&existing, b"saved").unwrap();
        let batch = Batch::prepare(&input, temp.path(), "sound", 3).unwrap();
        for i in 0..3 {
            fs::write(batch.staged(i), b"variant").unwrap();
        }
        // Simulate another writer winning the final path after preflight.
        let occupied = batch.target(2);
        fs::write(&occupied, b"later writer").unwrap();
        assert!(batch.publish().is_err());
        assert_eq!(fs::read(input).unwrap(), b"source");
        assert_eq!(fs::read(existing).unwrap(), b"saved");
        assert!(!temp.path().join("sound-001.ocp").exists());
        assert_eq!(fs::read(occupied).unwrap(), b"later writer");
        assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 3);
    }
}
