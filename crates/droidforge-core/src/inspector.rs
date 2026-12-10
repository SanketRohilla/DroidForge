use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{BufReader, Read};
use std::path::Path;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum InspectError {
    #[error("I/O error reading image: {0}")]
    Io(#[from] std::io::Error),
    #[error("Image file is too small ({0} bytes) to contain a valid header")]
    TooSmall(usize),
    #[error("Unrecognized image magic (expected ANDROID! or AVB0)")]
    UnknownMagic,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImageKind {
    AndroidBoot {
        header_version: u32,
        kernel_size: u32,
        ramdisk_size: u32,
        page_size: u32,
        os_version_raw: u32,
        has_kernel: bool,
    },
    AvbVbmeta {
        avb_version_major: u32,
        avb_version_minor: u32,
        flags: u32,
        verity_disabled: bool,
        verification_disabled: bool,
        release_string: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageReport {
    pub file_size: u64,
    pub sha256: String,
    pub kind: ImageKind,
}

/// Computes lowercase hex SHA-256 of a file using buffered streaming I/O.
pub fn compute_sha256(path: &Path) -> Result<String, std::io::Error> {
    let file = File::open(path)?;
    let mut reader = BufReader::with_capacity(256 * 1024, file);
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    Ok(hex)
}

fn read_u32_le(buf: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
}

fn read_u32_be(buf: &[u8], off: usize) -> u32 {
    u32::from_be_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
}

/// Parses an Android boot/recovery image (`ANDROID!` v0-v4) or AVB vbmeta (`AVB0`) header.
pub fn inspect_image(path: &Path) -> Result<ImageReport, InspectError> {
    let meta = std::fs::metadata(path)?;
    let file_size = meta.len();
    let mut file = File::open(path)?;
    let mut hdr = [0u8; 256];
    let n = file.read(&mut hdr)?;
    if n < 128 {
        return Err(InspectError::TooSmall(n));
    }

    let kind = if &hdr[0..8] == b"ANDROID!" {
        let kernel_size = read_u32_le(&hdr, 8);
        let ramdisk_size = read_u32_le(&hdr, 16);
        let second_or_page = read_u32_le(&hdr, 36);
        let header_version = read_u32_le(&hdr, 40);
        let os_version_raw = read_u32_le(&hdr, 44);
        // Boot image v3/v4 stores header_version at offset 40 and os_version at 12,
        // while v0-v2 stores page_size at offset 36 and header_version at 40.
        let (hdr_ver, page_size, os_raw, k_sz, rd_sz) = if header_version >= 3 && header_version <= 4 {
            (
                header_version,
                4096,
                read_u32_le(&hdr, 12),
                kernel_size,
                ramdisk_size,
            )
        } else if read_u32_le(&hdr, 16) == 4096 && (read_u32_le(&hdr, 40) == 3 || read_u32_le(&hdr, 40) == 4) {
            (
                read_u32_le(&hdr, 40),
                4096,
                read_u32_le(&hdr, 12),
                kernel_size,
                read_u32_le(&hdr, 16),
            )
        } else {
            (header_version, second_or_page, os_version_raw, kernel_size, ramdisk_size)
        };
        ImageKind::AndroidBoot {
            header_version: hdr_ver,
            kernel_size: k_sz,
            ramdisk_size: rd_sz,
            page_size,
            os_version_raw: os_raw,
            has_kernel: k_sz > 0,
        }
    } else if &hdr[0..4] == b"AVB0" {
        let major = read_u32_be(&hdr, 4);
        let minor = read_u32_be(&hdr, 8);
        let flags = read_u32_be(&hdr, 120);
        let rel_bytes = &hdr[128..176];
        let end = rel_bytes.iter().position(|&b| b == 0).unwrap_or(rel_bytes.len());
        let release_string = String::from_utf8_lossy(&rel_bytes[..end]).into_owned();
        ImageKind::AvbVbmeta {
            avb_version_major: major,
            avb_version_minor: minor,
            flags,
            verity_disabled: (flags & 0x01) != 0,
            verification_disabled: (flags & 0x02) != 0,
            release_string,
        }
    } else {
        return Err(InspectError::UnknownMagic);
    };

    let sha256 = compute_sha256(path)?;
    Ok(ImageReport {
        file_size,
        sha256,
        kind,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn parses_avb0_flags_0x03() {
        let mut buf = vec![0u8; 256];
        buf[0..4].copy_from_slice(b"AVB0");
        buf[4..8].copy_from_slice(&1u32.to_be_bytes());
        buf[8..12].copy_from_slice(&0u32.to_be_bytes());
        buf[120..124].copy_from_slice(&3u32.to_be_bytes());
        buf[128..141].copy_from_slice(b"avbtool 1.2.0");

        let path = std::env::temp_dir().join("droidforge_test_vbmeta.img");
        {
            let mut f = File::create(&path).unwrap();
            f.write_all(&buf).unwrap();
        }

        let report = inspect_image(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        match report.kind {
            ImageKind::AvbVbmeta {
                flags,
                verity_disabled,
                verification_disabled,
                release_string,
                ..
            } => {
                assert_eq!(flags, 3);
                assert!(verity_disabled);
                assert!(verification_disabled);
                assert_eq!(release_string, "avbtool 1.2.0");
            }
            _ => panic!("expected AvbVbmeta"),
        }
    }

    #[test]
    fn parses_android_boot_v4_no_kernel() {
        let mut buf = vec![0u8; 256];
        buf[0..8].copy_from_slice(b"ANDROID!");
        buf[8..12].copy_from_slice(&0u32.to_le_bytes());
        buf[16..20].copy_from_slice(&58_617_804u32.to_le_bytes());
        buf[40..44].copy_from_slice(&4u32.to_le_bytes());

        let path = std::env::temp_dir().join("droidforge_test_recovery.img");
        {
            let mut f = File::create(&path).unwrap();
            f.write_all(&buf).unwrap();
        }

        let report = inspect_image(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        match report.kind {
            ImageKind::AndroidBoot {
                header_version,
                kernel_size,
                ramdisk_size,
                has_kernel,
                ..
            } => {
                assert_eq!(header_version, 4);
                assert_eq!(kernel_size, 0);
                assert_eq!(ramdisk_size, 58_617_804);
                assert!(!has_kernel);
            }
            _ => panic!("expected AndroidBoot"),
        }
    }
}
