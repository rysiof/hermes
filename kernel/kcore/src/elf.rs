//! Reading a loadable module: a parser and relocator for untrusted ELF images, in safe code.
//!
//! Nothing in the image is believed. Every offset, size and address is checked against what
//! it refers to, so a bad image produces an error, and writes only ever land in the memory
//! lent to [`relocate`]. Symbols are not resolved against anything outside the module: it
//! can't import from the kernel by name, which is why a driver gets a table of functions.
//!
//! Modules come in two shapes, because precompiled `core` doesn't allow one everywhere:
//!
//! - Position independent, with a dynamic section whose relocations this applies.
//! - Linked at zero with `--emit-relocs`, keeping the static relocations in section headers.
//!   Most of those are PC-relative and survive moving the whole image unchanged. Those that
//!   aren't get the load address added. An instruction holding only the top half of an
//!   address needs the same, and one holding the bottom half needs nothing, provided the load
//!   address is aligned enough to have no bits there: see [`Machine::base_align`].

use crate::pagetable::PAGE_SIZE;

/// A CPU modules can be built for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Machine {
    Riscv32,
    Riscv64,
    Aarch64,
    ArmThumb,
    /// 32-bit Arm in Arm state, as on the A and R profiles.
    Arm,
    /// 32-bit x86.
    X86,
    X86_64,
}

impl Machine {
    /// The machine this code is compiled for, if modules can be built for it.
    pub const fn native() -> Self {
        #[cfg(target_arch = "riscv32")]
        return Self::Riscv32;
        #[cfg(target_arch = "riscv64")]
        return Self::Riscv64;
        #[cfg(target_arch = "aarch64")]
        return Self::Aarch64;
        #[cfg(all(target_arch = "arm", not(arm_state)))]
        return Self::ArmThumb;
        #[cfg(all(target_arch = "arm", arm_state))]
        return Self::Arm;
        #[cfg(target_arch = "x86")]
        return Self::X86;
        #[cfg(not(any(
            target_arch = "riscv32",
            target_arch = "riscv64",
            target_arch = "aarch64",
            target_arch = "arm",
            target_arch = "x86"
        )))]
        return Self::X86_64;
    }

    const fn is_64(self) -> bool {
        !matches!(self, Self::Riscv32 | Self::ArmThumb | Self::Arm | Self::X86)
    }

    const fn elf_machine(self) -> u16 {
        match self {
            Self::Riscv32 | Self::Riscv64 => 243,
            Self::Aarch64 => 183,
            Self::ArmThumb | Self::Arm => 40,
            Self::X86 => 3,
            Self::X86_64 => 62,
        }
    }

    /// What a module's load address must be a multiple of.
    pub const fn base_align(self) -> usize {
        match self {
            // MOVW/MOVT split addresses at 16 bits.
            Self::ArmThumb | Self::Arm => 64 * 1024,
            _ => PAGE_SIZE,
        }
    }

    const fn dynamic_reloc(self, kind: u32) -> DynamicReloc {
        match (self, kind) {
            (Self::Riscv32 | Self::Riscv64, 3) => DynamicReloc::Relative,
            (Self::Riscv32, 1) | (Self::Riscv64, 2) | (Self::Riscv32 | Self::Riscv64, 5) => DynamicReloc::Symbol,
            (Self::Aarch64, 1027) => DynamicReloc::Relative,
            (Self::Aarch64, 257 | 1025 | 1026) => DynamicReloc::Symbol,
            (Self::ArmThumb | Self::Arm, 23) => DynamicReloc::Relative,
            (Self::ArmThumb | Self::Arm, 2 | 21 | 22) => DynamicReloc::Symbol,
            // R_386_RELATIVE, and R_386_32, GLOB_DAT and JUMP_SLOT, with their addends in place.
            (Self::X86, 8) => DynamicReloc::Relative,
            (Self::X86, 1 | 6 | 7) => DynamicReloc::Symbol,
            (Self::X86_64, 8) => DynamicReloc::Relative,
            (Self::X86_64, 1 | 6 | 7) => DynamicReloc::Symbol,
            (_, 0) => DynamicReloc::None,
            _ => DynamicReloc::Unknown,
        }
    }

    const fn static_reloc(self, kind: u32) -> StaticReloc {
        use StaticReloc::{AddWord, HighHalfArm, HighHalfRiscv, HighHalfThumb, Keep, Unknown};
        match self {
            Self::Riscv32 => match kind {
                1 => AddWord,
                26 => HighHalfRiscv,
                // The low half of an absolute address, whose bits the load address doesn't
                // touch, and everything relative to the program counter or within a section.
                0 | 16..=19 | 23..=25 | 27..=28 | 33..=40 | 43..=45 | 51..=57 => Keep,
                _ => Unknown,
            },
            Self::ArmThumb => match kind {
                2 | 38 => AddWord,
                48 => HighHalfThumb,
                0 | 3 | 10 | 11 | 25 | 28 | 29 | 30 | 40..=42 | 45..=47 | 49..=51 | 53 | 54 | 102 | 103 => Keep,
                _ => Unknown,
            },
            Self::Arm => match kind {
                // R_ARM_ABS32 and R_ARM_TARGET1.
                2 | 38 => AddWord,
                // R_ARM_MOVT_ABS. R_ARM_MOVW_ABS_NC, 43, is the low half, like the others below.
                44 => HighHalfArm,
                // R_ARM_NONE, PC24, REL32, BASE_PREL, CALL, JUMP24, V4BX, TARGET2, PREL31, MOVW_ABS_NC,
                // MOVW_PREL_NC and MOVT_PREL: relative, or within a section, or nothing at all.
                0 | 1 | 3 | 25 | 28 | 29 | 40..=43 | 45 | 46 => Keep,
                _ => Unknown,
            },
            // Their modules are position independent, with no static relocations to do.
            _ => Unknown,
        }
    }
}

#[derive(Clone, Copy)]
enum DynamicReloc {
    None,
    Relative,
    Symbol,
    Unknown,
}

#[derive(Clone, Copy)]
enum StaticReloc {
    Keep,
    AddWord,
    HighHalfRiscv,
    HighHalfThumb,
    HighHalfArm,
    Unknown,
}

/// What's wrong with a module.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ElfError {
    /// Not an ELF image, or for another kind of CPU.
    WrongFormat,
    /// Some offset or size points outside the image.
    OutOfBounds,
    /// Loadable segments overlap, share a page with different access, or are missing.
    BadSegments,
    /// A segment is both writable and executable.
    WritableAndExecutable,
    /// More memory than the limit passed to [`parse`].
    TooBig,
    /// The entry point isn't in executable memory.
    BadEntry,
    /// A relocation that this doesn't know how to apply.
    UnknownRelocation,
    /// A relocation against something the module doesn't define.
    UnresolvedSymbol,
    /// The load address isn't aligned as this machine needs.
    BadBase,
    /// The manifest is missing or invalid.
    BadManifest,
    /// Built against another version of the kernel's interface.
    WrongAbi,
}

/// How a module's memory is used.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SegmentAccess {
    ReadOnly,
    ReadWrite,
    ReadExecute,
}

/// One range to load, in the module's own addresses.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Segment {
    pub vaddr: usize,
    pub file_offset: usize,
    pub file_size: usize,
    pub mem_size: usize,
    pub access: SegmentAccess,
}

