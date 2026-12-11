//! Ratatui and crossterm stay inside the TUI crate, so a GPUI front end can reuse every
//! other crate (PLAN.md, section 3).

#[test]
fn only_the_tui_depends_on_ratatui_or_crossterm() {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    for package in [
        "tasktrail-core",
        "tasktrail-proto",
        "tasktrail-client",
        "tasktrail-daemon",
        "tasktrail-agents",
        "tasktrail-resolver",
        "tasktrail-setup",
        "tasktrail-vivaos",
    ] {
        let out = std::process::Command::new(&cargo)
            .args(["tree", "--offline", "-e", "normal", "-p", package])
            .current_dir(root)
            .output()
            .expect("running cargo tree");
        assert!(out.status.success(), "cargo tree failed: {}", String::from_utf8_lossy(&out.stderr));
        let tree = String::from_utf8_lossy(&out.stdout);
        for ui in ["ratatui", "crossterm"] {
            assert!(!tree.contains(ui), "{package} depends on {ui}:\n{tree}");
        }
    }
}
