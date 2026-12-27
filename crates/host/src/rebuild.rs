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
    validate(rom)?;
    build_validated(layout, rom, output)
}

pub fn prepare(rom: &Path, output: &Path) -> Result<(), String> {
    validate(rom).inspect_err(|reason| println!("wrong-input game {reason}"))?;
    println!("progress 0.1 Compiling the game library");
    build_validated(&Layout::current(), rom, output)
}

fn build_validated(layout: &Layout, rom: &Path, output: &Path) -> Result<(), String> {
    if !output
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("dll"))
        || rom == output
    {
        return Err("Invalid library path".into());
    }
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
    let mut command = Command::new(tool);
    command
        .arg("build")
        .arg(rom)
        .arg(stage)
        .arg("--overrides")
        .arg(layout.overrides());
    configure_environment(&mut command, layout)?;
    run(&mut command)?;
    let library = stage.join(title_mirai::GENERATED_LIB);
    // Release the validation handle before the rename, otherwise Windows locks the DLL.
    drop(crate::checked_library(layout, Some(&library))?);
    fs::rename(library, output).map_err(|e| format!("{}: {e}", output.display()))
}

/// The operating system's own directories, kept on a release build's isolated PATH.
#[cfg(windows)]
fn system_dirs() -> Vec<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use windows::Win32::System::SystemInformation::{GetSystemDirectoryW, GetWindowsDirectoryW};

    fn query(get: unsafe fn(Option<&mut [u16]>) -> u32) -> Option<PathBuf> {
        let mut buffer = vec![0u16; 32768];
        // SAFETY: the buffer lives through the call and is larger than any directory path.
        let len = unsafe { get(Some(&mut buffer)) } as usize;
        if len == 0 || len >= buffer.len() {
            return None;
        }
        buffer.truncate(len);
        Some(PathBuf::from(std::ffi::OsString::from_wide(&buffer)))
    }

    let mut dirs = Vec::new();
    for path in [query(GetSystemDirectoryW), query(GetWindowsDirectoryW)]
        .into_iter()
        .flatten()
    {
        if !dirs.contains(&path) {
            dirs.push(path);
        }
    }
    dirs
}

#[cfg(not(windows))]
fn system_dirs() -> Vec<PathBuf> {
    vec![PathBuf::from("/usr/bin"), PathBuf::from("/bin")]
}

/// A release build gives the recompiler its own C compiler and a PATH holding only the
/// bundled toolchain and the system directories, so a developer's compiler never leaks in.
/// A source checkout leaves the command's environment untouched.
fn configure_environment(command: &mut Command, layout: &Layout) -> Result<(), String> {
    if !layout.is_release() {
        return Ok(());
    }
    let dirs = std::iter::once(layout.toolchain_bin()).chain(system_dirs());
    let path = std::env::join_paths(dirs)
        .map_err(|e| format!("toolchain directory cannot be in PATH: {e}"))?;
    command.env("CC", layout.clang());
    command.env("PATH", path);
    Ok(())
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

    fn write_clang(layout: &Layout) {
        fs::create_dir_all(layout.clang().parent().unwrap()).unwrap();
        fs::write(layout.clang(), b"").unwrap();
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
        write_clang(&layout);
        assert_eq!(resolve_tool(&layout).unwrap(), layout.tool());
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn release_layout_reports_missing_overrides() {
        let root = temp("release-overrides");
        let layout = Layout::release(root.clone());
        fs::create_dir_all(layout.tool().parent().unwrap()).unwrap();
        fs::write(layout.tool(), b"").unwrap();
        write_clang(&layout);

        let error = resolve_tool(&layout).unwrap_err();
        assert!(
            error.contains(&layout.overrides().display().to_string()),
            "{error}"
        );
        assert!(!error.contains(".ps1"), "{error}");
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn release_layout_reports_missing_bundled_clang() {
        let root = temp("release-clang");
        let layout = Layout::release(root.clone());
        fs::create_dir_all(layout.tool().parent().unwrap()).unwrap();
        fs::write(layout.tool(), b"").unwrap();
        fs::create_dir_all(layout.overrides()).unwrap();

        let error = resolve_tool(&layout).unwrap_err();
        assert!(
            error.contains(&layout.clang().display().to_string()),
            "{error}"
        );
        assert!(error.contains("tools/toolchain/bin/clang.exe"), "{error}");
        assert!(!error.contains(".ps1"), "{error}");
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn release_environment_uses_bundled_clang_and_isolated_path() {
        let root = temp("release-env");
        let layout = Layout::release(root.clone());
        let mut command = Command::new(layout.tool());
        configure_environment(&mut command, &layout).unwrap();
        let envs: std::collections::HashMap<std::ffi::OsString, std::ffi::OsString> = command
            .get_envs()
            .map(|(key, value)| (key.to_owned(), value.unwrap().to_owned()))
            .collect();
        assert_eq!(
            envs.get(std::ffi::OsStr::new("CC")),
            Some(&layout.clang().into_os_string())
        );
        let path = envs.get(std::ffi::OsStr::new("PATH")).unwrap();
        let entries: Vec<PathBuf> = std::env::split_paths(path).collect();
        assert_eq!(entries[0], layout.toolchain_bin());
        let system = system_dirs();
        assert!(!system.is_empty());
        for dir in &system {
            assert!(entries.contains(dir), "{dir:?} not in {entries:?}");
        }
        assert!(entries
            .iter()
            .all(|dir| *dir == layout.toolchain_bin() || system.contains(dir)));
        #[cfg(windows)]
        assert!(system.iter().any(|dir| dir
            .file_name()
            .is_some_and(|n| n.eq_ignore_ascii_case("System32"))));
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn source_environment_is_left_untouched() {
        let root = temp("source-env");
        let layout = Layout::source(root.clone());
        let mut command = Command::new(layout.tool());
        configure_environment(&mut command, &layout).unwrap();
        assert_eq!(command.get_envs().count(), 0);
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
