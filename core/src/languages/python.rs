use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use tree_sitter::{Node, Parser, Tree};

use crate::index::{ClassInfo, FileData, Symbol};
use crate::languages::{CompletionContext, LanguageModule};

const KEYWORDS: &[&str] = &[
    "False", "None", "True", "and", "as", "assert", "async", "await", "break", "class",
    "continue", "def", "del", "elif", "else", "except", "finally", "for", "from", "global",
    "if", "import", "in", "is", "lambda", "nonlocal", "not", "or", "pass", "raise", "return",
    "try", "while", "with", "yield",
];

const BUILTINS: &[&str] = &[
    "abs", "all", "any", "bool", "dict", "dir", "enumerate", "filter", "float", "help", "id",
    "input", "int", "isinstance", "issubclass", "len", "list", "map", "max", "min", "open",
    "print", "range", "reversed", "round", "set", "sorted", "str", "sum", "tuple", "type", "zip",
    "Exception", "KeyError", "IndexError", "TypeError", "ValueError",
];

const STR_METHODS: &[&str] = &[
    "capitalize", "casefold", "center", "count", "encode", "endswith", "find", "format", "index",
    "isalnum", "isalpha", "isdigit", "islower", "isspace", "isupper", "join", "lower", "lstrip",
    "replace", "rfind", "rindex", "rsplit", "rstrip", "split", "splitlines", "startswith",
    "strip", "title", "upper", "zfill",
];

const LIST_METHODS: &[&str] = &[
    "append", "clear", "copy", "count", "extend", "index", "insert", "pop", "remove", "reverse",
    "sort",
];

const DICT_METHODS: &[&str] = &[
    "clear", "copy", "fromkeys", "get", "items", "keys", "pop", "popitem", "setdefault",
    "update", "values",
];

const SET_METHODS: &[&str] = &[
    "add", "clear", "copy", "difference", "discard", "intersection", "issubset", "issuperset",
    "pop", "remove", "symmetric_difference", "union", "update",
];

pub struct PythonModule {
    parser: Parser,
    last_parse: Option<(String, Tree)>,
    builtins_cache: Vec<Symbol>,
    str_members: Vec<Symbol>,
    list_members: Vec<Symbol>,
    dict_members: Vec<Symbol>,
    set_members: Vec<Symbol>,
    introspector: ModuleIntrospector,
}

impl PythonModule {
    pub fn new() -> Self {
        let mut parser = Parser::new();
        parser
            .set_language(&tree_sitter_python::LANGUAGE.into())
            .expect("Failed to load tree-sitter-python grammar");

        let mut builtins_cache = Vec::with_capacity(KEYWORDS.len() + BUILTINS.len());
        for &kw in KEYWORDS {
            builtins_cache.push(Symbol {
                name: kw.to_string(),
                kind: "keyword",
            });
        }
        for &b in BUILTINS {
            builtins_cache.push(Symbol {
                name: b.to_string(),
                kind: "builtin",
            });
        }

        Self {
            parser,
            last_parse: None,
            builtins_cache,
            str_members: to_method_symbols(STR_METHODS),
            list_members: to_method_symbols(LIST_METHODS),
            dict_members: to_method_symbols(DICT_METHODS),
            set_members: to_method_symbols(SET_METHODS),
            introspector: ModuleIntrospector::new(),
        }
    }

    fn parse_cached(&mut self, source: &str) -> Option<&Tree> {
        let hit = self
            .last_parse
            .as_ref()
            .is_some_and(|(cached_src, _)| cached_src == source);
        if !hit {
            let tree = self.parser.parse(source, None)?;
            self.last_parse = Some((source.to_string(), tree));
        }
        self.last_parse.as_ref().map(|(_, tree)| tree)
    }
}

fn to_method_symbols(names: &[&str]) -> Vec<Symbol> {
    names
        .iter()
        .map(|&n| Symbol {
            name: n.to_string(),
            kind: "method",
        })
        .collect()
}

