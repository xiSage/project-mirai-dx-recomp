//! the ARM11 MPCore (ARMv6K) instruction interpreter
//!
//! split out of `zakuro-cpu`, which now only holds the core's state: anything that doesn't link
//! this crate carries no decoder and none of `arm`/`thumb`/`vfp`'s execution symbols

pub mod arm;
pub mod thumb;
pub mod vfp;

use zakuro_cpu::{Bus, Cpu, Exit, PC};

/// runs up to budget instructions, returning early on anything the caller has to deal w/
pub fn run<B: Bus>(cpu: &mut Cpu, bus: &mut B, budget: u64) -> Exit {
    let end = cpu.cycles.wrapping_add(budget);
    while cpu.cycles < end {
        if cpu.is_halted() {
            return Exit::Halted;
        }
        if let Some(exit) = step(cpu, bus) {
            return exit;
        }
    }
    Exit::Timeout
}

/// runs exactly one instruction
/// always inlined, a call for every instruction the interpreter runs costs it about a tenth,
/// and the compiler's choice flips w/ unrelated changes to its callers
#[inline(always)]
pub fn step<B: Bus>(cpu: &mut Cpu, bus: &mut B) -> Option<Exit> {
    cpu.cycles += 1;
    if cpu.cpsr.thumb {
        let addr = cpu.regs[PC];
        let opcode = bus.fetch16(addr) as u32;
        cpu.regs[PC] = addr.wrapping_add(4);
        let exit = thumb::execute(cpu, bus, opcode);
        if !cpu.take_branched() {
            cpu.regs[PC] = addr.wrapping_add(2);
        }
        exit
    } else {
        let addr = cpu.regs[PC];
        let opcode = bus.fetch32(addr);
        cpu.regs[PC] = addr.wrapping_add(8);
        let exit = arm::execute(cpu, bus, opcode);
        if !cpu.take_branched() {
            cpu.regs[PC] = addr.wrapping_add(4);
        }
        exit
    }
}
