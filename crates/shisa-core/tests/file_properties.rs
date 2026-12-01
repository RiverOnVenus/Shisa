//! Properties for the bounded file reader.
//!
//! The fixed tests in `files.rs` cover one virtual file that reports size zero.
//! These checks generalize the rule to every length: a read either returns the
//! whole file or fails, and it never returns more than the caller's limit.

use proptest::prelude::*;
use shisa_core::files::read_small_file;
use std::io;
use std::path::PathBuf;

struct Scratch {
    dir: PathBuf,
}

impl Scratch {
    fn new(name: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("shisa-file-property-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self { dir }
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

proptest! {
    #[test]
    fn a_read_returns_exactly_what_fits(
        limit in 0u64..2048,
        content in prop::collection::vec(any::<u8>(), 0..4096),
        name in 0u32..1_000_000,
    ) {
        let scratch = Scratch::new(&format!("{limit}-{name}"));
        let path = scratch.dir.join("input");
        std::fs::write(&path, &content).unwrap();
        let result = read_small_file(&path, limit, |_, _| Ok(()));
        if content.len() as u64 <= limit {
            prop_assert_eq!(result.unwrap(), content);
        } else {
            let error = result.unwrap_err();
            prop_assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        }
    }
}
