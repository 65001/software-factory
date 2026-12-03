use anyhow::{Context, Result, bail};
use std::path::Path;
use tokio::process::Command;

/// Deterministic shell script executed inside a `--network none` container before bundling.
/// Verifies:
/// 1. `base_sha` is an ancestor of `HEAD`
/// 2. Working tree has no uncommitted or untracked files
/// 3. `HEAD` is at least 1 commit ahead of `base_sha`
/// 4. Rendered instruction files were not modified or committed
///
/// Then exports `/out/task.bundle`.
pub fn pre_bundle_and_export_script(base_sha: &str, excluded_instruction_files: &[&str]) -> String {
    let mut check_excluded = String::new();
    for f in excluded_instruction_files {
        check_excluded.push_str(&format!(
            "if git diff --name-only {base_sha}..HEAD | grep -qx '{f}'; then echo 'ERROR: rendered instruction file {f} was committed' >&2; exit 24; fi\n"
        ));
    }
    format!(
        r#"set -eu
git merge-base --is-ancestor "{base_sha}" HEAD || {{ echo "ERROR: base commit {base_sha} is not an ancestor of HEAD" >&2; exit 21; }}
if [ -n "$(git status --porcelain)" ]; then echo "ERROR: working tree has uncommitted or untracked files" >&2; exit 22; fi
if [ "$(git rev-list --count "{base_sha}..HEAD")" -lt 1 ]; then echo "ERROR: HEAD has zero commits ahead of {base_sha}" >&2; exit 23; fi
{check_excluded}git bundle create /out/task.bundle "{base_sha}..HEAD"
"#
    )
}

/// Safely imports a `.bundle` file into the host's bare repository with all hooks,
/// fsmonitor, sshCommand, and submodule recursion disabled.
pub async fn import_bundle_into_bare_repo(
    bare_repo: &Path,
    bundle_path: &Path,
    target_ref: &str,
) -> Result<()> {
    let output = Command::new("git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .arg("--git-dir")
        .arg(bare_repo)
        .arg("-c")
        .arg("core.hooksPath=/dev/null")
        .arg("-c")
        .arg("core.fsmonitor=false")
        .arg("-c")
        .arg("core.sshCommand=false")
        .arg("-c")
        .arg("submodule.recurse=false")
        .arg("fetch")
        .arg(bundle_path)
        .arg(format!("HEAD:{target_ref}"))
        .output()
        .await
        .with_context(|| {
            format!(
                "failed to import bundle into bare repo {}",
                bare_repo.display()
            )
        })?;

    if !output.status.success() {
        bail!(
            "git fetch from bundle failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    Ok(())
}

/// Ensures a bare host repository exists at `bare_repo`.
pub async fn init_bare_repo(bare_repo: &Path) -> Result<()> {
    if bare_repo.join("HEAD").exists() {
        return Ok(());
    }
    std::fs::create_dir_all(bare_repo)?;
    let output = Command::new("git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .arg("init")
        .arg("--bare")
        .arg(bare_repo)
        .output()
        .await
        .context("failed to run git init --bare")?;
    if !output.status.success() {
        bail!(
            "git init --bare failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    Ok(())
}