impl LanguageModule for PythonModule {
    fn extensions(&self) -> &'static [&'static str] {
        &["py"]
    }

    fn extract_file_data(&mut self, source: &str) -> FileData {
        let mut data = FileData::default();
        let Some(tree) = self.parse_cached(source) else {
            return data;
        };

        let mut seen_symbols: HashMap<String, usize> = HashMap::new();
        let mut seen_exports: HashMap<String, usize> = HashMap::new();

        collect_node(
            tree.root_node(),
            source,
            &mut data,
            &mut seen_symbols,
            &mut seen_exports,
        );
        data
    }

    fn analyze_context(&mut self, source: &str, line: usize, col: usize) -> CompletionContext {
        let byte_offset = char_pos_to_byte_offset(source, line, col);
        let prefix = extract_prefix(source, byte_offset);
        let member_of = extract_member_target(source, byte_offset, prefix.len());

        let (in_comment_or_string, enclosing_class, suppress_callable_kind) = if byte_offset == 0 {
            (false, None, false)
        } else if let Some(tree) = self.parse_cached(source) {
            let probe = byte_offset.saturating_sub(1);
            let root = tree.root_node();
            (
                is_inside_comment_or_string(root, probe),
                find_enclosing_class(root, probe, source),
                is_inside_import_statement(root, probe),
            )
        } else {
            (false, None, false)
        };

        CompletionContext {
            prefix,
            member_of,
            enclosing_class,
            in_comment_or_string,
            suppress_callable_kind,
        }
    }

    fn builtins(&self) -> &[Symbol] {
        &self.builtins_cache
    }

    fn builtin_type_members(&self, type_name: &str) -> &[Symbol] {
        match type_name {
            "str" => &self.str_members,
            "list" => &self.list_members,
            "dict" => &self.dict_members,
            "set" => &self.set_members,
            _ => &[],
        }
    }

    fn self_keyword(&self) -> Option<&'static str> {
        Some("self")
    }

    fn module_file_candidates(&self, module_name: &str) -> Vec<String> {
        let rel = module_name.replace('.', "/");
        vec![format!("/{rel}.py"), format!("/{rel}/__init__.py")]
    }

    fn is_low_priority_member(&self, name: &str) -> bool {
        name.starts_with("__")
    }

    fn on_file_indexed(&mut self, data: &FileData, project_dir: &Path) {
        self.introspector
            .schedule_imports(&data.imports, project_dir.to_path_buf());
    }

    fn resolve_external_module(&mut self, mod_name: &str, project_dir: &Path) -> Vec<Symbol> {
        self.introspector.get_or_fetch(mod_name, project_dir)
    }
}

fn kind_priority(kind: &str) -> u8 {
    match kind {
        "class" => 4,
        "function" | "method" => 3,
        "module" => 2,
        _ => 1,
    }
}

fn push_symbol(
    name: &str,
    kind: &'static str,
    out: &mut Vec<Symbol>,
    seen: &mut HashMap<String, usize>,
) {
    if name.is_empty() || name == "_" {
        return;
    }
    if let Some(&idx) = seen.get(name) {
        if kind_priority(kind) > kind_priority(out[idx].kind) {
            out[idx].kind = kind;
        }
        return;
    }
    seen.insert(name.to_string(), out.len());
    out.push(Symbol {
        name: name.to_string(),
        kind,
    });
}

fn node_text<'a>(node: Node, source: &'a str) -> &'a str {
    node.utf8_text(source.as_bytes()).unwrap_or("")
}

fn is_top_level(node: Node) -> bool {
    let Some(parent) = node.parent() else {
        return false;
    };
    match parent.kind() {
        "module" => true,
        "decorated_definition" => parent.parent().is_some_and(|gp| gp.kind() == "module"),
        _ => false,
    }
}

