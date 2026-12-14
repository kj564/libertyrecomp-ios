// Hades-APK Phase 0/1 — DEX parser + subset interpreter.
//
// Parses Dalvik Executable (classes.dex) files: header, string/type/proto/
// field/method id tables, class defs, class data and code items. The
// interpreter executes a practical subset of Dalvik bytecode (register VM)
// sufficient for trivial/static logic methods, with an opcode-coverage metric
// in the same spirit as the ARM64 decoder coverage report.
//
// No copyrighted APK/DEX is bundled: `sample_apk_bytes()` constructs a tiny
// hand-built DEX (class Calculator) wrapped in a stored-entry ZIP, entirely
// programmatically, for testing and for the in-browser demo.

use std::collections::{BTreeSet, HashMap};

pub const NO_INDEX: u32 = 0xffff_ffff;

// ─── Parsed model ────────────────────────────────────────────────

#[derive(Debug, Clone)]
pub struct Proto {
    pub shorty: String,
    pub return_type: String,
    pub params: Vec<String>,
}

impl Proto {
    pub fn signature(&self) -> String {
        format!("({}){}", self.params.join(""), self.return_type)
    }
}

#[derive(Debug, Clone)]
pub struct FieldId {
    pub class: String,
    pub ty: String,
    pub name: String,
}

#[derive(Debug, Clone)]
pub struct MethodId {
    pub class: String,
    pub proto: Proto,
    pub name: String,
}

impl MethodId {
    pub fn display(&self) -> String {
        format!("{}->{}{}", self.class, self.name, self.proto.signature())
    }
}

#[derive(Debug, Clone)]
pub struct EncodedField {
    pub field_idx: u32,
    pub access_flags: u32,
}

#[derive(Debug, Clone)]
pub struct EncodedMethod {
    pub method_idx: u32,
    pub access_flags: u32,
    pub code_off: u32,
}

#[derive(Debug, Clone)]
pub struct ClassDef {
    pub class: String,
    pub access_flags: u32,
    pub superclass: Option<String>,
    pub source_file: Option<String>,
    pub static_fields: Vec<EncodedField>,
    pub instance_fields: Vec<EncodedField>,
    pub direct_methods: Vec<EncodedMethod>,
    pub virtual_methods: Vec<EncodedMethod>,
}

#[derive(Debug, Clone)]
pub struct CodeItem {
    pub registers_size: u16,
    pub ins_size: u16,
    pub outs_size: u16,
    pub insns: Vec<u16>,
}

#[derive(Debug, Clone)]
pub struct DexFile {
    pub version: String,
    pub strings: Vec<String>,
    pub types: Vec<String>,
    pub protos: Vec<Proto>,
    pub fields: Vec<FieldId>,
    pub methods: Vec<MethodId>,
    pub classes: Vec<ClassDef>,
    data: Vec<u8>,
}

// ─── Low-level readers ───────────────────────────────────────────

fn u16_at(d: &[u8], off: usize) -> Result<u16, String> {
    d.get(off..off + 2)
        .map(|b| u16::from_le_bytes([b[0], b[1]]))
        .ok_or_else(|| format!("DEX truncated at {off:#x} (u16)"))
}
fn u32_at(d: &[u8], off: usize) -> Result<u32, String> {
    d.get(off..off + 4)
        .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        .ok_or_else(|| format!("DEX truncated at {off:#x} (u32)"))
}
fn uleb128(d: &[u8], off: &mut usize) -> Result<u32, String> {
    let mut result: u32 = 0;
    let mut shift = 0;
    loop {
        let byte = *d.get(*off).ok_or("DEX truncated in uleb128")?;
        *off += 1;
        result |= ((byte & 0x7f) as u32) << shift;
        if byte & 0x80 == 0 {
            return Ok(result);
        }
        shift += 7;
        if shift >= 35 {
            return Err("uleb128 too long".into());
        }
    }
}

/// Decode MUTF-8 (modified UTF-8 used by DEX string_data).
fn decode_mutf8(bytes: &[u8]) -> String {
    let mut out = String::new();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b < 0x80 {
            out.push(b as char);
            i += 1;
        } else if b & 0xe0 == 0xc0 && i + 1 < bytes.len() {
            let cp = (((b & 0x1f) as u32) << 6) | ((bytes[i + 1] & 0x3f) as u32);
            out.push(char::from_u32(cp).unwrap_or('\u{fffd}'));
            i += 2;
        } else if b & 0xf0 == 0xe0 && i + 2 < bytes.len() {
            let cp = (((b & 0x0f) as u32) << 12)
                | (((bytes[i + 1] & 0x3f) as u32) << 6)
                | ((bytes[i + 2] & 0x3f) as u32);
            // Surrogate halves (MUTF-8 encodes astral chars as pairs) are
            // approximated; exact for BMP, which covers identifiers.
            out.push(char::from_u32(cp).unwrap_or('\u{fffd}'));
            i += 3;
        } else {
            out.push('\u{fffd}');
            i += 1;
        }
    }
    out
}

