use ctr_rom::Title;

fn main() {
    let mut args = std::env::args().skip(1);
    let rom = args.next().expect("rom path");
    let path = args.next().expect("romfs path");
    let out = args.next().expect("output path");
    let title = Title::load(&rom).expect("load rom");
    let romfs = title.romfs.as_ref().expect("romfs");
    let file = romfs.lookup(&path).expect("lookup");
    let bytes = title
        .read_romfs(&file, 0, file.data_size as usize)
        .expect("read file");
    std::fs::write(&out, &bytes).expect("write output");
    eprintln!("wrote {} bytes to {out}", bytes.len());
}
