//! Clean-room data-driven architecture audit (`zero_glue_architecture_audit`).
//!
//! Enforces strict separation between the generic engine and game content:
//! - Runtime source files must never hardcode copyrighted game titles, studio
//!   trademarks, disc serials, or specific vehicle/course asset glue.
//! - `SimCatalog::empty()` must contain zero cars and zero courses; all catalog
//!   entries are populated exclusively from user-supplied `--iso` / `--data`.

use std::fs;
use std::path::{Path, PathBuf};

use opengt4_sim::SimCatalog;

const FORBIDDEN_RUNTIME_LITERALS: &[&str] = &[
    "Gran Turismo",
    "gran_turismo",
    "Polyphony Digital",
    "PlayStation",
    "SCAJ_300",
    "SCUS_973",
    "SCES_517",
    "SCPS_170",
    "GT4_JP2560",
    "alfa0007",
    "tsukuba",
    "nurburgring",
];

const RUNTIME_DIRS: &[&str] = &[
    "crates/opengt4-formats/src",
    "crates/opengt4-sim/src",
    "crates/opengt4-pack/src",
    "crates/opengt4-gfx/src",
    "crates/opengt4-app/src",
];

fn audit_dir(root: &Path, dir: &Path, violations: &mut Vec<String>) {
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    for entry in rd.flatten() {
        let path = entry.path();
        if path.is_dir() {
            audit_dir(root, &path, violations);
        } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
            let src = fs::read_to_string(&path)
                .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
            let rel = path.strip_prefix(root).unwrap_or(&path);
            for (idx, line) in src.lines().enumerate() {
                for &lit in FORBIDDEN_RUNTIME_LITERALS {
                    if line.contains(lit) {
                        violations.push(format!(
                            "{}:{}: forbidden runtime content literal `{}`",
                            rel.display(),
                            idx + 1,
                            lit
                        ));
                    }
                }
            }
        }
    }
}

#[test]
fn zero_glue_architecture_audit() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let repo_root = manifest_dir
        .parent()
        .and_then(Path::parent)
        .expect("workspace root two levels above crates/opengt4-app");

    let mut violations = Vec::new();
    for rel in RUNTIME_DIRS {
        audit_dir(repo_root, &repo_root.join(rel), &mut violations);
    }

    assert!(
        violations.is_empty(),
        "Zero-glue architecture audit failed!\n{}",
        violations.join("\n")
    );

    let catalog = SimCatalog::empty();
    assert!(catalog.cars.is_empty(), "empty catalog must have 0 cars");
    assert!(
        catalog.courses.is_empty(),
        "empty catalog must have 0 courses"
    );
}