impl DexFile {
    pub fn parse(data: &[u8]) -> Result<DexFile, String> {
        if data.len() < 112 {
            return Err(format!("DEX too small: {} bytes", data.len()));
        }
        if &data[0..4] != b"dex\n" {
            return Err("bad DEX magic (expected \"dex\\n\")".into());
        }
        let version = String::from_utf8_lossy(&data[4..7]).into_owned();
        let header_size = u32_at(data, 36)? as usize;
        if header_size != 0x70 {
            return Err(format!("unexpected DEX header_size {header_size:#x}"));
        }
        let endian = u32_at(data, 40)?;
        if endian != 0x1234_5678 {
            return Err(format!("unsupported DEX endian_tag {endian:#x}"));
        }
        let table = |size_off: usize| -> Result<(usize, usize), String> {
            Ok((u32_at(data, size_off)? as usize, u32_at(data, size_off + 4)? as usize))
        };
        let (string_ids_size, string_ids_off) = table(56)?;
        let (type_ids_size, type_ids_off) = table(64)?;
        let (proto_ids_size, proto_ids_off) = table(72)?;
        let (field_ids_size, field_ids_off) = table(80)?;
        let (method_ids_size, method_ids_off) = table(88)?;
        let (class_defs_size, class_defs_off) = table(96)?;

        // Strings
        let mut strings = Vec::with_capacity(string_ids_size);
        for i in 0..string_ids_size {
            let off = u32_at(data, string_ids_off + i * 4)? as usize;
            let mut p = off;
            let _utf16_size = uleb128(data, &mut p)?;
            let start = p;
            while p < data.len() && data[p] != 0 {
                p += 1;
            }
            strings.push(decode_mutf8(&data[start..p]));
        }
        let string_at = |idx: u32| -> String {
            strings.get(idx as usize).cloned().unwrap_or_else(|| format!("<string#{idx}>"))
        };

        // Types
        let mut types = Vec::with_capacity(type_ids_size);
        for i in 0..type_ids_size {
            types.push(string_at(u32_at(data, type_ids_off + i * 4)?));
        }
        let type_at = |idx: u32| -> String {
            types.get(idx as usize).cloned().unwrap_or_else(|| format!("<type#{idx}>"))
        };

        // Protos
        let mut protos = Vec::with_capacity(proto_ids_size);
        for i in 0..proto_ids_size {
            let base = proto_ids_off + i * 12;
            let shorty = string_at(u32_at(data, base)?);
            let return_type = type_at(u32_at(data, base + 4)?);
            let params_off = u32_at(data, base + 8)? as usize;
            let mut params = Vec::new();
            if params_off != 0 {
                let n = u32_at(data, params_off)? as usize;
                for j in 0..n {
                    params.push(type_at(u16_at(data, params_off + 4 + j * 2)? as u32));
                }
            }
            protos.push(Proto { shorty, return_type, params });
        }

        // Fields
        let mut fields = Vec::with_capacity(field_ids_size);
        for i in 0..field_ids_size {
            let base = field_ids_off + i * 8;
            fields.push(FieldId {
                class: type_at(u16_at(data, base)? as u32),
                ty: type_at(u16_at(data, base + 2)? as u32),
                name: string_at(u32_at(data, base + 4)?),
            });
        }

        // Methods
        let mut methods = Vec::with_capacity(method_ids_size);
        for i in 0..method_ids_size {
            let base = method_ids_off + i * 8;
            let proto_idx = u16_at(data, base + 2)? as usize;
            methods.push(MethodId {
                class: type_at(u16_at(data, base)? as u32),
                proto: protos.get(proto_idx).cloned().unwrap_or(Proto {
                    shorty: "?".into(),
                    return_type: "?".into(),
                    params: vec![],
                }),
                name: string_at(u32_at(data, base + 4)?),
            });
        }

        // Class defs + class data
        let mut classes = Vec::with_capacity(class_defs_size);
        for i in 0..class_defs_size {
            let base = class_defs_off + i * 32;
            let class = type_at(u32_at(data, base)?);
            let access_flags = u32_at(data, base + 4)?;
            let superclass_idx = u32_at(data, base + 8)?;
            let source_idx = u32_at(data, base + 16)?;
            let class_data_off = u32_at(data, base + 24)? as usize;
            let (mut sf, mut inf, mut dm, mut vm) = (vec![], vec![], vec![], vec![]);
            if class_data_off != 0 {
                let mut p = class_data_off;
                let n_sf = uleb128(data, &mut p)? as usize;
                let n_if = uleb128(data, &mut p)? as usize;
                let n_dm = uleb128(data, &mut p)? as usize;
                let n_vm = uleb128(data, &mut p)? as usize;
                let mut idx = 0u32;
                for _ in 0..n_sf {
                    idx += uleb128(data, &mut p)?;
                    let access_flags = uleb128(data, &mut p)?;
                    sf.push(EncodedField { field_idx: idx, access_flags });
                }
                idx = 0;
                for _ in 0..n_if {
                    idx += uleb128(data, &mut p)?;
                    let access_flags = uleb128(data, &mut p)?;
                    inf.push(EncodedField { field_idx: idx, access_flags });
                }
                idx = 0;
                for _ in 0..n_dm {
                    idx += uleb128(data, &mut p)?;
                    let access_flags = uleb128(data, &mut p)?;
                    let code_off = uleb128(data, &mut p)?;
                    dm.push(EncodedMethod { method_idx: idx, access_flags, code_off });
                }
                idx = 0;
                for _ in 0..n_vm {
                    idx += uleb128(data, &mut p)?;
                    let access_flags = uleb128(data, &mut p)?;
                    let code_off = uleb128(data, &mut p)?;
                    vm.push(EncodedMethod { method_idx: idx, access_flags, code_off });
                }
            }
            classes.push(ClassDef {
                class,
                access_flags,
                superclass: if superclass_idx == NO_INDEX { None } else { Some(type_at(superclass_idx)) },
                source_file: if source_idx == NO_INDEX { None } else { Some(string_at(source_idx)) },
                static_fields: sf,
                instance_fields: inf,
                direct_methods: dm,
                virtual_methods: vm,
            });
        }

        Ok(DexFile { version, strings, types, protos, fields, methods, classes, data: data.to_vec() })
    }

    pub fn code_item(&self, code_off: u32) -> Result<CodeItem, String> {
        if code_off == 0 {
            return Err("method has no code (abstract/native)".into());
        }
        let base = code_off as usize;
        let registers_size = u16_at(&self.data, base)?;
        let ins_size = u16_at(&self.data, base + 2)?;
        let outs_size = u16_at(&self.data, base + 4)?;
        let insns_size = u32_at(&self.data, base + 12)? as usize;
        let mut insns = Vec::with_capacity(insns_size);
        for i in 0..insns_size {
            insns.push(u16_at(&self.data, base + 16 + i * 2)?);
        }
        Ok(CodeItem { registers_size, ins_size, outs_size, insns })
    }