impl Segment {
    /// The whole pages it occupies.
    pub fn pages(&self) -> (usize, usize) {
        let start = self.vaddr & !(PAGE_SIZE - 1);
        let end = (self.vaddr + self.mem_size).next_multiple_of(PAGE_SIZE);
        (start, end - start)
    }
}

/// The most loadable segments a module can have.
pub const MAX_SEGMENTS: usize = 6;

/// The result of checking a module's headers.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Plan {
    pub machine: Machine,
    pub segments: [Option<Segment>; MAX_SEGMENTS],
    /// Bytes of memory the module needs, in whole pages from its lowest address.
    pub span: usize,
    /// The entry point, as an offset from the load address.
    pub entry: usize,
    dynamic: Option<(usize, usize)>,
    sections: Option<(usize, usize, usize)>,
}

const PT_LOAD: u32 = 1;
const PT_DYNAMIC: u32 = 2;
const PF_X: u32 = 1;
const PF_W: u32 = 2;
const ET_EXEC: u16 = 2;
const ET_DYN: u16 = 3;
const SHT_RELA: u32 = 4;
const SHT_REL: u32 = 9;
const SHF_ALLOC: u64 = 2;

fn bytes(image: &[u8], at: usize, len: usize) -> Result<&[u8], ElfError> {
    let end = at.checked_add(len).ok_or(ElfError::OutOfBounds)?;
    image.get(at..end).ok_or(ElfError::OutOfBounds)
}

fn read_u16(image: &[u8], at: usize) -> Result<u16, ElfError> {
    let raw = bytes(image, at, 2)?;
    Ok(u16::from_le_bytes([raw[0], raw[1]]))
}

fn read_u32(image: &[u8], at: usize) -> Result<u32, ElfError> {
    let raw = bytes(image, at, 4)?;
    Ok(u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]))
}

fn read_u64(image: &[u8], at: usize) -> Result<u64, ElfError> {
    let raw = bytes(image, at, 8)?;
    Ok(u64::from_le_bytes([
        raw[0], raw[1], raw[2], raw[3], raw[4], raw[5], raw[6], raw[7],
    ]))
}

/// A word of the image's own size, widened.
fn read_word(image: &[u8], at: usize, wide: bool) -> Result<u64, ElfError> {
    if wide {
        read_u64(image, at)
    } else {
        read_u32(image, at).map(u64::from)
    }
}

fn to_usize(value: u64) -> Result<usize, ElfError> {
    usize::try_from(value).map_err(|_| ElfError::OutOfBounds)
}

/// Checks a module's headers. `max_size` limits how much memory it can ask for.
pub fn parse(image: &[u8], machine: Machine, max_size: usize) -> Result<Plan, ElfError> {
    let wide = machine.is_64();
    if bytes(image, 0, 4).map_err(|_| ElfError::WrongFormat)? != b"\x7fELF" {
        return Err(ElfError::WrongFormat);
    }
    let class = *image.get(4).ok_or(ElfError::WrongFormat)?;
    let little_endian = *image.get(5).ok_or(ElfError::WrongFormat)? == 1;
    if class != if wide { 2 } else { 1 } || !little_endian {
        return Err(ElfError::WrongFormat);
    }
    let kind = read_u16(image, 16).map_err(|_| ElfError::WrongFormat)?;
    if (kind != ET_EXEC && kind != ET_DYN)
        || read_u16(image, 18).map_err(|_| ElfError::WrongFormat)? != machine.elf_machine()
    {
        return Err(ElfError::WrongFormat);
    }

    let (entry_at, ph_at, sh_at, phent_at, phnum_at, shent_at, shnum_at) = if wide {
        (24, 32, 40, 54, 56, 58, 60)
    } else {
        (24, 28, 32, 42, 44, 46, 48)
    };
    let entry = to_usize(read_word(image, entry_at, wide)?)?;
    let ph_offset = to_usize(read_word(image, ph_at, wide)?)?;
    let sh_offset = to_usize(read_word(image, sh_at, wide)?)?;
    let ph_entry = read_u16(image, phent_at)? as usize;
    let ph_count = read_u16(image, phnum_at)? as usize;
    let sh_entry = read_u16(image, shent_at)? as usize;
    let sh_count = read_u16(image, shnum_at)? as usize;
    if ph_entry < if wide { 56 } else { 32 } {
        return Err(ElfError::WrongFormat);
    }

    let mut segments = [None; MAX_SEGMENTS];
    let mut count = 0;
    let mut dynamic = None;
    for index in 0..ph_count {
        let at = index
            .checked_mul(ph_entry)
            .and_then(|o| o.checked_add(ph_offset))
            .ok_or(ElfError::OutOfBounds)?;
        let kind = read_u32(image, at)?;
        // The two classes put these fields in different orders and sizes.
        let (offset, vaddr, file_size, mem_size, flags) = if wide {
            (
                read_u64(image, at + 8)?,
                read_u64(image, at + 16)?,
                read_u64(image, at + 32)?,
                read_u64(image, at + 40)?,
                read_u32(image, at + 4)?,
            )
        } else {
            (
                u64::from(read_u32(image, at + 4)?),
                u64::from(read_u32(image, at + 8)?),
                u64::from(read_u32(image, at + 16)?),
                u64::from(read_u32(image, at + 20)?),
                read_u32(image, at + 24)?,
            )
        };
        match kind {
            PT_DYNAMIC => dynamic = Some((to_usize(vaddr)?, to_usize(mem_size)?)),
            PT_LOAD if mem_size > 0 => {
                if flags & PF_W != 0 && flags & PF_X != 0 {
                    return Err(ElfError::WritableAndExecutable);
                }
                let segment = Segment {
                    vaddr: to_usize(vaddr)?,
                    file_offset: to_usize(offset)?,
                    file_size: to_usize(file_size)?,
                    mem_size: to_usize(mem_size)?,
                    access: if flags & PF_X != 0 {
                        SegmentAccess::ReadExecute
                    } else if flags & PF_W != 0 {
                        SegmentAccess::ReadWrite
                    } else {
                        SegmentAccess::ReadOnly
                    },
                };
                if segment.file_size > segment.mem_size {
                    return Err(ElfError::BadSegments);
                }
                bytes(image, segment.file_offset, segment.file_size)?;
                let end = segment
                    .vaddr
                    .checked_add(segment.mem_size)
                    .ok_or(ElfError::OutOfBounds)?;
                if end > usize::MAX - PAGE_SIZE {
                    return Err(ElfError::OutOfBounds);
                }
                *segments.get_mut(count).ok_or(ElfError::BadSegments)? = Some(segment);
                count += 1;
            }
            _ => {}
        }
    }
    if count == 0 {
        return Err(ElfError::BadSegments);
    }

    // In address order, each must start on a page after the last one's. The span then runs
    // from the first page, so the module's lowest address is at the load address.
    let list = &mut segments[..count];
    list.sort_unstable_by_key(|s| s.map_or(usize::MAX, |s| s.vaddr));
    let first_page = list[0].map_or(0, |s| s.pages().0);
    if first_page != 0 {
        return Err(ElfError::BadSegments);
    }
    let mut end_of_last = 0;
    let mut previous: Option<Segment> = None;
    for segment in list.iter().flatten() {
        let (start, size) = segment.pages();
        // Two segments may share a page only if there's no access to tell apart.
        if let Some(previous) = previous
            && start < end_of_last
            && (previous.access != segment.access || previous.vaddr + previous.mem_size > segment.vaddr)
        {
            return Err(ElfError::BadSegments);
        }
        end_of_last = start + size;
        previous = Some(*segment);
    }
    if end_of_last > max_size {
        return Err(ElfError::TooBig);
    }
    let in_code = segments
        .iter()
        .flatten()
        .any(|s| s.access == SegmentAccess::ReadExecute && s.vaddr <= entry && entry < s.vaddr + s.mem_size);
    if !in_code {
        return Err(ElfError::BadEntry);
    }

    let sections = (sh_offset != 0 && sh_count != 0).then_some((sh_offset, sh_entry, sh_count));
    Ok(Plan {
        machine,
        segments,
        span: end_of_last,
        entry,
        dynamic,
        sections,
    })
}

