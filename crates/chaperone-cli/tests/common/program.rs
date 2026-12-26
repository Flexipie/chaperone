//! The fake programs of every crate's tests. macOS checks each new executable file at its
//! first start, one at a time: with many tests at once a start took over 15 s (#629).

use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};

/// `script`, for `sh`, as the program at `path`, new or in place of the last one: a link to one
/// file of the repo, which runs the `.body` beside the link. Never write to `path` itself.
#[allow(dead_code)]
pub fn program(path: impl AsRef<Path>, script: impl AsRef<str>) {
    let one = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../chaperone-cli/tests/common/program"
    );
    let path = path.as_ref();
    // By rename: a command in the background may be reading the last one.
    let new = beside(path, ".new");
    std::fs::write(&new, format!("{}\n", script.as_ref())).unwrap();
    std::fs::rename(&new, beside(path, ".body")).unwrap();
    if path.read_link().ok().as_deref() != Some(Path::new(one)) {
        symlink(one, path).unwrap();
    }
}

/// [`program`] in a file of its own, for one that only `bwrap` starts: it shows no `.body`, and
/// macOS has none.
#[allow(dead_code)]
pub fn boxed_program(path: &Path, script: &str) {
    std::fs::write(path, format!("#!/bin/sh\n{script}\n")).unwrap();
    std::fs::set_permissions(path, PermissionsExt::from_mode(0o755)).unwrap();
}

fn beside(path: &Path, end: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(end);
    name.into()
}