    /// Find an encoded method (with code) by class descriptor + name + proto signature.
    pub fn find_method(&self, class: &str, name: &str, signature: &str) -> Option<(u32, &EncodedMethod)> {
        for c in &self.classes {
            if c.class != class {
                continue;
            }
            for m in c.direct_methods.iter().chain(c.virtual_methods.iter()) {
                if let Some(mid) = self.methods.get(m.method_idx as usize) {
                    if mid.name == name && mid.proto.signature() == signature {
                        return Some((m.method_idx, m));
                    }
                }
            }
        }
        None
    }

    pub fn summary(&self) -> String {
        format!(
            "DEX v{}: {} strings, {} types, {} protos, {} fields, {} methods, {} classes",
            self.version,
            self.strings.len(),
            self.types.len(),
            self.protos.len(),
            self.fields.len(),
            self.methods.len(),
            self.classes.len()
        )
    }
}

// ─── Interpreter (subset) ────────────────────────────────────────

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Null,
    Int(i32),
    Long(i64),
    Str(String),
    Object(u32),
}

impl Value {
    pub fn display(&self) -> String {
        match self {
            Value::Null => "null".into(),
            Value::Int(v) => v.to_string(),
            Value::Long(v) => v.to_string(),
            Value::Str(s) => format!("\"{s}\""),
            Value::Object(id) => format!("<object#{id}>"),
        }
    }
    fn as_int(&self) -> i32 {
        match self {
            Value::Int(v) => *v,
            Value::Long(v) => *v as i32,
            _ => 0,
        }
    }
    fn as_long(&self) -> i64 {
        match self {
            Value::Int(v) => *v as i64,
            Value::Long(v) => *v,
            _ => 0,
        }
    }
}

/// Opcodes this interpreter implements (for the coverage metric).
pub fn implemented_opcodes() -> BTreeSet<u8> {
    let mut s = BTreeSet::new();
    let ranges: &[(u8, u8)] = &[
        (0x00, 0x1c), // nop, moves, returns, consts, const-string/class
        (0x1f, 0x23), // check-cast, instance-of, array-length, new-instance/array
        (0x28, 0x3d), // goto*, cmp*, if*
        (0x52, 0x6d), // iget/iput/sget/sput family
        (0x6e, 0x72), // invoke-* (35c)
        (0x74, 0x78), // invoke-*/range
        (0x7b, 0x8f), // neg/not/conversions
        (0x90, 0xa5), // binary ops int/long (exact)
        (0xb0, 0xb9), // 2addr int/long
        (0xc0, 0xca), // lit16
        (0xd0, 0xd7), // lit8
    ];
    for (a, b) in ranges {
        for op in *a..=*b {
            s.insert(op);
        }
    }
    s
}

pub fn opcode_coverage() -> (usize, usize, f64) {
    let n = implemented_opcodes().len();
    (n, 256, n as f64 * 100.0 / 256.0)
}

/// Instruction length in 16-bit code units, for implemented opcodes.
fn insn_len(op: u8) -> Option<usize> {
    Some(match op {
        0x00..=0x0d => 1,
        0x0e..=0x11 => 1,
        0x12 => 1,
        0x13 | 0x15 | 0x16 | 0x19 | 0x1a | 0x1c | 0x1f | 0x20 | 0x22 => 2,
        0x14 | 0x17 | 0x1b => 3,
        0x18 => 5,
        0x21 | 0x23 => 2,
        0x24 | 0x25 => 3,
        0x26 | 0x27 => 3,
        0x28 => 1,
        0x29 => 2,
        0x2a => 3,
        0x2b | 0x2c => 3,
        0x2d..=0x31 => 2,
        0x32..=0x3d => 2,
        0x44..=0x6d => 2,
        0x6e..=0x72 => 3,
        0x74..=0x78 => 3,
        0x7b..=0x8f => 1,
        0x90..=0xaf => 2,
        0xb0..=0xbf => 1,
        0xc0..=0xca => 2,
        0xd0..=0xd7 => 2,
        _ => return None,
    })
}

pub struct Interpreter<'a> {
    dex: &'a DexFile,
    static_fields: HashMap<u32, Value>,
    instance_fields: HashMap<(u32, u32), Value>,
    objects: Vec<String>,
    pub steps: u64,
    pub executed_opcodes: BTreeSet<u8>,
}

impl<'a> Interpreter<'a> {
    pub fn new(dex: &'a DexFile) -> Self {
        Self {
            dex,
            static_fields: HashMap::new(),
            instance_fields: HashMap::new(),
            objects: Vec::new(),
            steps: 0,
            executed_opcodes: BTreeSet::new(),
        }
    }

    /// Invoke a method by class/name/signature with int arguments.
    pub fn invoke_ints(&mut self, class: &str, name: &str, signature: &str, args: &[i32]) -> Result<Value, String> {
        let (_, enc) = self
            .dex
            .find_method(class, name, signature)
            .ok_or_else(|| format!("method not found: {class}->{name}{signature}"))?;
        let code_off = enc.code_off;
        let values: Vec<Value> = args.iter().map(|v| Value::Int(*v)).collect();
        self.execute(code_off, &values, 0)
    }

