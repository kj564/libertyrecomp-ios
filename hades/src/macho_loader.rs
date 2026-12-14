// Mach-O Loader — Parse .ipa → Mach-O binary using goblin
//
// Flow:
// 1. .ipa = ZIP file → unzip → Payload/*.app/*.app/{executable}
// 2. Parse Mach-O header (goblin::mach::MachO)
// 3. Extract segments (__TEXT, __DATA, __LINKEDIT)
// 4. Extract sections (__text, __data, __bss, etc.)
// 5. Extract symbol table (for function boundaries)
// 6. Map virtual addresses to linear offsets

use goblin::mach::load_command::CommandVariant;
use goblin::mach::{Mach, MachO};
use goblin::Object;

/// CPU_TYPE_ARM64 (CPU_TYPE_ARM | CPU_ARCH_ABI64)
const CPU_TYPE_ARM64: u32 = 0x0100_000C;

pub struct MachOLoader {
    pub binary: Vec<u8>,
    pub base_vaddr: u64,
    pub entry_point: u64,
    pub segments: Vec<SegmentInfo>,
    pub sections: Vec<SectionInfo>,
    pub symbols: Vec<SymbolInfo>,
    /// LC_ENCRYPTION_INFO cryptid (0 = not encrypted / no encryption command)
    pub cryptid: u32,
    /// Dylibs this binary depends on (LC_LOAD_DYLIB etc.)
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
}

#[derive(Clone, Debug)]
pub struct SectionInfo {
    pub segname: String,
    pub sectname: String,
    pub addr: u64,
    pub size: u64,
    pub offset: u64,
    pub kind: SectionKind,
}

#[derive(Clone, Debug, PartialEq)]
pub enum SectionKind {
    Text,       // __TEXT,__text — executable code
    Data,       // __DATA,__data — initialized data
    Bss,        // __DATA,__bss — zero-initialized data
    Got,        // __DATA,__got — global offset table
    Stubs,      // __TEXT,__stubs — function stubs
    ObjcClasslist, // __DATA,__objc_classlist
    ObjcSelrefs,   // __DATA,__objc_selrefs
    Other,
}

#[derive(Clone, Debug)]
pub struct SymbolInfo {
    pub name: String,
    pub addr: u64,
    pub size: u64,
    pub is_function: bool,
}

impl MachOLoader {
    /// Load from raw Mach-O binary bytes
    pub fn from_bytes(data: &[u8]) -> Result<Self, String> {
        let object = Object::parse(data)
            .map_err(|e| format!("Failed to parse binary: {}", e))?;

        match object {
            Object::Mach(mach) => {
                match mach {
                    Mach::Binary(macho) => Self::parse_macho(&macho, data),
                    Mach::Fat(fat) => {
                        // Fat binary — prefer the ARM64 slice (real .ipa
                        // executables are usually arm64-only or arm64+x86_64),
                        // fall back to the first slice.
                        let arches = fat.arches()
                            .map_err(|e| format!("Failed to read fat arches: {}", e))?;
                        let slice = arches.iter()
                            .find(|a| a.cputype == CPU_TYPE_ARM64)
                            .or_else(|| arches.first())
                            .ok_or("Empty fat binary")?;
                        let start = slice.offset as usize;
                        let end = start.checked_add(slice.size as usize)
                            .filter(|&e| e <= data.len())
                            .ok_or("Fat slice out of bounds")?;
                        let slice_data = &data[start..end];
                        let sub_obj = Object::parse(slice_data)
                            .map_err(|e| format!("Failed to parse fat slice: {}", e))?;
                        if let Object::Mach(Mach::Binary(m)) = sub_obj {
                            Self::parse_macho(&m, slice_data)
                        } else {
                            Err("Fat slice is not Mach-O".into())
                        }
                    }
                }
            }
            _ => Err("Not a Mach-O binary".into()),
        }
    }

