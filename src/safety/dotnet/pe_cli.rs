use super::format_full_name;
use std::collections::HashSet;

// ─── Minimal ECMA-335 PE + Metadata Reader ───

pub(super) struct Section {
    virtual_addr: u32,
    virtual_size: u32,
    raw_ptr: u32,
    raw_size: u32,
}

pub(super) struct TypeRefRow {
    /// 1-based `AssemblyRef` row index if `ResolutionScope` points to `AssemblyRef` (tag 2).
    pub(super) assembly_ref_idx: Option<usize>,
    pub(super) name: String,
    pub(super) namespace: String,
}

pub(super) struct TypeDefRow {
    pub(super) flags: u32,
    pub(super) name: String,
    pub(super) namespace: String,
    pub(super) extends_coded: u32,
    pub(super) method_list: u32,
}

pub(super) struct MethodDefRow {
    pub(super) rva: u32,
    pub(super) name: String,
}

pub(super) struct InterfaceImplRow {
    pub(super) class_row: u32,
    pub(super) interface_coded: u32,
}

pub(super) struct MemberRefRow {
    pub(super) class_name: String,
    pub(super) name: String,
}

pub(super) struct CliImage<'a> {
    pub(super) data: &'a [u8],
    pub(super) sections: Vec<Section>,
    pub(super) strings_heap: &'a [u8],
    pub(super) tables_data: &'a [u8],
    pub(super) row_counts: [u32; 64],
    pub(super) table_offsets: [usize; 64],
    pub(super) table_row_sizes: [usize; 64],
    pub(super) string_idx_size: usize,
    pub(super) blob_idx_size: usize,
}

impl<'a> CliImage<'a> {
    pub(super) fn parse(data: &'a [u8]) -> Option<Self> {
        if data.len() < 0x40 || &data[0..2] != b"MZ" {
            return None;
        }
        let pe_off = read_u32(data, 0x3C)? as usize;
        if data.get(pe_off..pe_off + 4)? != b"PE\0\0" {
            return None;
        }
        let coff = pe_off + 4;
        let num_sections = read_u16(data, coff + 2)? as usize;
        let opt_size = read_u16(data, coff + 16)? as usize;
        let opt = coff + 20;
        let magic = read_u16(data, opt)?;
        let data_dirs_off = match magic {
            0x010B => opt + 96,  // PE32
            0x020B => opt + 112, // PE32+
            _ => return None,
        };
        // Data directory #14 is the CLR Runtime Header
        let cli_rva = read_u32(data, data_dirs_off + 14 * 8)?;
        if cli_rva == 0 {
            return None;
        }

        let sec_start = opt + opt_size;
        let mut sections = Vec::with_capacity(num_sections.min(64));
        for i in 0..num_sections.min(64) {
            let s = sec_start + i * 40;
            if s + 40 > data.len() {
                break;
            }
            sections.push(Section {
                virtual_size: read_u32(data, s + 8)?,
                virtual_addr: read_u32(data, s + 12)?,
                raw_size: read_u32(data, s + 16)?,
                raw_ptr: read_u32(data, s + 20)?,
            });
        }

        let cli_off = rva_to_offset(&sections, cli_rva)?;
        let meta_rva = read_u32(data, cli_off + 8)?;
        let meta_size = read_u32(data, cli_off + 12)? as usize;
        let meta_off = rva_to_offset(&sections, meta_rva)?;
        let meta = data.get(meta_off..meta_off.checked_add(meta_size)?)?;
        if read_u32(meta, 0)? != 0x424A_5342 {
            // "BSJB"
            return None;
        }
        let ver_len = read_u32(meta, 12)? as usize;
        let streams_hdr = 16usize.checked_add(ver_len)?;
        let num_streams = read_u16(meta, streams_hdr + 2)? as usize;

        let mut pos = streams_hdr + 4;
        let mut strings_heap: Option<&'a [u8]> = None;
        let mut tables_stream: Option<&'a [u8]> = None;
        for _ in 0..num_streams.min(32) {
            let s_off = read_u32(meta, pos)? as usize;
            let s_size = read_u32(meta, pos + 4)? as usize;
            pos += 8;
            let name_start = pos;
            while pos < meta.len() && meta[pos] != 0 {
                pos += 1;
            }
            let name = std::str::from_utf8(meta.get(name_start..pos)?).ok()?;
            // Advance past NUL and align to 4-byte boundary
            pos = (pos + 1 + 3) & !3;
            let slice = meta.get(s_off..s_off.checked_add(s_size)?)?;
            match name {
                "#Strings" => strings_heap = Some(slice),
                "#~" | "#-" => tables_stream = Some(slice),
                _ => {}
            }
        }

        let strings_heap = strings_heap?;
        let ts = tables_stream?;
        let heap_sizes = *ts.get(6)?;
        let string_idx_size = if (heap_sizes & 0x01) != 0 { 4 } else { 2 };
        let guid_idx_size = if (heap_sizes & 0x02) != 0 { 4 } else { 2 };
        let blob_idx_size = if (heap_sizes & 0x04) != 0 { 4 } else { 2 };
        let valid_mask = read_u64(ts, 8)?;

        let mut row_counts = [0u32; 64];
        let mut cursor = 24usize;
        for (tid, slot) in row_counts.iter_mut().enumerate() {
            if (valid_mask & (1u64 << tid)) != 0 {
                *slot = read_u32(ts, cursor)?;
                cursor += 4;
            }
        }

        let mut table_offsets = [0usize; 64];
        let mut table_row_sizes = [0usize; 64];
        for tid in 0..64 {
            let count = row_counts[tid] as usize;
            if count == 0 {
                continue;
            }
            let row_sz =
                compute_table_row_size(tid, &row_counts, string_idx_size, guid_idx_size, blob_idx_size)?;
            table_offsets[tid] = cursor;
            table_row_sizes[tid] = row_sz;
            cursor = cursor.checked_add(count.checked_mul(row_sz)?)?;
            if cursor > ts.len() {
                return None;
            }
        }

        Some(Self {
            data,
            sections,
            strings_heap,
            tables_data: ts,
            row_counts,
            table_offsets,
            table_row_sizes,
            string_idx_size,
            blob_idx_size,
        })
    }

