//! The smallest product that links `zakuro-core`: nothing to run, everything to link.
//!
//! `scripts/check-no-interp.ps1` reads this archive's symbols. Built with default features it must carry
//! none of the ARM interpreter; built with `--features interp` it carries it, which is the script's
//! self-test that the assertion can fail.
//!
//! A staticlib rather than a bin: it is a real link of core and every crate under it into one artefact,
//! and it keeps its COFF symbol table, which a PE exe or dll does not.

use zakuro_core::{Config, System};

/// builds the console the host would run, so core's code really is in the archive; never called
#[no_mangle]
pub extern "C" fn core_link_probe() -> usize {
    std::mem::size_of_val(&System::new(Config::default()))
}
