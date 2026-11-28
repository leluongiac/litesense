use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

#[derive(Clone)]
pub struct Symbol {
    pub name: String,
    pub kind: &'static str,
}

#[derive(Clone, Default)]
pub struct ClassInfo {
    pub bases: Vec<String>,
    pub members: Vec<Symbol>,
}

#[derive(Clone, Default)]
pub struct FileData {
    /// All symbols in the file, used for standard completion suggestions.
    pub symbols: Vec<Symbol>,
    /// Module-level symbols, used when another file imports this file and accesses `mod.`.
    pub exports: Vec<Symbol>,
    /// Classes and their associated methods and properties.
    pub classes: HashMap<String, ClassInfo>,
    /// Maps variable names to their inferred types or classes (e.g., `u` -> `QuanLyUser`, `arr` -> `list`).
    pub var_types: HashMap<String, String>,
    /// Maps import aliases to module names (e.g., `h` -> `helper`).
    pub imports: HashMap<String, String>,
}

#[derive(Default)]
pub struct SymbolIndex {
    files: HashMap<String, FileData>,
    active_files: HashSet<String>,
}

impl SymbolIndex {
    pub fn update_active_file(&mut self, norm_path: &str, data: FileData) {
        self.active_files.insert(norm_path.to_string());
        self.files.insert(norm_path.to_string(), data);
    }

    pub fn insert_background(&mut self, norm_path: &str, data: FileData) {
        if self.active_files.contains(norm_path) {
            return;
        }
        self.files.insert(norm_path.to_string(), data);
    }

    pub fn get_file(&self, norm_path: &str) -> Option<&FileData> {
        self.files.get(norm_path)
    }

    pub fn iter_files(&self) -> impl Iterator<Item = (&String, &FileData)> {
        self.files.iter()
    }
}

pub fn normalize_path(raw: &str) -> String {
    let path = Path::new(raw);
    if let Ok(canon) = std::fs::canonicalize(path) {
        return canon.to_string_lossy().into_owned();
    }
    if let (Some(parent), Some(name)) = (path.parent(), path.file_name()) {
        let base = if parent.as_os_str().is_empty() {
            Path::new(".")
        } else {
            parent
        };
        if let Ok(canon_dir) = std::fs::canonicalize(base) {
            return canon_dir.join(name).to_string_lossy().into_owned();
        }
    }
    raw.to_string()
}

pub fn resolve_parent_dir(raw: &str) -> Option<PathBuf> {
    let path = Path::new(raw);
    let parent = path.parent()?;
    let base = if parent.as_os_str().is_empty() {
        Path::new(".")
    } else {
        parent
    };
    std::fs::canonicalize(base).ok()
}
