// Mach-O Loader — Parse .ipa → Mach-O binary using goblin
//
// Flow:
// 1. .ipa = ZIP file → unzip → Payload/*.app/*.app/{executable}
// 2. Parse Mach-O header (goblin::mach::MachO)
// 3. Extract segments (__TEXT, __DATA, __LINKEDIT)
// 4. Extract sections (__text, __data, __bss, etc.)
// 5. Extract symbol table (for function boundaries)
// 6. Map virtual addresses to linear offsets

use goblin::mach::{Mach, MachO};
use goblin::Object;

pub struct MachOLoader {
    pub binary: Vec<u8>,
    pub base_vaddr: u64,
    pub entry_point: u64,
    pub segments: Vec<SegmentInfo>,
    pub sections: Vec<SectionInfo>,
    pub symbols: Vec<SymbolInfo>,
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
                        // Fat binary — pick first slice (usually ARM64)
                        let slice = fat.arches.first()
                            .ok_or("Empty fat binary")?;
                        let slice_data = &data[slice.offset as usize..(slice.offset + slice.size) as usize];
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
            let seg_name = seg.name().trim_end_matches('\0').to_string();
            let seg_info = SegmentInfo {
                name: seg_name.clone(),
                vmaddr: seg.vmaddr,
                vmsize: seg.vmsize,
                fileoff: seg.fileoff,
                filesize: seg.filesize,
                prot: seg.initprot,
            };

            if base_vaddr == 0 && seg.vmaddr > 0 {
                base_vaddr = seg.vmaddr;
            }

            segments.push(seg_info);

            // Parse sections within segment
            for sect in seg.sections() {
                if let Ok(s) = sect {
                    let sect_name = s.name().trim_end_matches('\0').to_string();
                    let seg_n = s.segname().trim_end_matches('\0').to_string();

                    let kind = match (seg_n.as_str(), sect_name.as_str()) {
                        ("__TEXT", "__text") => SectionKind::Text,
                        ("__DATA", "__data") => SectionKind::Data,
                        ("__DATA", "__bss") => SectionKind::Bss,
                        ("__DATA", "__got") => SectionKind::Got,
                        ("__TEXT", "__stubs") => SectionKind::Stubs,
                        ("__DATA", "__objc_classlist") => SectionKind::ObjcClasslist,
                        ("__DATA", "__objc_selrefs") => SectionKind::ObjcSelrefs,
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

        // Parse symbols
        if let Ok(syms) = macho.symbols() {
            for sym_result in syms {
                if let Ok(sym) = sym_result {
                    let name = sym.name().trim_end_matches('\0').to_string();
                    if !name.is_empty() && sym.n_value > 0 {
                        let is_func = sym.is_external() || name.starts_with("_");
                        symbols.push(SymbolInfo {
                            name,
                            addr: sym.n_value,
                            size: 0, // Size not always available
                            is_function: is_func,
                        });
                    }
                }
            }
        }

        // Entry point: typically _main or start of __TEXT,__text
        let entry_point = sections.iter()
            .find(|s| s.kind == SectionKind::Text)
            .map(|s| s.addr)
            .unwrap_or(base_vaddr);

        Ok(Self {
            binary: data.to_vec(),
            base_vaddr,
            entry_point,
            segments,
            sections,
            symbols,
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

    /// Check if binary is encrypted (FairPlay DRM)
    pub fn is_encrypted(&self) -> bool {
        // Check for LC_ENCRYPTION_INFO load command
        // If cryptid != 0, binary is encrypted
        // goblin exposes this via macho.load_commands
        // For now, check if __TEXT section has valid code
        if let Some(text) = self.get_text_section() {
            if let Some(bytes) = self.get_section_bytes(text) {
                // ARM64 instructions are 4 bytes, check first few
                if bytes.len() >= 4 {
                    let first_insn = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
                    // 0x00000000 or 0xFFFFFFFF usually means encrypted
                    first_insn == 0 || first_insn == 0xFFFFFFFF
                } else {
                    false
                }
            } else {
                true
            }
        } else {
            false
        }
    }
}

#[derive(Clone, Debug)]
pub struct FunctionInfo {
    pub name: String,
    pub addr: u64,
    pub size: u64,
}
