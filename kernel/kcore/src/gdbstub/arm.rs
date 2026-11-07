//! Where an AArch32 instruction can go next, for a step done by breakpoints. Zephyr's Cortex-A stub
//! steps by a breakpoint that matches any address but the PC's, which QEMU doesn't have: it says
//! "address mismatch breakpoint types not implemented". So the stub puts a breakpoint after the
//! instruction, and another where it may branch to, and whichever is reached first is the step.
//!
//! In Arm state that's every instruction that can write the PC: B, BL and BLX by an immediate, BX and
//! BLX by a register, LDR into the PC, LDM and POP with the PC, and data processing into the PC by an
//! immediate or a shifted register. Its condition isn't looked at: a conditional one gets both. In
//! Thumb state, which nothing the kernel builds is in, only the next instruction is found, by its
//! length, so a step of a Thumb branch runs on.

/// GDB's kinds of breakpoint: a Thumb one and an Arm one, by their lengths.
pub const KIND_THUMB: usize = 2;
pub const KIND_ARM: usize = 4;

/// CPSR's T bit.
pub const CPSR_THUMB: u32 = 1 << 5;
const CPSR_CARRY: u32 = 1 << 29;

/// The PC as an instruction reads it: 8 past itself in Arm state.
fn read_reg(regs: &[u32; 16], pc: u32, n: u32) -> u32 {
    if n == 15 { pc.wrapping_add(8) } else { regs[n as usize] }
}

/// Where a write of `value` to the PC goes, and in which state: as BX, which on Armv7 is what LDR,
/// LDM and the ALU's writes to the PC do in Arm state.
fn interworking(value: u32) -> (u32, usize) {
    if value & 1 != 0 {
        (value & !1, KIND_THUMB)
    } else {
        (value & !3, KIND_ARM)
    }
}

fn sign_extend_24(value: u32) -> u32 {
    ((value << 8) as i32 >> 8) as u32
}

/// A register shifted by an amount, as the shifter does it, with RRX for ROR by 0.
fn shift(value: u32, kind: u32, amount: u32, by_register: bool, carry: bool) -> u32 {
    match (kind, amount) {
        (_, 0) if by_register => value,
        (0, amount) => {
            if amount >= 32 {
                0
            } else {
                value << amount
            }
        }
        (1, 0) => 0,
        (1, amount) => {
            if amount >= 32 {
                0
            } else {
                value >> amount
            }
        }
        (2, 0) => ((value as i32) >> 31) as u32,
        (2, amount) => ((value as i32) >> amount.min(31)) as u32,
        (3, 0) => (value >> 1) | (u32::from(carry) << 31),
        (_, amount) => value.rotate_right(amount % 32),
    }
}

