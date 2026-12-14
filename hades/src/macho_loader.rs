// Mach-O Loader — Parse a Mach-O executable/dylib using goblin.
//
// The loader is deliberately conservative with malformed input: fat slices,
// segment file ranges, and section file ranges are bounds-checked before any
// bytes are copied. It records the metadata the recompiler needs for real
// iOS binaries (entry point, FairPlay cryptid, dylib dependencies, section
// flags, and symbol section membership) rather than only a toy __text range.

use goblin::mach::load_command::CommandVariant;
use goblin::mach::{Mach, MachO};
use goblin::Object;
use std::collections::BTreeMap;

/// CPU_TYPE_ARM64 (CPU_TYPE_ARM | CPU_ARCH_ABI64)
const CPU_TYPE_ARM64: u32 = 0x0100_000c;
/// Refuse to materialize an absurd zerofill section as a Vec. Real __bss
/// sections are far below this; the cap prevents a malformed header from
/// turning a parse into an out-of-memory abort.
const MAX_ZEROFILL_BYTES: u64 = 512 * 1024 * 1024;

pub struct MachOLoader {
    pub binary: Vec<u8>,
    pub base_vaddr: u64,
    pub entry_point: u64,
    pub segments: Vec<SegmentInfo>,
    pub sections: Vec<SectionInfo>,
    pub symbols: Vec<SymbolInfo>,
    /// LC_ENCRYPTION_INFO cryptid (0 = not encrypted / no encryption command)
    pub cryptid: u32,
    /// Dylibs this binary depends on (LC_LOAD_DYLIB etc.), excluding the
    /// binary's own LC_ID_DYLIB/self entry that goblin places first.
    pub libs: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct SegmentInfo {
    pub name: String,
    pub vmaddr: u64,
    pub vmsize: u64,
    pub fileoff: u64,
    pub filesize: u64,
    pub prot: u32,
    pub maxprot: u32,
    pub flags: u32,
}

#[derive(Clone, Debug)]
pub struct SectionInfo {
    pub segname: String,
    pub sectname: String,
    pub addr: u64,
    pub size: u64,
    pub offset: u64,
    pub align: u32,
    pub flags: u32,
    pub kind: SectionKind,
}

impl SectionInfo {
    pub fn end(&self) -> u64 {
        self.addr.saturating_add(self.size)
    }

