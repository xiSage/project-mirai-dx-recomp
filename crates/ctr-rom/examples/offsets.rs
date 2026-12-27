//! Prints the RomFS location of each file whose path contains the given substring:
//! `path data_size absolute_offset`, so a runtime read can be matched to a file.

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let filter = args
        .get(2)
        .map(|one| one.to_lowercase())
        .unwrap_or_default();
    let path = args.get(1).expect("usage: offsets <rom> [substring]");
    let title = ctr_rom::Title::load(path).expect("the image must load");
    let romfs = title.romfs.as_ref().expect("the title must carry a RomFS");
    println!(
        "romfs data start {:#X} image_offset {:#X}",
        romfs.data_start(),
        romfs.image_offset
    );
    fn walk(romfs: &ctr_rom::RomFs, dir: &ctr_rom::DirEntry, prefix: &str, filter: &str) {
        for (name, file) in romfs.files(dir) {
            let path = format!("{prefix}/{name}");
            if path.to_lowercase().contains(filter) {
                println!(
                    "{path} size={} data_offset={:#X} absolute={:#X}",
                    file.data_size,
                    file.data_offset(),
                    romfs.data_start() + file.data_offset()
                );
            }
        }
        for (name, child) in romfs.subdirs(dir) {
            walk(romfs, &child, &format!("{prefix}/{name}"), filter);
        }
    }
    walk(
        romfs,
        &romfs.root().expect("the root must parse"),
        "",
        &filter,
    );
}
