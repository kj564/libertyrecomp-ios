// Hades-APK Phase 0 — APK (ZIP) container parser.
//
// An .apk is a ZIP archive. This module reads the central directory, lists
// entries, and extracts classes*.dex (stored or deflated). Binary
// AndroidManifest.xml parsing is Phase 2+; the entry is listed for now.

use std::io::Read;

#[derive(Debug, Clone)]
pub struct ApkEntry {
    pub name: String,
    pub method: u16,
    pub compressed_size: usize,
    pub uncompressed_size: usize,
    local_header_off: usize,
}

#[derive(Debug, Clone)]
pub struct ApkFile {
    pub entries: Vec<ApkEntry>,
    data: Vec<u8>,
}

fn u16_at(d: &[u8], off: usize) -> Result<u16, String> {
    d.get(off..off + 2)
        .map(|b| u16::from_le_bytes([b[0], b[1]]))
        .ok_or_else(|| "APK/ZIP truncated (u16)".to_string())
}
fn u32_at(d: &[u8], off: usize) -> Result<u32, String> {
    d.get(off..off + 4)
        .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        .ok_or_else(|| "APK/ZIP truncated (u32)".to_string())
}

impl ApkFile {
    pub fn parse(data: &[u8]) -> Result<ApkFile, String> {
        // Find End Of Central Directory record (scan from the end).
        if data.len() < 22 {
            return Err("APK too small to be a ZIP".into());
        }
        let mut eocd = None;
        let start = data.len().saturating_sub(22 + 65536);
        for i in (start..=data.len() - 22).rev() {
            if &data[i..i + 4] == b"PK\x05\x06" {
                eocd = Some(i);
                break;
            }
        }
        let eocd = eocd.ok_or("APK/ZIP end-of-central-directory not found")?;
        let total = u16_at(data, eocd + 10)? as usize;
        let cd_off = u32_at(data, eocd + 16)? as usize;

        let mut entries = Vec::with_capacity(total);
        let mut p = cd_off;
        for _ in 0..total {
            if data.get(p..p + 4) != Some(b"PK\x01\x02".as_slice()) {
                return Err(format!("bad central directory entry at {p:#x}"));
            }
            let method = u16_at(data, p + 10)?;
            let compressed_size = u32_at(data, p + 20)? as usize;
            let uncompressed_size = u32_at(data, p + 24)? as usize;
            let name_len = u16_at(data, p + 28)? as usize;
            let extra_len = u16_at(data, p + 30)? as usize;
            let comment_len = u16_at(data, p + 32)? as usize;
            let local_header_off = u32_at(data, p + 42)? as usize;
            let name = String::from_utf8_lossy(
                data.get(p + 46..p + 46 + name_len).ok_or("APK/ZIP truncated (name)")?,
            )
            .into_owned();
            entries.push(ApkEntry { name, method, compressed_size, uncompressed_size, local_header_off });
            p += 46 + name_len + extra_len + comment_len;
        }
        Ok(ApkFile { entries, data: data.to_vec() })
    }

    pub fn extract(&self, entry: &ApkEntry) -> Result<Vec<u8>, String> {
        let p = entry.local_header_off;
        if self.data.get(p..p + 4) != Some(b"PK\x03\x04".as_slice()) {
            return Err(format!("bad local file header for {}", entry.name));
        }
        let name_len = u16_at(&self.data, p + 26)? as usize;
        let extra_len = u16_at(&self.data, p + 28)? as usize;
        let data_start = p + 30 + name_len + extra_len;
        let raw = self
            .data
            .get(data_start..data_start + entry.compressed_size)
            .ok_or_else(|| format!("APK/ZIP truncated (data of {})", entry.name))?;
        match entry.method {
            0 => Ok(raw.to_vec()),
            8 => {
                let mut decoder = flate2::read::DeflateDecoder::new(raw);
                let mut out = Vec::with_capacity(entry.uncompressed_size);
                decoder
                    .read_to_end(&mut out)
                    .map_err(|e| format!("deflate {} failed: {e}", entry.name))?;
                Ok(out)
            }
            m => Err(format!("unsupported ZIP compression method {m} for {}", entry.name)),
        }
    }

    /// All classes*.dex entries, in name order (classes.dex, classes2.dex, …).
    pub fn dex_entries(&self) -> Vec<&ApkEntry> {
        let mut v: Vec<&ApkEntry> = self
            .entries
            .iter()
            .filter(|e| {
                let n = e.name.rsplit('/').next().unwrap_or(&e.name);
                n.starts_with("classes") && n.ends_with(".dex")
            })
            .collect();
        v.sort_by(|a, b| a.name.cmp(&b.name));
        v
    }

    pub fn summary(&self) -> String {
        let dex_names: Vec<&str> = self.dex_entries().iter().map(|e| e.name.as_str()).collect();
        format!("APK: {} entries, DEX: [{}]", self.entries.len(), dex_names.join(", "))
    }
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &byte in data {
        crc ^= byte as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0xedb8_8320 } else { crc >> 1 };
        }
    }
    !crc
}

