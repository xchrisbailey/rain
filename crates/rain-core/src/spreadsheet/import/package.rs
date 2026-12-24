use std::collections::HashSet;
use std::io::{Cursor, Read};

use super::{ImportError, MAX_UNPACKED_BYTES, MAX_ZIP_ENTRIES};

pub(crate) struct Package<'a> {
    archive: zip::ZipArchive<Cursor<&'a [u8]>>,
    names: Vec<String>,
    unpacked: usize,
    drained: HashSet<String>,
}

impl<'a> Package<'a> {
    pub(crate) fn open(bytes: &'a [u8]) -> Result<Self, ImportError> {
        if bytes.starts_with(&[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1]) {
            return Err(ImportError::new(
                "file is password-protected, encrypted, or a legacy .xls workbook",
            ));
        }
        if !bytes.starts_with(b"PK") {
            return Err(ImportError::new(
                "not a readable .xlsx file: missing ZIP package",
            ));
        }
        let archive =
            zip::ZipArchive::new(Cursor::new(bytes)).map_err(|error| map_zip_error(&error))?;
        let count = archive.len();
        if count > MAX_ZIP_ENTRIES {
            return Err(ImportError::new(format!(
                "xlsx package has {count} entries; the limit is {MAX_ZIP_ENTRIES}"
            )));
        }
        let mut package = Self {
            archive,
            names: Vec::with_capacity(count),
            unpacked: 0,
            drained: HashSet::new(),
        };
        let mut seen = HashSet::with_capacity(count);
        for index in 0..count {
            let entry = package
                .archive
                .by_index_raw(index)
                .map_err(|error| map_zip_error(&error))?;
            let name = entry
                .name()
                .map_err(|error| map_zip_error(&error))?
                .into_owned();
            if name.is_empty() || name.contains('\0') || name.contains('\\') {
                return Err(ImportError::new(
                    "xlsx package contains an unsafe or empty entry name",
                ));
            }
            if !seen.insert(name.clone()) {
                return Err(ImportError::new(format!(
                    "xlsx package contains duplicate entry '{name}'"
                )));
            }
            package.names.push(name);
        }
        Ok(package)
    }

    pub(crate) fn names(&self) -> &[String] {
        &self.names
    }

    pub(crate) fn has(&self, name: &str) -> bool {
        self.names.iter().any(|candidate| candidate == name)
    }

    pub(crate) fn is_drained(&self, name: &str) -> bool {
        self.drained.contains(name)
    }

    pub(crate) fn read(&mut self, name: &str) -> Result<Option<Vec<u8>>, ImportError> {
        if !self.has(name) {
            return Ok(None);
        }
        let mut file = self
            .archive
            .by_name(name)
            .map_err(|error| map_zip_error(&error))?;
        if file.encrypted() {
            return Err(ImportError::new("file is password-protected or encrypted"));
        }
        let mut output = Vec::new();
        let mut buffer = [0u8; 64 * 1024];
        loop {
            let read = file
                .read(&mut buffer)
                .map_err(|error| map_zip_error(&zip::result::ZipError::Io(error)))?;
            if read == 0 {
                break;
            }
            self.unpacked = self.unpacked.saturating_add(read);
            if self.unpacked > MAX_UNPACKED_BYTES {
                return Err(ImportError::new(format!(
                    "xlsx unpacked size exceeds the limit of {MAX_UNPACKED_BYTES} bytes"
                )));
            }
            output.extend_from_slice(&buffer[..read]);
        }
        self.drained.insert(name.to_owned());
        Ok(Some(output))
    }

    pub(crate) fn read_required(&mut self, name: &str) -> Result<Vec<u8>, ImportError> {
        self.read(name)?
            .ok_or_else(|| ImportError::new(format!("xlsx package is missing {name}")))
    }

    /// Reads and discards one entry so every unpacked byte counts toward the limit.
    pub(crate) fn drain(&mut self, name: &str) -> Result<(), ImportError> {
        if self.drained.contains(name) {
            return Ok(());
        }
        if !self.has(name) {
            return Ok(());
        }
        let mut file = self
            .archive
            .by_name(name)
            .map_err(|error| map_zip_error(&error))?;
        if file.encrypted() {
            return Err(ImportError::new("file is password-protected or encrypted"));
        }
        let mut buffer = [0u8; 64 * 1024];
        loop {
            let read = file
                .read(&mut buffer)
                .map_err(|error| map_zip_error(&zip::result::ZipError::Io(error)))?;
            if read == 0 {
                break;
            }
            self.unpacked = self.unpacked.saturating_add(read);
            if self.unpacked > MAX_UNPACKED_BYTES {
                return Err(ImportError::new(format!(
                    "xlsx unpacked size exceeds the limit of {MAX_UNPACKED_BYTES} bytes"
                )));
            }
        }
        self.drained.insert(name.to_owned());
        Ok(())
    }
}

fn map_zip_error(error: &zip::result::ZipError) -> ImportError {
    let text = error.to_string();
    if text.contains("Password required") || text.contains("password") || text.contains("encrypted")
    {
        ImportError::new("file is password-protected or encrypted")
    } else {
        ImportError::new(format!("unreadable or damaged xlsx package: {text}"))
    }
}

/// Resolves a relationship target against a package folder without touching disk.
pub(crate) fn resolve_target(folder: &str, target: &str) -> Option<String> {
    if target.is_empty() || target.contains('\0') {
        return None;
    }
    let cleaned = target.replace('\\', "/");
    let mut parts: Vec<&str> = if cleaned.starts_with('/') {
        Vec::new()
    } else {
        folder.split('/').filter(|part| !part.is_empty()).collect()
    };
    for segment in cleaned.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            other => parts.push(other),
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("/"))
    }
}
