//! `update --install` also refreshes `<install>/guilds` from the same release
//! archive, whose SHA-256 the caller has already checked (CAMINO 6.5: without
//! this the pinned versions stay the old ones).
//!
//! Same result as reinstalling: release files overwrite, files the operator
//! added stay. The tree is built aside and swapped in, and the previous one is
//! kept (nothing is deleted).

use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, bail};

const MAX_GUILDS_BYTES: u64 = 256 * 1024 * 1024;

#[derive(Debug)]
pub enum Refresh {
    /// The archive carries no `guilds/`: nothing was touched.
    NotShipped,
    Updated { previous: Option<PathBuf> },
}

/// Path inside `guilds/` for an archive entry, or `None` when the entry is not
/// part of the guilds. Anything that could land elsewhere is an error.
fn guild_path(entry: &Path) -> Result<Option<PathBuf>> {
    let mut parts = entry.components().skip_while(|c| *c == Component::CurDir);
    if parts.next() != Some(Component::Normal("guilds".as_ref())) {
        return Ok(None);
    }
    let mut relative = PathBuf::new();
    for part in parts {
        let safe = match part {
            Component::Normal(name) => name.to_str().filter(|name| {
                !name.ends_with('.')
                    && name.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
            }),
            _ => None,
        };
        let Some(name) = safe else {
            bail!("unsafe guild entry in the release archive: {}", entry.display());
        };
        relative.push(name);
    }
    Ok((!relative.as_os_str().is_empty()).then_some(relative))
}

/// Write the archive's guild files into `into`; returns how many.
fn extract(archive: &[u8], into: &Path) -> Result<usize> {
    let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(archive));
    let (mut files, mut bytes) = (0usize, 0u64);
    for entry in tar.entries().context("Could not read release archive")? {
        let mut entry = entry.context("Could not read archive entry")?;
        let Some(relative) = guild_path(&entry.path().context("Could not read entry path")?)? else {
            continue;
        };
        let kind = entry.header().entry_type();
        if kind.is_dir() {
            continue;
        }
        if !kind.is_file() {
            bail!("guild entry {} is not a regular file ({kind:?})", relative.display());
        }
        bytes = bytes.saturating_add(entry.header().size()?);
        if bytes > MAX_GUILDS_BYTES {
            bail!("guilds expand beyond the {} MiB limit", MAX_GUILDS_BYTES / 1024 / 1024);
        }
        let target = into.join(&relative);
        std::fs::create_dir_all(target.parent().unwrap_or(into))?;
        let mut file = std::fs::File::create(&target)
            .with_context(|| format!("Could not write {}", relative.display()))?;
        std::io::copy(&mut entry, &mut file)?;
        files += 1;
    }
    Ok(files)
}

/// Copy the current tree, skipping bytecode caches. Links are refused rather
/// than silently turned into something else.
fn copy_tree(from: &Path, to: &Path) -> Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let target = to.join(entry.file_name());
        if kind.is_symlink() {
            bail!("{} is a link; refresh the guilds with the installer", entry.path().display());
        } else if kind.is_dir() {
            if entry.file_name() != "__pycache__" {
                copy_tree(&entry.path(), &target)?;
            }
        } else {
            std::fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

/// First free `guilds.previous-<version>` name: earlier copies are never overwritten.
fn previous_dir(bin_dir: &Path, version: &str) -> PathBuf {
    let base = bin_dir.join(format!("guilds.previous-{version}"));
    let mut candidate = base.clone();
    let mut n = 1;
    while candidate.exists() {
        n += 1;
        candidate = bin_dir.join(format!("guilds.previous-{version}.{n}"));
    }
    candidate
}

pub fn refresh(archive: &[u8], bin_dir: &Path, old_version: &str) -> Result<Refresh> {
    let current = bin_dir.join("guilds");
    let stage = bin_dir.join(format!(".tylluan-guilds-{}.stage", std::process::id()));
    if stage.exists() {
        std::fs::remove_dir_all(&stage).context("Could not clear a stale guild staging dir")?;
    }
    let result = swap_in(archive, &current, &stage, bin_dir, old_version);
    let _ = std::fs::remove_dir_all(&stage);
    result
}

fn swap_in(archive: &[u8], current: &Path, stage: &Path, bin_dir: &Path, old: &str) -> Result<Refresh> {
    let next = stage.join("guilds");
    if current.is_dir() {
        copy_tree(current, &next)?;
    }
    if extract(archive, &next)? == 0 {
        return Ok(Refresh::NotShipped);
    }
    if !current.exists() {
        std::fs::rename(&next, current).context("Could not install the guilds")?;
        return Ok(Refresh::Updated { previous: None });
    }
    let previous = previous_dir(bin_dir, old);
    std::fs::rename(current, &previous)
        .context("Could not set the current guilds aside (is a kernel still running?)")?;
    if let Err(error) = std::fs::rename(&next, current) {
        let _ = std::fs::rename(&previous, current);
        return Err(error).context("Could not install the new guilds; the previous ones are back");
    }
    Ok(Refresh::Updated { previous: Some(previous) })
}

#[cfg(test)]
mod tests;
