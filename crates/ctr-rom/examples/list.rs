//! Lists a RomFS tree from a decrypted cart image: `list <rom> [substring]`.
//! A diagnostic tool; not part of the host.

use ctr_rom::{DirEntry, RomFs};

fn walk(tree: &RomFs, dir: &DirEntry, prefix: &str, filter: &str) {
    for (_, file) in tree.files(dir) {
        let path = if prefix.is_empty() {
            format!("/{}", file.name)
        } else {
            format!("{prefix}/{}", file.name)
        };
        if filter.is_empty() || path.to_lowercase().contains(filter) {
            println!("{} {}", path, file.data_size);
        }
    }
    for (_, child) in tree.subdirs(dir) {
        let name = if child.name.is_empty() {
            prefix.to_string()
        } else {
            format!("{prefix}/{}", child.name)
        };
        walk(tree, &child, &name, filter);
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let path = args.get(1).expect("usage: list <rom> [substring]");
    let filter = args
        .get(2)
        .map(|text| text.to_lowercase())
        .unwrap_or_default();
    let title = ctr_rom::Title::load(path).expect("the image must load");
    let tree = title.romfs.as_ref().expect("the image has a RomFS");
    let root = tree.root().expect("the RomFS has a root");
    walk(tree, &root, "", &filter);
}