/// Finds a module's manifest, in its read-only memory, and checks it.
pub fn find_manifest(image: &[u8], plan: &Plan) -> Result<hermes_abi::Manifest, ElfError> {
    for segment in plan
        .segments
        .iter()
        .flatten()
        .filter(|s| s.access != SegmentAccess::ReadWrite)
    {
        let data = bytes(image, segment.file_offset, segment.file_size)?;
        let mut at = 0;
        while at + hermes_abi::Manifest::SIZE <= data.len() {
            // Its place in memory is aligned, which isn't to say that its place in the file is.
            let in_memory = segment.vaddr + at;
            if in_memory.is_multiple_of(4) && read_u32(data, at)? == hermes_abi::MANIFEST_MAGIC {
                return decode_manifest(data, at);
            }
            at += 1;
        }
    }
    Err(ElfError::BadManifest)
}

fn decode_manifest(data: &[u8], at: usize) -> Result<hermes_abi::Manifest, ElfError> {
    let mut name = [0; hermes_abi::MANIFEST_NAME_LEN];
    name.copy_from_slice(bytes(data, at + 24, hermes_abi::MANIFEST_NAME_LEN)?);
    let manifest = hermes_abi::Manifest {
        magic: read_u32(data, at)?,
        abi_version: read_u32(data, at + 4)?,
        kind: read_u32(data, at + 8)?,
        stack_size: read_u32(data, at + 12)?,
        priority: read_u32(data, at + 16)?,
        reserved: read_u32(data, at + 20)?,
        name,
    };
    if manifest.abi_version != hermes_abi::ABI_VERSION {
        return Err(ElfError::WrongAbi);
    }
    if hermes_abi::ModuleKind::from_raw(manifest.kind).is_none() || manifest.name().is_none_or(str::is_empty) {
        return Err(ElfError::BadManifest);
    }
    Ok(manifest)
}

/// Copies a module's segments into `memory`, which must be `plan.span` bytes and zeroed.
pub fn copy_segments(image: &[u8], plan: &Plan, memory: &mut [u8]) -> Result<(), ElfError> {
    for segment in plan.segments.iter().flatten() {
        let data = bytes(image, segment.file_offset, segment.file_size)?;
        let end = segment.vaddr.checked_add(data.len()).ok_or(ElfError::OutOfBounds)?;
        memory
            .get_mut(segment.vaddr..end)
            .ok_or(ElfError::OutOfBounds)?
            .copy_from_slice(data);
    }
    Ok(())
}

fn write_word(memory: &mut [u8], at: usize, value: u64, wide: bool) -> Result<(), ElfError> {
    let len = if wide { 8 } else { 4 };
    let end = at.checked_add(len).ok_or(ElfError::OutOfBounds)?;
    let slot = memory.get_mut(at..end).ok_or(ElfError::OutOfBounds)?;
    slot.copy_from_slice(&value.to_le_bytes()[..len]);
    Ok(())
}

/// Applies a module's relocations for loading at `base`, after [`copy_segments`].
pub fn relocate(image: &[u8], plan: &Plan, memory: &mut [u8], base: u64) -> Result<(), ElfError> {
    if !base.is_multiple_of(plan.machine.base_align() as u64) {
        return Err(ElfError::BadBase);
    }
    if let Some((at, size)) = plan.dynamic {
        relocate_dynamic(plan, memory, base, at, size)?;
    }
    if let Some((offset, entry, count)) = plan.sections {
        relocate_static(image, plan, memory, base, offset, entry, count)?;
    }
    Ok(())
}

const DT_NULL: u64 = 0;
const DT_PLTRELSZ: u64 = 2;
const DT_SYMTAB: u64 = 6;
const DT_RELA: u64 = 7;
const DT_RELASZ: u64 = 8;
const DT_REL: u64 = 17;
const DT_RELSZ: u64 = 18;
const DT_PLTREL: u64 = 20;
const DT_JMPREL: u64 = 23;
const DT_RELRSZ: u64 = 35;
const DT_RELR: u64 = 36;

#[derive(Default)]
struct DynamicInfo {
    rela: u64,
    rela_size: u64,
    rel: u64,
    rel_size: u64,
    jmprel: u64,
    plt_size: u64,
    plt_is_rela: bool,
    symtab: u64,
}

fn relocate_dynamic(plan: &Plan, memory: &mut [u8], base: u64, at: usize, size: usize) -> Result<(), ElfError> {
    let wide = plan.machine.is_64();
    let word = if wide { 8 } else { 4 };
    let mut info = DynamicInfo::default();
    let mut offset = 0;
    while offset + 2 * word <= size {
        let entry = at.checked_add(offset).ok_or(ElfError::OutOfBounds)?;
        let tag = read_word(memory, entry, wide)?;
        let value = read_word(memory, entry + word, wide)?;
        match tag {
            DT_NULL => break,
            DT_RELA => info.rela = value,
            DT_RELASZ => info.rela_size = value,
            DT_REL => info.rel = value,
            DT_RELSZ => info.rel_size = value,
            DT_JMPREL => info.jmprel = value,
            DT_PLTRELSZ => info.plt_size = value,
            DT_PLTREL => info.plt_is_rela = value == DT_RELA,
            DT_SYMTAB => info.symtab = value,
            DT_RELR | DT_RELRSZ => return Err(ElfError::UnknownRelocation),
            _ => {}
        }
        offset += 2 * word;
    }
    apply_table(plan, memory, base, info.symtab, info.rela, info.rela_size, true)?;
    apply_table(plan, memory, base, info.symtab, info.rel, info.rel_size, false)?;
    apply_table(
        plan,
        memory,
        base,
        info.symtab,
        info.jmprel,
        info.plt_size,
        info.plt_is_rela,
    )
}

