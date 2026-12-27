//! Writable archives. Directories are keyed by archive id and path, not by handles that get
//! reassigned on every launch.
use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

pub(super) struct Archive {
    dir: Option<PathBuf>,
    pub(super) files: BTreeMap<String, Vec<u8>>,
}

// Keep the legacy hexadecimal naming. Slashes and other characters in guest paths never take
// part in host path resolution.
fn hex_name(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut name = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        write!(name, "{byte:02X}").unwrap();
    }
    name
}

fn guest_path(name: &str) -> Option<String> {
    if !name.is_ascii() || !name.len().is_multiple_of(2) {
        return None;
    }
    let bytes: Vec<u8> = (0..name.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&name[i..i + 2], 16).ok())
        .collect::<Option<_>>()?;
    String::from_utf8(bytes).ok()
}

impl Archive {
    pub(super) fn open(root: Option<&Path>, id: u32, kind: u32, path: &[u8]) -> io::Result<Self> {
        let mut files = BTreeMap::new();
        let Some(root) = root else {
            return Ok(Self { dir: None, files });
        };
        let mut dir = root.join(format!("{id:08X}-{}", hex_name(path)));
        // PATH_EMPTY's placeholder byte is not a save identifier. Reuse an existing legacy
        // directory when one is present.
        if kind == 1 {
            let empty = root.join(format!("{id:08X}-"));
            if empty.try_exists()? || !dir.try_exists()? {
                dir = empty;
            }
        }
        if dir.try_exists()? {
            for entry in fs::read_dir(&dir)? {
                let entry = entry?;
                if let Some(path) = entry.file_name().to_str().and_then(guest_path) {
                    files.insert(path, fs::read(entry.path())?);
                }
            }
            eprintln!(
                "fs:USER OpenArchive: {} file(s) restored from {}",
                files.len(),
                dir.display()
            );
        }
        Ok(Self {
            dir: Some(dir),
            files,
        })
    }

    /// Write a temporary file in the same directory, then replace the old save. On failure both
    /// disk and memory keep the previous write.
    pub(super) fn put(&mut self, path: &str, data: Vec<u8>) -> io::Result<()> {
        if let Some(dir) = &self.dir {
            fs::create_dir_all(dir)?;
            let dest = dir.join(hex_name(path.as_bytes()));
            let tmp = dest.with_extension(format!("{}.tmp", std::process::id()));
            let mut file = fs::File::create_new(&tmp)?;
            let result = file.write_all(&data);
            drop(file);
            if let Err(error) = result.and_then(|()| fs::rename(&tmp, &dest)) {
                let _ = fs::remove_file(&tmp);
                return Err(error);
            }
        }
        self.files.insert(path.to_owned(), data);
        Ok(())
    }

    pub(super) fn delete(&mut self, path: &str) -> io::Result<()> {
        if let Some(dir) = &self.dir {
            if self.files.contains_key(path) {
                fs::remove_file(dir.join(hex_name(path.as_bytes())))?;
            }
        }
        self.files.remove(path);
        Ok(())
    }
}
