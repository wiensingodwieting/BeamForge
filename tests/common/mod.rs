use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

pub struct Sandbox {
    root: TempDir,
}

impl Sandbox {
    pub fn new() -> io::Result<Self> {
        let root = tempfile::Builder::new()
            .prefix("beamforge-test-")
            .tempdir()?;
        for name in ["storage", "target", "profiles"] {
            fs::create_dir(root.path().join(name))?;
        }
        Ok(Self { root })
    }

    pub fn root(&self) -> &Path {
        self.root.path()
    }

    pub fn storage(&self) -> PathBuf {
        self.root().join("storage")
    }

    pub fn target(&self) -> PathBuf {
        self.root().join("target")
    }

    pub fn profiles(&self) -> PathBuf {
        self.root().join("profiles")
    }
}
