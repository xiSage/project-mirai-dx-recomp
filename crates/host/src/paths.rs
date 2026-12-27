//! Where the host finds the recompiler, its overrides and the generated title library.
//!
//! A packaged release keeps `tools/3dsrecomp.exe`, the C toolchain under
//! `tools/toolchain` and `overrides/` in the directory of the host executable and
//! writes generated files to the per-user cache, under this version's own directory.
//! A source checkout builds the tool under `.build` and writes generated files into
//! its build tree. Neither layout uses the working directory to find or place its files.

use std::path::{Path, PathBuf};

/// The recompiler shipped next to a release host executable.
pub const RELEASE_TOOL: &str = "tools/3dsrecomp.exe";
/// The C compiler shipped with a release host executable.
pub const RELEASE_CLANG: &str = "tools/toolchain/bin/clang.exe";
/// The directory holding the bundled C toolchain in a release.
pub const RELEASE_TOOLCHAIN_BIN: &str = "tools/toolchain/bin";
/// The recompiler built by `tools/3dsrecomp/pin.ps1` in a source checkout.
pub const SOURCE_TOOL: &str = ".build/tools/3dsrecomp/target/release/3dsrecomp.exe";
/// The script that fetches and builds the recompiler in a source checkout.
pub const SOURCE_PIN: &str = "tools/3dsrecomp/pin.ps1";
/// The directory holding code overrides.
pub const OVERRIDES: &str = "overrides";
/// This build's version; release caches live under it so upgrades start isolated.
pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

/// How the host was started: from a packaged release or from a source checkout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Release,
    Source,
}

/// Resolved directories for one running host executable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Layout {
    root: PathBuf,
    mode: Mode,
}