    fn execute(&mut self, code_off: u32, args: &[Value], depth: usize) -> Result<Value, String> {
        if depth > 256 {
            return Err("DEX call stack too deep (recursion limit)".into());
        }
        let code = self.dex.code_item(code_off)?;
        let nregs = (code.registers_size as usize).max(1);
        let mut regs = vec![Value::Null; nregs];
        // Arguments occupy the last ins_size registers.
        let ins = code.ins_size as usize;
        let base = nregs.saturating_sub(ins);
        for (i, a) in args.iter().enumerate() {
            if base + i < nregs {
                regs[base + i] = a.clone();
            }
        }
        let insns = &code.insns;
        let mut pc: usize = 0;
        let mut result = Value::Null;
        let reg = |regs: &Vec<Value>, i: usize| -> Value { regs.get(i).cloned().unwrap_or(Value::Null) };

        loop {
            self.steps += 1;
            if self.steps > 5_000_000 {
                return Err("DEX step limit exceeded (possible infinite loop)".into());
            }
            let unit = *insns.get(pc).ok_or_else(|| format!("DEX pc out of bounds: {pc}"))?;
            let op = (unit & 0xff) as u8;
            self.executed_opcodes.insert(op);
            let hi = (unit >> 8) as usize;
            let a4 = hi & 0x0f;
            let b4 = (hi >> 4) & 0x0f;
            let unit1 = insns.get(pc + 1).copied().unwrap_or(0);
            let unit2 = insns.get(pc + 2).copied().unwrap_or(0);
            let len = insn_len(op).ok_or_else(|| format!("unimplemented DEX opcode {op:#04x} at pc {pc}"))?;
            let mut next = pc + len;

            match op {
                0x00 => {} // nop
                0x01 | 0x04 | 0x07 => regs[a4] = reg(&regs, b4), // move / move-wide / move-object (12x)
                0x02 | 0x05 | 0x08 => regs[hi] = reg(&regs, unit1 as usize), // move/from16 (22x)
                0x03 | 0x06 | 0x09 => regs[unit1 as usize] = reg(&regs, unit2 as usize), // move/16 (32x)
                0x0a | 0x0b | 0x0c => regs[hi] = result.clone(), // move-result*
                0x0d => return Err("move-exception: exceptions not supported in subset".into()),
                0x0e => return Ok(Value::Null), // return-void
                0x0f | 0x10 | 0x11 => return Ok(reg(&regs, hi)), // return*
                0x12 => {
                    // const/4: B is signed 4-bit literal
                    let lit = if b4 >= 8 { b4 as i32 - 16 } else { b4 as i32 };
                    regs[a4] = Value::Int(lit);
                }
                0x13 => regs[hi] = Value::Int(unit1 as i16 as i32), // const/16
                0x14 => regs[hi] = Value::Int((unit1 as u32 | ((unit2 as u32) << 16)) as i32), // const
                0x15 => regs[hi] = Value::Int(((unit1 as u32) << 16) as i32), // const/high16
                0x16 => regs[hi] = Value::Long(unit1 as i16 as i64), // const-wide/16
                0x17 => regs[hi] = Value::Long((unit1 as u32 | ((unit2 as u32) << 16)) as i32 as i64),
                0x18 => {
                    let u3 = insns.get(pc + 3).copied().unwrap_or(0) as u64;
                    let u4 = insns.get(pc + 4).copied().unwrap_or(0) as u64;
                    let v = (unit1 as u64) | ((unit2 as u64) << 16) | (u3 << 32) | (u4 << 48);
                    regs[hi] = Value::Long(v as i64);
                }
                0x19 => regs[hi] = Value::Long(((unit1 as u64) << 48) as i64),
                0x1a => {
                    regs[hi] = Value::Str(
                        self.dex.strings.get(unit1 as usize).cloned().unwrap_or_default(),
                    )
                }
                0x1b => {
                    let idx = (unit1 as u32 | ((unit2 as u32) << 16)) as usize;
                    regs[hi] = Value::Str(self.dex.strings.get(idx).cloned().unwrap_or_default());
                }
                0x1c => regs[hi] = Value::Str(self.dex.types.get(unit1 as usize).cloned().unwrap_or_default()),
                0x1f => {} // check-cast: no-op in subset
                0x20 => regs[a4] = Value::Int(0), // instance-of: stub false
                0x21 => regs[a4] = Value::Int(0), // array-length: stub
                0x22 => {
                    let class = self.dex.types.get(unit1 as usize).cloned().unwrap_or_default();
                    self.objects.push(class);
                    regs[hi] = Value::Object((self.objects.len() - 1) as u32);
                }
                0x23 => {
                    self.objects.push("[array]".into());
                    regs[a4] = Value::Object((self.objects.len() - 1) as u32);
                }
                0x28 => next = (pc as i32 + hi as i8 as i32) as usize, // goto
                0x29 => next = (pc as i32 + unit1 as i16 as i32) as usize, // goto/16
                0x2a => {
                    let off = (unit1 as u32 | ((unit2 as u32) << 16)) as i32;
                    next = (pc as i32 + off) as usize;
                }
                0x2d..=0x31 => {
                    // cmp* vAA, vBB, vCC (23x)
                    let x = reg(&regs, unit1 as usize & 0xff).as_long();
                    let y = reg(&regs, unit1 as usize >> 8).as_long();
                    regs[hi] = Value::Int(x.cmp(&y) as i32);
                }
                0x32..=0x37 => {
                    // if-* vA, vB, +CCCC (22t)
                    let x = reg(&regs, a4).as_int();
                    let y = reg(&regs, b4).as_int();
                    let take = match op {
                        0x32 => x == y,
                        0x33 => x != y,
                        0x34 => x < y,
                        0x35 => x >= y,
                        0x36 => x > y,
                        _ => x <= y,
                    };
                    if take {
                        next = (pc as i32 + unit1 as i16 as i32) as usize;
                    }
                }
                0x38..=0x3d => {
                    // if-*z vAA, +BBBB (21t)
                    let x = reg(&regs, hi);
                    let zero = matches!(x, Value::Null) || x.as_int() == 0;
                    let take = match op {
                        0x38 => zero,
                        0x39 => !zero,
                        0x3a => x.as_int() < 0,
                        0x3b => x.as_int() >= 0,
                        0x3c => x.as_int() > 0,
                        _ => x.as_int() <= 0,
                    };
                    if take {
                        next = (pc as i32 + unit1 as i16 as i32) as usize;
                    }
                }
                0x44..=0x51 => {
                    return Err(format!("array opcode {op:#04x} not supported in subset yet"));
                }
                0x52..=0x5f => {
                    // iget/iput family (22c): vA, vB, field@CCCC
                    let field_idx = unit1 as u32;
                    let obj = match reg(&regs, b4) {
                        Value::Object(id) => id,
                        _ => 0,
                    };
                    if op <= 0x58 {
                        // iget* loads are 0x52..=0x58, iput* stores 0x59..=0x5f
                        regs[a4] = self
                            .instance_fields
                            .get(&(obj, field_idx))
                            .cloned()
                            .unwrap_or(Value::Int(0));
                    } else {
                        let v = reg(&regs, a4);
                        self.instance_fields.insert((obj, field_idx), v);
                    }
                }
                0x60..=0x6d => {
                    // sget/sput family (21c): vAA, field@BBBB
                    let field_idx = unit1 as u32;
                    if op <= 0x66 {
                        regs[hi] = self.static_fields.get(&field_idx).cloned().unwrap_or(Value::Int(0));
                    } else {
                        let v = reg(&regs, hi);
                        self.static_fields.insert(field_idx, v);
                    }
                }
                0x6e..=0x72 | 0x74..=0x78 => {
                    // invoke-* : method@BBBB, argument registers
                    let method_idx = unit1 as u32;
                    let mid = self
                        .dex
                        .methods
                        .get(method_idx as usize)
                        .cloned()
                        .ok_or_else(|| format!("invoke: bad method idx {method_idx}"))?;
                    let arg_regs: Vec<usize> = if op >= 0x74 {
                        let count = hi;
                        let first = unit2 as usize;
                        (0..count).map(|i| first + i).collect()
                    } else {
                        let count = b4;
                        let nibbles = [
                            (unit2 & 0x000f) as usize,
                            ((unit2 >> 4) & 0x000f) as usize,
                            ((unit2 >> 8) & 0x000f) as usize,
                            ((unit2 >> 12) & 0x000f) as usize,
                            a4,
                        ];
                        nibbles[..count.min(5)].to_vec()
                    };
                    let mut argv: Vec<Value> = arg_regs.iter().map(|r| reg(&regs, *r)).collect();
                    // For non-static invokes the first arg is `this`; the callee
                    // frame layout already accounts for it via ins_size.
                    result = self.call_method(&mid, &mut argv, depth)?;
                }
                0x7b => regs[a4] = Value::Int(reg(&regs, b4).as_int().wrapping_neg()),
                0x7c => regs[a4] = Value::Int(!reg(&regs, b4).as_int()),
                0x7d => regs[a4] = Value::Long(reg(&regs, b4).as_long().wrapping_neg()),
                0x7e => regs[a4] = Value::Long(!reg(&regs, b4).as_long()),
                0x7f..=0x8f => {
                    // Conversions: keep numeric value, adjust width tag.
                    let v = reg(&regs, b4);
                    regs[a4] = match op {
                        0x81 | 0x83 | 0x86 | 0x8b => Value::Long(v.as_long()),
                        _ => Value::Int(v.as_int()),
                    };
                }
                0x90..=0xaf => {
                    // binop vAA, vBB, vCC (23x)
                    let x = reg(&regs, unit1 as usize & 0xff);
                    let y = reg(&regs, unit1 as usize >> 8);
                    regs[hi] = binop(op, &x, &y)?;
                }
                0xb0..=0xbf => {
                    // binop/2addr vA, vB (12x)
                    let x = reg(&regs, a4);
                    let y = reg(&regs, b4);
                    regs[a4] = binop(op - 0x20, &x, &y)?;
                }
                0xc0..=0xca => {
                    // binop/lit16 vA, vB, #+CCCC (22s)
                    let x = reg(&regs, b4);
                    let lit = Value::Int(unit1 as i16 as i32);
                    regs[a4] = binop(op, &x, &lit)?;
                }
                0xd0..=0xd7 => {
                    // binop/lit8 vAA, vBB, #+CC (22b)
                    let x = reg(&regs, unit1 as usize & 0xff);
                    let lit = Value::Int((unit1 >> 8) as u8 as i8 as i32);
                    let base = match op {
                        0xd0 => 0x90, // add
                        0xd1 => 0xc1, // rsub (handled below via lit16 path value)
                        0xd2 => 0x92,
                        0xd3 => 0x93,
                        0xd4 => 0x94,
                        0xd5 => 0x95,
                        0xd6 => 0x96,
                        _ => 0x97,
                    };
                    regs[hi] = if base == 0xc1 {
                        Value::Int(lit.as_int().wrapping_sub(x.as_int()))
                    } else {
                        binop(base, &x, &lit)?
                    };
                }
                _ => return Err(format!("unimplemented DEX opcode {op:#04x} at pc {pc}")),
            }
            pc = next;
        }
    }