    pub(super) fn read_string(&self, idx: usize) -> String {
        if idx >= self.strings_heap.len() {
            return String::new();
        }
        let rest = &self.strings_heap[idx..];
        let end = rest.iter().position(|&b| b == 0).unwrap_or(rest.len());
        String::from_utf8_lossy(&rest[..end]).into_owned()
    }

    pub(super) fn read_idx(&self, slice: &[u8], off: &mut usize, sz: usize) -> u32 {
        let val = if sz == 4 {
            read_u32(slice, *off).unwrap_or(0)
        } else {
            read_u16(slice, *off).unwrap_or(0) as u32
        };
        *off += sz;
        val
    }

    pub(super) fn table_slice(&self, tid: usize) -> Option<(&'a [u8], usize, usize)> {
        let count = self.row_counts[tid] as usize;
        let row_sz = self.table_row_sizes[tid];
        if count == 0 || row_sz == 0 {
            return None;
        }
        let start = self.table_offsets[tid];
        let end = start.checked_add(count.checked_mul(row_sz)?)?;
        Some((self.tables_data.get(start..end)?, count, row_sz))
    }

    pub(super) fn read_assembly_name(&self) -> Option<String> {
        let (rows, count, row_sz) = self.table_slice(0x20)?;
        if count == 0 {
            return None;
        }
        let row = &rows[0..row_sz];
        // HashAlgId(4) + Version(8) + Flags(4) + PublicKey(blob) + Name(string) + Culture(string)
        let mut off = 16 + self.blob_idx_size;
        let name_idx = self.read_idx(row, &mut off, self.string_idx_size) as usize;
        let name = self.read_string(name_idx);
        (!name.is_empty()).then_some(name)
    }

