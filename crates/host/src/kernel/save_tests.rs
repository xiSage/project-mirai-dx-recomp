use super::*;

const BASE: u32 = 0x0FF0_0000;
const NAME: u32 = BASE + 0x100;
const DATA: u32 = BASE + 0x200;
const SAVE: &[u8] = b"/bk_m2r.bin\0";
const LEN: u32 = SAVE.len() as u32;
const DESC: u32 = (LEN << 14) | 2;

// Call the service dispatcher with the arguments the game actually sends. Tests use handle 0
// to mean fs:USER.
fn ipc(kernel: &mut Kernel, mem: &mut Memory, handle: u32, words: &[u32]) -> [u32; 3] {
    let buf = CommandBuffer { base: BASE, pc: 0 };
    for (i, &word) in words.iter().enumerate() {
        buf.set(mem, i as u32, word);
    }
    // SAFETY: Context holds only integers and raw pointers; these commands touch only registers.
    let mut ctx: Context = unsafe { std::mem::zeroed() };
    ctx.r[0] = handle;
    let service = if handle == 0 { "fs:USER" } else { "file:FILE" };
    kernel.service_request(service, BASE, mem, &mut ctx);
    [buf.get(mem, 1), buf.get(mem, 2), buf.get(mem, 3)]
}

#[test]
fn main_save_survives_restart_until_deleted() {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("mirai-save-{}-{stamp}", std::process::id()));
    std::fs::create_dir(&root).unwrap();
    let boot = || {
        let mut kernel = Kernel {
            archive_root: Some(root.clone()),
            ..Kernel::default()
        };
        let mut mem = Memory::new();
        mem.map("save IPC", BASE, vec![0; PAGE_SIZE], true);
        mem.write(0, NAME, SAVE);
        let mount = [0x080C_00C2, 4, 1, 1, 0x4002, NAME + LEN];
        let [result, lo, hi] = ipc(&mut kernel, &mut mem, 0, &mount);
        assert_eq!(result, 0);
        (kernel, mem, lo, hi)
    };

    let (mut kernel, mut mem, lo, hi) = boot();
    let open = |flags| [0x0802_01C2, 0, lo, hi, 3, LEN, flags, 0, DESC, NAME];
    assert_eq!(ipc(&mut kernel, &mut mem, 0, &open(1))[0], FS_NOT_FOUND);
    assert_eq!(ipc(&mut kernel, &mut mem, 0, &open(2))[0], FS_NOT_FOUND);
    let [result, _, file] = ipc(&mut kernel, &mut mem, 0, &open(6));
    assert_eq!(result, 0);
    mem.write(0, DATA, b"save");
    let write = [0x0803_0102, 0, 0, 4, 1, 0x4A, DATA];
    assert_eq!(ipc(&mut kernel, &mut mem, file, &write)[..2], [0, 4]);
    // A failed write must not report success, nor leave data that never reached disk in memory.
    let blocked = root
        .join("00000004-")
        .join(format!("2F626B5F6D32722E62696E.{}.tmp", std::process::id()));
    std::fs::create_dir(&blocked).unwrap();
    mem.write(0, DATA, b"lost");
    assert_eq!(ipc(&mut kernel, &mut mem, file, &write)[0], FS_IO_ERROR);
    std::fs::remove_dir(blocked).unwrap();
    let read = [0x0802_00C2, 0, 0, 4, 0x4C, DATA];
    assert_eq!(ipc(&mut kernel, &mut mem, file, &read)[..2], [0, 4]);
    assert_eq!(mem.peek(DATA, 4), b"save");
    assert_eq!(ipc(&mut kernel, &mut mem, file, &[0x0808_0000])[0], 0);
    // Reopening an existing file with WRITE | CREATE must not truncate its contents.
    let [result, _, file] = ipc(&mut kernel, &mut mem, 0, &open(6));
    assert_eq!(result, 0);
    assert_eq!(ipc(&mut kernel, &mut mem, file, &[0x0804_0000]), [0, 4, 0]);
    drop((kernel, mem));

    let (mut kernel, mut mem, lo, hi) = boot();
    let read_only = [0x0802_01C2, 0, lo, hi, 3, LEN, 1, 0, DESC, NAME];
    let [result, _, file] = ipc(&mut kernel, &mut mem, 0, &read_only);
    assert_eq!(result, 0);
    assert_eq!(ipc(&mut kernel, &mut mem, file, &read)[..2], [0, 4]);
    assert_eq!(mem.peek(DATA, 4), b"save");
    assert_eq!(ipc(&mut kernel, &mut mem, file, &[0x0808_0000])[0], 0);
    // DeleteFile's path pointer is at index 7, not 8.
    let delete = [0x0804_0142, 0, lo, hi, 3, LEN, DESC, NAME];
    assert_eq!(ipc(&mut kernel, &mut mem, 0, &delete)[0], 0);
    assert_eq!(ipc(&mut kernel, &mut mem, 0, &read_only)[0], FS_NOT_FOUND);
    drop((kernel, mem));

    let (mut kernel, mut mem, lo, hi) = boot();
    let read_only = [0x0802_01C2, 0, lo, hi, 3, LEN, 1, 0, DESC, NAME];
    assert_eq!(ipc(&mut kernel, &mut mem, 0, &read_only)[0], FS_NOT_FOUND);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn archive_root_isolates_headless_runs_unless_explicitly_overridden() {
    use crate::archive_root;
    use std::path::PathBuf;

    assert_eq!(archive_root(false, None).unwrap(), None);
    let default = archive_root(true, None).unwrap().unwrap();
    assert!(default.is_absolute());
    assert!(default.ends_with("saves/000400000014A800"));
    for windowed in [false, true] {
        let custom = PathBuf::from("my-test-saves");
        assert_eq!(
            archive_root(windowed, Some(custom.clone())).unwrap(),
            Some(custom)
        );
    }
}

