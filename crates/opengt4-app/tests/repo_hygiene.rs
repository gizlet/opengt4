//! Repository IP & asset hygiene test: fails if any copyrighted game file,
//! PS2 executable/serial, packed artifact, or local capture appears in the tree.

use std::fs;
use std::path::{Path, PathBuf};

const FORBIDDEN_EXTENSIONS: &[&str] = &[
    "iso", "bin", "cue", "chd", "vol", "gt4", "img", "irx", "elf", "cnf", "car", "crs", "pat",
    "dbt", "idi", "sdb", "rt2", "ads", "adm", "ins", "pss", "ipu", "ad", "adc", "og4idx",
    "og4tex", "og4msh", "ppm", "png", "bmp", "jpg", "jpeg", "tga",
];

const FORBIDDEN_DIRS: &[&str] = &["data", "packeddata", "assets_local", ".opengt4"];

const FORBIDDEN_SERIAL_PREFIXES: &[&str] = &[
    "SCAJ_", "SCUS_", "SCES_", "SCPS_", "SLUS_", "SLES_", "SLPS_", "SLPM_", "SCKA_",
];

const MAX_REPO_FILE_BYTES: u64 = 2 * 1024 * 1024;

fn scan_dir(root: &Path, dir: &Path, violations: &mut Vec<String>) {
    let entries = match fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(e) => panic!("failed to read directory {}: {e}", dir.display()),
    };

    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let name_str = name.to_string_lossy();

        if name_str == ".git" || name_str == "target" {
            continue;
        }

        if path.is_dir() {
            let lower = name_str.to_ascii_lowercase();
            if FORBIDDEN_DIRS.contains(&lower.as_str()) {
                let rel = path.strip_prefix(root).unwrap_or(&path);
                violations.push(format!("forbidden directory: {}", rel.display()));
            }
            scan_dir(root, &path, violations);
        } else if path.is_file() {
            let upper = name_str.to_ascii_uppercase();
            for &prefix in FORBIDDEN_SERIAL_PREFIXES {
                if upper.starts_with(prefix) {
                    let rel = path.strip_prefix(root).unwrap_or(&path);
                    violations.push(format!("forbidden disc serial file: {}", rel.display()));
                }
            }
            if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
                let lower = ext.to_ascii_lowercase();
                if FORBIDDEN_EXTENSIONS.contains(&lower.as_str()) {
                    let rel = path.strip_prefix(root).unwrap_or(&path);
                    violations.push(format!(
                        "forbidden asset extension '.{lower}': {}",
                        rel.display()
                    ));
                }
            }
            if let Ok(meta) = fs::metadata(&path) {
                if meta.len() > MAX_REPO_FILE_BYTES {
                    let rel = path.strip_prefix(root).unwrap_or(&path);
                    violations.push(format!(
                        "oversized file ({} bytes > {}): {}",
                        meta.len(),
                        MAX_REPO_FILE_BYTES,
                        rel.display()
                    ));
                }
            }
        }
    }
}

#[test]
fn repo_contains_no_copyrighted_game_assets() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let repo_root = manifest_dir
        .parent()
        .and_then(Path::parent)
        .expect("workspace root two levels above crates/opengt4-app");

    assert!(
        repo_root.join("Cargo.toml").is_file(),
        "expected workspace Cargo.toml at {}",
        repo_root.display()
    );

    let mut violations = Vec::new();
    scan_dir(repo_root, repo_root, &mut violations);

    assert!(
        violations.is_empty(),
        "Repository IP hygiene check failed! Forbidden files found:\n{}",
        violations.join("\n")
    );
}
