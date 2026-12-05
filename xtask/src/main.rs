//! Repository automation, run as `cargo xtask <command>`.

mod policy;

use std::path::{Path, PathBuf};
use std::process::ExitCode;

const USAGE: &str = "usage: cargo xtask policy [ROOT]";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["policy"] => run_policy(&repo_root()),
        ["policy", root] => run_policy(Path::new(root)),
        _ => {
            eprintln!("{USAGE}");
            ExitCode::from(2)
        }
    }
}

/// The workspace root: the parent of this crate's manifest directory.
fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("xtask lives one level below the workspace root")
        .to_path_buf()
}

fn run_policy(root: &Path) -> ExitCode {
    let violations = policy::check(root);
    if violations.is_empty() {
        println!("policy: no violations in {}", root.display());
        return ExitCode::SUCCESS;
    }
    for violation in &violations {
        eprintln!("{violation}");
    }
    eprintln!(
        "policy: {} violation(s) in {}",
        violations.len(),
        root.display()
    );
    ExitCode::FAILURE
}
