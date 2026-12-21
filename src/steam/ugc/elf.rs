use anyhow::{Context, Result, bail};
use std::fs;
use std::path::Path;

/// Discovers the exported `SteamAPI_SteamUGC_vNNN` symbol from `libsteam_api.so`
/// by parsing the ELF64 `.dynsym` + `.dynstr` sections directly (no external `nm`).
pub fn discover_steam_ugc_symbol(so_path: &Path) -> Result<String> {
    let bytes = fs::read(so_path)
        .with_context(|| format!("failed reading {}", so_path.display()))?;
    if let Some(sym) = parse_elf64_dynsym_for_prefix(&bytes, "SteamAPI_SteamUGC_v") {
        return Ok(sym);
    }
    bail!(
        "could not locate SteamAPI_SteamUGC_v* symbol in {}",
        so_path.display()
    )
}

pub(super) fn discover_steam_utils_symbol(so_path: &Path) -> Option<String> {
    let bytes = fs::read(so_path).ok()?;
    parse_elf64_dynsym_for_prefix(&bytes, "SteamAPI_SteamUtils_v")
}

#[cfg(test)]
pub(super) fn parse_elf64_dynsym_for_ugc(data: &[u8]) -> Option<String> {
    parse_elf64_dynsym_for_prefix(data, "SteamAPI_SteamUGC_v")
}

pub(super) fn parse_elf64_dynsym_for_prefix(data: &[u8], prefix: &str) -> Option<String> {
    // Check ELF64 little-endian magic
    if data.len() < 64 || &data[0..4] != b"\x7fELF" || data[4] != 2 || data[5] != 1 {
        return None;
    }
    let e_shoff = u64::from_le_bytes(data[40..48].try_into().ok()?) as usize;
    let e_shentsize = u16::from_le_bytes(data[58..60].try_into().ok()?) as usize;
    let e_shnum = u16::from_le_bytes(data[60..62].try_into().ok()?) as usize;

    if e_shoff == 0 || e_shentsize < 64 || e_shnum == 0 {
        return None;
    }

    let section_header = |idx: usize| -> Option<&[u8]> {
        let start = e_shoff.checked_add(idx.checked_mul(e_shentsize)?)?;
        let end = start.checked_add(e_shentsize)?;
        data.get(start..end)
    };

    const SHT_DYNSYM: u32 = 11;
    let mut best: Option<String> = None;

    for i in 0..e_shnum {
        let sh = section_header(i)?;
        let sh_type = u32::from_le_bytes(sh[4..8].try_into().ok()?);
        if sh_type != SHT_DYNSYM {
            continue;
        }
        let sh_offset = u64::from_le_bytes(sh[24..32].try_into().ok()?) as usize;
        let sh_size = u64::from_le_bytes(sh[32..40].try_into().ok()?) as usize;
        let sh_link = u32::from_le_bytes(sh[40..44].try_into().ok()?) as usize;
        let sh_entsize = u64::from_le_bytes(sh[56..64].try_into().ok()?) as usize;
        if sh_entsize < 24 {
            continue;
        }

        let str_sh = section_header(sh_link)?;
        let str_off = u64::from_le_bytes(str_sh[24..32].try_into().ok()?) as usize;
        let str_size = u64::from_le_bytes(str_sh[32..40].try_into().ok()?) as usize;
        let strtab = data.get(str_off..str_off.checked_add(str_size)?)?;

        let count = sh_size / sh_entsize;
        for sym_idx in 0..count {
            let off = sym_idx.checked_mul(sh_entsize)?.checked_add(sh_offset)?;
            let end = off.checked_add(sh_entsize)?;
            let sym = data.get(off..end)?;
            let st_name = u32::from_le_bytes(sym[0..4].try_into().ok()?) as usize;
            if st_name >= strtab.len() {
                continue;
            }
            let rest = &strtab[st_name..];
            let nul = rest.iter().position(|&b| b == 0).unwrap_or(rest.len());
            if let Ok(name) = std::str::from_utf8(&rest[..nul])
                && name.starts_with(prefix)
                && best.as_deref().is_none_or(|prev| name > prev)
            {
                best = Some(name.to_string());
            }
        }
    }

    best
}