fn collect_node(
    node: Node,
    source: &str,
    data: &mut FileData,
    seen_symbols: &mut HashMap<String, usize>,
    seen_exports: &mut HashMap<String, usize>,
) {
    let top_level = is_top_level(node);

    match node.kind() {
        "function_definition" => {
            if let Some(name_node) = node.child_by_field_name("name") {
                let name = node_text(name_node, source);
                push_symbol(name, "function", &mut data.symbols, seen_symbols);
                if top_level {
                    push_symbol(name, "function", &mut data.exports, seen_exports);
                }
            }
            if let Some(params) = node.child_by_field_name("parameters") {
                collect_parameters(params, source, data, seen_symbols);
            }
        }
        "class_definition" => {
            if let Some(name_node) = node.child_by_field_name("name") {
                let class_name = node_text(name_node, source);
                push_symbol(class_name, "class", &mut data.symbols, seen_symbols);
                if top_level {
                    push_symbol(class_name, "class", &mut data.exports, seen_exports);
                }
                let class_info = extract_class_info(node, source);
                data.classes.insert(class_name.to_string(), class_info);
            }
        }
        "assignment" => {
            if let Some(left) = node.child_by_field_name("left") {
                collect_target_identifiers(
                    left,
                    source,
                    &mut data.symbols,
                    seen_symbols,
                    if top_level {
                        Some((&mut data.exports, seen_exports))
                    } else {
                        None
                    },
                );

                if left.kind() == "identifier" {
                    let var_name = node_text(left, source);
                    if let Some(inferred) = infer_assignment_type(node, source) {
                        data.var_types.insert(var_name.to_string(), inferred);
                    }
                }
            }
        }
        "augmented_assignment" | "for_statement" => {
            if let Some(left) = node.child_by_field_name("left") {
                collect_target_identifiers(left, source, &mut data.symbols, seen_symbols, None);
            }
        }
        "as_pattern" => {
            if let Some(alias) = node.child_by_field_name("alias") {
                collect_target_identifiers(alias, source, &mut data.symbols, seen_symbols, None);
            }
        }
        "import_statement" => {
            collect_import_statement(node, source, data, seen_symbols);
        }
        "import_from_statement" => {
            collect_import_from_statement(node, source, data, seen_symbols);
        }
        _ => {}
    }

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_node(child, source, data, seen_symbols, seen_exports);
    }
}

fn extract_class_info(class_node: Node, source: &str) -> ClassInfo {
    let mut info = ClassInfo::default();
    let mut seen_members: HashMap<String, usize> = HashMap::new();

    if let Some(supers) = class_node.child_by_field_name("superclasses") {
        let mut cursor = supers.walk();
        for child in supers.named_children(&mut cursor) {
            if matches!(child.kind(), "identifier" | "attribute") {
                let base = node_text(child, source);
                if !base.is_empty() {
                    info.bases.push(base.to_string());
                }
            }
        }
    }

    if let Some(body) = class_node.child_by_field_name("body") {
        collect_class_members(body, source, &mut info.members, &mut seen_members);
    }

    info
}

fn collect_class_members(
    body: Node,
    source: &str,
    members: &mut Vec<Symbol>,
    seen: &mut HashMap<String, usize>,
) {
    let mut cursor = body.walk();
    for child in body.named_children(&mut cursor) {
        let target = if child.kind() == "decorated_definition" {
            child.child_by_field_name("definition").unwrap_or(child)
        } else {
            child
        };

        match target.kind() {
            "function_definition" => {
                if let Some(name_node) = target.child_by_field_name("name") {
                    push_symbol(node_text(name_node, source), "method", members, seen);
                }
                if let Some(fn_body) = target.child_by_field_name("body") {
                    collect_self_attributes(fn_body, source, members, seen);
                }
            }
            "assignment" => {
                if let Some(left) = target.child_by_field_name("left") {
                    if left.kind() == "identifier" {
                        push_symbol(node_text(left, source), "property", members, seen);
                    }
                }
            }
            _ => {}
        }
    }
}

