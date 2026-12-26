//! A whole directory belongs to one test, including its lock files and history.
use std::{
    fs,
    path::{Path, PathBuf},
};

pub struct Scratch(PathBuf);

impl Scratch {
    pub fn new() -> Self {
        // Both apps/* and crates/* are two levels below the workspace root.
        let workspace = std::env::var_os("PASSGO_TEST_WORKSPACE")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .ancestors()
                    .nth(2)
                    .expect("workspace")
                    .to_path_buf()
            });
        assert!(
            workspace.is_absolute(),
            "an explicitly relocated test workspace must be absolute"
        );
        let metadata = fs::symlink_metadata(&workspace).expect("test workspace");
        assert!(metadata.is_dir() && !metadata.is_symlink());
        let mut parent = workspace;
        for component in [".local", "tests"] {
            parent.push(component);
            fs::create_dir_all(&parent).expect("workspace test directory");
            let metadata = fs::symlink_metadata(&parent).expect("test directory metadata");
            assert!(metadata.is_dir() && !metadata.is_symlink());
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                assert_eq!(
                    metadata.file_attributes() & 0x400,
                    0,
                    "test directory is a reparse point"
                );
            }
        }
        let root = parent.join(format!("scratch-{:032x}", rand::random::<u128>()));
        // Never acquire ownership of an existing directory, even on collision.
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder
            .recursive(false)
            .create(&root)
            .expect("exclusive test directory");
        Self(root)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        // The root is private, immutable and never taken from a profile. Rust's
        // remove_dir_all does not traverse symbolic links in the fixture.
        if let Err(error) = fs::remove_dir_all(&self.0)
            && !std::thread::panicking()
        {
            panic!("test fixture cleanup failed: {error}");
        }
    }
}
