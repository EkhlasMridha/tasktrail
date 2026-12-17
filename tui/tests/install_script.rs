//! Runs `scripts/test-install.sh`, the scratch-repo test of install.sh's versioning
//! (plan 29.1). Unix only: `scripts/test-install.ps1` covers install.ps1 on Windows.

#[cfg(unix)]
#[test]
fn the_install_script_versions_as_planned() {
    use std::process::Command;
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let have = |p: &str| Command::new(p).arg("--version").output().is_ok();
    if !have("bash") || !have("git") {
        eprintln!("skipped: bash and git are needed");
        return;
    }
    let out = Command::new("bash")
        .arg(root.join("scripts/test-install.sh"))
        .env_remove("CARGO_TARGET_DIR")
        .output()
        .expect("run scripts/test-install.sh");
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{text}\n{}", String::from_utf8_lossy(&out.stderr));
}