#[test]
fn name_reaches_both_the_shared_block_and_the_apt_receiver() {
    let mut kernel = Kernel::default();
    let mut mem = Memory::new();
    mem.map("keyboard", BASE, vec![0; PAGE_SIZE], true);
    // SAFETY: Context holds only integers and raw pointers; these commands touch only registers
    // and TLS.
    let mut ctx: Context = unsafe { std::mem::zeroed() };
    ctx.r[..4].copy_from_slice(&[3, BASE, PAGE_SIZE as u32, 3]);
    kernel.create_memory_block(&mut ctx);
    let block = ctx.r[1];
    assert!(matches!(
        kernel.get(block),
        Some(Object::MemoryBlock {
            size: 4096,
            mapped: Some(BASE)
        })
    ));
    kernel.apt.keyboard = Some(Keyboard {
        config: vec![0; KEYBOARD_CONFIG],
        block,
        text: "RIN7".into(),
    });
    assert!(kernel.keyboard_finish(&mut mem));
    assert_eq!(mem.peek(BASE, 10), b"R\0I\0N\x007\0\0\0");

    let receiver = BASE + 0x400;
    let buf = CommandBuffer {
        base: BASE + 0x80,
        pc: 0,
    };
    ctx.tls = BASE;
    mem.write_u32(0, BASE + 0x180, (KEYBOARD_CONFIG as u32) << 14 | 2);
    mem.write_u32(0, BASE + 0x184, receiver);
    for command in [0x000E, 0x000D] {
        buf.set(&mut mem, 0, CommandBuffer::header(command, 2, 0));
        buf.set(&mut mem, 1, 0x300);
        buf.set(&mut mem, 2, KEYBOARD_CONFIG as u32);
        kernel.service_request("APT:A", buf.base, &mut mem, &mut ctx);
        assert_eq!(buf.get(&mut mem, 1), 0);
        assert_eq!(buf.get(&mut mem, 8), receiver);
        assert_eq!(mem.read_u16(0, receiver + 0x148), 4);
        assert_eq!(kernel.apt.parameter.is_some(), command == 0x000E);
    }
}
