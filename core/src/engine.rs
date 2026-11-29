use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::index::{normalize_path, resolve_parent_dir, FileData, Symbol, SymbolIndex};
use crate::languages::{CompletionContext, LanguageModule, LanguageRegistry};
use crate::protocol::CompletionItem;
use crate::scanner::BackgroundScanner;

const MAX_RESULTS: usize = 20;

const BONUS_CURRENT_FILE: i32 = 120;
const BONUS_OTHER_FILE: i32 = 40;
const BONUS_BUILTIN: i32 = 0;

pub struct Engine {
    index: Arc<Mutex<SymbolIndex>>,
    buffers: HashMap<String, String>,
    registry: LanguageRegistry,
    scanner: BackgroundScanner,
}

impl Engine {
    pub fn new() -> Self {
        let index = Arc::new(Mutex::new(SymbolIndex::default()));
        let scanner = BackgroundScanner::new(Arc::clone(&index));

        Self {
            index,
            buffers: HashMap::new(),
            registry: LanguageRegistry::new(),
            scanner,
        }
    }

    pub fn update(&mut self, file: &str, content: String) {
        let norm = normalize_path(file);

        if let Some(lang) = self.registry.get_for_file(&norm) {
            let file_data = lang.extract_file_data(&content);
            let project_dir = resolve_parent_dir(&norm).unwrap_or_else(|| PathBuf::from("."));
            lang.on_file_indexed(&file_data, &project_dir);

            if let Ok(mut idx) = self.index.lock() {
                idx.update_active_file(&norm, file_data);
            }
            self.scanner.schedule_for_file(&norm);
        }

        self.buffers.insert(norm, content);
    }

    pub fn complete(&mut self, file: &str, line: usize, col: usize) -> Vec<CompletionItem> {
        let norm = normalize_path(file);
        let source = self.buffers.get(&norm).map(String::as_str).unwrap_or("");

        let Some(lang) = self.registry.get_for_file(&norm) else {
            return Vec::new();
        };

        let ctx = lang.analyze_context(source, line, col);
        if ctx.in_comment_or_string {
            return Vec::new();
        }

        let mut items = if let Some(ref target) = ctx.member_of {
            complete_members(&self.index, &norm, target, &ctx, lang)
        } else if ctx.prefix.is_empty() {
            return Vec::new();
        } else {
            complete_normal(&self.index, &norm, &ctx.prefix, lang)
        };

        if ctx.suppress_callable_kind {
            for item in &mut items {
                if matches!(item.kind, "function" | "method" | "builtin") {
                    item.kind = "symbol";
                }
            }
        }

        items
    }
}

