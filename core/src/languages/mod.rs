pub mod python;

use std::collections::HashMap;
use std::path::Path;

use crate::index::{FileData, Symbol};
use python::PythonModule;

pub struct CompletionContext {
    pub prefix: String,
    pub member_of: Option<String>,
    pub enclosing_class: Option<String>,
    pub in_comment_or_string: bool,
    pub suppress_callable_kind: bool,
}

pub trait LanguageModule: Send {
    fn extensions(&self) -> &'static [&'static str];
    fn extract_file_data(&mut self, source: &str) -> FileData;
    fn analyze_context(&mut self, source: &str, line: usize, col: usize) -> CompletionContext;
    fn builtins(&self) -> &[Symbol];

    fn builtin_type_members(&self, _type_name: &str) -> &[Symbol] {
        &[]
    }

    fn self_keyword(&self) -> Option<&'static str> {
        None
    }

    fn module_file_candidates(&self, _module_name: &str) -> Vec<String> {
        Vec::new()
    }

    fn is_low_priority_member(&self, _name: &str) -> bool {
        false
    }

    fn on_file_indexed(&mut self, _data: &FileData, _project_dir: &Path) {}

    fn resolve_external_module(&mut self, _mod_name: &str, _project_dir: &Path) -> Vec<Symbol> {
        Vec::new()
    }
}

pub struct LanguageRegistry {
    modules: Vec<Box<dyn LanguageModule>>,
    ext_map: HashMap<String, usize>,
}

impl LanguageRegistry {
    pub fn new() -> Self {
        let mut registry = Self {
            modules: Vec::new(),
            ext_map: HashMap::new(),
        };
        registry.register(Box::new(PythonModule::new()));
        registry
    }

    pub fn register(&mut self, module: Box<dyn LanguageModule>) {
        let idx = self.modules.len();
        for &ext in module.extensions() {
            self.ext_map.insert(ext.to_ascii_lowercase(), idx);
        }
        self.modules.push(module);
    }

    pub fn get_for_file(&mut self, file: &str) -> Option<&mut dyn LanguageModule> {
        let ext = Path::new(file)
            .extension()?
            .to_str()?
            .to_ascii_lowercase();
        let &idx = self.ext_map.get(&ext)?;
        Some(self.modules[idx].as_mut())
    }
}