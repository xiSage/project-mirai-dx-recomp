//! Runs guest instructions the frontend left without a function, one at a time.
//!
//! 3dsrecomp's discovery cannot see every entry: RVCT's relative init array and a
//! function pointer built at run time from a literal plus the pc both name code no
//! absolute pointer names, so the library has no function there and the host's lookup
//! misses. Unwinding on that stops a run over a gap that is not fatal, so the host runs
//! the instructions itself and hands back to generated code the moment the pc lands on
//! an entry it knows. This is the interpreter the map kept optional: the host's, not the
//! generated library's, and only ever entered where the generated code has a hole.

use zakuro_cpu::{Bus, Cpu, Exit, PC};

use crate::mem::Memory;

/// How many instructions one bridged stretch may run before the host calls it a spin.
pub const LIMIT: u64 = 1 << 20;

/// Memory as the interpreter sees it. The pc is only there for the read accounting that
/// blames the code making the access.
pub struct GuestBus<'a> {
    pub memory: &'a mut Memory,
    pub pc: u32,
}

impl Bus for GuestBus<'_> {
    fn read8(&mut self, address: u32) -> u8 {
        self.memory.read_u8(self.pc, address)
    }

    fn read16(&mut self, address: u32) -> u16 {
        self.memory.read_u16(self.pc, address)
    }

    fn read32(&mut self, address: u32) -> u32 {
        self.memory.read_u32(self.pc, address)
    }

    fn write8(&mut self, address: u32, value: u8) {
        self.memory.write_u8(self.pc, address, value)
    }

    fn write16(&mut self, address: u32, value: u16) {
        self.memory.write_u16(self.pc, address, value)
    }

    fn write32(&mut self, address: u32, value: u32) {
        self.memory.write_u32(self.pc, address, value)
    }
}

/// Why a bridged stretch ended.
#[derive(Debug)]
pub enum End {
    /// the pc is an entry the library has code for again
    Entry,
    /// the guest returned out of the top frame
    Returned,
    /// it ran long enough to look like a spin
    Limit,
    /// an instruction the interpreter does not implement
    Undefined { pc: u32, opcode: u32 },
    /// bkpt or halt
    Halted,
    /// an svc inside the stretch parked the thread: the machine goes on with another one
    Parked,
}

/// The interpreter's core, kept across stretches so its cp15 and flags stay warm.
pub struct Bridge {
    cpu: Cpu,
}

impl Default for Bridge {
    fn default() -> Self {
        Bridge { cpu: Cpu::new() }
    }
}

impl Bridge {
    /// Points the interpreter at the guest's registers. The tls is the cp15 thread id
    /// user code reads, and the mode is the one libctru runs in so a supervisor call is
    /// the only thing that changes privilege.
    pub fn enter(&mut self, regs: &[u32; 16], thumb: bool, tls: u32) {
        self.cpu = Cpu::new();
        self.cpu.regs = *regs;
        self.cpu.cpsr.thumb = thumb;
        self.cpu.cp15.thread_id_ro = tls;
        self.cpu.cp15.thread_id_rw = tls;
    }

    /// The pc the next instruction starts at.
    pub fn pc(&self) -> u32 {
        self.cpu.regs[PC]
    }

    /// Whether the next instruction is Thumb.
    pub fn thumb(&self) -> bool {
        self.cpu.cpsr.thumb
    }

    /// Steps one instruction, with the pc it ran at for the report.
    pub fn step(&mut self, memory: &mut Memory) -> (Option<Exit>, u32) {
        let pc = self.cpu.regs[PC];
        let mut bus = GuestBus { memory, pc };
        (zakuro_interp::step(&mut self.cpu, &mut bus), pc)
    }

    /// The registers as they stand, for an svc the host runs in the middle of a stretch.
    pub fn regs(&self) -> [u32; 16] {
        self.cpu.regs
    }

    /// Takes back the registers an svc left behind.
    pub fn resume(&mut self, regs: [u32; 16], thumb: bool) {
        self.cpu.regs = regs;
        self.cpu.cpsr.thumb = thumb;
    }

    /// The guest state after the stretch, as the recomp interface wants it: r15 even,
    /// the set in the flag.
    pub fn leave(&self) -> ([u32; 16], bool) {
        (self.cpu.regs, self.cpu.cpsr.thumb)
    }
}