    pub fn is_zerofill(&self) -> bool {
        // Section type is the low byte of flags: S_ZEROFILL = 0x1,
        // S_THREAD_LOCAL_ZEROFILL = 0x12.
        matches!(self.flags & 0xff, 0x1 | 0x12) || self.kind == SectionKind::Bss
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SectionKind {
    Text,
    Stubs,
    Const,
    CString,
    Data,
    Bss,
    Got,
    LazySymbolPtr,
    ObjcClasslist,
    ObjcSelrefs,
    ObjcData,
    ModInitFunc,
    UnwindInfo,
    Other,
}

#[derive(Clone, Debug)]
pub struct SymbolInfo {
    pub name: String,
    pub addr: u64,
    pub size: u64,
    pub is_function: bool,
    /// 1-based Mach-O section ordinal from nlist.n_sect; 0 means NO_SECT.
    pub section_index: usize,
    pub is_external: bool,
    pub is_weak: bool,
}

/// A segment's file-backed bytes at its virtual address, ready to be copied
/// into WASM linear memory at `vaddr - base_vaddr`.
#[derive(Clone, Debug)]
pub struct MappedSegment {
    pub name: String,
    pub vaddr: u64,
    pub bytes: Vec<u8>,
}

impl MachOLoader {
    /// Load from raw Mach-O binary bytes. Fat binaries select the ARM64
    /// slice; a fat binary without one is rejected because Hades only
    /// recompiles ARM64.
    pub fn from_bytes(data: &[u8]) -> Result<Self, String> {
        let object = Object::parse(data).map_err(|e| format!("Failed to parse binary: {e}"))?;

        match object {
            Object::Mach(Mach::Binary(macho)) => Self::parse_macho(&macho, data),
            Object::Mach(Mach::Fat(fat)) => {
                let arches = fat
                    .arches()
                    .map_err(|e| format!("Failed to read fat arches: {e}"))?;
                let slice = arches
                    .iter()
                    .find(|arch| arch.cputype == CPU_TYPE_ARM64)
                    .ok_or("Fat binary has no ARM64 slice")?;
                let start = usize::try_from(slice.offset)
                    .map_err(|_| "Fat slice offset out of range".to_string())?;
                let size = usize::try_from(slice.size)
                    .map_err(|_| "Fat slice size out of range".to_string())?;
                let end = start
                    .checked_add(size)
                    .filter(|end| *end <= data.len())
                    .ok_or("Fat slice out of bounds")?;
                let slice_data = &data[start..end];
                let sub_object = Object::parse(slice_data)
                    .map_err(|e| format!("Failed to parse fat slice: {e}"))?;
                if let Object::Mach(Mach::Binary(macho)) = sub_object {
                    Self::parse_macho(&macho, slice_data)
                } else {
                    Err("Fat ARM64 slice is not a Mach-O binary".into())
                }
            }
            _ => Err("Not a Mach-O binary".into()),
        }
    }

    fn parse_macho(macho: &MachO, data: &[u8]) -> Result<Self, String> {
        if macho.header.cputype != CPU_TYPE_ARM64 {
            return Err(format!(
                "Unsupported Mach-O CPU type 0x{:x}; Hades requires ARM64",
                macho.header.cputype
            ));
        }

        let mut segments = Vec::new();
        let mut sections = Vec::new();
        let mut base_vaddr = 0u64;

        for segment in macho.segments.iter() {
            let segment_name = clean_name(segment.name().unwrap_or(""));
            if segment_name == "__TEXT" && segment.vmaddr > 0 {
                base_vaddr = segment.vmaddr;
            } else if base_vaddr == 0 && segment.vmaddr > 0 {
                base_vaddr = segment.vmaddr;
            }

            segments.push(SegmentInfo {
                name: segment_name,
                vmaddr: segment.vmaddr,
                vmsize: segment.vmsize,
                fileoff: segment.fileoff,
                filesize: segment.filesize,
                prot: segment.initprot,
                maxprot: segment.maxprot,
                flags: segment.flags,
            });

            if let Ok(segment_sections) = segment.sections() {
                for (section, _section_data) in segment_sections {
                    let sectname = clean_name(section.name().unwrap_or(""));
                    let segname = clean_name(section.segname().unwrap_or(""));
                    let kind = classify_section(&segname, &sectname);
                    sections.push(SectionInfo {
                        segname,
                        sectname,
                        addr: section.addr,
                        size: section.size,
                        offset: section.offset as u64,
                        align: section.align,
                        flags: section.flags,
                        kind,
                    });
                }
            }
        }

        let text_range = sections
            .iter()
            .find(|section| section.kind == SectionKind::Text)
            .map(|section| (section.addr, section.end()));

        let mut symbols = Vec::new();
        for symbol_result in macho.symbols() {
            let Ok((name, nlist)) = symbol_result else {
                continue;
            };
            let name = name.trim_end_matches('\0');
            if name.is_empty() || nlist.n_value == 0 || nlist.is_stab() {
                continue;
            }
            let section = nlist
                .n_sect
                .checked_sub(1)
                .and_then(|index| sections.get(index));
            let in_text = text_range
                .map(|(start, end)| nlist.n_value >= start && nlist.n_value < end)
                .unwrap_or(false);
            let is_function = in_text
                || section
                    .map(|section| {
                        matches!(section.kind, SectionKind::Text | SectionKind::Stubs)
                            && nlist.n_value >= section.addr
                            && nlist.n_value < section.end()
                    })
                    .unwrap_or(false);
            symbols.push(SymbolInfo {
                name: name.to_string(),
                addr: nlist.n_value,
                size: 0,
                is_function,
                section_index: nlist.n_sect,
                is_external: nlist.is_global(),
                is_weak: nlist.is_weak(),
            });
        }

        // Derive sizes from the next symbol, capped at the containing
        // section. Without the cap the last __text symbol (usually _main)
        // incorrectly extends to the first data symbol.
        symbols.sort_by(|a, b| a.addr.cmp(&b.addr).then_with(|| a.name.cmp(&b.name)));
        symbols.dedup_by(|a, b| a.addr == b.addr && a.name == b.name);
        for index in 0..symbols.len() {
            let addr = symbols[index].addr;
            let section_limit = symbols[index]
                .section_index
                .checked_sub(1)
                .and_then(|section_index| sections.get(section_index))
                .filter(|section| addr >= section.addr && addr < section.end())
                .map(|section| section.end())
                .or_else(|| {
                    sections
                        .iter()
                        .filter(|section| addr >= section.addr && addr < section.end())
                        .map(|section| section.end())
                        .min()
                });
            let next = symbols
                .get(index + 1)
                .map(|symbol| symbol.addr)
                .filter(|next| *next > addr);
            let end = match (next, section_limit) {
                (Some(next), Some(limit)) => next.min(limit),
                (Some(next), None) => next,
                (None, Some(limit)) => limit,
                (None, None) => addr,
            };
            symbols[index].size = end.saturating_sub(addr);
        }

        let entry_point = if macho.entry != 0 {
            macho.entry
        } else {
            sections
                .iter()
                .find(|section| section.kind == SectionKind::Text)
                .map(|section| section.addr)
                .unwrap_or(base_vaddr)
        };

        let mut cryptid = 0u32;
        for load_command in &macho.load_commands {
            match &load_command.command {
                CommandVariant::EncryptionInfo64(info) => cryptid = info.cryptid,
                CommandVariant::EncryptionInfo32(info) => cryptid = info.cryptid,
                _ => {}
            }
        }

        // goblin's libs[0] is "self" for executables or the LC_ID_DYLIB name
        // for dylibs; dependencies follow it.
        let libs = macho
            .libs
            .iter()
            .skip(1)
            .map(|library| library.to_string())
            .collect();

        Ok(Self {
            binary: data.to_vec(),
            base_vaddr,
            entry_point,
            segments,
            sections,
            symbols,
            cryptid,
            libs,
        })
    }

    pub fn get_text_section(&self) -> Option<&SectionInfo> {
        self.sections
            .iter()
            .find(|section| section.kind == SectionKind::Text)
    }

    /// Get a section's bytes. Zerofill sections have no file bytes and are
    /// materialized as zeros instead of incorrectly reading from offset 0.
    pub fn get_section_bytes(&self, section: &SectionInfo) -> Option<Vec<u8>> {
        if section.is_zerofill() {
            if section.size > MAX_ZEROFILL_BYTES {
                return None;
            }
            return Some(vec![0; usize::try_from(section.size).ok()?]);
        }
        self.file_range(section.offset, section.size)
    }

    pub fn get_segment_bytes(&self, segment: &SegmentInfo) -> Option<Vec<u8>> {
        self.file_range(segment.fileoff, segment.filesize)
    }

    fn file_range(&self, offset: u64, size: u64) -> Option<Vec<u8>> {
        let start = usize::try_from(offset).ok()?;
        let size = usize::try_from(size).ok()?;
        let end = start.checked_add(size)?;
        self.binary.get(start..end).map(|bytes| bytes.to_vec())
    }

    /// File-backed segments that can be mapped into linear memory relative
    /// to `base_vaddr`, sorted by virtual address.
    pub fn mapped_segments(&self) -> Vec<MappedSegment> {
        let mut mapped = self
            .segments
            .iter()
            .filter(|segment| {
                segment.name != "__PAGEZERO"
                    && segment.filesize > 0
                    && segment.vmsize > 0
                    && segment.vmaddr >= self.base_vaddr
            })
            .filter_map(|segment| {
                let size = segment.filesize.min(segment.vmsize);
                let bytes = self.file_range(segment.fileoff, size)?;
                Some(MappedSegment {
                    name: segment.name.clone(),
                    vaddr: segment.vmaddr,
                    bytes,
                })
            })
            .collect::<Vec<_>>();
        mapped.sort_by_key(|segment| segment.vaddr);
        mapped
    }

    /// Function symbols inside __text, deduplicated by address (aliases are
    /// common in real binaries).
    pub fn get_functions(&self) -> Vec<FunctionInfo> {
        let Some(text) = self.get_text_section() else {
            return Vec::new();
        };
        let mut by_addr = BTreeMap::<u64, FunctionInfo>::new();
        for symbol in self.symbols.iter().filter(|symbol| {
            symbol.is_function && symbol.addr >= text.addr && symbol.addr < text.end()
        }) {
            let candidate = FunctionInfo {
                name: symbol.name.clone(),
                addr: symbol.addr,
                size: symbol.size.min(text.end().saturating_sub(symbol.addr)),
            };
            match by_addr.get(&symbol.addr) {
                None => {
                    by_addr.insert(symbol.addr, candidate);
                }
                Some(existing)
                    if existing.name == "__mh_execute_header"
                        || (existing.size == 0 && candidate.size > 0) =>
                {
                    by_addr.insert(symbol.addr, candidate);
                }
                Some(_) => {}
            }
        }
        by_addr.into_values().collect()
    }

    /// Check if binary is encrypted (FairPlay DRM).
    /// Authoritative signal: LC_ENCRYPTION_INFO(_64) cryptid != 0.
    /// Decrypted binaries keep the load command with cryptid == 0;
    /// binaries without the command (dylibs, test builds) are not encrypted.
    pub fn is_encrypted(&self) -> bool {
        self.cryptid != 0
    }
}

fn clean_name(name: &str) -> String {
    name.trim_end_matches('\0').to_string()
}

fn classify_section(segname: &str, sectname: &str) -> SectionKind {
    match (segname, sectname) {
        ("__TEXT", "__text") => SectionKind::Text,
        ("__TEXT", "__stubs") => SectionKind::Stubs,
        ("__TEXT", "__const") | ("__DATA_CONST", "__const") => SectionKind::Const,
        ("__TEXT", "__cstring") => SectionKind::CString,
        ("__TEXT", "__unwind_info") => SectionKind::UnwindInfo,
        ("__DATA", "__data") => SectionKind::Data,
        ("__DATA", "__bss") | ("__DATA", "__common") => SectionKind::Bss,
        ("__DATA", "__got") | ("__DATA_CONST", "__got") => SectionKind::Got,
        ("__DATA", "__la_symbol_ptr") => SectionKind::LazySymbolPtr,
        (_, "__objc_classlist") => SectionKind::ObjcClasslist,
        (_, "__objc_selrefs") => SectionKind::ObjcSelrefs,
        (_, "__objc_data") => SectionKind::ObjcData,
        (_, "__mod_init_func") => SectionKind::ModInitFunc,
        _ => SectionKind::Other,
    }
}

#[derive(Clone, Debug)]
pub struct FunctionInfo {
    pub name: String,
    pub addr: u64,
    pub size: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put_u32(data: &mut [u8], offset: usize, value: u32) {
        data[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }

    fn put_u64(data: &mut [u8], offset: usize, value: u64) {
        data[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
    }

    fn put_name(data: &mut [u8], offset: usize, name: &str) {
        data[offset..offset + name.len()].copy_from_slice(name.as_bytes());
    }

    /// Minimal synthetic ARM64 Mach-O executable: __TEXT/__text, LC_MAIN,
    /// LC_ENCRYPTION_INFO_64, and one LC_LOAD_DYLIB. No third-party code.
    fn synthetic_macho(cryptid: u32) -> Vec<u8> {
        let mut data = vec![0u8; 0x1000];
        // mach_header_64
        put_u32(&mut data, 0, 0xfeed_facf);
        put_u32(&mut data, 4, CPU_TYPE_ARM64);
        put_u32(&mut data, 8, 0); // cpusubtype
        put_u32(&mut data, 12, 2); // MH_EXECUTE
        put_u32(&mut data, 16, 4); // ncmds
        put_u32(&mut data, 20, 256); // sizeofcmds
        put_u32(&mut data, 24, 0); // flags
        put_u32(&mut data, 28, 0); // reserved

        // LC_SEGMENT_64 __TEXT with one __text section.
        let segment = 32;
        put_u32(&mut data, segment, 0x19);
        put_u32(&mut data, segment + 4, 152);
        put_name(&mut data, segment + 8, "__TEXT");
        put_u64(&mut data, segment + 24, 0x1_0000_0000);
        put_u64(&mut data, segment + 32, 0x4000);
        put_u64(&mut data, segment + 40, 0);
        put_u64(&mut data, segment + 48, 0x1000);
        put_u32(&mut data, segment + 56, 5);
        put_u32(&mut data, segment + 60, 5);
        put_u32(&mut data, segment + 64, 1);
        put_u32(&mut data, segment + 68, 0);
        let section = segment + 72;
        put_name(&mut data, section, "__text");
        put_name(&mut data, section + 16, "__TEXT");
        put_u64(&mut data, section + 32, 0x1_0000_0f00);
        put_u64(&mut data, section + 40, 4);
        put_u32(&mut data, section + 48, 0xf00);
        put_u32(&mut data, section + 52, 2);
        put_u32(&mut data, section + 64, 0x8000_0400);

        // LC_ENCRYPTION_INFO_64
        let encryption = segment + 152;
        put_u32(&mut data, encryption, 0x2c);
        put_u32(&mut data, encryption + 4, 24);
        put_u32(&mut data, encryption + 8, 0xf00);
        put_u32(&mut data, encryption + 12, 0x100);
        put_u32(&mut data, encryption + 16, cryptid);

        // LC_MAIN
        let main = encryption + 24;
        put_u32(&mut data, main, 0x8000_0028);
        put_u32(&mut data, main + 4, 24);
        put_u64(&mut data, main + 8, 0xf00);
        put_u64(&mut data, main + 16, 0);

        // LC_LOAD_DYLIB
        let dylib = main + 24;
        put_u32(&mut data, dylib, 0x0c);
        put_u32(&mut data, dylib + 4, 56);
        put_u32(&mut data, dylib + 8, 24);
        put_u32(&mut data, dylib + 12, 2);
        put_u32(&mut data, dylib + 16, 0x1_0000);
        put_u32(&mut data, dylib + 20, 0x1_0000);
        put_name(&mut data, dylib + 24, "/usr/lib/libSystem.B.dylib");

        // ret
        put_u32(&mut data, 0xf00, 0xd65f_03c0);
        data
    }

    #[test]
    fn parses_synthetic_macho_metadata() {
        let loader = MachOLoader::from_bytes(&synthetic_macho(0)).unwrap();
        assert_eq!(loader.base_vaddr, 0x1_0000_0000);
        assert_eq!(loader.entry_point, 0x1_0000_0f00);
        assert_eq!(loader.cryptid, 0);
        assert!(!loader.is_encrypted());
        assert_eq!(loader.libs, vec!["/usr/lib/libSystem.B.dylib"]);
        let text = loader.get_text_section().unwrap();
        assert_eq!(text.addr, 0x1_0000_0f00);
        assert_eq!(loader.get_section_bytes(text).unwrap(), vec![0xc0, 0x03, 0x5f, 0xd6]);
    }

    #[test]
    fn detects_fairplay_cryptid() {
        let loader = MachOLoader::from_bytes(&synthetic_macho(1)).unwrap();
        assert_eq!(loader.cryptid, 1);
        assert!(loader.is_encrypted());
    }

    #[test]
    fn selects_arm64_slice_from_fat_binary() {
        let arm = synthetic_macho(0);
        let mut fat = vec![0u8; 0x1000 + arm.len()];
        fat[0..4].copy_from_slice(&0xcafe_babeu32.to_be_bytes());
        fat[4..8].copy_from_slice(&2u32.to_be_bytes());
        // x86_64 slice first, ARM64 slice second.
        let mut put_be = |offset: usize, value: u32| {
            fat[offset..offset + 4].copy_from_slice(&value.to_be_bytes());
        };
        put_be(8, 0x0100_0007);
        put_be(12, 3);
        put_be(16, 0x100);
        put_be(20, 16);
        put_be(24, 4);
        put_be(28, CPU_TYPE_ARM64);
        put_be(32, 0);
        put_be(36, 0x1000);
        put_be(40, arm.len() as u32);
        put_be(44, 12);
        fat[0x1000..].copy_from_slice(&arm);

        let loader = MachOLoader::from_bytes(&fat).unwrap();
        assert_eq!(loader.entry_point, 0x1_0000_0f00);
        assert_eq!(loader.binary.len(), arm.len());
    }

    #[test]
    fn zerofill_section_reads_as_zeros() {
        let loader = MachOLoader {
            binary: vec![0xaa; 16],
            base_vaddr: 0x1_0000_0000,
            entry_point: 0x1_0000_0000,
            segments: vec![],
            sections: vec![SectionInfo {
                segname: "__DATA".into(),
                sectname: "__bss".into(),
                addr: 0x1_0000_8000,
                size: 8,
                offset: 0,
                align: 3,
                flags: 1,
                kind: SectionKind::Bss,
            }],
            symbols: vec![],
            cryptid: 0,
            libs: vec![],
        };
        assert_eq!(
            loader.get_section_bytes(&loader.sections[0]).unwrap(),
            vec![0; 8]
        );
    }
}