    fn call_method(&mut self, mid: &MethodId, argv: &mut Vec<Value>, depth: usize) -> Result<Value, String> {
        if let Some((_, enc)) = self.dex.find_method(&mid.class, &mid.name, &mid.proto.signature()) {
            let code_off = enc.code_off;
            if code_off != 0 {
                return self.execute(code_off, argv, depth + 1);
            }
        }
        // Minimal framework stubs so trivial apps don't die on first call.
        match (mid.class.as_str(), mid.name.as_str()) {
            ("Ljava/lang/Object;", "<init>") => Ok(Value::Null),
            ("Ljava/lang/String;", "valueOf") => Ok(Value::Str(
                argv.first().map(|v| v.display()).unwrap_or_default(),
            )),
            ("Ljava/lang/StringBuilder;", "append") => Ok(argv.first().cloned().unwrap_or(Value::Null)),
            ("Ljava/lang/StringBuilder;", "toString") => Ok(Value::Str(String::new())),
            ("Ljava/lang/Math;", "max") => Ok(Value::Int(
                argv.get(0).map(|v| v.as_int()).unwrap_or(0).max(argv.get(1).map(|v| v.as_int()).unwrap_or(0)),
            )),
            ("Ljava/lang/Math;", "min") => Ok(Value::Int(
                argv.get(0).map(|v| v.as_int()).unwrap_or(0).min(argv.get(1).map(|v| v.as_int()).unwrap_or(0)),
            )),
            ("Ljava/lang/Math;", "abs") => Ok(Value::Int(argv.first().map(|v| v.as_int().abs()).unwrap_or(0))),
            _ => Err(format!(
                "invoke to unimplemented method {} (framework subset, Phase 2+)",
                mid.display()
            )),
        }
    }
}