/// The next instruction after the one at `pc`, and where it may branch to instead, in Arm or Thumb
/// state by `cpsr`. `insn` is the word at `pc`, and `read` reads others, for LDR and LDM.
pub fn next_pcs(
    pc: u32,
    insn: u32,
    regs: &[u32; 16],
    cpsr: u32,
    mut read: impl FnMut(u32) -> Option<u32>,
) -> [Option<(u32, usize)>; 2] {
    if cpsr & CPSR_THUMB != 0 {
        // The first halfword says whether there's a second.
        let first = insn & 0xffff;
        let len = if first >> 11 >= 0b11101 { 4 } else { 2 };
        return [Some((pc.wrapping_add(len), KIND_THUMB)), None];
    }
    let next = (pc.wrapping_add(4), KIND_ARM);
    let condition = insn >> 28;
    let carry = cpsr & CPSR_CARRY != 0;
    let target = if condition == 0xf {
        // BLX by an immediate, to Thumb; the rest of this space doesn't branch.
        (insn & 0x0e00_0000 == 0x0a00_0000).then(|| {
            let offset = sign_extend_24(insn & 0x00ff_ffff) << 2 | (insn >> 24 & 1) << 1;
            (pc.wrapping_add(8).wrapping_add(offset), KIND_THUMB)
        })
    } else if insn & 0x0e00_0000 == 0x0a00_0000 {
        // B and BL.
        let offset = sign_extend_24(insn & 0x00ff_ffff) << 2;
        Some((pc.wrapping_add(8).wrapping_add(offset), KIND_ARM))
    } else if insn & 0x0fff_ffd0 == 0x012f_ff10 {
        // BX and BLX by a register.
        Some(interworking(read_reg(regs, pc, insn & 0xf)))
    } else if insn & 0x0c50_f000 == 0x0410_f000 && !(insn & 1 << 25 != 0 && insn & 1 << 4 != 0) {
        // LDR into the PC, by an immediate or a shifted register.
        let base = read_reg(regs, pc, insn >> 16 & 0xf);
        let offset = if insn & 1 << 25 == 0 {
            insn & 0xfff
        } else {
            shift(
                read_reg(regs, pc, insn & 0xf),
                insn >> 5 & 3,
                insn >> 7 & 0x1f,
                false,
                carry,
            )
        };
        let indexed = if insn & 1 << 23 != 0 {
            base.wrapping_add(offset)
        } else {
            base.wrapping_sub(offset)
        };
        let address = if insn & 1 << 24 != 0 { indexed } else { base };
        read(address).map(interworking)
    } else if insn & 0x0e10_8000 == 0x0810_8000 {
        // LDM with the PC among its registers, which is the highest, so the last word.
        let base = read_reg(regs, pc, insn >> 16 & 0xf);
        let count = (insn & 0xffff).count_ones();
        let address = match (insn & 1 << 24 != 0, insn & 1 << 23 != 0) {
            (false, true) => base.wrapping_add(4 * (count - 1)),
            (true, true) => base.wrapping_add(4 * count),
            (false, false) => base,
            (true, false) => base.wrapping_sub(4),
        };
        read(address).map(interworking)
    } else if insn & 0x0c00_f000 == 0x0000_f000 {
        data_processing(pc, insn, regs, carry)
    } else {
        None
    };
    match target {
        // Always taken, so there's nowhere else to go.
        Some(target) if condition == 0xe || condition == 0xf => [Some(target), None],
        Some(target) if target.0 == next.0 => [Some(next), None],
        Some(target) => [Some(next), Some(target)],
        None => [Some(next), None],
    }
}

/// An ALU instruction with the PC as its destination, if that's what `insn` is.
fn data_processing(pc: u32, insn: u32, regs: &[u32; 16], carry: bool) -> Option<(u32, usize)> {
    let immediate = insn & 1 << 25 != 0;
    let opcode = insn >> 21 & 0xf;
    // TST, TEQ, CMP and CMN write no register, and without S they're other instructions entirely.
    if (8..=11).contains(&opcode) {
        return None;
    }
    // Multiplies and the extra loads and stores.
    if !immediate && insn & 1 << 4 != 0 && insn & 1 << 7 != 0 {
        return None;
    }
    let operand = if immediate {
        (insn & 0xff).rotate_right((insn >> 8 & 0xf) * 2)
    } else if insn & 1 << 4 != 0 {
        let amount = read_reg(regs, pc, insn >> 8 & 0xf) & 0xff;
        shift(read_reg(regs, pc, insn & 0xf), insn >> 5 & 3, amount, true, carry)
    } else {
        shift(
            read_reg(regs, pc, insn & 0xf),
            insn >> 5 & 3,
            insn >> 7 & 0x1f,
            false,
            carry,
        )
    };
    let first = read_reg(regs, pc, insn >> 16 & 0xf);
    let carry = u32::from(carry);
    let value = match opcode {
        0 => first & operand,
        1 => first ^ operand,
        2 => first.wrapping_sub(operand),
        3 => operand.wrapping_sub(first),
        4 => first.wrapping_add(operand),
        5 => first.wrapping_add(operand).wrapping_add(carry),
        6 => first.wrapping_sub(operand).wrapping_sub(1 - carry),
        7 => operand.wrapping_sub(first).wrapping_sub(1 - carry),
        12 => first | operand,
        13 => operand,
        14 => first & !operand,
        _ => !operand,
    };
    Some(interworking(value))
}

#[cfg(test)]
mod tests {
    use super::*;

    const PC: u32 = 0x4000_1000;

    fn regs() -> [u32; 16] {
        let mut regs = [0; 16];
        for (n, reg) in regs.iter_mut().enumerate() {
            *reg = 0x4000_2000 + n as u32 * 0x100;
        }
        regs[15] = PC;
        regs
    }

    fn next(insn: u32) -> [Option<(u32, usize)>; 2] {
        next_pcs(PC, insn, &regs(), 0x1d3, |address| Some(address ^ 0x10))
    }