fn collect_self_attributes(
    node: Node,
    source: &str,
    members: &mut Vec<Symbol>,
    seen: &mut HashMap<String, usize>,
) {
    if matches!(node.kind(), "class_definition" | "function_definition") {
        return;
    }

    if node.kind() == "assignment" {
        if let Some(left) = node.child_by_field_name("left") {
            if left.kind() == "attribute" {
                let is_self = left
                    .child_by_field_name("object")
                    .is_some_and(|obj| node_text(obj, source) == "self");
                if is_self {
                    if let Some(attr) = left.child_by_field_name("attribute") {
                        push_symbol(node_text(attr, source), "property", members, seen);
                    }
                }
            }
        }
    }

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_self_attributes(child, source, members, seen);
    }
}

fn infer_assignment_type(assign_node: Node, source: &str) -> Option<String> {
    if let Some(ty_node) = assign_node.child_by_field_name("type") {
        if let Some(ty) = extract_type_name(ty_node, source) {
            return Some(ty);
        }
    }

    let right = assign_node.child_by_field_name("right")?;
    match right.kind() {
        "call" => {
            let func = right.child_by_field_name("function")?;
            if matches!(func.kind(), "identifier" | "attribute") {
                let text = node_text(func, source);
                if !text.is_empty() {
                    return Some(text.to_string());
                }
            }
            None
        }
        "string" | "concatenated_string" => Some("str".to_string()),
        "list" | "list_comprehension" => Some("list".to_string()),
        "dictionary" | "dictionary_comprehension" => Some("dict".to_string()),
        "set" | "set_comprehension" => Some("set".to_string()),
        _ => None,
    }
}

fn extract_type_name(node: Node, source: &str) -> Option<String> {
    match node.kind() {
        "type" | "generic_type" => node
            .named_child(0)
            .and_then(|c| extract_type_name(c, source)),
        "identifier" | "attribute" => {
            let text = node_text(node, source);
            (!text.is_empty()).then(|| text.to_string())
        }
        _ => None,
    }
}

fn collect_parameters(
    node: Node,
    source: &str,
    data: &mut FileData,
    seen_symbols: &mut HashMap<String, usize>,
) {
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        match child.kind() {
            "identifier" => {
                push_symbol(
                    node_text(child, source),
                    "variable",
                    &mut data.symbols,
                    seen_symbols,
                );
            }
            "default_parameter" => {
                if let Some(name_node) = child.child_by_field_name("name") {
                    push_symbol(
                        node_text(name_node, source),
                        "variable",
                        &mut data.symbols,
                        seen_symbols,
                    );
                }
            }
            "typed_parameter" => {
                let mut p_cursor = child.walk();
                let mut param_name: Option<&str> = None;
                for sub in child.named_children(&mut p_cursor) {
                    if sub.kind() == "identifier" && param_name.is_none() {
                        let name = node_text(sub, source);
                        push_symbol(name, "variable", &mut data.symbols, seen_symbols);
                        param_name = Some(name);
                    } else if sub.kind() == "type" {
                        if let (Some(p), Some(ty)) = (param_name, extract_type_name(sub, source)) {
                            data.var_types.insert(p.to_string(), ty);
                        }
                    }
                }
            }
            "typed_default_parameter" => {
                if let Some(name_node) = child.child_by_field_name("name") {
                    let name = node_text(name_node, source);
                    push_symbol(name, "variable", &mut data.symbols, seen_symbols);
                    if let Some(ty_node) = child.child_by_field_name("type") {
                        if let Some(ty) = extract_type_name(ty_node, source) {
                            data.var_types.insert(name.to_string(), ty);
                        }
                    }
                }
            }
            "list_splat_pattern" | "dictionary_splat_pattern" => {
                collect_parameters(child, source, data, seen_symbols);
            }
            _ => {}
        }
    }
}