    pub(super) fn read_assembly_refs(&self) -> Vec<String> {
        let Some((rows, count, row_sz)) = self.table_slice(0x23) else {
            return Vec::new();
        };
        let mut out = Vec::with_capacity(count);
        for i in 0..count {
            let row = &rows[i * row_sz..(i + 1) * row_sz];
            // Version(8) + Flags(4) + PublicKeyOrToken(blob) + Name(string) + Culture(string) + HashValue(blob)
            let mut off = 12 + self.blob_idx_size;
            let name_idx = self.read_idx(row, &mut off, self.string_idx_size) as usize;
            let name = self.read_string(name_idx);
            if !name.is_empty() {
                out.push(name);
            }
        }
        out
    }

    pub(super) fn read_type_refs(&self) -> Vec<TypeRefRow> {
        let Some((rows, count, row_sz)) = self.table_slice(0x01) else {
            return Vec::new();
        };
        let scope_sz = coded_size(&self.row_counts, &[0x00, 0x1A, 0x23, 0x01], 2);
        let mut out = Vec::with_capacity(count);
        for i in 0..count {
            let row = &rows[i * row_sz..(i + 1) * row_sz];
            let mut off = 0;
            let scope = self.read_idx(row, &mut off, scope_sz);
            // ResolutionScope tag 2 == AssemblyRef (table 0x23)
            let assembly_ref_idx = if (scope & 0x3) == 2 && (scope >> 2) > 0 {
                Some((scope >> 2) as usize)
            } else {
                None
            };
            let name_idx = self.read_idx(row, &mut off, self.string_idx_size) as usize;
            let ns_idx = self.read_idx(row, &mut off, self.string_idx_size) as usize;
            out.push(TypeRefRow {
                assembly_ref_idx,
                name: self.read_string(name_idx),
                namespace: self.read_string(ns_idx),
            });
        }
        out
    }

    pub(super) fn read_type_defs(&self) -> Vec<TypeDefRow> {
        let Some((rows, count, row_sz)) = self.table_slice(0x02) else {
            return Vec::new();
        };
        let extends_sz = coded_size(&self.row_counts, &[0x02, 0x01, 0x1B], 2);
        let field_sz = simple_size(&self.row_counts, 0x04);
        let method_sz = simple_size(&self.row_counts, 0x06);
        let mut out = Vec::with_capacity(count);
        for i in 0..count {
            let row = &rows[i * row_sz..(i + 1) * row_sz];
            // Flags(4) + TypeName(str) + TypeNamespace(str) + Extends(coded) + FieldList + MethodList
            let flags = read_u32(row, 0).unwrap_or(0);
            let mut off = 4;
            let name_idx = self.read_idx(row, &mut off, self.string_idx_size) as usize;
            let ns_idx = self.read_idx(row, &mut off, self.string_idx_size) as usize;
            let extends_coded = self.read_idx(row, &mut off, extends_sz);
            off += field_sz;
            let method_list = self.read_idx(row, &mut off, method_sz);
            out.push(TypeDefRow {
                flags,
                name: self.read_string(name_idx),
                namespace: self.read_string(ns_idx),
                extends_coded,
                method_list,
            });
        }
        out
    }

    pub(super) fn read_method_defs(&self) -> Vec<MethodDefRow> {
        let Some((rows, count, row_sz)) = self.table_slice(0x06) else {
            return Vec::new();
        };
        let mut out = Vec::with_capacity(count);
        for i in 0..count {
            let row = &rows[i * row_sz..(i + 1) * row_sz];
            // RVA(4) + ImplFlags(2) + Flags(2) + Name(str) + Signature(blob) + ParamList
            let rva = read_u32(row, 0).unwrap_or(0);
            let mut off = 8;
            let name_idx = self.read_idx(row, &mut off, self.string_idx_size) as usize;
            out.push(MethodDefRow {
                rva,
                name: self.read_string(name_idx),
            });
        }
        out
    }