/// Build a tiny stored-entry ZIP (used for the hand-built sample APK).
pub fn build_stored_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out: Vec<u8> = Vec::new();
    let mut central: Vec<u8> = Vec::new();
    for (name, data) in entries {
        let local_off = out.len() as u32;
        let crc = crc32(data);
        out.extend_from_slice(b"PK\x03\x04");
        out.extend_from_slice(&20u16.to_le_bytes()); // version needed
        out.extend_from_slice(&0u16.to_le_bytes()); // flags
        out.extend_from_slice(&0u16.to_le_bytes()); // method = stored
        out.extend_from_slice(&0u16.to_le_bytes()); // mod time
        out.extend_from_slice(&0x21u16.to_le_bytes()); // mod date (1980-01-01)
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(name.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // extra len
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(data);

        central.extend_from_slice(b"PK\x01\x02");
        central.extend_from_slice(&20u16.to_le_bytes()); // version made by
        central.extend_from_slice(&20u16.to_le_bytes()); // version needed
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0x21u16.to_le_bytes());
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&(data.len() as u32).to_le_bytes());
        central.extend_from_slice(&(data.len() as u32).to_le_bytes());
        central.extend_from_slice(&(name.len() as u16).to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes()); // extra
        central.extend_from_slice(&0u16.to_le_bytes()); // comment
        central.extend_from_slice(&0u16.to_le_bytes()); // disk
        central.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
        central.extend_from_slice(&0u32.to_le_bytes()); // external attrs
        central.extend_from_slice(&local_off.to_le_bytes());
        central.extend_from_slice(name.as_bytes());
    }
    let cd_off = out.len() as u32;
    let cd_size = central.len() as u32;
    out.extend_from_slice(&central);
    out.extend_from_slice(b"PK\x05\x06");
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_off.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // comment len
    out
}

/// Hand-built sample APK: classes.dex = Calculator DEX, plus a placeholder
/// manifest entry. Entirely programmatic; no copyrighted content.
pub fn sample_apk_bytes() -> Vec<u8> {
    let dex = crate::dex::sample_dex_bytes();
    build_stored_zip(&[
        ("classes.dex", &dex),
        ("AndroidManifest.xml", b"<!-- sample placeholder; binary AXML parsing is Phase 2+ -->"),
        ("META-INF/MANIFEST.MF", b"Manifest-Version: 1.0\r\n\r\n"),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sample_apk_roundtrip() {
        let bytes = sample_apk_bytes();
        let apk = ApkFile::parse(&bytes).expect("parse sample apk");
        assert_eq!(apk.entries.len(), 3);
        let dex_entries = apk.dex_entries();
        assert_eq!(dex_entries.len(), 1);
        assert_eq!(dex_entries[0].name, "classes.dex");
        let dex_bytes = apk.extract(dex_entries[0]).unwrap();
        let dex = crate::dex::DexFile::parse(&dex_bytes).unwrap();
        assert_eq!(dex.classes[0].class, "LCalculator;");
    }

    #[test]
    fn deflated_entry_extracts() {
        // Build a deflated entry by hand using flate2, wrap in ZIP structure
        // via stored builder trick: replace method/data is complex, so test
        // the decoder path directly through a crafted archive.
        use std::io::Write;
        let payload = b"hello hades-apk deflate ".repeat(20);
        let mut enc = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
        enc.write_all(&payload).unwrap();
        let compressed = enc.finish().unwrap();

        // Craft minimal zip with one deflated entry "classes.dex".
        let name = b"classes.dex";
        let crc = crc32(&payload);
        let mut out = Vec::new();
        out.extend_from_slice(b"PK\x03\x04");
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&8u16.to_le_bytes()); // deflate
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0x21u16.to_le_bytes());
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&(compressed.len() as u32).to_le_bytes());
        out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        out.extend_from_slice(&(name.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(name);
        out.extend_from_slice(&compressed);
        let cd_off = out.len() as u32;
        let mut central = Vec::new();
        central.extend_from_slice(b"PK\x01\x02");
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&8u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0x21u16.to_le_bytes());
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&(compressed.len() as u32).to_le_bytes());
        central.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        central.extend_from_slice(&(name.len() as u16).to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u32.to_le_bytes());
        central.extend_from_slice(&0u32.to_le_bytes());
        central.extend_from_slice(name);
        let cd_size = central.len() as u32;
        out.extend_from_slice(&central);
        out.extend_from_slice(b"PK\x05\x06");
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&cd_size.to_le_bytes());
        out.extend_from_slice(&cd_off.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());

        let apk = ApkFile::parse(&out).unwrap();
        let extracted = apk.extract(&apk.entries[0]).unwrap();
        assert_eq!(extracted, payload);
    }
}
