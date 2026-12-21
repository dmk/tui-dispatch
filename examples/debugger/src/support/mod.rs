use std::{
    env, fs,
    path::{Path, PathBuf},
};

pub struct TempDir(PathBuf);

impl TempDir {
    pub fn new() -> Self {
        #[cfg(unix)]
        use std::os::unix::fs::DirBuilderExt;

        // Keep the Unix path short enough for sockaddr_un even with a long TMPDIR.
        let base = if cfg!(unix) {
            PathBuf::from("/tmp")
        } else {
            env::temp_dir()
        };
        let path = base.join(format!("tuidbg-example-{}", std::process::id()));
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        builder.mode(0o700);
        builder.create(&path).unwrap();
        Self(path)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
