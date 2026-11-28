use serde::{Deserialize, Serialize};

#[derive(Deserialize)]
#[serde(tag = "cmd", rename_all = "lowercase")]
pub enum Request {
    Update {
        #[allow(dead_code)]
        id: u64,
        file: String,
        content: String,
    },
    Complete {
        id: u64,
        file: String,
        line: usize,
        col: usize,
    },
    Shutdown {
        #[allow(dead_code)]
        id: u64,
    },
}

#[derive(Serialize)]
pub struct CompletionItem {
    pub label: String,
    pub kind: &'static str,
}

#[derive(Serialize)]
pub struct CompleteResponse {
    pub id: u64,
    pub items: Vec<CompletionItem>,
}