fn complete_normal(
    index: &Arc<Mutex<SymbolIndex>>,
    norm: &str,
    prefix: &str,
    lang: &dyn LanguageModule,
) -> Vec<CompletionItem> {
    let mut best_by_name: HashMap<String, (i32, &'static str)> = HashMap::new();

    if let Ok(idx) = index.lock() {
        for (path, data) in idx.iter_files() {
            let tier_bonus = if path == norm {
                BONUS_CURRENT_FILE
            } else {
                BONUS_OTHER_FILE
            };

            for sym in &data.symbols {
                if let Some(base) = fuzzy_score(prefix, &sym.name) {
                    insert_best(&mut best_by_name, &sym.name, base + tier_bonus, sym.kind);
                }
            }
        }
    }

    for sym in lang.builtins() {
        if let Some(base) = fuzzy_score(prefix, &sym.name) {
            insert_best(&mut best_by_name, &sym.name, base + BONUS_BUILTIN, sym.kind);
        }
    }

    rank_and_take(best_by_name)
}

fn complete_members(
    index: &Arc<Mutex<SymbolIndex>>,
    norm: &str,
    target: &str,
    ctx: &CompletionContext,
    lang: &mut dyn LanguageModule,
) -> Vec<CompletionItem> {
    let mut candidates: Vec<Symbol> = Vec::new();
    let mut external_mod_to_query: Option<String> = None;

    if let Ok(idx) = index.lock() {
        let current_data = idx.get_file(norm);

        if lang.self_keyword() == Some(target) {
            if let Some(cls) = ctx.enclosing_class.as_deref() {
                collect_class_hierarchy_members(&idx, norm, cls, &mut candidates);
            }
        } else {
            let (resolved_mod, is_imported) = resolve_import_target(current_data, target);

            if let Some(mod_data) = find_module_file(&idx, norm, &resolved_mod, lang) {
                candidates.extend(mod_data.exports.iter().cloned());
            } else if is_imported {
                external_mod_to_query = Some(resolved_mod);
            }

            if candidates.is_empty() && external_mod_to_query.is_none() {
                let inferred_type = current_data
                    .and_then(|d| d.var_types.get(target))
                    .map(String::as_str)
                    .unwrap_or(target);

                let builtin_members = lang.builtin_type_members(inferred_type);
                if !builtin_members.is_empty() {
                    candidates.extend(builtin_members.iter().cloned());
                } else {
                    resolve_qualified_class_members(
                        &idx,
                        norm,
                        current_data,
                        inferred_type,
                        lang,
                        &mut candidates,
                    );
                }
            }
        }
    }

    if candidates.is_empty() {
        if let Some(mod_name) = external_mod_to_query {
            let project_dir = resolve_parent_dir(norm).unwrap_or_else(|| PathBuf::from("."));
            candidates = lang.resolve_external_module(&mod_name, &project_dir);
        }
    }

    if candidates.is_empty() {
        return Vec::new();
    }

    let mut best_by_name: HashMap<String, (i32, &'static str)> = HashMap::new();
    for (order, sym) in candidates.iter().enumerate() {
        if let Some(base) = fuzzy_score(&ctx.prefix, &sym.name) {
            let low_prio_penalty = if lang.is_low_priority_member(&sym.name) && ctx.prefix.is_empty() {
                -50
            } else {
                0
            };
            let order_bonus = -(order as i32);
            insert_best(
                &mut best_by_name,
                &sym.name,
                base + low_prio_penalty + order_bonus,
                sym.kind,
            );
        }
    }

    rank_and_take(best_by_name)
}

fn resolve_import_target(current_data: Option<&FileData>, target: &str) -> (String, bool) {
    let Some(data) = current_data else {
        return (target.to_string(), false);
    };
    if let Some(mapped) = data.imports.get(target) {
        return (mapped.clone(), true);
    }
    if let Some((head, tail)) = target.split_once('.') {
        if let Some(mapped_head) = data.imports.get(head) {
            return (format!("{mapped_head}.{tail}"), true);
        }
    }
    (target.to_string(), false)
}

fn resolve_qualified_class_members(
    idx: &SymbolIndex,
    current_norm: &str,
    current_data: Option<&FileData>,
    type_ref: &str,
    lang: &dyn LanguageModule,
    out: &mut Vec<Symbol>,
) {
    if let Some((mod_alias, cls_name)) = type_ref.rsplit_once('.') {
        let resolved_mod = current_data
            .and_then(|d| d.imports.get(mod_alias))
            .map(String::as_str)
            .unwrap_or(mod_alias);

        if let Some(mod_data) = find_module_file(idx, current_norm, resolved_mod, lang) {
            let mut visited = HashSet::new();
            collect_class_from_data(idx, current_norm, mod_data, cls_name, &mut visited, out);
            return;
        }
    }

    collect_class_hierarchy_members(idx, current_norm, type_ref, out);
}

fn collect_class_hierarchy_members(
    idx: &SymbolIndex,
    current_norm: &str,
    class_name: &str,
    out: &mut Vec<Symbol>,
) {
    let mut visited = HashSet::new();
    collect_class_recursive(idx, current_norm, class_name, &mut visited, out);
}

fn collect_class_recursive(
    idx: &SymbolIndex,
    current_norm: &str,
    class_name: &str,
    visited: &mut HashSet<String>,
    out: &mut Vec<Symbol>,
) {
    let bare_name = class_name.rsplit('.').next().unwrap_or(class_name);
    if !visited.insert(bare_name.to_string()) {
        return;
    }

    if let Some(cur) = idx.get_file(current_norm) {
        if let Some(cls) = cur.classes.get(bare_name) {
            out.extend(cls.members.iter().cloned());
            for base in &cls.bases {
                collect_class_recursive(idx, current_norm, base, visited, out);
            }
            return;
        }
    }

    for (path, data) in idx.iter_files() {
        if path == current_norm {
            continue;
        }
        if let Some(cls) = data.classes.get(bare_name) {
            out.extend(cls.members.iter().cloned());
            for base in &cls.bases {
                collect_class_recursive(idx, current_norm, base, visited, out);
            }
            return;
        }
    }
}

fn collect_class_from_data(
    idx: &SymbolIndex,
    current_norm: &str,
    file_data: &FileData,
    class_name: &str,
    visited: &mut HashSet<String>,
    out: &mut Vec<Symbol>,
) {
    if !visited.insert(class_name.to_string()) {
        return;
    }
    if let Some(cls) = file_data.classes.get(class_name) {
        out.extend(cls.members.iter().cloned());
        for base in &cls.bases {
            collect_class_recursive(idx, current_norm, base, visited, out);
        }
    }
}

fn find_module_file<'a>(
    idx: &'a SymbolIndex,
    current_norm: &str,
    module_name: &str,
    lang: &dyn LanguageModule,
) -> Option<&'a FileData> {
    let suffixes = lang.module_file_candidates(module_name);
    if suffixes.is_empty() {
        return None;
    }
    let current_dir = Path::new(current_norm).parent();

    let mut fallback: Option<&'a FileData> = None;
    for (path, data) in idx.iter_files() {
        let p_slash = path.replace('\\', "/");
        if suffixes.iter().any(|suf| p_slash.ends_with(suf)) {
            if Path::new(path).parent() == current_dir {
                return Some(data);
            }
            if fallback.is_none() {
                fallback = Some(data);
            }
        }
    }
    fallback
}