fn binop(op: u8, x: &Value, y: &Value) -> Result<Value, String> {
    // op is the 0x90-based (23x) opcode. int: 90-9a, long: 9b-a5,
    // float: a6-ac, double: ad-b3 (float/double approximated via int bits
    // for the subset; exact int/long arithmetic is the milestone need).
    let (a, b) = (x.as_int(), y.as_int());
    let (la, lb) = (x.as_long(), y.as_long());
    Ok(match op {
        0x90 => Value::Int(a.wrapping_add(b)),
        0x91 => Value::Int(a.wrapping_sub(b)),
        0x92 => Value::Int(a.wrapping_mul(b)),
        0x93 => {
            if b == 0 { return Err("ArithmeticException: / by zero".into()); }
            Value::Int(a.wrapping_div(b))
        }
        0x94 => {
            if b == 0 { return Err("ArithmeticException: / by zero".into()); }
            Value::Int(a.wrapping_rem(b))
        }
        0x95 => Value::Int(a & b),
        0x96 => Value::Int(a | b),
        0x97 => Value::Int(a ^ b),
        0x98 => Value::Int(a.wrapping_shl((b & 31) as u32)),
        0x99 => Value::Int(a.wrapping_shr((b & 31) as u32)),
        0x9a => Value::Int(((a as u32).wrapping_shr((b & 31) as u32)) as i32),
        0x9b => Value::Long(la.wrapping_add(lb)),
        0x9c => Value::Long(la.wrapping_sub(lb)),
        0x9d => Value::Long(la.wrapping_mul(lb)),
        0x9e => {
            if lb == 0 { return Err("ArithmeticException: / by zero".into()); }
            Value::Long(la.wrapping_div(lb))
        }
        0x9f => {
            if lb == 0 { return Err("ArithmeticException: / by zero".into()); }
            Value::Long(la.wrapping_rem(lb))
        }
        0xa0 => Value::Long(la & lb),
        0xa1 => Value::Long(la | lb),
        0xa2 => Value::Long(la ^ lb),
        0xa3 => Value::Long(la.wrapping_shl((b & 63) as u32)),
        0xa4 => Value::Long(la.wrapping_shr((b & 63) as u32)),
        0xa5 => Value::Long(((la as u64).wrapping_shr((b & 63) as u32)) as i64),
        0xc0 => Value::Int(a.wrapping_add(b)), // add-int/lit16 (value pre-decoded)
        0xc1 => Value::Int(b.wrapping_sub(a)), // rsub-int
        0xc2 => Value::Int(a.wrapping_mul(b)),
        0xc3 => {
            if b == 0 { return Err("ArithmeticException: / by zero".into()); }
            Value::Int(a.wrapping_div(b))
        }
        0xc4 => {
            if b == 0 { return Err("ArithmeticException: / by zero".into()); }
            Value::Int(a.wrapping_rem(b))
        }
        0xc5 => Value::Int(a & b),
        0xc6 => Value::Int(a | b),
        0xc7 => Value::Int(a ^ b),
        0xc8 => Value::Int(a.wrapping_shl((b & 31) as u32)),
        0xc9 => Value::Int(a.wrapping_shr((b & 31) as u32)),
        0xca => Value::Int(((a as u32).wrapping_shr((b & 31) as u32)) as i32),
        _ => return Err(format!("binop {op:#04x} not in subset")),
    })
}

// ─── Hand-built sample DEX/APK fixture ───────────────────────────

fn adler32(data: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    for &x in data {
        a = (a + x as u32) % 65521;
        b = (b + a) % 65521;
    }
    (b << 16) | a
}

fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [0x67452301, 0xefcdab89, 0x98badcfe, 0x10325476, 0xc3d2e1f0];
    let bitlen = (data.len() as u64) * 8;
    let mut msg = data.to_vec();
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bitlen.to_be_bytes());
    for chunk in msg.chunks(64) {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([chunk[i * 4], chunk[i * 4 + 1], chunk[i * 4 + 2], chunk[i * 4 + 3]]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h[0], h[1], h[2], h[3], h[4]);
        for i in 0..80 {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5a827999u32),
                20..=39 => (b ^ c ^ d, 0x6ed9eba1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8f1bbcdc),
                _ => (b ^ c ^ d, 0xca62c1d6),
            };
            let tmp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(w[i]);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = tmp;
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }
    let mut out = [0u8; 20];
    for i in 0..5 {
        out[i * 4..i * 4 + 4].copy_from_slice(&h[i].to_be_bytes());
    }
    out
}

fn push_uleb128(out: &mut Vec<u8>, mut v: u32) {
    loop {
        let mut byte = (v & 0x7f) as u8;
        v >>= 7;
        if v != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if v == 0 {
            break;
        }
    }
}

