//! Publishing a rebuilt pack and index: temp files, and the crash-safe order of the renames.
use super::format::PackWriter;
use crate::store::{sibling, temp_path, DataDir};
use anyhow::{Context, Result};
use std::fs::File;
use std::path::PathBuf;

/// Deletes its files when dropped (temp files left by a failed build; renamed files are already gone).
#[derive(Debug)]
pub(super) struct RemoveOnDrop(Vec<PathBuf>);

impl Drop for RemoveOnDrop {
    fn drop(&mut self) {
        for p in &self.0 {
            let _ = std::fs::remove_file(p);
        }
    }
}

/// Flush `file` and its contents to disk, so a rename that follows cannot publish a short file after a crash.
pub(super) fn sync(file: std::fs::File) -> Result<()> {
    file.sync_all().context("syncing to disk")
}

/// One step of publishing a new pack and index.
#[derive(Debug, Clone, Copy)]
pub(super) enum Step {
    RemoveIndex,
    RenamePack,
    RenameIndex,
}

/// The order a rebuild is published in. The old index goes first, so whatever point a crash
/// stops at, `index.bin` is either missing (rebuilt from the pack by the next lookup) or pairs
/// with `defs.pack`; it never describes a pack it was not built from.
pub(super) const PUBLISH: [Step; 3] = [Step::RemoveIndex, Step::RenamePack, Step::RenameIndex];

/// Paths a rebuild publishes from and to.
#[derive(Debug)]
pub(super) struct Publish {
    pack_tmp: PathBuf,
    pack: PathBuf,
    pub(super) index_new: PathBuf,
    pub(super) index: PathBuf,
}

impl Publish {
    pub(super) fn new(data: &DataDir, id: &str) -> Self {
        Publish {
            pack_tmp: temp_path(&data.pack(id)),
            pack: data.pack(id),
            index_new: sibling(&data.index(id), "new"),
            index: data.index(id),
        }
    }

    /// Removes whatever of the temp files a build leaves unpublished.
    pub(super) fn cleanup(&self) -> RemoveOnDrop {
        RemoveOnDrop(vec![self.pack_tmp.clone(), self.index_new.clone()])
    }

    pub(super) fn create_pack(&self) -> Result<PackWriter<std::io::BufWriter<File>>> {
        PackWriter::new(std::io::BufWriter::new(File::create(&self.pack_tmp)?))
    }

    pub(super) fn run(&self, steps: &[Step]) -> Result<()> {
        for step in steps {
            match step {
                Step::RemoveIndex => match std::fs::remove_file(&self.index) {
                    Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                        return Err(e)
                            .with_context(|| format!("removing {}", self.index.display()));
                    }
                    _ => {}
                },
                Step::RenamePack => std::fs::rename(&self.pack_tmp, &self.pack)
                    .with_context(|| format!("replacing {}", self.pack.display()))?,
                Step::RenameIndex => std::fs::rename(&self.index_new, &self.index)
                    .with_context(|| format!("replacing {}", self.index.display()))?,
            }
        }
        Ok(())
    }
}
