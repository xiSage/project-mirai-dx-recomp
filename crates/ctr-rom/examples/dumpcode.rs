use ctr_rom::Title;

fn main() {
    let mut args = std::env::args().skip(1);
    let rom = args.next().expect("rom path");
    let out = args.next().expect("output path");
    let title = Title::load(&rom).expect("load rom");
    let code = title.code().expect("read code");
    std::fs::write(&out, &code).expect("write output");
    eprintln!("wrote {} bytes to {out}", code.len());
}