fn apply_table(
    plan: &Plan,
    memory: &mut [u8],
    base: u64,
    symtab: u64,
    table: u64,
    size: u64,
    has_addend: bool,
) -> Result<(), ElfError> {
    let wide = plan.machine.is_64();
    let word = if wide { 8 } else { 4 };
    let entry_size = if has_addend { 3 * word } else { 2 * word };
    let table = to_usize(table)?;
    let size = to_usize(size)?;
    let mut offset = 0;
    while offset + entry_size <= size {
        let entry = table.checked_add(offset).ok_or(ElfError::OutOfBounds)?;
        let target = to_usize(read_word(memory, entry, wide)?)?;
        let info = read_word(memory, entry + word, wide)?;
        let (kind, symbol) = if wide {
            (info as u32, info >> 32)
        } else {
            (info as u32 & 0xff, info >> 8)
        };
        let addend = if has_addend {
            read_word(memory, entry + 2 * word, wide)?
        } else {
            read_word(memory, target, wide)?
        };
        let value = match plan.machine.dynamic_reloc(kind) {
            DynamicReloc::None => None,
            DynamicReloc::Relative => Some(addend.wrapping_add(base)),
            DynamicReloc::Symbol => Some(
                symbol_value(memory, symtab, symbol, wide)?
                    .wrapping_add(base)
                    .wrapping_add(addend),
            ),
            DynamicReloc::Unknown => return Err(ElfError::UnknownRelocation),
        };
        if let Some(value) = value {
            write_word(memory, target, value, wide)?;
        }
        offset += entry_size;
    }
    Ok(())
}

/// The module-relative value of a symbol that the module itself defines.
fn symbol_value(memory: &[u8], symtab: u64, symbol: u64, wide: bool) -> Result<u64, ElfError> {
    let symtab = to_usize(symtab)?;
    let index = to_usize(symbol)?;
    let size = if wide { 24 } else { 16 };
    let at = index
        .checked_mul(size)
        .and_then(|o| o.checked_add(symtab))
        .ok_or(ElfError::OutOfBounds)?;
    let (value, section) = if wide {
        (read_u64(memory, at + 8)?, read_u16(memory, at + 6)?)
    } else {
        (u64::from(read_u32(memory, at + 4)?), read_u16(memory, at + 14)?)
    };
    if section == 0 {
        return Err(ElfError::UnresolvedSymbol);
    }
    Ok(value)
}

fn relocate_static(
    image: &[u8],
    plan: &Plan,
    memory: &mut [u8],
    base: u64,
    offset: usize,
    entry: usize,
    count: usize,
) -> Result<(), ElfError> {
    let wide = plan.machine.is_64();
    if entry < if wide { 64 } else { 40 } {
        return Err(ElfError::OutOfBounds);
    }
    let section_field = |index: usize, narrow: usize, broad: usize| -> Result<u64, ElfError> {
        let at = index
            .checked_mul(entry)
            .and_then(|o| o.checked_add(offset))
            .ok_or(ElfError::OutOfBounds)?;
        read_word(image, at + if wide { broad } else { narrow }, wide)
    };
    for index in 0..count {
        let at = index
            .checked_mul(entry)
            .and_then(|o| o.checked_add(offset))
            .ok_or(ElfError::OutOfBounds)?;
        let kind = read_u32(image, at + 4)?;
        if kind != SHT_REL && kind != SHT_RELA {
            continue;
        }
        // Debug information and the like aren't loaded, so have nothing to fix up.
        let target_section = read_u32(image, at + if wide { 44 } else { 28 })? as usize;
        if target_section >= count || section_field(target_section, 8, 8)? & SHF_ALLOC == 0 {
            continue;
        }
        let table = to_usize(section_field(index, 16, 24)?)?;
        let size = to_usize(section_field(index, 20, 32)?)?;
        let word = if wide { 8 } else { 4 };
        let entry_size = if kind == SHT_RELA { 3 * word } else { 2 * word };
        let data = bytes(image, table, size)?;
        let mut at = 0;
        while at + entry_size <= data.len() {
            let target = to_usize(read_word(data, at, wide)?)?;
            let info = read_word(data, at + word, wide)?;
            let reloc = if wide { info as u32 } else { info as u32 & 0xff };
            apply_static(plan.machine, memory, target, reloc, base)?;
            at += entry_size;
        }
    }
    Ok(())
}