impl Layout {
    /// Resolves the layout from the executable path.
    ///
    /// A directory holding `tools/3dsrecomp.exe` or `overrides/` beside the executable
    /// is a release. Otherwise a source checkout is recognized only when the executable
    /// lives under that checkout's `target` directory (`<root>/target/...`), which
    /// requires `tools/3dsrecomp/pin.ps1` and `overrides/` in `<root>`. The working
    /// directory is never consulted. When neither matches, the executable's directory
    /// is treated as an incomplete release so missing files are reported by their fixed
    /// paths.
    pub fn detect(exe: &Path) -> Self {
        let exe_dir = exe
            .parent()
            .filter(|dir| !dir.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf();
        if has_release_marker(&exe_dir) {
            return Self {
                root: exe_dir,
                mode: Mode::Release,
            };
        }
        if let Some(root) = source_root_under_target(&exe_dir) {
            return Self {
                root,
                mode: Mode::Source,
            };
        }
        Self {
            root: exe_dir,
            mode: Mode::Release,
        }
    }

    /// Resolves the layout of the running host from its own executable path alone.
    pub fn current() -> Self {
        match std::env::current_exe() {
            Ok(exe) => Self::detect(&exe),
            Err(_) => Self {
                root: std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
                mode: Mode::Release,
            },
        }
    }

    /// Whether this layout describes a packaged release rather than a source checkout.
    pub fn is_release(&self) -> bool {
        self.mode == Mode::Release
    }

    #[cfg(test)]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The ROM assumed when `--rom` is not given and the launcher has no saved choice.
    pub fn default_rom(&self) -> PathBuf {
        self.root.join(title_mirai::ROM_FILE)
    }

    /// The recompiler executable for this layout.
    pub fn tool(&self) -> PathBuf {
        match self.mode {
            Mode::Release => self.root.join(RELEASE_TOOL),
            Mode::Source => self.root.join(SOURCE_TOOL),
        }
    }

    /// The bundled C compiler a release build passes to the recompiler.
    pub fn clang(&self) -> PathBuf {
        self.root.join(RELEASE_CLANG)
    }

    /// The directory holding the bundled C toolchain in a release.
    pub fn toolchain_bin(&self) -> PathBuf {
        self.root.join(RELEASE_TOOLCHAIN_BIN)
    }

    /// The directory of source overrides passed to the recompiler.
    pub fn overrides(&self) -> PathBuf {
        self.root.join(OVERRIDES)
    }

    /// The script that fetches and builds the recompiler in a source checkout.
    pub fn source_tool_script(&self) -> PathBuf {
        self.root.join(SOURCE_PIN)
    }

    /// The directory a generated library belongs in for this layout.
    pub fn library_dir(&self) -> Result<PathBuf, String> {
        match self.mode {
            Mode::Source => Ok(self
                .root
                .join(".build")
                .join("recomp")
                .join(title_mirai::GENERATED_DIR)),
            Mode::Release => Ok(cache_root()?
                .join(APP_VERSION)
                .join("recomp")
                .join(title_mirai::GENERATED_DIR)),
        }
    }

    /// The generated library this layout expects when `--lib` is not given.
    pub fn library(&self) -> Result<PathBuf, String> {
        Ok(self.library_dir()?.join(title_mirai::GENERATED_LIB))
    }

    /// Where a rebuild writes its library: `--lib` when given, the layout default otherwise.
    pub fn output(&self, explicit: Option<&Path>) -> Result<PathBuf, String> {
        match explicit {
            Some(path) => Ok(path.to_path_buf()),
            None => self.library(),
        }
    }

    /// Libraries to try in order. `--lib` replaces the default list.
    pub fn library_candidates(&self, explicit: Option<&Path>) -> Result<Vec<PathBuf>, String> {
        if let Some(path) = explicit {
            return Ok(vec![path.to_path_buf()]);
        }
        let mut candidates = vec![self.library()?];
        if self.mode == Mode::Source {
            if let Some(appdata) = std::env::var_os("APPDATA") {
                candidates.push(
                    Path::new(&appdata)
                        .join("3dsrecomp")
                        .join(title_mirai::GENERATED_LIB),
                );
            }
        }
        Ok(candidates)
    }

    /// Files a release needs beside the executable that are missing now.
    pub fn missing_resources(&self) -> Vec<(&'static str, PathBuf)> {
        if self.mode != Mode::Release {
            return Vec::new();
        }
        let mut missing = Vec::new();
        if !self.root.join(RELEASE_TOOL).is_file() {
            missing.push(("recompiler", self.tool()));
        }
        if !self.clang().is_file() {
            missing.push(("C compiler", self.clang()));
        }
        if !self.overrides().is_dir() {
            missing.push(("overrides", self.overrides()));
        }
        missing
    }

    /// A prompt naming every release file that is missing, or `None` when all are present.
    pub fn missing_resources_message(&self) -> Option<String> {
        let missing = self.missing_resources();
        if missing.is_empty() {
            return None;
        }
        let list = missing
            .iter()
            .map(|(what, path)| format!("  {what}: {}", path.display()))
            .collect::<Vec<_>>()
            .join("\n");
        Some(format!(
            "the release directory {} is incomplete; expected files:\n{list}\n\
             keep tools/3dsrecomp.exe, tools/toolchain and overrides beside the host executable",
            self.root.display()
        ))
    }

    /// Prompt used when no candidate library exists.
    pub fn missing_library_message(&self, candidates: &[PathBuf]) -> String {
        let tried = candidates
            .iter()
            .map(|path| format!("  {}", path.display()))
            .collect::<Vec<_>>()
            .join("\n");
        match self.mode {
            Mode::Release => {
                let mut message = format!(
                    "no generated library found, looked in:\n{tried}\n\
                     choose the game ROM in the launcher and select Recompile to build it"
                );
                match self.missing_resources_message() {
                    Some(missing) => {
                        message.push('\n');
                        message.push_str(&missing);
                    }
                    None => message.push_str(&format!(
                        "\nthe build uses {}, {} and {}",
                        self.tool().display(),
                        self.clang().display(),
                        self.overrides().display()
                    )),
                }
                message
            }
            Mode::Source => format!(
                "no generated library found, looked in:\n{tried}\n\
                 run `pwsh scripts/build.ps1 -Dll` first (it builds {} into .build/recomp/{})",
                title_mirai::ROM_FILE,
                title_mirai::GENERATED_DIR
            ),
        }
    }

    /// Prompt used when the configured or default ROM does not exist.
    pub fn missing_rom_message(&self, rom: &Path) -> String {
        match self.mode {
            Mode::Release => format!(
                "game ROM not found: {}\nplace the decrypted Japanese ROM there, or choose it in the launcher",
                rom.display()
            ),
            Mode::Source => format!(
                "game ROM not found: {}\nplace it there or pass --rom <path>",
                rom.display()
            ),
        }
    }

    #[cfg(test)]
    pub(crate) fn release(root: PathBuf) -> Self {
        Self {
            root,
            mode: Mode::Release,
        }
    }

    #[cfg(test)]
    pub(crate) fn source(root: PathBuf) -> Self {
        Self {
            root,
            mode: Mode::Source,
        }
    }
}

/// The per-user directory for generated files, independent of the host's location.
pub fn cache_root() -> Result<PathBuf, String> {
    let dirs = directories::ProjectDirs::from("", "", "mirai-dx").ok_or_else(|| {
        "cannot locate the user cache directory for generated libraries".to_owned()
    })?;
    Ok(dirs.cache_dir().to_path_buf())
}

fn has_release_marker(dir: &Path) -> bool {
    dir.join(RELEASE_TOOL).is_file() || dir.join(OVERRIDES).is_dir()
}

fn is_source_root(dir: &Path) -> bool {
    dir.join(SOURCE_PIN).is_file() && dir.join(OVERRIDES).is_dir()
}

/// A source checkout is recognized only for an executable under its `target` tree.
fn source_root_under_target(exe_dir: &Path) -> Option<PathBuf> {
    for dir in exe_dir.ancestors() {
        if dir.file_name().is_some_and(|name| name == "target") {
            if let Some(root) = dir.parent() {
                if is_source_root(root) {
                    return Some(root.to_path_buf());
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("mirai-paths-{name}-{}", std::process::id()));
        if dir.exists() {
            fs::remove_dir_all(&dir).unwrap();
        }
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write(path: &Path, bytes: &[u8]) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, bytes).unwrap();
    }

    #[test]
    fn release_layout_is_fixed_to_exe_directory() {
        let root = temp("release");
        let checkout = root.join("checkout");
        write(&checkout.join("tools/3dsrecomp/pin.ps1"), b"");
        fs::create_dir_all(checkout.join("overrides")).unwrap();
        // The release sits inside a source checkout, but outside its target tree.
        let app = checkout.join("dist");
        write(&app.join("tools/3dsrecomp.exe"), b"");
        write(&app.join(RELEASE_CLANG), b"");
        fs::create_dir_all(app.join("overrides")).unwrap();

        let exe = app.join("mirai-host.exe");
        let layout = Layout::detect(&exe);
        assert!(layout.is_release());
        assert_eq!(layout.root(), app.as_path());
        assert_eq!(layout.tool(), app.join("tools/3dsrecomp.exe"));
        assert_eq!(layout.clang(), app.join(RELEASE_CLANG));
        assert_eq!(layout.toolchain_bin(), app.join(RELEASE_TOOLCHAIN_BIN));
        assert_eq!(layout.overrides(), app.join("overrides"));
        assert_eq!(layout.default_rom(), app.join(title_mirai::ROM_FILE));
        assert!(layout.missing_resources().is_empty());
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn source_layout_is_recognized_only_under_the_target_tree() {
        let root = temp("target-only");
        let checkout = root.join("repo");
        write(&checkout.join("tools/3dsrecomp/pin.ps1"), b"");
        fs::create_dir_all(checkout.join("overrides")).unwrap();

        for exe in [
            checkout.join("target/debug/mirai-host.exe"),
            checkout.join("target/release/deps/mirai_host-1234.exe"),
        ] {
            let layout = Layout::detect(&exe);
            assert!(!layout.is_release(), "{}", exe.display());
            assert_eq!(layout.root(), checkout.as_path(), "{}", exe.display());
            assert_eq!(layout.overrides(), checkout.join("overrides"));
        }

        // An executable elsewhere in the checkout never selects the source layout.
        for exe in [
            checkout.join("mirai-host.exe"),
            checkout.join("dist/mirai-host.exe"),
        ] {
            let layout = Layout::detect(&exe);
            assert!(layout.is_release(), "{}", exe.display());
            assert_eq!(layout.root(), exe.parent().unwrap(), "{}", exe.display());
        }

        // A target directory whose parent lacks the checkout markers is a release too.
        let unrelated = root.join("other");
        fs::create_dir_all(unrelated.join("target/debug")).unwrap();
        let layout = Layout::detect(&unrelated.join("target/debug/mirai-host.exe"));
        assert!(layout.is_release());
        assert_eq!(layout.root(), unrelated.join("target/debug"));
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn partial_release_reports_its_missing_files() {
        let root = temp("partial");

        let only_overrides = root.join("only-overrides");
        fs::create_dir_all(only_overrides.join("overrides")).unwrap();
        let layout = Layout::detect(&only_overrides.join("mirai-host.exe"));
        assert!(layout.is_release());
        let message = layout.missing_resources_message().unwrap();
        assert!(
            message.contains(&layout.tool().display().to_string()),
            "{message}"
        );
        assert!(message.contains("tools/3dsrecomp.exe"), "{message}");
        assert!(
            message.contains(&layout.clang().display().to_string()),
            "{message}"
        );
        assert!(!message.contains(".ps1"), "{message}");

        let only_tool = root.join("only-tool");
        write(&only_tool.join("tools/3dsrecomp.exe"), b"");
        let layout = Layout::detect(&only_tool.join("mirai-host.exe"));
        assert!(layout.is_release());
        let message = layout.missing_resources_message().unwrap();
        assert!(
            message.contains(&layout.overrides().display().to_string()),
            "{message}"
        );
        assert!(
            message.contains(&layout.clang().display().to_string()),
            "{message}"
        );
        assert!(!message.contains(".ps1"), "{message}");

        // A host with neither marker is still an incomplete release at its own directory.
        let bare = root.join("bare");
        fs::create_dir_all(&bare).unwrap();
        let layout = Layout::detect(&bare.join("mirai-host.exe"));
        assert!(layout.is_release());
        assert_eq!(layout.root(), bare.as_path());
        let names: Vec<_> = layout
            .missing_resources()
            .into_iter()
            .map(|(what, _)| what)
            .collect();
        assert_eq!(names, vec!["recompiler", "C compiler", "overrides"]);

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn source_checkout_keeps_its_build_tree_paths() {
        let root = temp("source");
        let checkout = root.join("repo");
        write(&checkout.join("tools/3dsrecomp/pin.ps1"), b"");
        fs::create_dir_all(checkout.join("overrides")).unwrap();
        let exe = checkout.join("target/debug/mirai-host.exe");

        let layout = Layout::detect(&exe);
        assert!(!layout.is_release());
        assert_eq!(layout.root(), checkout.as_path());
        assert_eq!(
            layout.tool(),
            checkout.join(".build/tools/3dsrecomp/target/release/3dsrecomp.exe")
        );
        assert_eq!(
            layout.library().unwrap(),
            checkout
                .join(".build/recomp")
                .join(title_mirai::GENERATED_DIR)
                .join(title_mirai::GENERATED_LIB)
        );
        assert_eq!(
            layout.library_candidates(None).unwrap()[0],
            layout.library().unwrap()
        );
        assert_eq!(layout.overrides(), checkout.join("overrides"));
        assert_eq!(layout.default_rom(), checkout.join(title_mirai::ROM_FILE));
        assert!(layout.missing_resources().is_empty());
        assert!(layout.missing_resources_message().is_none());
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn missing_library_message_names_the_right_layout() {
        let root = temp("messages");
        let release = Layout::detect(&root.join("mirai-host.exe"));
        assert!(release.is_release());
        let cache = release.library().unwrap();
        assert_eq!(
            cache,
            cache_root()
                .unwrap()
                .join(APP_VERSION)
                .join("recomp")
                .join(title_mirai::GENERATED_DIR)
                .join(title_mirai::GENERATED_LIB)
        );
        assert!(cache
            .components()
            .any(|part| part.as_os_str().to_str() == Some(APP_VERSION)));
        let candidates = release.library_candidates(None).unwrap();
        assert_eq!(candidates, vec![cache.clone()]);
        let message = release.missing_library_message(&candidates);
        assert!(message.contains(&cache.display().to_string()), "{message}");
        assert!(!message.contains("generate.ps1"), "{message}");
        assert!(!message.contains("pwsh"), "{message}");
        assert!(message.contains("3dsrecomp.exe"), "{message}");
        assert!(
            message.contains(&release.clang().display().to_string()),
            "{message}"
        );

        let explicit = root.join("custom.dll");
        assert_eq!(
            release.library_candidates(Some(&explicit)).unwrap(),
            vec![explicit.clone()]
        );
        assert_eq!(release.output(Some(&explicit)).unwrap(), explicit);
        assert_eq!(release.output(None).unwrap(), cache);

        let checkout = root.join("repo");
        write(&checkout.join("tools/3dsrecomp/pin.ps1"), b"");
        fs::create_dir_all(checkout.join("overrides")).unwrap();
        let source = Layout::detect(&checkout.join("target/debug/mirai-host.exe"));
        assert!(!source.is_release());
        let candidates = source.library_candidates(None).unwrap();
        assert_eq!(candidates[0], source.library().unwrap());
        let message = source.missing_library_message(&candidates);
        assert!(message.contains("build.ps1 -Dll"), "{message}");
        assert!(
            message.contains(&source.library().unwrap().display().to_string()),
            "{message}"
        );
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn missing_rom_message_points_at_the_expected_place() {
        let root = temp("rom");
        let release = Layout::release(root.clone());
        let rom = release.default_rom();
        assert_eq!(rom, root.join(title_mirai::ROM_FILE));
        let message = release.missing_rom_message(&rom);
        assert!(message.contains(&rom.display().to_string()), "{message}");
        assert!(message.contains("launcher"), "{message}");

        let source = Layout::source(root.join("repo"));
        let rom = source.default_rom();
        let message = source.missing_rom_message(&rom);
        assert!(message.contains(&rom.display().to_string()), "{message}");
        assert!(message.contains("--rom"), "{message}");
        fs::remove_dir_all(&root).unwrap();
    }
}