    fn parse_macho(macho: &MachO, data: &[u8]) -> Result<Self, String> {
        let mut segments = Vec::new();
        let mut sections = Vec::new();
        let mut symbols = Vec::new();
        let mut base_vaddr = 0u64;

        // Parse segments
        for seg in macho.segments.iter() {
            let seg_name = seg.name().unwrap_or("").trim_end_matches('\0').to_string();
            let seg_info = SegmentInfo {
                name: seg_name.clone(),
                vmaddr: seg.vmaddr,
                vmsize: seg.vmsize,
                fileoff: seg.fileoff,
                filesize: seg.filesize,
                prot: seg.initprot,
            };

            // Base vaddr = __TEXT vmaddr (skip __PAGEZERO at 0); fall back
            // to the first segment mapped above zero.
            if seg_name == "__TEXT" && seg.vmaddr > 0 {
                base_vaddr = seg.vmaddr;
            } else if base_vaddr == 0 && seg.vmaddr > 0 {
                base_vaddr = seg.vmaddr;
            }

            segments.push(seg_info);

            // Parse sections within segment
            if let Ok(seg_sections) = seg.sections() {
                for (s, _section_data) in seg_sections {
                    let sect_name = s.name().unwrap_or("").trim_end_matches('\0').to_string();
                    let seg_n = s.segname().unwrap_or("").trim_end_matches('\0').to_string();

                    let kind = match (seg_n.as_str(), sect_name.as_str()) {
                        ("__TEXT", "__text") => SectionKind::Text,
                        ("__DATA", "__data") | ("__DATA_CONST", "__const") => SectionKind::Data,
                        ("__DATA", "__bss") | ("__DATA", "__common") => SectionKind::Bss,
                        ("__DATA", "__got") | ("__DATA_CONST", "__got")
                        | ("__DATA", "__la_symbol_ptr") => SectionKind::Got,
                        ("__TEXT", "__stubs") => SectionKind::Stubs,
                        (_, "__objc_classlist") => SectionKind::ObjcClasslist,
                        (_, "__objc_selrefs") => SectionKind::ObjcSelrefs,
                        _ => SectionKind::Other,
                    };

                    sections.push(SectionInfo {
                        segname: seg_n,
                        sectname: sect_name,
                        addr: s.addr,
                        size: s.size,
                        offset: s.offset as u64,
                        kind,
                    });
                }
            }
        }

        // Parse symbols (skip stab debug entries, common in real binaries)
        for sym_result in macho.symbols() {
            if let Ok((name, nlist)) = sym_result {
                let name = name.trim_end_matches('\0');
                if !name.is_empty() && nlist.n_value > 0 && !nlist.is_stab() {
                    let is_func = nlist.is_global() || name.starts_with('_');
                    symbols.push(SymbolInfo {
                        name: name.to_string(),
                        addr: nlist.n_value,
                        size: 0, // filled in below from sorted addresses
                        is_function: is_func,
                    });
                }
            }
        }

        // Derive symbol sizes from the next symbol's address
        symbols.sort_by_key(|s| s.addr);
        symbols.dedup_by(|a, b| a.addr == b.addr && a.name == b.name);
        let text_end = sections.iter()
            .find(|s| s.kind == SectionKind::Text)
            .map(|s| s.addr + s.size)
            .unwrap_or(0);
        for i in 0..symbols.len() {
            let next = symbols.get(i + 1).map(|s| s.addr).unwrap_or(text_end);
            if next > symbols[i].addr {
                symbols[i].size = next - symbols[i].addr;
            }
        }

        // Entry point: LC_MAIN/LC_UNIXTHREAD vaddr from goblin, else __text
        let entry_point = if macho.entry != 0 {
            macho.entry
        } else {
            sections.iter()
                .find(|s| s.kind == SectionKind::Text)
                .map(|s| s.addr)
                .unwrap_or(base_vaddr)
        };

        // FairPlay encryption state from LC_ENCRYPTION_INFO(_64)
        let mut cryptid = 0u32;
        for lc in &macho.load_commands {
            match &lc.command {
                CommandVariant::EncryptionInfo64(info) => cryptid = info.cryptid,
                CommandVariant::EncryptionInfo32(info) => cryptid = info.cryptid,
                _ => {}
            }
        }

        let libs = macho.libs.iter().map(|s| s.to_string()).collect();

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

    /// Get the __TEXT,__text section (executable code)
    pub fn get_text_section(&self) -> Option<&SectionInfo> {
        self.sections.iter().find(|s| s.kind == SectionKind::Text)
    }

    /// Get raw bytes of a section
    pub fn get_section_bytes(&self, section: &SectionInfo) -> Option<Vec<u8>> {
        let start = section.offset as usize;
        let end = start + section.size as usize;
        if end <= self.binary.len() {
            Some(self.binary[start..end].to_vec())
        } else {
            None
        }
    }

    /// Find function boundaries from symbol table
    pub fn get_functions(&self) -> Vec<FunctionInfo> {
        let text = self.get_text_section();
        let text_start = text.map(|t| t.addr).unwrap_or(0);
        let text_end = text.map(|t| t.addr + t.size).unwrap_or(0);

        self.symbols.iter()
            .filter(|s| s.is_function && s.addr >= text_start && s.addr < text_end)
            .map(|s| FunctionInfo {
                name: s.name.clone(),
                addr: s.addr,
                size: s.size,
            })
            .collect()
    }

    /// Check if binary is encrypted (FairPlay DRM).
    /// Authoritative signal: LC_ENCRYPTION_INFO(_64) cryptid != 0.
    /// Decrypted binaries keep the load command with cryptid == 0;
    /// binaries without the command (dylibs, test builds) are not encrypted.
    pub fn is_encrypted(&self) -> bool {
        self.cryptid != 0
    }
}

#[derive(Clone, Debug)]
pub struct FunctionInfo {
    pub name: String,
    pub addr: u64,
    pub size: u64,
}
