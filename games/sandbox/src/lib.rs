//! Sandbox Realm: the minimal reference game that drives the engine.
//!
//! The simulation ([`sim`]) is always built; the windowed client ([`client`]) sits behind the
//! `client` feature so that `--no-default-features` stays free of every presentation crate.
//! [`SandboxGame`] is what the command line of the `sandbox` binary and the tests run.

pub mod sim;

#[cfg(feature = "client")]
pub mod client;

pub use sim::SandboxGame;

use std::path::PathBuf;

/// Where the files the game reads at run time are: beside the executable in a packaged build
/// (the `packaged` feature, which `cargo xtask package` turns on), in the source directory of
/// the crate otherwise.
///
/// # Panics
///
/// A packaged build panics when it cannot tell where it is installed: there is no other place
/// to read from, and the working directory is not one. The command line reports this as
/// `game.panicked`.
pub(crate) fn data_dir() -> PathBuf {
    #[cfg(feature = "packaged")]
    {
        install_dir(std::env::current_exe())
            .unwrap_or_else(|why| panic!("the game cannot find its files: {why}"))
    }
    #[cfg(not(feature = "packaged"))]
    {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
    }
}

/// The directory the executable at `executable` is installed in. A symbolic link is followed,
/// so that a link to the program finds the files beside the program and never reads what lies
/// beside the link.
#[cfg(any(feature = "packaged", test))]
fn install_dir(executable: std::io::Result<PathBuf>) -> Result<PathBuf, String> {
    let executable =
        executable.map_err(|error| format!("the executable cannot be located: {error}"))?;
    let executable = std::fs::canonicalize(&executable)
        .map_err(|error| format!("{}: {error}", executable.display()))?;
    match executable.parent() {
        Some(directory) if directory.is_absolute() => Ok(directory.to_path_buf()),
        _ => Err(format!(
            "{} is not the full path of the executable",
            executable.display()
        )),
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Error, ErrorKind};

    use super::*;

    #[test]
    fn an_executable_that_cannot_be_located_is_an_error() {
        let why = install_dir(Err(Error::new(ErrorKind::NotFound, "gone"))).unwrap_err();
        assert!(why.contains("cannot be located: gone"), "{why}");
    }

    #[test]
    fn a_relative_path_never_reads_from_the_working_directory() {
        // On Unix the file does not exist; elsewhere the path has no directory to speak of.
        assert!(install_dir(Ok(PathBuf::from("no-such-program"))).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_link_to_the_program_finds_the_files_beside_the_program() {
        let scratch = std::env::temp_dir().join(format!("sandbox-install-{}", std::process::id()));
        let (installed, elsewhere) = (scratch.join("installed"), scratch.join("elsewhere"));
        std::fs::create_dir_all(&installed).unwrap();
        std::fs::create_dir_all(&elsewhere).unwrap();
        std::fs::write(installed.join("sandbox"), b"").unwrap();
        let link = elsewhere.join("sandbox");
        std::os::unix::fs::symlink(installed.join("sandbox"), &link).unwrap();
        let found = install_dir(Ok(link));
        let expected = std::fs::canonicalize(&installed);
        std::fs::remove_dir_all(&scratch).unwrap();
        assert_eq!(found.unwrap(), expected.unwrap());
    }
}
