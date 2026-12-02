use std::collections::HashSet;
use std::path::Path;

use anyhow::{Context, anyhow};
use typst_package_check::github::git::PackagesRepo;
use walkdir::{DirEntry, WalkDir};

pub fn packages() -> anyhow::Result<()> {
    let package_paths = std::fs::read_dir("tests/ref")
        .context("reading references")?
        .flatten()
        .filter_map(|e| {
            let relative = e.path().file_stem()?.to_str()?.replace('+', "/");
            Some(Path::new("packages").join(relative))
        })
        .collect::<Vec<_>>();

    // Sparse checkout
    eprintln!("\x1b[32msparse checkout\x1b[0m");
    let repo = PackagesRepo::create_or_open("tests/packages".into())
        .map_err(|err| anyhow!("{}", err.message))?;
    repo.sparse_checkout(&package_paths)
        .map_err(|err| anyhow!("{}", err.message))?;

    eprintln!("\x1b[32msync local packages\x1b[0m");
    // Sync local packages.
    let src_dir = Path::new("tests/local");
    let dest_dir = Path::new("tests/packages/packages/local");
    let src = collect_files(src_dir);

    let expected = src
        .iter()
        .map(|entry| {
            let is_dir = entry.file_type().is_dir();
            (is_dir, entry.path().strip_prefix(src_dir).unwrap())
        })
        .collect::<HashSet<_>>();

    // Remove unexpected local package files.
    let dest = collect_files(dest_dir);
    for entry in dest.iter().rev() {
        let is_dir = entry.file_type().is_dir();
        let package_path = entry.path().strip_prefix(dest_dir).unwrap();

        if !expected.contains(&(is_dir, package_path)) {
            if is_dir {
                std::fs::remove_dir(entry.path()).context("deleting directory")?;
            } else {
                std::fs::remove_file(entry.path()).context("deleting file")?;
            }
        }
    }

    // Copy local package files
    for entry in src.iter() {
        let is_dir = entry.file_type().is_dir();
        let package_path = entry.path().strip_prefix(src_dir).unwrap();
        let dest_path = dest_dir.join(package_path);

        if is_dir {
            std::fs::create_dir_all(dest_path).context("creating directory")?;
        } else {
            std::fs::copy(entry.path(), dest_path).context("copying file")?;
        }
    }

    Ok(())
}

fn collect_files(dir: &Path) -> Vec<DirEntry> {
    WalkDir::new(dir)
        .sort_by_file_name()
        .into_iter()
        .flatten()
        .collect()
}