    pub(super) fn read_interface_impls(&self) -> Vec<InterfaceImplRow> {
        let Some((rows, count, row_sz)) = self.table_slice(0x09) else {
            return Vec::new();
        };
        let class_sz = simple_size(&self.row_counts, 0x02);
        let iface_sz = coded_size(&self.row_counts, &[0x02, 0x01, 0x1B], 2);
        let mut out = Vec::with_capacity(count);
        for i in 0..count {
            let row = &rows[i * row_sz..(i + 1) * row_sz];
            let mut off = 0;
            let class_row = self.read_idx(row, &mut off, class_sz);
            let interface_coded = self.read_idx(row, &mut off, iface_sz);
            out.push(InterfaceImplRow {
                class_row,
                interface_coded,
            });
        }
        out
    }

    pub(super) fn read_member_refs(
        &self,
        type_refs: &[TypeRefRow],
        type_defs: &[TypeDefRow],
    ) -> Vec<MemberRefRow> {
        let Some((rows, count, row_sz)) = self.table_slice(0x0A) else {
            return Vec::new();
        };
        let parent_sz = coded_size(&self.row_counts, &[0x02, 0x01, 0x1A, 0x06, 0x1B], 3);
        let mut out = Vec::with_capacity(count);
        for i in 0..count {
            let row = &rows[i * row_sz..(i + 1) * row_sz];
            let mut off = 0;
            let parent = self.read_idx(row, &mut off, parent_sz);
            let name_idx = self.read_idx(row, &mut off, self.string_idx_size) as usize;
            let tag = parent & 0x7;
            let idx = (parent >> 3) as usize;
            let class_name = match tag {
                0 if idx > 0 => type_defs
                    .get(idx - 1)
                    .map(|t| format_full_name(&t.namespace, &t.name))
                    .unwrap_or_default(),
                1 if idx > 0 => type_refs
                    .get(idx - 1)
                    .map(|t| format_full_name(&t.namespace, &t.name))
                    .unwrap_or_default(),
                _ => String::new(),
            };
            out.push(MemberRefRow {
                class_name,
                name: self.read_string(name_idx),
            });
        }
        out
    }

    /// Reads the raw CIL instruction byte slice for a method at `rva`.
    pub(super) fn read_method_il(&self, rva: u32) -> Option<&'a [u8]> {
        let off = rva_to_offset(&self.sections, rva)?;
        let first = *self.data.get(off)?;
        match first & 0x03 {
            // Tiny format: upper 6 bits = code size, 1-byte header
            0x02 => {
                let code_size = (first >> 2) as usize;
                self.data.get(off + 1..off + 1 + code_size)
            }
            // Fat format: 12-byte header (Size in dwords in upper 4 bits of byte 1)
            0x03 => {
                let flags_and_size = read_u16(self.data, off)?;
                let hdr_bytes = ((flags_and_size >> 12) as usize) * 4;
                if hdr_bytes < 12 {
                    return None;
                }
                let code_size = read_u32(self.data, off + 4)? as usize;
                let start = off.checked_add(hdr_bytes)?;
                self.data.get(start..start.checked_add(code_size)?)
            }
            _ => None,
        }
    }
}

/// Decodes CIL instruction boundaries accurately and checks if any `call` (0x28)
/// or `callvirt` (0x6F) targets a `MemberRef` (table 0x0A) in `target_refs`.
pub(super) fn il_calls_any_member_ref(il: &[u8], target_refs: &HashSet<u32>) -> bool {
    let mut pc = 0usize;
    while pc < il.len() {
        let op = il[pc];
        pc += 1;
        if op == 0xFE {
            let Some(&op2) = il.get(pc) else { break };
            pc += 1;
            let imm = two_byte_opcode_imm_size(op2);
            pc = pc.saturating_add(imm);
            continue;
        }
        if op == 0x45 {
            // switch: u32 count followed by `count` i32 jump targets
            let Some(count) = read_u32(il, pc) else { break };
            pc = pc
                .saturating_add(4)
                .saturating_add((count as usize).saturating_mul(4));
            continue;
        }
        if op == 0x28 || op == 0x6F {
            // call / callvirt: 4-byte metadata token
            let Some(token) = read_u32(il, pc) else { break };
            pc += 4;
            if (token >> 24) == 0x0A && target_refs.contains(&(token & 0x00FF_FFFF)) {
                return true;
            }
            continue;
        }
        let imm = single_byte_opcode_imm_size(op);
        pc = pc.saturating_add(imm);
    }
    false
}