fn collect_target_identifiers(
    node: Node,
    source: &str,
    symbols: &mut Vec<Symbol>,
    seen_symbols: &mut HashMap<String, usize>,
    mut exports: Option<(&mut Vec<Symbol>, &mut HashMap<String, usize>)>,
) {
    match node.kind() {
        "identifier" => {
            let name = node_text(node, source);
            push_symbol(name, "variable", symbols, seen_symbols);
            if let Some((exp, seen_exp)) = exports {
                push_symbol(name, "variable", exp, seen_exp);
            }
        }
        "pattern_list"
        | "tuple_pattern"
        | "list_pattern"
        | "parenthesized_expression"
        | "list_splat_pattern"
        | "as_pattern_target" => {
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                let exp_ref = match exports {
                    Some((ref mut e, ref mut s)) => Some((&mut **e, &mut **s)),
                    None => None,
                };
                collect_target_identifiers(child, source, symbols, seen_symbols, exp_ref);
            }
        }
        _ => {}
    }
}

fn collect_import_statement(
    node: Node,
    source: &str,
    data: &mut FileData,
    seen_symbols: &mut HashMap<String, usize>,
) {
    let mut cursor = node.walk();
    for child in node.children_by_field_name("name", &mut cursor) {
        match child.kind() {
            "dotted_name" => {
                let full = node_text(child, source);
                let root = full.split('.').next().unwrap_or("");
                push_symbol(root, "module", &mut data.symbols, seen_symbols);
                if !root.is_empty() {
                    data.imports.insert(root.to_string(), root.to_string());
                }
            }
            "aliased_import" => {
                let full = child
                    .child_by_field_name("name")
                    .map(|n| node_text(n, source))
                    .unwrap_or("");
                if let Some(alias_node) = child.child_by_field_name("alias") {
                    let alias = node_text(alias_node, source);
                    push_symbol(alias, "module", &mut data.symbols, seen_symbols);
                    if !alias.is_empty() && !full.is_empty() {
                        data.imports.insert(alias.to_string(), full.to_string());
                    }
                }
            }
            _ => {}
        }
    }
}

fn collect_import_from_statement(
    node: Node,
    source: &str,
    data: &mut FileData,
    seen_symbols: &mut HashMap<String, usize>,
) {
    let mod_prefix = node
        .child_by_field_name("module_name")
        .map(|n| node_text(n, source).trim_start_matches('.'))
        .unwrap_or("");

    let mut cursor = node.walk();
    for child in node.children_by_field_name("name", &mut cursor) {
        match child.kind() {
            "dotted_name" => {
                let item = node_text(child, source);
                push_symbol(item, "module", &mut data.symbols, seen_symbols);
                if !item.is_empty() {
                    let target = if mod_prefix.is_empty() {
                        item.to_string()
                    } else {
                        format!("{mod_prefix}.{item}")
                    };
                    data.imports.insert(item.to_string(), target);
                }
            }
            "aliased_import" => {
                let item = child
                    .child_by_field_name("name")
                    .map(|n| node_text(n, source))
                    .unwrap_or("");
                if let Some(alias_node) = child.child_by_field_name("alias") {
                    let alias = node_text(alias_node, source);
                    push_symbol(alias, "module", &mut data.symbols, seen_symbols);
                    if !alias.is_empty() && !item.is_empty() {
                        let target = if mod_prefix.is_empty() {
                            item.to_string()
                        } else {
                            format!("{mod_prefix}.{item}")
                        };
                        data.imports.insert(alias.to_string(), target);
                    }
                }
            }
            _ => {}
        }
    }
}

fn char_pos_to_byte_offset(source: &str, target_line: usize, target_col: usize) -> usize {
    let mut current_line = 0;
    let mut line_start_byte = 0;

    if target_line > 0 {
        for (idx, ch) in source.char_indices() {
            if ch == '\n' {
                current_line += 1;
                if current_line == target_line {
                    line_start_byte = idx + 1;
                    break;
                }
            }
        }
        if current_line < target_line {
            return source.len();
        }
    }

    let rest = &source[line_start_byte..];
    let mut col_count = 0;
    for (idx, ch) in rest.char_indices() {
        if ch == '\n' || col_count == target_col {
            return line_start_byte + idx;
        }
        col_count += 1;
    }

    source.len()
}