fn apply_static(machine: Machine, memory: &mut [u8], target: usize, reloc: u32, base: u64) -> Result<(), ElfError> {
    let base = base as u32;
    match machine.static_reloc(reloc) {
        StaticReloc::Keep => Ok(()),
        StaticReloc::Unknown => Err(ElfError::UnknownRelocation),
        StaticReloc::AddWord => {
            let value = read_u32(memory, target)?.wrapping_add(base);
            write_word(memory, target, u64::from(value), false)
        }
        StaticReloc::HighHalfRiscv => {
            let instruction = read_u32(memory, target)?;
            let value = instruction.wrapping_add(base & 0xffff_f000);
            write_word(memory, target, u64::from(value), false)
        }
        StaticReloc::HighHalfThumb => {
            // MOVT: 11110 i 101100 imm4, then 0 imm3 Rd imm8.
            let first = read_u16(memory, target)?;
            let second = read_u16(memory, target.checked_add(2).ok_or(ElfError::OutOfBounds)?)?;
            let imm4 = u32::from(first & 0xf);
            let i = u32::from(first >> 10 & 1);
            let imm3 = u32::from(second >> 12 & 7);
            let imm8 = u32::from(second & 0xff);
            let old = imm4 << 12 | i << 11 | imm3 << 8 | imm8;
            let new = old.wrapping_add(base >> 16) & 0xffff;
            let first = (first & !0x040f) | ((new >> 12) as u16 & 0xf) | (((new >> 11) as u16 & 1) << 10);
            let second = (second & !0x70ff) | (((new >> 8) as u16 & 7) << 12) | (new as u16 & 0xff);
            let value = u32::from(first) | u32::from(second) << 16;
            write_word(memory, target, u64::from(value), false)
        }
        StaticReloc::HighHalfArm => {
            // MOVT: cond 00110100 imm4 Rd imm12.
            let instruction = read_u32(memory, target)?;
            let old = (instruction >> 16 & 0xf) << 12 | (instruction & 0xfff);
            let new = old.wrapping_add(base >> 16) & 0xffff;
            let value = (instruction & !0x000f_0fff) | (new >> 12) << 16 | (new & 0xfff);
            write_word(memory, target, u64::from(value), false)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hermes_abi::{ABI_VERSION, MANIFEST_MAGIC, Manifest, ModuleKind};
    use std::vec;
    use std::vec::Vec;

    const LIMIT: usize = 16 * 1024 * 1024;
    const TEXT: usize = 0x1000;
    const RODATA: usize = 0x2000;
    const DATA: usize = 0x3000;
    const BSS_SIZE: usize = 0x400;
    const DYNAMIC: usize = DATA + 0x100;
    const RELOCS: usize = DATA + 0x200;

    /// Writes a module's bytes without any toolchain, so that every machine can be tested on
    /// any host and each field can be made wrong on purpose.
    struct Builder {
        machine: Machine,
        file: Vec<u8>,
        wide: bool,
    }

    impl Builder {
        fn new(machine: Machine) -> Self {
            Self {
                machine,
                file: vec![0; 0x10000],
                wide: machine.is_64(),
            }
        }

        fn put_u16(&mut self, at: usize, value: u16) {
            self.file[at..at + 2].copy_from_slice(&value.to_le_bytes());
        }
        fn put_u32(&mut self, at: usize, value: u32) {
            self.file[at..at + 4].copy_from_slice(&value.to_le_bytes());
        }
        fn put_u64(&mut self, at: usize, value: u64) {
            self.file[at..at + 8].copy_from_slice(&value.to_le_bytes());
        }
        fn put_word(&mut self, at: usize, value: u64) {
            if self.wide {
                self.put_u64(at, value)
            } else {
                self.put_u32(at, value as u32)
            }
        }

        /// Headers for: page 0 read-only, then code, read-only data, and writable data.
        fn base(mut self, kind: u16) -> Self {
            self.file[..4].copy_from_slice(b"\x7fELF");
            self.file[4] = if self.wide { 2 } else { 1 };
            self.file[5] = 1;
            self.put_u16(16, kind);
            self.put_u16(18, self.machine.elf_machine());
            let segments = [
                (0, 0, 0x800, 4u32),
                (TEXT, TEXT, 0x800, 5),
                (RODATA, RODATA, 0x800, 4),
                (DATA, DATA, 0x800, 6),
            ];
            let ph_at = if self.wide { 64 } else { 52 };
            let ph_size = if self.wide { 56 } else { 32 };
            self.put_word(24, TEXT as u64);
            if self.wide {
                self.put_u64(32, ph_at as u64);
                self.put_u16(54, ph_size as u16);
                self.put_u16(56, segments.len() as u16 + 1);
                self.put_u16(58, 64);
            } else {
                self.put_u32(28, ph_at as u32);
                self.put_u16(42, ph_size as u16);
                self.put_u16(44, segments.len() as u16 + 1);
                self.put_u16(46, 40);
            }
            for (index, &(vaddr, offset, size, flags)) in segments.iter().enumerate() {
                let mem_size = if flags & PF_W != 0 { size + BSS_SIZE } else { size };
                self.program_header(ph_at + index * ph_size, PT_LOAD, flags, offset, vaddr, size, mem_size);
            }
            self.program_header(ph_at + 4 * ph_size, PT_DYNAMIC, 6, DYNAMIC, DYNAMIC, 0x80, 0x80);
            self
        }

        #[allow(clippy::too_many_arguments)]
        fn program_header(
            &mut self,
            at: usize,
            kind: u32,
            flags: u32,
            offset: usize,
            vaddr: usize,
            file: usize,
            mem: usize,
        ) {
            self.put_u32(at, kind);
            if self.wide {
                self.put_u32(at + 4, flags);
                self.put_u64(at + 8, offset as u64);
                self.put_u64(at + 16, vaddr as u64);
                self.put_u64(at + 32, file as u64);
                self.put_u64(at + 40, mem as u64);
            } else {
                self.put_u32(at + 4, offset as u32);
                self.put_u32(at + 8, vaddr as u32);
                self.put_u32(at + 16, file as u32);
                self.put_u32(at + 20, mem as u32);
                self.put_u32(at + 24, flags);
            }
        }

        fn manifest(mut self) -> Self {
            self.write_manifest(ABI_VERSION, ModuleKind::App as u32, b"tester");
            self
        }

        fn write_manifest(&mut self, abi: u32, kind: u32, name: &[u8]) {
            let at = RODATA;
            self.put_u32(at, MANIFEST_MAGIC);
            self.put_u32(at + 4, abi);
            self.put_u32(at + 8, kind);
            self.put_u32(at + 12, 8192);
            self.put_u32(at + 16, 12);
            self.file[at + 24..at + 24 + name.len()].copy_from_slice(name);
        }

        /// A relocation table in the dynamic section, with addends if `rela`.
        fn dynamic(mut self, rela: bool, relocs: &[(usize, u64, u64)]) -> Self {
            let word = if self.wide { 8 } else { 4 };
            let entry = if rela { 3 } else { 2 } * word;
            for (index, &(target, info, addend)) in relocs.iter().enumerate() {
                let at = RELOCS + index * entry;
                self.put_word(at, target as u64);
                self.put_word(at + word, info);
                if rela {
                    self.put_word(at + 2 * word, addend);
                } else {
                    self.put_word(target, addend);
                }
            }
            let (table, size) = if rela { (DT_RELA, DT_RELASZ) } else { (DT_REL, DT_RELSZ) };
            let tags = [
                (table, RELOCS as u64),
                (size, (relocs.len() * entry) as u64),
                (DT_SYMTAB, (DATA + 0x400) as u64),
            ];
            for (index, (tag, value)) in tags.iter().enumerate() {
                self.put_word(DYNAMIC + index * 2 * word, *tag);
                self.put_word(DYNAMIC + index * 2 * word + word, *value);
            }
            self
        }

        fn build(self) -> Vec<u8> {
            self.file
        }
    }

    fn loaded(image: &[u8], machine: Machine, base: u64) -> Result<(Plan, Vec<u8>), ElfError> {
        let plan = parse(image, machine, LIMIT)?;
        let mut memory = vec![0; plan.span];
        copy_segments(image, &plan, &mut memory)?;
        relocate(image, &plan, &mut memory, base)?;
        Ok((plan, memory))
    }

    const ALL: [Machine; 7] = [
        Machine::Riscv32,
        Machine::Riscv64,
        Machine::Aarch64,
        Machine::ArmThumb,
        Machine::Arm,
        Machine::X86,
        Machine::X86_64,
    ];

    fn relative_kind(machine: Machine) -> u64 {
        match machine {
            Machine::Riscv32 | Machine::Riscv64 => 3,
            Machine::Aarch64 => 1027,
            Machine::ArmThumb | Machine::Arm => 23,
            Machine::X86 | Machine::X86_64 => 8,
        }
    }

    fn read_back(memory: &[u8], at: usize, machine: Machine) -> u64 {
        read_word(memory, at, machine.is_64()).unwrap()
    }

    fn good(machine: Machine) -> Vec<u8> {
        Builder::new(machine).base(ET_DYN).manifest().dynamic(true, &[]).build()
    }

    #[test]
    fn a_well_formed_module_is_accepted_on_every_machine() {
        for machine in ALL {
            let plan = parse(&good(machine), machine, LIMIT).unwrap();
            assert_eq!(plan.entry, TEXT);
            assert_eq!(plan.span, DATA + 0x1000);
            assert_eq!(plan.segments.iter().flatten().count(), 4);
        }
    }

    #[test]
    fn segments_load_with_their_contents_and_zeroed_bss() {
        for machine in ALL {
            let mut b = Builder::new(machine).base(ET_DYN).manifest().dynamic(true, &[]);
            b.file[TEXT] = 0xc3;
            b.file[DATA] = 0x11;
            let image = b.build();
            let (_, memory) = loaded(&image, machine, 0x10_0000).unwrap();
            assert_eq!(memory[TEXT], 0xc3);
            assert_eq!(memory[DATA], 0x11);
            assert_eq!(memory[DATA + 0x800 + 8], 0, "bss wasn't zero");
        }
    }

    #[test]
    fn relative_relocations_add_the_load_address() {
        for machine in ALL {
            let rela = machine.is_64() || machine == Machine::Riscv32;
            let image = Builder::new(machine)
                .base(ET_DYN)
                .manifest()
                .dynamic(rela, &[(DATA + 0x10, relative_kind(machine), 0x123)])
                .build();
            let (_, memory) = loaded(&image, machine, 0x10_0000).unwrap();
            assert_eq!(read_back(&memory, DATA + 0x10, machine), 0x10_0123, "{machine:?}");
        }
    }

    #[test]
    fn an_unknown_dynamic_relocation_is_refused() {
        for machine in [Machine::Aarch64, Machine::X86_64, Machine::Riscv64] {
            let image = Builder::new(machine)
                .base(ET_DYN)
                .manifest()
                .dynamic(true, &[(DATA + 0x10, 999, 0)])
                .build();
            assert_eq!(
                loaded(&image, machine, 0x10_0000).unwrap_err(),
                ElfError::UnknownRelocation
            );
        }
    }

    #[test]
    fn a_relocation_outside_the_module_is_refused() {
        for machine in ALL {
            let rela = machine.is_64() || machine == Machine::Riscv32;
            let word = if machine.is_64() { 8 } else { 4 };
            let mut b = Builder::new(machine)
                .base(ET_DYN)
                .manifest()
                .dynamic(rela, &[(DATA, relative_kind(machine), 0)]);
            for target in [0x40_0000u64, DATA as u64 + 0x1000 - word, u32::MAX as u64 - 1] {
                b.put_word(RELOCS, target);
                let image = b.file.clone();
                let result = loaded(&image, machine, 0x10_0000);
                if target == DATA as u64 + 0x1000 - word {
                    assert!(result.is_ok(), "the last word in memory is fair game");
                } else {
                    assert_eq!(
                        result.unwrap_err(),
                        ElfError::OutOfBounds,
                        "{machine:?} target {target:#x}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_relocation_against_an_undefined_symbol_is_refused() {
        // Index 1 in the symbol table, all zeros, so its section is "undefined".
        let machine = Machine::X86_64;
        let image = Builder::new(machine)
            .base(ET_DYN)
            .manifest()
            .dynamic(true, &[(DATA + 0x10, 1 << 32 | 6, 0)])
            .build();
        assert_eq!(
            loaded(&image, machine, 0x10_0000).unwrap_err(),
            ElfError::UnresolvedSymbol
        );
    }

    #[test]
    fn a_defined_symbol_resolves_to_within_the_module() {
        let machine = Machine::X86_64;
        let mut b = Builder::new(machine)
            .base(ET_DYN)
            .manifest()
            .dynamic(true, &[(DATA + 0x10, 1 << 32 | 1, 0x4)]);
        b.put_u16(DATA + 0x400 + 24 + 6, 1);
        b.put_u64(DATA + 0x400 + 24 + 8, 0x700);
        let image = b.build();
        let (_, memory) = loaded(&image, machine, 0x10_0000).unwrap();
        assert_eq!(read_back(&memory, DATA + 0x10, machine), 0x10_0704);
    }

    fn corrupt_header(machine: Machine, at: usize, value: &[u8]) -> Vec<u8> {
        let mut image = good(machine);
        image[at..at + value.len()].copy_from_slice(value);
        image
    }

    #[test]
    fn the_wrong_kind_of_file_is_refused() {
        for machine in ALL {
            assert_eq!(parse(&[], machine, LIMIT), Err(ElfError::WrongFormat));
            assert_eq!(parse(b"\x7fEL", machine, LIMIT), Err(ElfError::WrongFormat));
            assert_eq!(
                parse(&corrupt_header(machine, 0, b"\x7fELG"), machine, LIMIT),
                Err(ElfError::WrongFormat)
            );
            let other_class = if machine.is_64() { 1 } else { 2 };
            assert_eq!(
                parse(&corrupt_header(machine, 4, &[other_class]), machine, LIMIT),
                Err(ElfError::WrongFormat)
            );
            assert_eq!(
                parse(&corrupt_header(machine, 5, &[2]), machine, LIMIT),
                Err(ElfError::WrongFormat)
            );
            assert_eq!(
                parse(&corrupt_header(machine, 16, &[1, 0]), machine, LIMIT),
                Err(ElfError::WrongFormat)
            );
            assert_eq!(
                parse(&corrupt_header(machine, 18, &[0x99, 0]), machine, LIMIT),
                Err(ElfError::WrongFormat)
            );
        }
    }

    #[test]
    fn a_module_for_another_cpu_is_refused() {
        for built_for in ALL {
            for running_on in ALL {
                if built_for != running_on {
                    let same_class = built_for.is_64() == running_on.is_64();
                    let same_machine = built_for.elf_machine() == running_on.elf_machine();
                    if !(same_class && same_machine) {
                        assert_eq!(
                            parse(&good(built_for), running_on, LIMIT).unwrap_err(),
                            ElfError::WrongFormat
                        );
                    }
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn with_segment(
        machine: Machine,
        index: usize,
        kind: u32,
        flags: u32,
        offset: usize,
        vaddr: usize,
        file: usize,
        mem: usize,
    ) -> Vec<u8> {
        let mut b = Builder::new(machine).base(ET_DYN).manifest().dynamic(true, &[]);
        let (at, size) = if machine.is_64() { (64, 56) } else { (52, 32) };
        b.program_header(at + index * size, kind, flags, offset, vaddr, file, mem);
        b.build()
    }

    #[test]
    fn writable_and_executable_is_refused() {
        for machine in ALL {
            let image = with_segment(machine, 1, PT_LOAD, 7, TEXT, TEXT, 0x800, 0x800);
            assert_eq!(parse(&image, machine, LIMIT), Err(ElfError::WritableAndExecutable));
        }
    }

    #[test]
    fn a_segment_past_the_end_of_the_file_is_refused() {
        for machine in ALL {
            let image = with_segment(machine, 3, PT_LOAD, 6, 0xff00, DATA, 0x1000, 0x1000);
            assert_eq!(parse(&image, machine, LIMIT), Err(ElfError::OutOfBounds));
            let huge = with_segment(machine, 3, PT_LOAD, 6, usize::MAX as u32 as usize, DATA, 0x1000, 0x1000);
            assert_eq!(parse(&huge, machine, LIMIT), Err(ElfError::OutOfBounds));
        }
    }

    #[test]
    fn more_file_than_memory_is_refused() {
        for machine in ALL {
            let image = with_segment(machine, 3, PT_LOAD, 6, DATA, DATA, 0x800, 0x400);
            assert_eq!(parse(&image, machine, LIMIT), Err(ElfError::BadSegments));
        }
    }

    #[test]
    fn overlapping_segments_are_refused() {
        for machine in ALL {
            let image = with_segment(machine, 3, PT_LOAD, 6, DATA, RODATA + 0x100, 0x800, 0x800);
            assert_eq!(parse(&image, machine, LIMIT), Err(ElfError::BadSegments));
        }
    }

    #[test]
    fn a_page_shared_between_different_access_is_refused() {
        // Otherwise one or the other would end up with more access than it asked for.
        for machine in ALL {
            let image = with_segment(machine, 3, PT_LOAD, 6, DATA, RODATA + 0x800, 0x400, 0x400);
            assert_eq!(parse(&image, machine, LIMIT), Err(ElfError::BadSegments));
        }
    }

    #[test]
    fn asking_for_too_much_memory_is_refused() {
        for machine in ALL {
            let image = with_segment(machine, 3, PT_LOAD, 6, DATA, DATA, 0x800, 0x100_0000);
            assert_eq!(parse(&image, machine, LIMIT), Err(ElfError::TooBig));
        }
    }

    #[test]
    fn segments_that_wrap_the_address_space_are_refused() {
        let machine = Machine::Riscv32;
        let image = with_segment(machine, 3, PT_LOAD, 6, DATA, 0xffff_f000, 0x800, 0x2000);
        // Which error depends on the host's word size. The point is that it's one.
        assert!(parse(&image, machine, LIMIT).is_err());
        let machine = Machine::X86_64;
        let mut b = Builder::new(machine).base(ET_DYN).manifest().dynamic(true, &[]);
        b.put_u64(64 + 3 * 56 + 16, u64::MAX - 0x100);
        assert!(parse(&b.build(), machine, LIMIT).is_err());
    }

    #[test]
    fn an_entry_point_outside_code_is_refused() {
        for machine in ALL {
            for entry in [DATA, RODATA, 0, 0x7000_0000] {
                let mut b = Builder::new(machine).base(ET_DYN).manifest().dynamic(true, &[]);
                b.put_word(24, entry as u64);
                assert_eq!(
                    parse(&b.build(), machine, LIMIT),
                    Err(ElfError::BadEntry),
                    "entry {entry:#x}"
                );
            }
        }
    }

    #[test]
    fn a_module_without_segments_is_refused() {
        for machine in ALL {
            let mut b = Builder::new(machine).base(ET_DYN);
            let at = if machine.is_64() { 56 } else { 44 };
            b.put_u16(at, 0);
            assert_eq!(parse(&b.build(), machine, LIMIT), Err(ElfError::BadSegments));
        }
    }

    #[test]
    fn too_many_segments_are_refused_not_overflowed() {
        let machine = Machine::X86_64;
        let mut b = Builder::new(machine).base(ET_DYN);
        b.put_u16(56, 12);
        for index in 0..12 {
            b.program_header(64 + index * 56, PT_LOAD, 4, 0, 0x1000 * index, 0x10, 0x10);
        }
        assert_eq!(parse(&b.build(), machine, LIMIT), Err(ElfError::BadSegments));
    }

    #[test]
    fn a_module_not_starting_at_zero_is_refused() {
        for machine in ALL {
            let image = with_segment(machine, 0, PT_LOAD, 4, 0, 0x5000, 0x800, 0x800);
            assert_eq!(parse(&image, machine, LIMIT), Err(ElfError::BadSegments));
        }
    }

    #[test]
    fn manifests_are_found_and_checked() {
        let machine = Machine::X86_64;
        let image = good(machine);
        let plan = parse(&image, machine, LIMIT).unwrap();
        let manifest: Manifest = find_manifest(&image, &plan).unwrap();
        assert_eq!(manifest.name(), Some("tester"));
        assert_eq!(manifest.stack_size, 8192);

        let check = |abi: u32, kind: u32, name: &[u8]| {
            let mut b = Builder::new(machine).base(ET_DYN).dynamic(true, &[]);
            b.write_manifest(abi, kind, name);
            let image = b.build();
            let plan = parse(&image, machine, LIMIT).unwrap();
            find_manifest(&image, &plan).map(|_| ())
        };
        assert_eq!(check(ABI_VERSION, 1, b"ok"), Ok(()));
        assert_eq!(check(ABI_VERSION + 1, 1, b"ok"), Err(ElfError::WrongAbi));
        assert_eq!(check(ABI_VERSION, 77, b"ok"), Err(ElfError::BadManifest));
        assert_eq!(check(ABI_VERSION, 1, b""), Err(ElfError::BadManifest));
        assert_eq!(check(ABI_VERSION, 1, b"\xff\xfe"), Err(ElfError::BadManifest));

        let bare = Builder::new(machine).base(ET_DYN).dynamic(true, &[]).build();
        let plan = parse(&bare, machine, LIMIT).unwrap();
        assert_eq!(find_manifest(&bare, &plan).unwrap_err(), ElfError::BadManifest);
    }

    /// A module linked at zero, with one section of static relocations.
    fn static_module(machine: Machine, relocs: &[(usize, u32)]) -> Builder {
        let mut b = Builder::new(machine).base(ET_EXEC).manifest();
        let table = 0x8000;
        for (index, (target, kind)) in relocs.iter().enumerate() {
            b.put_u32(table + index * 8, *target as u32);
            b.put_u32(table + index * 8 + 4, *kind);
        }
        // Three sections: null, the code they apply to, and the table.
        let sections = 0x9000usize;
        b.put_u32(32, sections as u32);
        b.put_u16(46, 40);
        b.put_u16(48, 3);
        b.put_u32(sections + 40 + 8, SHF_ALLOC as u32);
        let at = sections + 2 * 40;
        b.put_u32(at + 4, SHT_REL);
        b.put_u32(at + 16, table as u32);
        b.put_u32(at + 20, (relocs.len() * 8) as u32);
        b.put_u32(at + 28, 1);
        b
    }

    #[test]
    fn static_word_relocations_add_the_load_address() {
        for (machine, kind) in [(Machine::ArmThumb, 2), (Machine::Arm, 2), (Machine::Riscv32, 1)] {
            let mut b = static_module(machine, &[(DATA + 0x10, kind)]);
            b.put_u32(DATA + 0x10, 0x1234);
            let image = b.build();
            let (_, memory) = loaded(&image, machine, 0x2010_0000).unwrap();
            assert_eq!(read_u32(&memory, DATA + 0x10).unwrap(), 0x2010_1234);
        }
    }

    #[test]
    fn a_riscv_high_half_gets_the_load_address_and_the_low_half_stays() {
        let machine = Machine::Riscv32;
        let lui_a0_0x2 = 0x0000_2537;
        let addi_a0_a0_0x10 = 0x0105_0513;
        let mut b = static_module(machine, &[(TEXT, 26), (TEXT + 4, 27)]);
        b.put_u32(TEXT, lui_a0_0x2);
        b.put_u32(TEXT + 4, addi_a0_a0_0x10);
        let image = b.build();
        let (_, memory) = loaded(&image, machine, 0x8123_4000).unwrap();
        assert_eq!(read_u32(&memory, TEXT).unwrap(), 0x8123_6537, "lui a0, 0x81236");
        assert_eq!(read_u32(&memory, TEXT + 4).unwrap(), addi_a0_a0_0x10);
    }

    #[test]
    fn a_thumb_movt_gets_the_load_address_including_across_its_split_fields() {
        let machine = Machine::ArmThumb;
        // movt r0, #0xabcd: the immediate is spread over imm4:i:imm3:imm8.
        let encode = |imm: u16| -> (u16, u16) {
            let imm = u32::from(imm);
            let first = 0xf2c0 | (imm >> 12) as u16 & 0xf | (((imm >> 11) & 1) as u16) << 10;
            let second = ((imm >> 8) as u16 & 7) << 12 | imm as u16 & 0xff;
            (first, second)
        };
        for (linked, base, want) in [
            (0x0000u16, 0x2010_0000u64, 0x2010u16),
            (0xabcd, 0x0001_0000, 0xabce),
            (0x0fff, 0x0001_0000, 0x1000),
            (0xffff, 0x0001_0000, 0x0000),
            (0x07ff, 0x0001_0000, 0x0800),
        ] {
            let mut b = static_module(machine, &[(TEXT, 48), (TEXT + 8, 47)]);
            let (first, second) = encode(linked);
            b.put_u16(TEXT, first);
            b.put_u16(TEXT + 2, second);
            b.put_u32(TEXT + 8, 0x1234_5678);
            let image = b.build();
            let (_, memory) = loaded(&image, machine, base).unwrap();
            let (first, second) = encode(want);
            assert_eq!(read_u16(&memory, TEXT).unwrap(), first, "{linked:#x}+{base:#x}");
            assert_eq!(read_u16(&memory, TEXT + 2).unwrap(), second, "{linked:#x}+{base:#x}");
            assert_eq!(read_u32(&memory, TEXT + 8).unwrap(), 0x1234_5678, "MOVW must stay");
        }
    }

    fn high_half_reloc(machine: Machine) -> u32 {
        match machine {
            Machine::ArmThumb => 48,
            Machine::Arm => 44,
            _ => 26,
        }
    }

    #[test]
    fn an_arm_movt_gets_the_load_address_including_across_its_split_fields() {
        let machine = Machine::Arm;
        // movt r3, #imm: the immediate is spread over imm4 and imm12, with the condition and
        // register around it.
        let encode = |imm: u32| 0xe340_3000 | (imm >> 12) << 16 | (imm & 0xfff);
        for (linked, base, want) in [
            (0x0000u32, 0x4010_0000u64, 0x4010u32),
            (0xabcd, 0x0001_0000, 0xabce),
            (0x0fff, 0x0001_0000, 0x1000),
            (0xffff, 0x0001_0000, 0x0000),
        ] {
            // R_ARM_MOVW_ABS_NC, for the low half, stays as it is.
            let mut b = static_module(machine, &[(TEXT, 44), (TEXT + 8, 43)]);
            b.put_u32(TEXT, encode(linked));
            b.put_u32(TEXT + 8, 0xe301_2345);
            let image = b.build();
            let (_, memory) = loaded(&image, machine, base).unwrap();
            assert_eq!(read_u32(&memory, TEXT).unwrap(), encode(want), "{linked:#x}+{base:#x}");
            assert_eq!(read_u32(&memory, TEXT + 8).unwrap(), 0xe301_2345, "MOVW must stay");
        }
    }

    #[test]
    fn arm_absolute_words_get_the_load_address_and_thumb_only_kinds_are_refused() {
        let machine = Machine::Arm;
        for kind in [2, 38] {
            let mut b = static_module(machine, &[(DATA, kind)]);
            b.put_u32(DATA, 0x1234);
            let (_, memory) = loaded(&b.build(), machine, 0x4010_0000).unwrap();
            assert_eq!(read_u32(&memory, DATA).unwrap(), 0x4010_1234, "kind {kind}");
        }
        // These would need Thumb's encodings, so an Arm image using them makes no sense.
        for kind in [48, 10, 30] {
            let image = static_module(machine, &[(TEXT, kind)]).build();
            assert_eq!(
                loaded(&image, machine, 0x4010_0000).unwrap_err(),
                ElfError::UnknownRelocation
            );
        }
    }

    #[test]
    fn a_misaligned_load_address_is_refused_when_it_would_break_a_split_address() {
        let image = static_module(Machine::ArmThumb, &[]).build();
        let plan = parse(&image, Machine::ArmThumb, LIMIT).unwrap();
        let mut memory = vec![0; plan.span];
        copy_segments(&image, &plan, &mut memory).unwrap();
        assert_eq!(
            relocate(&image, &plan, &mut memory, 0x2000_1000),
            Err(ElfError::BadBase)
        );
        assert_eq!(relocate(&image, &plan, &mut memory, 0x2001_0000), Ok(()));
    }

    #[test]
    fn program_counter_relative_static_relocations_change_nothing() {
        for (machine, kind) in [
            (Machine::ArmThumb, 10),
            (Machine::ArmThumb, 30),
            (Machine::Arm, 28),
            (Machine::Arm, 29),
            (Machine::Arm, 3),
            (Machine::Riscv32, 19),
            (Machine::Riscv32, 23),
        ] {
            let mut b = static_module(machine, &[(TEXT, kind)]);
            b.put_u32(TEXT, 0xdead_beef);
            let image = b.build();
            let (_, memory) = loaded(&image, machine, 0x2010_0000).unwrap();
            assert_eq!(read_u32(&memory, TEXT).unwrap(), 0xdead_beef);
        }
    }

    #[test]
    fn an_unknown_static_relocation_is_refused() {
        for machine in [Machine::ArmThumb, Machine::Arm, Machine::Riscv32] {
            let image = static_module(machine, &[(TEXT, 250)]).build();
            assert_eq!(
                loaded(&image, machine, 0x2010_0000).unwrap_err(),
                ElfError::UnknownRelocation
            );
        }
    }

    #[test]
    fn a_static_relocation_outside_the_module_is_refused() {
        let image = static_module(Machine::ArmThumb, &[(0xffff_fff0, 2)]).build();
        assert_eq!(
            loaded(&image, Machine::ArmThumb, 0x2010_0000).unwrap_err(),
            ElfError::OutOfBounds
        );
    }

    #[test]
    fn relocations_for_sections_not_loaded_are_skipped() {
        let mut b = static_module(Machine::ArmThumb, &[(0xffff_fff0, 2)]);
        b.put_u32(0x9000 + 40 + 8, 0);
        assert!(loaded(&b.build(), Machine::ArmThumb, 0x2010_0000).is_ok());
    }

    /// Every corruption must give an error or a load within bounds, never a panic.
    fn survives_corruption(machine: Machine, image: &[u8], seed: u64) {
        let mut state = seed | 1;
        let mut rand = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        for _ in 0..3000 {
            let mut bad = image.to_vec();
            for _ in 0..1 + rand() % 8 {
                // Mostly in the headers and tables, where a wrong value can do something.
                let at = match rand() % 4 {
                    0 => rand() as usize % 0x100,
                    1 => DYNAMIC + rand() as usize % 0x200,
                    2 => 0x9000 + rand() as usize % 0x100,
                    _ => rand() as usize % bad.len(),
                };
                let value = match rand() % 4 {
                    0 => 0xff,
                    1 => 0,
                    _ => rand() as u8,
                };
                bad[at] = value;
            }
            let truncate = rand() as usize % (bad.len() + 1);
            if rand().is_multiple_of(4) {
                bad.truncate(truncate);
            }
            if let Ok(plan) = parse(&bad, machine, LIMIT) {
                let _ = find_manifest(&bad, &plan);
                let mut memory = vec![0; plan.span];
                if copy_segments(&bad, &plan, &mut memory).is_ok() {
                    let _ = relocate(&bad, &plan, &mut memory, 0x4000_0000);
                }
            }
        }
    }

    #[test]
    fn random_corruption_never_panics() {
        for (index, machine) in ALL.into_iter().enumerate() {
            let rela = machine.is_64() || machine == Machine::Riscv32;
            let image = Builder::new(machine)
                .base(ET_DYN)
                .manifest()
                .dynamic(
                    rela,
                    &[(DATA + 0x10, relative_kind(machine), 0x10), (DATA + 0x20, 1, 0)],
                )
                .build();
            survives_corruption(machine, &image, 0x1000 + index as u64);
        }
        for machine in [Machine::ArmThumb, Machine::Arm, Machine::Riscv32] {
            let image = static_module(machine, &[(TEXT, high_half_reloc(machine)), (DATA, 2)]).build();
            survives_corruption(machine, &image, 0x2000);
        }
    }
}