/// Operand byte size for single-byte CIL opcodes (ECMA-335 §III.3-4).
fn single_byte_opcode_imm_size(op: u8) -> usize {
    match op {
        // 1-byte immediate (ShortInlineI / ShortInlineVar / ShortInlineBrTarget)
        0x0E..=0x13 | 0x1F | 0x2B..=0x37 | 0xDE => 1,
        // 4-byte immediate (InlineI / ShortInlineR / InlineBrTarget / InlineToken / InlineString / InlineSig)
        0x20
        | 0x22
        | 0x27..=0x29
        | 0x38..=0x44
        | 0x6F..=0x75
        | 0x79
        | 0x7B..=0x81
        | 0x8C..=0x8D
        | 0x8F
        | 0xA3..=0xA5
        | 0xC2
        | 0xC6
        | 0xD0
        | 0xDD => 4,
        // 8-byte immediate (InlineI8 / InlineR)
        0x21 | 0x23 => 8,
        // Everything else has 0-byte operand
        _ => 0,
    }
}

/// Operand byte size for `0xFE <op2>` two-byte CIL opcodes.
fn two_byte_opcode_imm_size(op2: u8) -> usize {
    match op2 {
        0x06 | 0x07 | 0x15 | 0x16 | 0x1C => 4, // ldftn, ldvirtftn, initobj, constrained., sizeof
        0x09..=0x0E => 2,                      // ldarg, ldarga, starg, ldloc, ldloca, stloc
        0x12 => 1,                             // unaligned.
        _ => 0,
    }
}

fn simple_size(counts: &[u32; 64], tid: usize) -> usize {
    if counts[tid] < 0x10000 { 2 } else { 4 }
}

fn coded_size(counts: &[u32; 64], tables: &[usize], tag_bits: u32) -> usize {
    let max_rows = tables.iter().map(|&t| counts[t]).max().unwrap_or(0);
    let threshold = 1u32 << (16 - tag_bits);
    if max_rows < threshold { 2 } else { 4 }
}

