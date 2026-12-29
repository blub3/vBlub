//! Which memory an instruction accesses.

use vblub_ppc::{Cpu, instruction::Instruction};

pub struct MemoryOperand {
    pub address: u32,
    pub bytes: u32,
    pub store: bool,
}

/// Bytes and direction of the instruction with opcode 31 and this extended
/// opcode. Strings and `dcbz` are not here.
pub fn indexed_access(extended_opcode: u32) -> Option<(u32, bool)> {
    Some(match extended_opcode {
        23 | 55 | 20 | 534 | 535 | 567 => (4, false),
        87 | 119 => (1, false),
        279 | 311 | 343 | 375 | 790 => (2, false),
        599 | 631 => (8, false),
        151 | 183 | 150 | 662 | 663 | 695 | 983 => (4, true),
        215 | 247 => (1, true),
        407 | 439 | 918 => (2, true),
        727 | 759 => (8, true),
        // dcbst, dcbf
        54 | 86 => (1, false),
        // AltiVec
        7 | 39 | 71 | 103 | 359 => (16, false),
        135 | 167 | 199 | 231 | 487 => (16, true),
        _ => return None,
    })
}

fn is_altivec(extended_opcode: u32) -> bool {
    matches!(
        extended_opcode,
        7 | 39 | 71 | 103 | 359 | 135 | 167 | 199 | 231 | 487
    )
}

/// Whether the instruction raises an exception, before it looks for the page,
/// if its address is not a multiple of four
pub fn needs_alignment(i: Instruction) -> bool {
    match i.opcode() {
        // lmw, stmw, floating point
        46..=55 => true,
        // lwarx, stwcx., stfiwx, floating point
        31 => matches!(
            i.extended_opcode(),
            20 | 150 | 983 | 535 | 567 | 599 | 631 | 663 | 695 | 727 | 759
        ),
        _ => false,
    }
}

/// The access of `i` with the present registers, or None if it is no load or
/// store.
pub fn memory_operand(cpu: &Cpu, i: Instruction) -> Option<MemoryOperand> {
    let base = if i.ra() == 0 { 0 } else { cpu.gpr[i.ra()] };
    let opcode = i.opcode();
    if opcode != 31 {
        let (bytes, store) = match opcode {
            32 | 33 | 48 | 49 => (4, false),
            34 | 35 => (1, false),
            36 | 37 | 52 | 53 => (4, true),
            38 | 39 => (1, true),
            40..=43 => (2, false),
            44 | 45 => (2, true),
            46 | 47 => (4 * (32 - i.rd() as u32), opcode == 47),
            50 | 51 => (8, false),
            54 | 55 => (8, true),
            _ => return None,
        };
        let address = base.wrapping_add(i.simm());
        return Some(MemoryOperand {
            address,
            bytes,
            store,
        });
    }
    let address = base.wrapping_add(cpu.gpr[i.rb()]);
    let extended = i.extended_opcode();
    let immediate_length = if i.sh() == 0 { 32 } else { i.sh() };
    let (address, bytes, store) = match extended {
        // lswx, lswi, stswx, stswi
        533 | 661 => (address, cpu.xer.count.into(), extended == 661),
        597 | 725 => (base, immediate_length, extended == 725),
        // dcbz
        1014 => (address & !31, 32, true),
        _ => {
            let (bytes, store) = indexed_access(extended)?;
            let address = if is_altivec(extended) {
                address & !15
            } else {
                address
            };
            (address, bytes, store)
        }
    };
    Some(MemoryOperand {
        address,
        bytes,
        store,
    })
}
