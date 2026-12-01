//! Helpers for tests that drive an external reference tool.
//!
//! A missing tool makes a test print why and do nothing, so a contributor
//! without it can still run the suite; `OTF_REQUIRE_REFERENCE=1` (as CI sets)
//! turns that into a failure, so CI cannot pass by skipping.

#![allow(
    dead_code,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "shared test helpers; not every test uses every helper"
)]

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Whether a missing reference tool is a failure rather than a skip.
pub fn required() -> bool {
    std::env::var_os("OTF_REQUIRE_REFERENCE").is_some()
}

/// Report a missing tool: a failure when required, otherwise a skip notice.
pub fn missing(tool: &str) {
    assert!(!required(), "{tool} is required but was not found");
    eprintln!("{tool} not found: skipping this reference comparison");
}

/// A scratch directory removed on drop.
pub struct TempDir(PathBuf);

impl TempDir {
    pub fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("otf-compress-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    pub fn file(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Run `program` in Ghostscript with file access limited to `dir`.
/// `None` when Ghostscript is not installed.
pub fn ghostscript(dir: &Path, program: &str) -> Option<()> {
    let script = dir.join("program.ps");
    std::fs::write(&script, program).unwrap();
    let mut permit = dir.as_os_str().to_owned();
    permit.push("/");
    let mut arg = std::ffi::OsString::from("--permit-file-all=");
    arg.push(&permit);
    let Ok(out) = Command::new("gs")
        .args(["-q", "-dNODISPLAY", "-dBATCH", "-dNOPAUSE", "-dSAFER"])
        .arg(arg)
        .arg(&script)
        .stdin(Stdio::null())
        .output()
    else {
        missing("Ghostscript (gs)");
        return None;
    };
    assert!(
        out.status.success(),
        "Ghostscript failed:\n{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    Some(())
}

/// PostScript that pipes `input` through a decode filter into `output`.
pub fn ps_decode(input: &Path, output: &Path, filter: &str) -> String {
    format!(
        "/src ({}) (r) file {filter} def /dst ({}) (w) file def /buf 65536 string def \
         {{ src buf readstring exch dst exch writestring not {{ exit }} if }} loop dst closefile\n",
        input.display(),
        output.display()
    )
}

/// PostScript that pipes `input` through an encode filter into `output`.
pub fn ps_encode(input: &Path, output: &Path, filter: &str) -> String {
    format!(
        "/src ({}) (r) file def /dst ({}) (w) file {filter} def /buf 65536 string def \
         {{ src buf readstring exch dst exch writestring not {{ exit }} if }} loop dst closefile\n",
        input.display(),
        output.display()
    )
}

/// Deterministic test data: `len` bytes over an alphabet of `alphabet` symbols.
pub fn noise(seed: &mut u32, len: usize, alphabet: u32) -> Vec<u8> {
    (0..len)
        .map(|_| {
            *seed ^= *seed << 13;
            *seed ^= *seed >> 17;
            *seed ^= *seed << 5;
            (*seed % alphabet) as u8
        })
        .collect()
}