fn extract_prefix(source: &str, byte_offset: usize) -> String {
    let before = &source[..byte_offset.min(source.len())];
    let start = before
        .char_indices()
        .rev()
        .take_while(|&(_, c)| c.is_ascii_alphanumeric() || c == '_')
        .last()
        .map(|(idx, _)| idx)
        .unwrap_or(before.len());
    before[start..].to_string()
}

fn extract_member_target(source: &str, byte_offset: usize, prefix_len: usize) -> Option<String> {
    let prefix_start = byte_offset.min(source.len()).saturating_sub(prefix_len);
    let before_prefix = &source[..prefix_start];
    if !before_prefix.ends_with('.') {
        return None;
    }

    let before_dot = &before_prefix[..before_prefix.len() - 1];
    let start = before_dot
        .char_indices()
        .rev()
        .take_while(|&(_, c)| c.is_ascii_alphanumeric() || c == '_' || c == '.')
        .last()
        .map(|(idx, _)| idx)
        .unwrap_or(before_dot.len());

    let target = &before_dot[start..];
    if target.is_empty()
        || target.starts_with('.')
        || target.ends_with('.')
        || target.starts_with(|c: char| c.is_ascii_digit())
    {
        return None;
    }
    Some(target.to_string())
}

fn find_enclosing_class(root: Node, probe_byte: usize, source: &str) -> Option<String> {
    let mut node = root.descendant_for_byte_range(probe_byte, probe_byte)?;
    loop {
        if node.kind() == "class_definition" {
            return node
                .child_by_field_name("name")
                .map(|n| node_text(n, source).to_string());
        }
        node = node.parent()?;
    }
}

fn is_inside_import_statement(root: Node, probe_byte: usize) -> bool {
    let Some(mut node) = root.descendant_for_byte_range(probe_byte, probe_byte) else {
        return false;
    };
    loop {
        if matches!(
            node.kind(),
            "import_statement" | "import_from_statement"
        ) {
            return true;
        }
        match node.parent() {
            Some(p) => node = p,
            None => return false,
        }
    }
}

fn is_inside_comment_or_string(root: Node, probe_byte: usize) -> bool {
    let Some(mut node) = root.descendant_for_byte_range(probe_byte, probe_byte) else {
        return false;
    };

    loop {
        match node.kind() {
            "interpolation" => return false,
            "comment" | "string" | "string_content" | "string_start" | "string_end" => {
                return true;
            }
            _ => {}
        }
        match node.parent() {
            Some(p) => node = p,
            None => return false,
        }
    }
}

// =========================================================
// Python Stdlib / Virtualenv Background Introspector
// =========================================================

const INTROSPECT_SCRIPT: &str = r#"
import importlib, inspect, sys
try:
    m = importlib.import_module(sys.argv[1])
    for name in dir(m):
        if name.startswith('_'):
            continue
        try:
            obj = getattr(m, name)
            if inspect.ismodule(obj):
                kind = 'module'
            elif inspect.isclass(obj):
                kind = 'class'
            elif callable(obj):
                kind = 'function'
            else:
                kind = 'property'
        except Exception:
            kind = 'property'
        print(f"{name}\t{kind}")
except Exception:
    pass
"#;

struct ModuleIntrospector {
    tx: Sender<(String, PathBuf)>,
    scheduled: HashSet<String>,
    cache: Arc<Mutex<HashMap<String, Vec<Symbol>>>>,
}