fn insert_best(
    map: &mut HashMap<String, (i32, &'static str)>,
    name: &str,
    score: i32,
    kind: &'static str,
) {
    if let Some(entry) = map.get_mut(name) {
        if score > entry.0 {
            *entry = (score, kind);
        }
    } else {
        map.insert(name.to_string(), (score, kind));
    }
}

fn rank_and_take(best_by_name: HashMap<String, (i32, &'static str)>) -> Vec<CompletionItem> {
    let mut ranked: Vec<(String, i32, &'static str)> = best_by_name
        .into_iter()
        .map(|(name, (score, kind))| (name, score, kind))
        .collect();

    ranked.sort_by(|a, b| {
        b.1.cmp(&a.1)
            .then_with(|| a.0.len().cmp(&b.0.len()))
            .then_with(|| a.0.cmp(&b.0))
    });

    ranked
        .into_iter()
        .take(MAX_RESULTS)
        .map(|(label, _, kind)| CompletionItem { label, kind })
        .collect()
}

fn fuzzy_score(query: &str, target: &str) -> Option<i32> {
    if query.is_empty() {
        return Some(500);
    }

    if target.starts_with(query) {
        return Some(1000 - (target.len() as i32 - query.len() as i32));
    }

    let q_lower = query.to_ascii_lowercase();
    let t_lower = target.to_ascii_lowercase();

    if t_lower.starts_with(&q_lower) {
        return Some(800 - (target.len() as i32 - query.len() as i32));
    }

    if let Some(pos) = t_lower.find(&q_lower) {
        return Some(500 - pos as i32);
    }

    let q_bytes = q_lower.as_bytes();
    let t_bytes = target.as_bytes();
    let t_lower_bytes = t_lower.as_bytes();

    let mut qi = 0;
    let mut score = 200i32;
    let mut prev_match: Option<usize> = None;

    for (ti, &tb) in t_lower_bytes.iter().enumerate() {
        if tb == q_bytes[qi] {
            if let Some(prev) = prev_match {
                if ti == prev + 1 {
                    score += 20;
                } else {
                    score -= (ti - prev) as i32;
                }
            }
            if ti == 0 || t_bytes[ti - 1] == b'_' || t_bytes[ti].is_ascii_uppercase() {
                score += 30;
            }
            prev_match = Some(ti);
            qi += 1;
            if qi == q_bytes.len() {
                return Some(score);
            }
        }
    }

    None
}