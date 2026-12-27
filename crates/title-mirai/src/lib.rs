//! Everything this runtime knows about the one title it exists for.
//!
//! Generic 3DS facts live in `ctr-rom` / the host,
//! `mirai2`-specific facts live here. If a constant would still be true for another
//! 3DS game, it does not belong in this crate.

/// Supported Japanese title ID.
pub const TITLE_ID: u64 = 0x0004_0000_0014_A800;

/// Program name in the extended header.
pub const EXHEADER_NAME: &str = "mirai2";

/// Japanese cartridge product code.
pub const PRODUCT_CODE: &str = "CTR-P-BRXJ";

/// Save data program ID.
pub const SAVEDATA_ID: u64 = 0x1_4A80_0CC4;

/// Optional developer input; never included in a distribution.
pub const ROM_FILE: &str = "rom/mirai.cci";

/// Filename of the locally generated library.
pub const GENERATED_LIB: &str = "000400000014A800.dll";

/// Title-specific output directory.
pub const GENERATED_DIR: &str = "000400000014A800";

/// Expected entry count for the supported build.
pub const ENTRY_COUNT: u32 = 124_291;

/// Required interface and code generation versions.
pub const ABI: u32 = 8;
pub const GENERATION: u32 = 6;