impl ModuleIntrospector {
    fn new() -> Self {
        let (tx, rx) = mpsc::channel::<(String, PathBuf)>();
        let cache = Arc::new(Mutex::new(HashMap::<String, Vec<Symbol>>::new()));
        let worker_cache = Arc::clone(&cache);

        thread::spawn(move || {
            while let Ok((mod_name, project_dir)) = rx.recv() {
                if let Ok(guard) = worker_cache.lock() {
                    if guard.contains_key(&mod_name) {
                        continue;
                    }
                }
                if is_local_module(&mod_name, &project_dir) {
                    continue;
                }
                let symbols = run_python_introspect(&mod_name, &project_dir);
                if let Ok(mut guard) = worker_cache.lock() {
                    guard.insert(mod_name, symbols);
                }
            }
        });

        Self {
            tx,
            scheduled: HashSet::new(),
            cache,
        }
    }

    fn schedule_imports(&mut self, imports: &HashMap<String, String>, project_dir: PathBuf) {
        for mod_name in imports.values() {
            if is_valid_module_name(mod_name) && self.scheduled.insert(mod_name.clone()) {
                let _ = self.tx.send((mod_name.clone(), project_dir.clone()));
            }
        }
    }

    fn get_or_fetch(&mut self, mod_name: &str, project_dir: &Path) -> Vec<Symbol> {
        if !is_valid_module_name(mod_name) {
            return Vec::new();
        }
        if let Ok(guard) = self.cache.lock() {
            if let Some(cached) = guard.get(mod_name) {
                return cached.clone();
            }
        }
        if is_local_module(mod_name, project_dir) {
            return Vec::new();
        }
        // Queue in background so completion never blocks on Python startup/import.
        if self.scheduled.insert(mod_name.to_string()) {
            let _ = self
                .tx
                .send((mod_name.to_string(), project_dir.to_path_buf()));
        }
        Vec::new()
    }
}

fn is_valid_module_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('.')
        && !name.ends_with('.')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.')
}

fn is_local_module(mod_name: &str, project_dir: &Path) -> bool {
    let rel = mod_name.replace('.', "/");
    project_dir.join(format!("{rel}.py")).is_file()
        || project_dir.join(format!("{rel}/__init__.py")).is_file()
}

fn find_python_bin(project_dir: &Path) -> PathBuf {
    let candidates = [
        project_dir.join(".venv/bin/python"),
        project_dir.join("venv/bin/python"),
        project_dir.join(".venv/bin/python3"),
        project_dir.join("venv/bin/python3"),
    ];
    for c in &candidates {
        if c.is_file() {
            return c.clone();
        }
    }
    if let Some(parent) = project_dir.parent() {
        let parent_candidates = [
            parent.join(".venv/bin/python"),
            parent.join("venv/bin/python"),
        ];
        for c in &parent_candidates {
            if c.is_file() {
                return c.clone();
            }
        }
    }
    PathBuf::from("python3")
}

const INTROSPECT_TIMEOUT: Duration = Duration::from_secs(3);

fn run_python_introspect(mod_name: &str, project_dir: &Path) -> Vec<Symbol> {
    let py = find_python_bin(project_dir);
    let Ok(mut child) = Command::new(py)
        .arg("-c")
        .arg(INTROSPECT_SCRIPT)
        .arg(mod_name)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return Vec::new();
    };

    let reader = child.stdout.take().map(|mut out| {
        thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = out.read_to_end(&mut buf);
            buf
        })
    });

    let deadline = Instant::now() + INTROSPECT_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
                thread::sleep(Duration::from_millis(20));
            }
            Err(_) => break None,
        }
    };

    let Some(status) = status else {
        if let Some(handle) = reader {
            let _ = handle.join();
        }
        return Vec::new();
    };

    let stdout_bytes = reader
        .and_then(|handle| handle.join().ok())
        .unwrap_or_default();
    if !status.success() {
        return Vec::new();
    }

    let stdout = String::from_utf8_lossy(&stdout_bytes);
    let mut symbols = Vec::new();
    for line in stdout.lines() {
        let Some((name, kind_raw)) = line.split_once('\t') else {
            continue;
        };
        let kind = match kind_raw {
            "module" => "module",
            "class" => "class",
            "function" => "function",
            _ => "property",
        };
        symbols.push(Symbol {
            name: name.to_string(),
            kind,
        });
    }
    symbols
}