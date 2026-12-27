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

// Never join a guest path onto the host filesystem. Accept only the camera's
// fixed DCF naming scheme and include the roll to distinguish repeated numbers.
fn photo_name(path: &str) -> Option<String> {
    let (roll, file) = path.strip_prefix("/DCIM/")?.split_once('/')?;
    let number = file.strip_prefix("HNI_")?.strip_suffix(".JPG")?;
    if roll.len() != 8
        || !roll.bytes().all(|c| c.is_ascii_alphanumeric())
        || number.len() != 4
        || !number.bytes().all(|c| c.is_ascii_digit())
    {
        return None;
    }
    Some(format!("{roll}-{file}"))
}

pub(super) fn export_photos(root: &Path) -> io::Result<PathBuf> {
    let album = root.join("photos");
    fs::create_dir_all(&album)?;
    let card = root.join("00000009-");
    if !card.try_exists()? {
        return Ok(album);
    }
    for entry in fs::read_dir(card)? {
        let entry = entry?;
        let Some(name) = entry
            .file_name()
            .to_str()
            .and_then(guest_path)
            .as_deref()
            .and_then(photo_name)
        else {
            continue;
        };
        let dest = album.join(name);
        if !entry.file_type()?.is_file() || dest.try_exists()? {
            continue;
        }
        let data = fs::read(entry.path())?;
        if data.starts_with(&[0xff, 0xd8, 0xff]) {
            let mut file = fs::File::create_new(&dest)?;
            if let Err(err) = file.write_all(&data) {
                drop(file);
                let _ = fs::remove_file(dest);
                return Err(err);
            }
        }
    }
    Ok(album)
}

#[test]
fn only_camera_files_are_exported() {
    assert_eq!(
        photo_name("/DCIM/100NIN03/HNI_0002.JPG").as_deref(),
        Some("100NIN03-HNI_0002.JPG")
    );
    assert_eq!(photo_name("/DCIM/100NIN03/../HNI_0002.JPG"), None);
    assert_eq!(photo_name("/DCIM/100NIN03/HNI_00:2.JPG"), None);
    assert_eq!(photo_name("/Nintendo 3DS/Private/phtcache.bin"), None);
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
