mod engine;
mod index;
mod languages;
mod protocol;
mod scanner;

use std::io::{self, BufRead, Write};

use engine::Engine;
use protocol::{CompleteResponse, Request};

fn main() {
    let stdin = io::stdin();
    let mut stdout = io::stdout().lock();
    let mut engine = Engine::new();

    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        let Ok(req) = serde_json::from_str::<Request>(trimmed) else {
            continue;
        };

        match req {
            Request::Update { file, content, .. } => {
                engine.update(&file, content);
            }
            Request::Complete {
                id,
                file,
                line,
                col,
            } => {
                let items = engine.complete(&file, line, col);
                let resp = CompleteResponse { id, items };
                if let Ok(json) = serde_json::to_string(&resp) {
                    let _ = writeln!(stdout, "{json}");
                    let _ = stdout.flush();
                }
            }
            Request::Shutdown { .. } => break,
        }
    }
}
