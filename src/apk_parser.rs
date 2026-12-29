use std::collections::BTreeSet;
use std::fs::File;
use std::io::Read;
use std::path::Path;
use thiserror::Error;
use zip::ZipArchive;

#[derive(Debug, Error)]
pub enum ApkParseError {
    #[error("Gagal membuka file APK: {0}")]
    Io(#[from] std::io::Error),
    #[error("Format arsip ZIP/APK tidak valid: {0}")]
    Zip(#[from] zip::result::ZipError),
    #[error("AndroidManifest.xml tidak ditemukan di dalam APK")]
    MissingManifest,
    #[error("Struktur biner AXML rusak atau terpotong")]
    InvalidAxml,
}

#[derive(Debug, Clone)]
pub struct ApkInfo {
    pub file_path: String,
    pub package_name: String,
    pub version_name: String,
    pub version_code: u32,
    pub min_sdk: u32,
    pub target_sdk: u32,
    pub launch_activity: Option<String>,
    pub permissions: Vec<String>,
    pub abis: Vec<String>,
    pub apk_size_mb: f64,
    pub estimated_ram_mb: u32,
}

impl ApkInfo {
    pub fn requires_arm_translation(&self) -> bool {
        let has_x86 = self.abis.iter().any(|a| a == "x86_64" || a == "x86");
        let has_arm = self.abis.iter().any(|a| a == "arm64-v8a" || a == "armeabi-v7a");
        has_arm && !has_x86
    }

    pub fn abi_summary(&self) -> String {
        if self.abis.is_empty() {
            "Pure Java/Kotlin (ABI Universal)".to_string()
        } else {
            self.abis.join(", ")
        }
    }
}

pub fn parse_apk<P: AsRef<Path>>(path: P) -> Result<ApkInfo, ApkParseError> {
    let path_ref = path.as_ref();
    let file = File::open(path_ref)?;
    let apk_size_mb = file.metadata()?.len() as f64 / (1024.0 * 1024.0);
    let mut archive = ZipArchive::new(file)?;

    let mut abi_set = BTreeSet::new();
    for i in 0..archive.len() {
        if let Ok(entry) = archive.by_index(i) {
            let name = entry.name();
            if let Some(rest) = name.strip_prefix("lib/") {
                if let Some((abi, _)) = rest.split_once('/') {
                    if !abi.is_empty() {
                        abi_set.insert(abi.to_string());
                    }
                }
            }
        }
    }
    let abis: Vec<String> = abi_set.into_iter().collect();

    let mut manifest_bytes = Vec::new();
    {
        let mut manifest_entry = archive
            .by_name("AndroidManifest.xml")
            .map_err(|_| ApkParseError::MissingManifest)?;
        manifest_entry.read_to_end(&mut manifest_bytes)?;
    }

    let parsed = parse_axml(&manifest_bytes)?;
    let estimated_ram_mb = estimate_ram_mb(apk_size_mb, &abis, parsed.target_sdk);

    Ok(ApkInfo {
        file_path: path_ref.to_string_lossy().to_string(),
        package_name: parsed.package_name,
        version_name: parsed.version_name,
        version_code: parsed.version_code,
        min_sdk: parsed.min_sdk,
        target_sdk: parsed.target_sdk,
        launch_activity: parsed.launch_activity,
        permissions: parsed.permissions,
        abis,
        apk_size_mb,
        estimated_ram_mb,
    })
}

fn estimate_ram_mb(apk_size_mb: f64, abis: &[String], target_sdk: u32) -> u32 {
    let base: u32 = if target_sdk >= 33 { 1536 } else { 1280 };
    let size_bonus: u32 = if apk_size_mb > 150.0 {
        1536
    } else if apk_size_mb > 60.0 {
        768
    } else if apk_size_mb > 20.0 {
        256
    } else {
        0
    };
    let has_x86 = abis.iter().any(|a| a == "x86_64" || a == "x86");
    let has_arm = abis.iter().any(|a| a == "arm64-v8a" || a == "armeabi-v7a");
    let translation_overhead: u32 = if has_arm && !has_x86 { 512 } else { 0 };

    (base + size_bonus + translation_overhead).clamp(1536, 4096)
}

const RES_STRING_POOL_TYPE: u16 = 0x0001;
const RES_XML_TYPE: u16 = 0x0003;
const RES_XML_RESOURCE_MAP_TYPE: u16 = 0x0180;
const RES_XML_START_ELEMENT_TYPE: u16 = 0x0102;
const RES_XML_END_ELEMENT_TYPE: u16 = 0x0103;

const TYPE_STRING: u8 = 0x03;
const TYPE_INT_DEC: u8 = 0x10;
const TYPE_INT_HEX: u8 = 0x11;

struct ManifestAccumulator {
    package_name: String,
    version_name: String,
    version_code: u32,
    min_sdk: u32,
    target_sdk: u32,
    permissions: Vec<String>,
    launch_activity: Option<String>,
}

fn read_u16_le(data: &[u8], offset: usize) -> Result<u16, ApkParseError> {
    let slice = data.get(offset..offset + 2).ok_or(ApkParseError::InvalidAxml)?;
    Ok(u16::from_le_bytes([slice[0], slice[1]]))
}

fn read_u32_le(data: &[u8], offset: usize) -> Result<u32, ApkParseError> {
    let slice = data.get(offset..offset + 4).ok_or(ApkParseError::InvalidAxml)?;
    Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn parse_string_pool(chunk: &[u8]) -> Result<Vec<String>, ApkParseError> {
    if chunk.len() < 28 {
        return Err(ApkParseError::InvalidAxml);
    }
    let string_count = read_u32_le(chunk, 8)? as usize;
    let flags = read_u32_le(chunk, 16)?;
    let strings_start = read_u32_le(chunk, 20)? as usize;
    let is_utf8 = (flags & (1 << 8)) != 0;

    let mut out = Vec::with_capacity(string_count);
    for i in 0..string_count {
        let offset_pos = 28 + i * 4;
        let rel_offset = read_u32_le(chunk, offset_pos)? as usize;
        let pos = strings_start + rel_offset;

        if is_utf8 {
            let mut cursor = pos;
            let (_char_len, adv1) = read_utf8_len(chunk, cursor)?;
            cursor += adv1;
            let (byte_len, adv2) = read_utf8_len(chunk, cursor)?;
            cursor += adv2;
            let end = cursor.saturating_add(byte_len).min(chunk.len());
            let s = String::from_utf8_lossy(&chunk[cursor..end]).into_owned();
            out.push(s);
        } else {
            let mut cursor = pos;
            let first = read_u16_le(chunk, cursor)?;
            cursor += 2;
            let len = if (first & 0x8000) != 0 {
                let second = read_u16_le(chunk, cursor)?;
                cursor += 2;
                (((first & 0x7FFF) as usize) << 16) | (second as usize)
            } else {
                first as usize
            };
            let byte_end = cursor.saturating_add(len * 2).min(chunk.len());
            let utf16: Vec<u16> = chunk[cursor..byte_end]
                .chunks_exact(2)
                .map(|b| u16::from_le_bytes([b[0], b[1]]))
                .collect();
            out.push(String::from_utf16_lossy(&utf16));
        }
    }
    Ok(out)
}

fn read_utf8_len(data: &[u8], offset: usize) -> Result<(usize, usize), ApkParseError> {
    let b0 = *data.get(offset).ok_or(ApkParseError::InvalidAxml)?;
    if (b0 & 0x80) != 0 {
        let b1 = *data.get(offset + 1).ok_or(ApkParseError::InvalidAxml)?;
        Ok(((((b0 & 0x7F) as usize) << 8) | (b1 as usize)), 2))
    } else {
        Ok((b0 as usize, 1))
    }
}

fn resolve_attr_name(strings: &[String], res_map: &[u32], name_idx: u32) -> String {
    if let Some(s) = strings.get(name_idx as usize) {
        if !s.is_empty() {
            return s.clone();
        }
    }
    if let Some(&res_id) = res_map.get(name_idx as usize) {
        return match res_id {
            0x01010003 => "name".to_string(),
            0x0101020c => "minSdkVersion".to_string(),
            0x0101021b => "versionCode".to_string(),
            0x0101021c => "versionName".to_string(),
            0x01010270 => "targetSdkVersion".to_string(),
            _ => format!("0x{:08x}", res_id),
        };
    }
    String::new()
}

fn parse_axml(data: &[u8]) -> Result<ManifestAccumulator, ApkParseError> {
    if data.len() < 8 {
        return Err(ApkParseError::InvalidAxml);
    }
    let root_type = read_u16_le(data, 0)?;
    if root_type != RES_XML_TYPE {
        return Err(ApkParseError::InvalidAxml);
    }

    let mut acc = ManifestAccumulator {
        package_name: String::from("unknown.package"),
        version_name: String::from("?"),
        version_code: 0,
        min_sdk: 0,
        target_sdk: 0,
        permissions: Vec::new(),
        launch_activity: None,
    };

    let mut strings: Vec<String> = Vec::new();
    let mut res_map: Vec<u32> = Vec::new();
    let mut offset = read_u16_le(data, 2)? as usize;

    let mut current_activity: Option<String> = None;
    let mut in_intent_filter = false;
    let mut has_main_action = false;
    let mut has_launcher_category = false;

    while offset + 8 <= data.len() {
        let chunk_type = read_u16_le(data, offset)?;
        let header_size = read_u16_le(data, offset + 2)? as usize;
        let chunk_size = read_u32_le(data, offset + 4)? as usize;
        if chunk_size < 8 || offset + chunk_size > data.len() {
            break;
        }
        let chunk = &data[offset..offset + chunk_size];

        match chunk_type {
            RES_STRING_POOL_TYPE => {
                strings = parse_string_pool(chunk)?;
            }
            RES_XML_RESOURCE_MAP_TYPE => {
                res_map.clear();
                let mut pos = header_size;
                while pos + 4 <= chunk.len() {
                    res_map.push(read_u32_le(chunk, pos)?);
                    pos += 4;
                }
            }
            RES_XML_START_ELEMENT_TYPE => {
                if chunk.len() < 36 {
                    offset += chunk_size;
                    continue;
                }
                let name_idx = read_u32_le(chunk, 20)? as usize;
                let tag = strings.get(name_idx).map(|s| s.as_str()).unwrap_or("");
                let attr_start = read_u16_le(chunk, 24)? as usize;
                let attr_size = read_u16_le(chunk, 26)? as usize;
                let attr_count = read_u16_le(chunk, 28)? as usize;

                let attrs_base = 16 + attr_start;
                let mut tag_name_attr: Option<String> = None;

                for i in 0..attr_count {
                    let a_off = attrs_base + i * attr_size;
                    if a_off + 20 > chunk.len() {
                        break;
                    }
                    let a_name_idx = read_u32_le(chunk, a_off + 4)?;
                    let a_raw_val = read_u32_le(chunk, a_off + 8)?;
                    let a_data_type = chunk[a_off + 15];
                    let a_data = read_u32_le(chunk, a_off + 16)?;

                    let attr_name = resolve_attr_name(&strings, &res_map, a_name_idx);
                    let str_val = if a_data_type == TYPE_STRING {
                        strings.get(a_data as usize).cloned()
                    } else if a_raw_val != u32::MAX {
                        strings.get(a_raw_val as usize).cloned()
                    } else {
                        None
                    };
                    let int_val = if a_data_type == TYPE_INT_DEC || a_data_type == TYPE_INT_HEX {
                        Some(a_data)
                    } else {
                        None
                    };

                    match tag {
                        "manifest" => match attr_name.as_str() {
                            "package" => {
                                if let Some(v) = str_val {
                                    acc.package_name = v;
                                }
                            }
                            "versionName" => {
                                if let Some(v) = str_val {
                                    acc.version_name = v;
                                }
                            }
                            "versionCode" => {
                                if let Some(v) = int_val {
                                    acc.version_code = v;
                                }
                            }
                            _ => {}
                        },
                        "uses-sdk" => match attr_name.as_str() {
                            "minSdkVersion" => {
                                if let Some(v) = int_val {
                                    acc.min_sdk = v;
                                }
                            }
                            "targetSdkVersion" => {
                                if let Some(v) = int_val {
                                    acc.target_sdk = v;
                                }
                            }
                            _ => {}
                        },
                        "uses-permission" | "uses-permission-sdk-23" => {
                            if attr_name == "name" {
                                if let Some(v) = str_val {
                                    if !acc.permissions.contains(&v) {
                                        acc.permissions.push(v);
                                    }
                                }
                            }
                        }
                        "activity" | "activity-alias" => {
                            if attr_name == "name" {
                                tag_name_attr = str_val;
                            }
                        }
                        "action" if in_intent_filter && attr_name == "name" => {
                            if str_val.as_deref() == Some("android.intent.action.MAIN") {
                                has_main_action = true;
                            }
                        }
                        "category" if in_intent_filter && attr_name == "name" => {
                            if str_val.as_deref() == Some("android.intent.category.LAUNCHER") {
                                has_launcher_category = true;
                            }
                        }
                        _ => {}
                    }
                }

                if tag == "activity" || tag == "activity-alias" {
                    current_activity = tag_name_attr;
                } else if tag == "intent-filter" && current_activity.is_some() {
                    in_intent_filter = true;
                    has_main_action = false;
                    has_launcher_category = false;
                }
            }
            RES_XML_END_ELEMENT_TYPE => {
                if chunk.len() >= 24 {
                    let name_idx = read_u32_le(chunk, 20)? as usize;
                    let tag = strings.get(name_idx).map(|s| s.as_str()).unwrap_or("");
                    if tag == "intent-filter" {
                        if in_intent_filter
                            && has_main_action
                            && has_launcher_category
                            && acc.launch_activity.is_none()
                        {
                            acc.launch_activity = current_activity.clone();
                        }
                        in_intent_filter = false;
                    } else if tag == "activity" || tag == "activity-alias" {
                        current_activity = None;
                    }
                }
            }
            _ => {}
        }

        offset += chunk_size;
    }

    Ok(acc)
}
