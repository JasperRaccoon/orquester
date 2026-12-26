//! Port of apps/daemon/src/knowledge/install/overlay.ts
//!
//! Orquester's myKG prompt overlay (spec "Prompt overlay"). myKG reads its prompts from `<site-packages>/mykg/prompts/<step>/<name>.txt` at import
//! (`mykg/prompts.py`) and nothing in its config replaces them; its Pass 2 prompt is written for WWII aircraft documents.
//! `assets/knowledge/mykg-prompts/<line>/` mirrors the package's paths with versions for saved posts, threads, articles and notes. They keep myKG's
//! output contract (JSON shapes, field names, and the "## SOURCE TEXT" / "## SCHEMA:" headers that end the system prompts: myKG sends the source
//! text or schema as the separate user message, and may append its own blocks, such as a schema lock, to the system prompt after the header) and
//! change only the domain guidance and examples.
//!
//! Overlaid for 0.4: pass1/system, pass2/system, normalize/system and the four schema_merge prompts. Not overlaid (no domain wording): feedback/*
//! (generic repair prompts) and orphan/* (the orphan pass is off).
//!
//! The installer copies the overlay over the package's files inside the plugin's private venv only, after checking every target exists: a myKG that
//! renamed or moved a prompt fails the install instead of running with a mismatched one.
//!
//! `root` is [`MYKG_PROMPTS_ROOT`] when `None`.
use rt::fs;
use rt::{Error, Result, crypto, path, str16};
use std::sync::LazyLock;

/// The shipped `knowledge/mykg-prompts/`.
pub static MYKG_PROMPTS_ROOT: LazyLock<String> = LazyLock::new(|| rt::assets::path("knowledge/mykg-prompts/"));

/// The overlay dir of a minor line ("0.4").
pub fn overlay_dir(line: &str, root: Option<&str>) -> String {
    path::join(&[root.unwrap_or(&MYKG_PROMPTS_ROOT), line])
}

/// Every overlay file of `line`, as package-relative POSIX paths ("pass2/system.txt"), sorted.
pub async fn overlay_files(line: &str, root: Option<&str>) -> Result<Vec<String>> {
    let base = overlay_dir(line, root);
    let mut out = vec![];
    let mut dirs = vec![base.clone()];
    while let Some(dir) = dirs.pop() {
        for entry in fs::readdir_types(&dir).await? {
            let file = path::join(&[&dir, &entry.name]);
            if entry.is_directory() {
                dirs.push(file);
            } else if entry.is_file() && entry.name.ends_with(".txt") {
                out.push(path::relative(&base, &file));
            }
        }
    }
    out.sort_by(|a, b| str16::compare(a, b));
    Ok(out)
}

/// One sha256 over the overlay's paths and bytes: what an installed runtime records, to notice a changed overlay.
pub async fn overlay_digest(line: &str, root: Option<&str>) -> Result<String> {
    let mut hash = crypto::sha256();
    for file in overlay_files(line, root).await? {
        hash.push(format!("{file}\0"));
        hash.push(fs::read_file(&path::join(&[&overlay_dir(line, root), &file])).await?);
        hash.push("\0");
    }
    Ok(hash.digest_hex())
}

/// Copy the overlay of `line` over `<prompts_dir>/<file>`. Every target must already exist as a file (fails naming the first missing one, before
/// anything is copied). Returns the files overlaid.
pub async fn apply_overlay(line: &str, prompts_dir: &str, root: Option<&str>) -> Result<Vec<String>> {
    let files = overlay_files(line, root).await?;
    if files.is_empty() {
        return Err(Error::new(format!("no prompt overlay for myKG {line}")));
    }
    for file in &files {
        if !fs::stat(&path::join(&[prompts_dir, file])).await.is_ok_and(|info| info.is_file()) {
            return Err(Error::new(format!("the installed myKG has no prompts/{file} to overlay")));
        }
    }
    for file in &files {
        fs::copy_file(&path::join(&[&overlay_dir(line, root), file]), &path::join(&[prompts_dir, file]), 0).await?;
    }
    Ok(files)
}

/// Whether every overlay file of `line` is in `prompts_dir` with the overlay's bytes.
pub async fn overlay_applied(line: &str, prompts_dir: &str, root: Option<&str>) -> Result<bool> {
    for file in overlay_files(line, root).await? {
        let want = fs::read_file(&path::join(&[&overlay_dir(line, root), &file])).await?;
        if fs::read_file(&path::join(&[prompts_dir, &file])).await.ok() != Some(want) {
            return Ok(false);
        }
    }
    Ok(true)
}

#[cfg(test)]
#[path = "overlay_test.rs"]
mod overlay_test;