    #[test]
    fn plain_instructions_go_on() {
        // mov r0, #1; str r1, [sp]; ldr r0, [r1]; add r0, r1, r2
        for insn in [0xe3a0_0001, 0xe58d_1000, 0xe591_0000, 0xe081_0002] {
            assert_eq!(next(insn), [Some((PC + 4, KIND_ARM)), None], "{insn:#x}");
        }
    }

    #[test]
    fn branches() {
        // b .+0x100: the offset is from PC + 8.
        assert_eq!(next(0xea00_003e), [Some((PC + 0x100, KIND_ARM)), None]);
        // bl .-8
        assert_eq!(next(0xebff_fffc), [Some((PC - 8, KIND_ARM)), None]);
        // beq .+0x100: either.
        assert_eq!(
            next(0x0a00_003e),
            [Some((PC + 4, KIND_ARM)), Some((PC + 0x100, KIND_ARM))]
        );
        // blx .+0x102, to Thumb, by H.
        assert_eq!(next(0xfb00_003e), [Some((PC + 0x102, KIND_THUMB)), None]);
    }

    #[test]
    fn by_register() {
        // bx lr
        assert_eq!(next(0xe12f_ff1e), [Some((regs()[14], KIND_ARM)), None]);
        // blx r3, to Thumb when its low bit is set.
        let mut r = regs();
        r[3] |= 1;
        assert_eq!(
            next_pcs(PC, 0xe12f_ff33, &r, 0x1d3, |_| None),
            [Some((r[3] & !1, KIND_THUMB)), None]
        );
        // mov pc, lr
        assert_eq!(next(0xe1a0_f00e), [Some((regs()[14], KIND_ARM)), None]);
        // add pc, pc, r0, lsl #2: a jump table, from PC + 8.
        assert_eq!(next(0xe08f_f100), [Some((PC + 8 + (regs()[0] << 2), KIND_ARM)), None]);
        // subs pc, lr, #4
        assert_eq!(next(0xe25e_f004), [Some((regs()[14] - 4, KIND_ARM)), None]);
    }

    #[test]
    fn loads_into_the_pc() {
        // pop {r4, pc}: the second word at sp.
        let sp = regs()[13];
        assert_eq!(next(0xe8bd_8010), [Some(((sp + 4) ^ 0x10, KIND_ARM)), None]);
        // ldmdb r11, {r4, r11, sp, pc}: the word just below.
        assert_eq!(next(0xe91b_a810), [Some(((regs()[11] - 4) ^ 0x10, KIND_ARM)), None]);
        // ldr pc, [sp], #4
        assert_eq!(next(0xe49d_f004), [Some((sp ^ 0x10, KIND_ARM)), None]);
        // ldr pc, [pc, #-4]
        assert_eq!(next(0xe51f_f004), [Some(((PC + 4) ^ 0x10, KIND_ARM)), None]);
        // ldr pc, [r1, r2, lsl #2]
        let address = regs()[1] + (regs()[2] << 2);
        assert_eq!(next(0xe791_f102), [Some((address ^ 0x10, KIND_ARM)), None]);
        // ldrne pc, [r0]: either.
        assert_eq!(
            next(0x1590_f000),
            [Some((PC + 4, KIND_ARM)), Some((regs()[0] ^ 0x10, KIND_ARM))]
        );
    }

    #[test]
    fn not_into_the_pc() {
        // cmp pc, r0; mul r0, r1, r2 (with Rd 15 as an encoding would put it); ldrb pc, [r0]
        for insn in [0xe15f_0000, 0xe000_f291, 0xe5d0_f000] {
            assert_eq!(next(insn), [Some((PC + 4, KIND_ARM)), None], "{insn:#x}");
        }
    }

    #[test]
    fn thumb_by_length() {
        let thumb = 0x1d3 | CPSR_THUMB;
        // movs r0, #1
        assert_eq!(
            next_pcs(PC, 0x2001, &regs(), thumb, |_| None),
            [Some((PC + 2, KIND_THUMB)), None]
        );
        // bl, whose first half is 0xf000
        assert_eq!(
            next_pcs(PC, 0xf800_f000, &regs(), thumb, |_| None),
            [Some((PC + 4, KIND_THUMB)), None]
        );
    }
}