fn compute_table_row_size(
    tid: usize,
    c: &[u32; 64],
    s: usize,
    g: usize,
    b: usize,
) -> Option<usize> {
    let t = |id: usize| simple_size(c, id);
    let type_def_or_ref = coded_size(c, &[0x02, 0x01, 0x1B], 2);
    let has_constant = coded_size(c, &[0x04, 0x08, 0x17], 2);
    let has_custom_attr = coded_size(
        c,
        &[
            0x06, 0x04, 0x01, 0x02, 0x08, 0x09, 0x0A, 0x00, 0x0E, 0x17, 0x14, 0x11, 0x1A, 0x1B,
            0x20, 0x23, 0x26, 0x27, 0x28, 0x2A, 0x2C, 0x2B,
        ],
        5,
    );
    let has_field_marshal = coded_size(c, &[0x04, 0x08], 1);
    let has_decl_security = coded_size(c, &[0x02, 0x06, 0x20], 2);
    let member_ref_parent = coded_size(c, &[0x02, 0x01, 0x1A, 0x06, 0x1B], 3);
    let has_semantics = coded_size(c, &[0x14, 0x17], 1);
    let method_def_or_ref = coded_size(c, &[0x06, 0x0A], 1);
    let member_forwarded = coded_size(c, &[0x04, 0x06], 1);
    let implementation = coded_size(c, &[0x26, 0x23, 0x27], 2);
    let custom_attr_type = coded_size(c, &[0x06, 0x0A], 3);
    let resolution_scope = coded_size(c, &[0x00, 0x1A, 0x23, 0x01], 2);
    let type_or_method_def = coded_size(c, &[0x02, 0x06], 1);

    let sz = match tid {
        0x00 => 2 + s + g + g + g,                              // Module
        0x01 => resolution_scope + s + s,                       // TypeRef
        0x02 => 4 + s + s + type_def_or_ref + t(0x04) + t(0x06),// TypeDef
        0x03 => t(0x04),                                        // FieldPtr
        0x04 => 2 + s + b,                                      // Field
        0x05 => t(0x06),                                        // MethodPtr
        0x06 => 4 + 2 + 2 + s + b + t(0x08),                    // MethodDef
        0x07 => t(0x08),                                        // ParamPtr
        0x08 => 2 + 2 + s,                                      // Param
        0x09 => t(0x02) + type_def_or_ref,                      // InterfaceImpl
        0x0A => member_ref_parent + s + b,                      // MemberRef
        0x0B => 2 + has_constant + b,                           // Constant
        0x0C => has_custom_attr + custom_attr_type + b,         // CustomAttribute
        0x0D => has_field_marshal + b,                          // FieldMarshal
        0x0E => 2 + has_decl_security + b,                      // DeclSecurity
        0x0F => 2 + 4 + t(0x02),                                // ClassLayout
        0x10 => 4 + t(0x04),                                    // FieldLayout
        0x11 => b,                                              // StandAloneSig
        0x12 => t(0x02) + t(0x14),                              // EventMap
        0x13 => t(0x14),                                        // EventPtr
        0x14 => 2 + s + type_def_or_ref,                        // Event
        0x15 => t(0x02) + t(0x17),                              // PropertyMap
        0x16 => t(0x17),                                        // PropertyPtr
        0x17 => 2 + s + b,                                      // Property
        0x18 => 2 + t(0x06) + has_semantics,                    // MethodSemantics
        0x19 => t(0x02) + method_def_or_ref + method_def_or_ref,// MethodImpl
        0x1A => s,                                              // ModuleRef
        0x1B => b,                                              // TypeSpec
        0x1C => 2 + member_forwarded + s + t(0x1A),             // ImplMap
        0x1D => 4 + t(0x04),                                    // FieldRVA
        0x1E => 4 + 4,                                          // ENCLog
        0x1F => 4,                                              // ENCMap
        0x20 => 4 + 8 + 4 + b + s + s,                          // Assembly
        0x21 => 4,                                              // AssemblyProcessor
        0x22 => 4 + 4 + 4,                                      // AssemblyOS
        0x23 => 8 + 4 + b + s + s + b,                          // AssemblyRef
        0x24 => 4 + t(0x23),                                    // AssemblyRefProcessor
        0x25 => 4 + 4 + 4 + t(0x23),                            // AssemblyRefOS
        0x26 => 4 + s + b,                                      // File
        0x27 => 4 + 4 + s + s + implementation,                 // ExportedType
        0x28 => 4 + 4 + s + implementation,                     // ManifestResource
        0x29 => t(0x02) + t(0x02),                              // NestedClass
        0x2A => 2 + 2 + type_or_method_def + s,                 // GenericParam
        0x2B => method_def_or_ref + b,                          // MethodSpec
        0x2C => t(0x2A) + type_def_or_ref,                      // GenericParamConstraint
        _ => return None,
    };
    Some(sz)
}

fn rva_to_offset(sections: &[Section], rva: u32) -> Option<usize> {
    for s in sections {
        let span = s.virtual_size.max(s.raw_size);
        if rva >= s.virtual_addr && rva < s.virtual_addr.saturating_add(span) {
            let delta = rva - s.virtual_addr;
            if delta < s.raw_size {
                return Some((s.raw_ptr + delta) as usize);
            }
        }
    }
    None
}

fn read_u16(data: &[u8], off: usize) -> Option<u16> {
    let b: [u8; 2] = data.get(off..off + 2)?.try_into().ok()?;
    Some(u16::from_le_bytes(b))
}

fn read_u32(data: &[u8], off: usize) -> Option<u32> {
    let b: [u8; 4] = data.get(off..off + 4)?.try_into().ok()?;
    Some(u32::from_le_bytes(b))
}

fn read_u64(data: &[u8], off: usize) -> Option<u64> {
    let b: [u8; 8] = data.get(off..off + 8)?.try_into().ok()?;
    Some(u64::from_le_bytes(b))
}

