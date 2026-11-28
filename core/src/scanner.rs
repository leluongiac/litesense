use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread;

use crate::index::{normalize_path, resolve_parent_dir, SymbolIndex};
use crate::languages::LanguageRegistry;

const MAX_SCAN_DEPTH: usize = 4;
const MAX_SCAN_FILES: usize = 200;
const MAX_FILE_BYTES: u64 = 512 * 1024;

const IGNORED_DIRS: &[&str] = &[
    "__pycache__",
    "venv",
    "env",
    "node_modules",
    "target",
    "build",
    "dist",
];

pub struct BackgroundScanner {
    tx: Sender<PathBuf>,
    scheduled_dirs: HashSet<PathBuf>,
}

impl BackgroundScanner {
    pub fn new(index: Arc<Mutex<SymbolIndex>>) -> Self {
        let (tx, rx) = mpsc::channel::<PathBuf>();

        thread::spawn(move || {
            let mut registry = LanguageRegistry::new();
            while let Ok(dir) = rx.recv() {
                let mut scanned_count = 0usize;
                scan_dir(&dir, 0, &mut scanned_count, &mut registry, &index);
            }
        });

        Self {
            tx,
            scheduled_dirs: HashSet::new(),
        }
    }

    pub fn schedule_for_file(&mut self, file: &str) {
        let Some(dir) = resolve_parent_dir(file) else {
            return;
        };
        if self.scheduled_dirs.insert(dir.clone()) {
            let _ = self.tx.send(dir);
        }
    }
}

fn should_skip_dir(name: &str) -> bool {
    name.starts_with('.') || IGNORED_DIRS.contains(&name)
}

fn scan_dir(
    dir: &Path,
    depth: usize,
    scanned_count: &mut usize,
    registry: &mut LanguageRegistry,
    index: &Arc<Mutex<SymbolIndex>>,
) {
    if depth > MAX_SCAN_DEPTH || *scanned_count >= MAX_SCAN_FILES {
        return;
    }

    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };

    for entry in entries.flatten() {
        if *scanned_count >= MAX_SCAN_FILES {
            return;
        }

        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };

        if file_type.is_dir() {
            if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                if !should_skip_dir(name) {
                    scan_dir(&path, depth + 1, scanned_count, registry, index);
                }
            }
            continue;
        }

        if !file_type.is_file() {
            continue;
        }

        let path_str = path.to_string_lossy();
        let Some(lang) = registry.get_for_file(&path_str) else {
            continue;
        };

        if let Ok(meta) = entry.metadata() {
            if meta.len() > MAX_FILE_BYTES {
                continue;
            }
        }

        let Ok(content) = fs::read_to_string(&path) else {
            continue;
        };

        let file_data = lang.extract_file_data(&content);
        let norm = normalize_path(&path_str);
        if let Ok(mut idx) = index.lock() {
            idx.insert_background(&norm, file_data);
        }
        *scanned_count += 1;
    }
}
