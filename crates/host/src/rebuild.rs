//! Build a title library off the UI thread. The running game still needs the original ROM.
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::paths::Layout;

#[cfg(windows)]
pub fn choose() -> Result<Option<PathBuf>, String> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use windows::core::{w, PWSTR};
    use windows::Win32::UI::Controls::Dialogs::{
        CommDlgExtendedError, GetOpenFileNameW, OFN_EXPLORER, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR,
        OFN_PATHMUSTEXIST, OPENFILENAMEW,
    };

    let mut path = vec![0u16; 32768];
    let mut dialog = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        lpstrFilter: w!("Nintendo 3DS\0*.cci;*.3ds;*.cia;*.cxi\0*.*\0*.*\0"),
        nFilterIndex: 1,
        lpstrFile: PWSTR(path.as_mut_ptr()),
        nMaxFile: path.len() as u32,
        Flags: OFN_EXPLORER | OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR,
        ..Default::default()
    };
    // SAFETY: the single-selection buffer lives throughout the synchronous dialog call.
    if !unsafe { GetOpenFileNameW(&mut dialog) }.as_bool() {
        // SAFETY: called on the same thread immediately after the failed dialog.
        return match unsafe { CommDlgExtendedError() }.0 {
            0 => Ok(None),
            code => Err(format!("GetOpenFileNameW: {code:#x}")),
        };
    }
    let len = path.iter().position(|&c| c == 0).unwrap_or(path.len());
    Ok(Some(OsString::from_wide(&path[..len]).into()))
}

#[cfg(not(windows))]
pub fn choose() -> Result<Option<PathBuf>, String> {
    Err("Building the title library requires Windows.".into())
}

fn validate(rom: &Path) -> Result<(), String> {
    let title = ctr_rom::Title::load(rom).map_err(|e| format!("{}: {e}", rom.display()))?;
    if title.program_id() != title_mirai::TITLE_ID {
        return Err(format!(
            "Expected Japanese title {:016X}, found {:016X}",
            title_mirai::TITLE_ID,
            title.program_id()
        ));
    }
    if title.romfs.is_none() || title.code().map_err(|e| e.to_string())?.is_empty() {
        return Err("The ROM is missing its RomFS or executable code".into());
    }
    Ok(())
}

fn run(command: &mut Command) -> Result<(), String> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000); // CREATE_NO_WINDOW
    }
    let program = command.get_program().to_string_lossy().into_owned();
    let result = command.output().map_err(|e| format!("{program}: {e}"))?;
    if result.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&result.stderr);
    let stdout = String::from_utf8_lossy(&result.stdout);
    eprintln!("{program}: {stdout}\n{stderr}");
    let reason = stdout
        .lines()
        .chain(stderr.lines())
        .rfind(|s| !s.trim().is_empty())
        .unwrap_or("");
    Err(format!("{program} ({}): {reason}", result.status))
}

/// Only use an explicitly installed tool, including in development builds.
fn resolve_tool(layout: &Layout) -> Result<PathBuf, String> {
    if let Some(message) = layout.missing_resources_message() {
        return Err(message);
    }
    let tool = layout.tool();
    if !tool.is_file() {
        return Err(format!(
            "Missing recompiler: {}. Run pwsh \"{}\" first.",
            tool.display(),
            layout.source_tool_script().display()
        ));
    }
    Ok(tool)
}
pub fn build(rom: &Path, output: &Path) -> Result<(), String> {
    build_with(&Layout::current(), rom, output)
}

fn build_with(layout: &Layout, rom: &Path, output: &Path) -> Result<(), String> {
    if !output
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("dll"))
        || rom == output
    {
        return Err("Invalid library path".into());
    }
    validate(rom)?;
    let tool = resolve_tool(layout)?;
    let parent = output.parent().ok_or("Invalid library path")?;
    fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    // A fresh sibling directory prevents stale DLLs from passing the success check and keeps
    // the final rename on the same volume. Never unlink the old library before replacement.
    let stage = parent.join(format!(".rebuild-{}", std::process::id()));
    fs::create_dir(&stage).map_err(|e| format!("{}: {e}", stage.display()))?;
    let result = generate(layout, &tool, rom, &stage, output);
    if let Err(e) = fs::remove_dir_all(&stage) {
        eprintln!("{}: {e}", stage.display());
    }
    result
}

fn generate(
    layout: &Layout,
    tool: &Path,
    rom: &Path,
    stage: &Path,
    output: &Path,
) -> Result<(), String> {
    run(Command::new(tool)
        .arg("build")
        .arg(rom)
        .arg(stage)
        .arg("--overrides")
        .arg(layout.overrides()))?;
    let library = stage.join(title_mirai::GENERATED_LIB);
    // Release the validation handle before the rename, otherwise Windows locks the DLL.
    drop(crate::checked_library(layout, Some(&library))?);
    fs::rename(library, output).map_err(|e| format!("{}: {e}", output.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_dump_leaves_existing_library_intact() {
        let dir = std::env::temp_dir().join(format!("mirai-rebuild-test-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let rom = dir.join("invalid.cci");
        let dll = dir.join(title_mirai::GENERATED_LIB);
        fs::write(&rom, [0; 512]).unwrap();
        fs::write(&dll, b"previous library").unwrap();
        let result = build(&rom, &dll);
        let contents = fs::read(&dll).unwrap();
        fs::remove_dir_all(dir).unwrap();
        assert!(result.is_err());
        assert_eq!(contents, b"previous library");
    }

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("mirai-rebuild-{name}-{}", std::process::id()));
        if dir.exists() {
            fs::remove_dir_all(&dir).unwrap();
        }
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn release_layout_never_runs_a_script_for_a_missing_tool() {
        let root = temp("release-tool");
        let layout = Layout::release(root.clone());
        fs::create_dir_all(layout.overrides()).unwrap();

        let error = resolve_tool(&layout).unwrap_err();
        assert!(
            error.contains(&layout.tool().display().to_string()),
            "{error}"
        );
        assert!(error.contains("tools/3dsrecomp.exe"), "{error}");
        assert!(!error.contains(".ps1"), "{error}");
        assert!(!layout.source_tool_script().exists());

        fs::create_dir_all(layout.tool().parent().unwrap()).unwrap();
        fs::write(layout.tool(), b"").unwrap();
        assert_eq!(resolve_tool(&layout).unwrap(), layout.tool());
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn release_layout_reports_missing_overrides() {
        let root = temp("release-overrides");
        let layout = Layout::release(root.clone());
        fs::create_dir_all(layout.tool().parent().unwrap()).unwrap();
        fs::write(layout.tool(), b"").unwrap();

        let error = resolve_tool(&layout).unwrap_err();
        assert!(
            error.contains(&layout.overrides().display().to_string()),
            "{error}"
        );
        assert!(!error.contains(".ps1"), "{error}");
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn source_layout_points_at_the_checkout_script_when_tool_is_missing() {
        let root = temp("source-tool");
        let layout = Layout::source(root.clone());

        let error = resolve_tool(&layout).unwrap_err();
        assert!(
            error.contains(&layout.tool().display().to_string()),
            "{error}"
        );
        assert!(
            error.contains(&layout.source_tool_script().display().to_string()),
            "{error}"
        );
        fs::remove_dir_all(&root).unwrap();
    }
}