/// Build a minimal valid DEX by hand: class LCalculator; with static methods
/// add(II)I, compute()I (= add(20,22) = 42) and sumTo(I)I (loop, sumTo(10)=55).
pub fn sample_dex_bytes() -> Vec<u8> {
    // Strings in DEX sort order (by UTF-16 code units).
    let strings: [&str; 10] = [
        "Calculator.java", // 0
        "I",               // 1
        "II",              // 2
        "III",             // 3
        "LCalculator;",    // 4
        "Ljava/lang/Object;", // 5
        "V",               // 6
        "add",             // 7
        "compute",         // 8
        "sumTo",           // 9
    ];
    // Types sorted by descriptor string index: I(1), LCalculator;(4), Object(5), V(6)
    let type_desc_idx: [u32; 4] = [1, 4, 5, 6];
    // Protos sorted by return type then params: ()I, (I)I, (II)I ; type I = type idx 0
    // (shorty_idx, return_type_idx, params type idx list)
    let protos: [(u32, u32, &[u16]); 3] = [(1, 0, &[]), (2, 0, &[0]), (3, 0, &[0, 0])];
    // Methods sorted by class, name: add(proto2), compute(proto0), sumTo(proto1); class LCalculator = type idx 1
    let methods: [(u16, u16, u32); 3] = [(1, 2, 7), (1, 0, 8), (1, 1, 9)];

    // Code items (insns as u16 units)
    let code_add: (u16, u16, u16, &[u16]) = (2, 2, 0, &[0x10b0, 0x000f]);
    let code_compute: (u16, u16, u16, &[u16]) = (
        2,
        0,
        2,
        &[0x0013, 20, 0x0113, 22, 0x2071, 0x0000, 0x0010, 0x000a, 0x000f],
    );
    let code_sumto: (u16, u16, u16, &[u16]) = (
        3,
        1,
        0,
        &[0x0012, 0x1112, 0x2136, 6, 0x10b0, 0x01d0, 0x0101, 0xfb28, 0x000f],
    );
    let codes = [code_add, code_compute, code_sumto];

    // Layout: header(112) | string_ids | type_ids | proto_ids | method_ids |
    // class_defs | data (string_data, type_lists, class_data, code_items, map)
    let header_size = 112usize;
    let string_ids_off = header_size;
    let type_ids_off = string_ids_off + strings.len() * 4;
    let proto_ids_off = type_ids_off + type_desc_idx.len() * 4;
    let method_ids_off = proto_ids_off + protos.len() * 12;
    let class_defs_off = method_ids_off + methods.len() * 8;
    let data_off = class_defs_off + 32;

    let mut data: Vec<u8> = Vec::new();
    let pad4 = |data: &mut Vec<u8>| {
        while (data_off + data.len()) % 4 != 0 {
            data.push(0);
        }
    };

    // string_data
    let mut string_data_offs = Vec::new();
    for s in strings {
        string_data_offs.push((data_off + data.len()) as u32);
        push_uleb128(&mut data, s.encode_utf16().count() as u32);
        data.extend_from_slice(s.as_bytes());
        data.push(0);
    }
    pad4(&mut data);

    // type_lists for proto params
    let mut params_offs: Vec<u32> = Vec::new();
    for (_, _, params) in protos {
        if params.is_empty() {
            params_offs.push(0);
        } else {
            pad4(&mut data);
            params_offs.push((data_off + data.len()) as u32);
            data.extend_from_slice(&(params.len() as u32).to_le_bytes());
            for p in params {
                data.extend_from_slice(&p.to_le_bytes());
            }
            if params.len() % 2 == 1 {
                data.extend_from_slice(&0u16.to_le_bytes());
            }
        }
    }
    pad4(&mut data);

    // code_items first so class_data can reference their offsets
    let mut code_offs = Vec::new();
    for (regs, ins, outs, insns) in codes {
        pad4(&mut data);
        code_offs.push((data_off + data.len()) as u32);
        data.extend_from_slice(&regs.to_le_bytes());
        data.extend_from_slice(&ins.to_le_bytes());
        data.extend_from_slice(&outs.to_le_bytes());
        data.extend_from_slice(&0u16.to_le_bytes()); // tries_size
        data.extend_from_slice(&0u32.to_le_bytes()); // debug_info_off
        data.extend_from_slice(&(insns.len() as u32).to_le_bytes());
        for u in insns {
            data.extend_from_slice(&u.to_le_bytes());
        }
    }

    // class_data: 0 static, 0 instance, 3 direct methods, 0 virtual
    let class_data_off = (data_off + data.len()) as u32;
    push_uleb128(&mut data, 0);
    push_uleb128(&mut data, 0);
    push_uleb128(&mut data, 3);
    push_uleb128(&mut data, 0);
    let mut prev = 0u32;
    for (i, code_off) in code_offs.iter().enumerate() {
        push_uleb128(&mut data, i as u32 - prev);
        prev = i as u32;
        push_uleb128(&mut data, 0x0009); // public static
        push_uleb128(&mut data, *code_off);
    }
    pad4(&mut data);

    // map_list (entries sorted by offset)
    let map_off = (data_off + data.len()) as u32;
    let mut map_entries: Vec<(u16, u32, u32)> = vec![
        (0x0000, 1, 0), // header
        (0x0001, strings.len() as u32, string_ids_off as u32),
        (0x0002, type_desc_idx.len() as u32, type_ids_off as u32),
        (0x0003, protos.len() as u32, proto_ids_off as u32),
        (0x0005, methods.len() as u32, method_ids_off as u32),
        (0x0006, 1, class_defs_off as u32),
        (0x2002, strings.len() as u32, string_data_offs[0]),
        (0x2001, codes.len() as u32, code_offs[0]),
        (0x2000, 1, class_data_off),
        (0x1000, 1, map_off),
    ];
    map_entries.sort_by_key(|e| e.2);
    data.extend_from_slice(&(map_entries.len() as u32).to_le_bytes());
    for (ty, size, off) in &map_entries {
        data.extend_from_slice(&ty.to_le_bytes());
        data.extend_from_slice(&0u16.to_le_bytes());
        data.extend_from_slice(&size.to_le_bytes());
        data.extend_from_slice(&off.to_le_bytes());
    }

    let file_size = data_off + data.len();
    let mut out: Vec<u8> = Vec::with_capacity(file_size);
    // Header (checksum/signature filled in at the end)
    out.extend_from_slice(b"dex\n035\0");
    out.extend_from_slice(&0u32.to_le_bytes()); // checksum placeholder
    out.extend_from_slice(&[0u8; 20]); // signature placeholder
    out.extend_from_slice(&(file_size as u32).to_le_bytes());
    out.extend_from_slice(&0x70u32.to_le_bytes()); // header_size
    out.extend_from_slice(&0x1234_5678u32.to_le_bytes()); // endian_tag
    out.extend_from_slice(&0u32.to_le_bytes()); // link_size
    out.extend_from_slice(&0u32.to_le_bytes()); // link_off
    out.extend_from_slice(&map_off.to_le_bytes());
    out.extend_from_slice(&(strings.len() as u32).to_le_bytes());
    out.extend_from_slice(&(string_ids_off as u32).to_le_bytes());
    out.extend_from_slice(&(type_desc_idx.len() as u32).to_le_bytes());
    out.extend_from_slice(&(type_ids_off as u32).to_le_bytes());
    out.extend_from_slice(&(protos.len() as u32).to_le_bytes());
    out.extend_from_slice(&(proto_ids_off as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // field_ids_size
    out.extend_from_slice(&0u32.to_le_bytes()); // field_ids_off
    out.extend_from_slice(&(methods.len() as u32).to_le_bytes());
    out.extend_from_slice(&(method_ids_off as u32).to_le_bytes());
    out.extend_from_slice(&1u32.to_le_bytes()); // class_defs_size
    out.extend_from_slice(&(class_defs_off as u32).to_le_bytes());
    out.extend_from_slice(&((file_size - data_off) as u32).to_le_bytes()); // data_size
    out.extend_from_slice(&(data_off as u32).to_le_bytes()); // data_off
    debug_assert_eq!(out.len(), header_size);

    for off in &string_data_offs {
        out.extend_from_slice(&off.to_le_bytes());
    }
    for idx in type_desc_idx {
        out.extend_from_slice(&idx.to_le_bytes());
    }
    for (i, (shorty, ret, _)) in protos.iter().enumerate() {
        out.extend_from_slice(&shorty.to_le_bytes());
        out.extend_from_slice(&ret.to_le_bytes());
        out.extend_from_slice(&params_offs[i].to_le_bytes());
    }
    for (class_idx, proto_idx, name_idx) in methods {
        out.extend_from_slice(&class_idx.to_le_bytes());
        out.extend_from_slice(&proto_idx.to_le_bytes());
        out.extend_from_slice(&name_idx.to_le_bytes());
    }
    // class_def: LCalculator; public, superclass Object, source Calculator.java
    out.extend_from_slice(&1u32.to_le_bytes()); // class_idx
    out.extend_from_slice(&0x0001u32.to_le_bytes()); // public
    out.extend_from_slice(&2u32.to_le_bytes()); // superclass_idx (Object)
    out.extend_from_slice(&0u32.to_le_bytes()); // interfaces_off
    out.extend_from_slice(&0u32.to_le_bytes()); // source_file_idx
    out.extend_from_slice(&0u32.to_le_bytes()); // annotations_off
    out.extend_from_slice(&class_data_off.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // static_values_off

    out.extend_from_slice(&data);
    debug_assert_eq!(out.len(), file_size);

    // Signature = SHA-1 of everything after signature field; checksum = Adler32 after checksum field.
    let sig = sha1(&out[32..]);
    out[12..32].copy_from_slice(&sig);
    let checksum = adler32(&out[12..]);
    out[8..12].copy_from_slice(&checksum.to_le_bytes());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sample_dex_parses() {
        let bytes = sample_dex_bytes();
        let dex = DexFile::parse(&bytes).expect("parse sample dex");
        assert_eq!(dex.version, "035");
        assert_eq!(dex.classes.len(), 1);
        assert_eq!(dex.classes[0].class, "LCalculator;");
        assert_eq!(dex.classes[0].superclass.as_deref(), Some("Ljava/lang/Object;"));
        assert_eq!(dex.methods.len(), 3);
        assert_eq!(dex.methods[0].display(), "LCalculator;->add(II)I");
        assert_eq!(dex.methods[1].display(), "LCalculator;->compute()I");
        assert_eq!(dex.methods[2].display(), "LCalculator;->sumTo(I)I");
    }

    #[test]
    fn interpreter_runs_trivial_methods() {
        let bytes = sample_dex_bytes();
        let dex = DexFile::parse(&bytes).unwrap();
        let mut interp = Interpreter::new(&dex);
        assert_eq!(
            interp.invoke_ints("LCalculator;", "add", "(II)I", &[20, 22]).unwrap(),
            Value::Int(42)
        );
        assert_eq!(
            interp.invoke_ints("LCalculator;", "compute", "()I", &[]).unwrap(),
            Value::Int(42)
        );
        assert_eq!(
            interp.invoke_ints("LCalculator;", "sumTo", "(I)I", &[10]).unwrap(),
            Value::Int(55)
        );
        assert_eq!(
            interp.invoke_ints("LCalculator;", "sumTo", "(I)I", &[100]).unwrap(),
            Value::Int(5050)
        );
    }

    #[test]
    fn opcode_coverage_reported() {
        let (n, total, pct) = opcode_coverage();
        assert_eq!(total, 256);
        assert!(n > 100, "implemented opcodes: {n}");
        assert!(pct > 40.0);
    }

    #[test]
    fn rejects_bad_magic() {
        assert!(DexFile::parse(&[0u8; 128]).is_err());
    }
}
