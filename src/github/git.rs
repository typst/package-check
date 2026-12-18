//! Wrapper around the `git` command line.

use std::ffi::OsStr;
use std::fmt::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use tracing::debug;

use crate::check::codes::Code;
use crate::check::diagnostics::Diagnostic;
use crate::check::{Result, TryExt};

/// The local `typst/packages` repository.
pub struct PackagesRepo {
    dir: PathBuf,
}

impl PackagesRepo {
    pub fn open(dir: PathBuf) -> Self {
        PackagesRepo { dir }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn create_or_open(dir: PathBuf) -> Result<Self> {
        if !dir.exists() {
            std::fs::create_dir_all(&dir).map_err(|err| {
                Diagnostic::error(Code::Io)
                    .with_message(format!("failed to create packages repository dir ({err})"))
            })?;
        }

        let repo = PackagesRepo::open(dir);

        if !repo.dir.join(".git").exists() {
            git(&repo, "init").run_traced()?.expect_success()?;
        }

        Ok(repo)
    }

    pub fn sparse_checkout(
        &self,
        paths: impl IntoIterator<Item = impl AsRef<OsStr>>,
    ) -> Result<()> {
        git(self, "sparse-checkout")
            .arg("set")
            .args(paths)
            .run_traced()?
            .expect_success()?;
        git(self, "remote")
            .args(["add", "upstream", "https://github.com/typst/packages"])
            .run_traced()?;
        git(self, "config")
            .args(["remote.upstream.partialclonefilter", "tree:0"])
            .run_traced()?
            .expect_success()?;
        git(self, "fetch")
            .args(["upstream", "main"])
            .run_traced()?
            .expect_success()?;
        git(self, "checkout")
            .args(["--force", "-B", "main", "FETCH_HEAD"])
            .run_traced()?
            .expect_success()?;

        Ok(())
    }

    pub fn files_touched_by(&self, sha: impl AsRef<str>) -> Result<Vec<PathBuf>> {
        debug!("Listing files touched by {}", sha.as_ref());

        let output = git(self, "diff-tree")
            .args([
                "--no-commit-id",
                "--name-only",
                "-r",
                "--merge-base",
                std::env::var("GITHUB_BASE_REF")
                    .as_deref()
                    .unwrap_or("main"),
                sha.as_ref(),
                "--",
            ])
            .run_traced()?;

        let output = String::from_utf8(output.stdout)
            .error(Code::GitUtf8, "Invalid UTF-8 output from Git")?;

        Ok(parse_diff_tree_paths(&output))
    }

    /// `file` should be a path relative to the repository root.
    pub fn commit_for_file(&self, file: &Path) -> Result<String> {
        debug!("Finding the commit that last touched {}", file.display());

        let output = git(self, "blame")
            .args(["--porcelain", "--"])
            .arg(file)
            .run_traced()?
            .expect_success()?;

        let text =
            str::from_utf8(&output.stdout).error(Code::GitUtf8, "Invalid UTF-8 output from Git")?;

        let commit = text.lines().next().and_then(|line| line.split(' ').next());

        commit.map(str::to_string).ok_or_else(|| {
            Diagnostic::error(Code::GitIo)
                .with_message(format!("No commit found for file `{}`", file.display()))
        })
    }
}

fn git(repo: &PackagesRepo, sub_cmd: &str) -> Command {
    let mut cmd = Command::new("git");
    cmd.arg("-c")
        .arg(format!("safe.directory={}", repo.dir.display()))
        .arg("-C")
        .arg(&repo.dir)
        .arg(sub_cmd);
    cmd
}

trait RunTraced {
    fn run_traced(&mut self) -> Result<Output>;
}

impl RunTraced for Command {
    #[tracing::instrument(name = "git-command")]
    fn run_traced(self: &mut Command) -> Result<Output> {
        let out = self
            .stderr(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .error(Code::GitIo, "Failed to spawn git subprocess")?
            .wait_with_output()
            .error(Code::GitIo, "Failed to read git output")?;

        if let Ok(stderr) = std::str::from_utf8(&out.stderr) {
            debug!(stderr = stderr)
        }
        if let Ok(stdout) = std::str::from_utf8(&out.stdout) {
            debug!(stdout = stdout)
        }

        Ok(out)
    }
}

trait ExpectSuccess {
    fn expect_success(self) -> Result<Output>;
}

impl ExpectSuccess for Output {
    fn expect_success(self) -> Result<Output> {
        if !self.status.success() {
            let mut message = "Git command failed".to_string();
            if let Ok(stderr) = str::from_utf8(&self.stderr) {
                write!(message, " ({stderr})").ok();
            }
            return Err(Diagnostic::error(Code::GitIo).with_message(message));
        }
        Ok(self)
    }
}

fn parse_diff_tree_paths(output: &str) -> Vec<PathBuf> {
    output
        .lines()
        .map(|l| {
            if l.starts_with('"') && l.ends_with('"') {
                let mut path = Vec::new();
                let mut escape_seq = 0;
                let mut escaped = String::new();
                for c in l[1..l.len() - 2].chars() {
                    if c == '\\' {
                        escape_seq = 3;
                        continue;
                    }

                    if escape_seq == 0 {
                        let start = path.len();
                        path.resize(start + c.len_utf8(), 0);
                        c.encode_utf8(&mut path[start..]);
                    } else {
                        escaped.push(c);
                        escape_seq -= 1;

                        if escape_seq == 0 {
                            path.push(
                                u8::from_str_radix(&escaped, 8)
                                    .expect("Invalid escape sequence from Git"),
                            );
                            escaped = String::new()
                        }
                    }
                }

                PathBuf::from(String::from_utf8(path).expect("Invalid UTF8 in path")).to_owned()
            } else {
                Path::new(l).to_owned()
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    #[test]
    fn touched_filed() {
        let output = r#"packages/preview/scholarly-tauthesis/0.8.0/.gitattributes
packages/preview/scholarly-tauthesis/0.8.0/.gitignore
packages/preview/scholarly-tauthesis/0.8.0/LICENSE
packages/preview/scholarly-tauthesis/0.8.0/README.md
packages/preview/scholarly-tauthesis/0.8.0/tauthesis.typ
packages/preview/scholarly-tauthesis/0.8.0/template/bibliography.bib
packages/preview/scholarly-tauthesis/0.8.0/template/code/README.md
packages/preview/scholarly-tauthesis/0.8.0/template/code/square.jl
packages/preview/scholarly-tauthesis/0.8.0/template/content/01.typ
packages/preview/scholarly-tauthesis/0.8.0/template/content/02.typ
packages/preview/scholarly-tauthesis/0.8.0/template/content/03.typ
packages/preview/scholarly-tauthesis/0.8.0/template/content/04.typ
packages/preview/scholarly-tauthesis/0.8.0/template/content/A.typ
packages/preview/scholarly-tauthesis/0.8.0/template/content/README.md
packages/preview/scholarly-tauthesis/0.8.0/template/content/abstract.typ
packages/preview/scholarly-tauthesis/0.8.0/template/content/glossary.typ
packages/preview/scholarly-tauthesis/0.8.0/template/content/preface.typ
packages/preview/scholarly-tauthesis/0.8.0/template/content/tekoalyn-kaytto.typ
"packages/preview/scholarly-tauthesis/0.8.0/template/content/tiivistelm\303\244.typ"
packages/preview/scholarly-tauthesis/0.8.0/template/content/use-of-ai.typ
packages/preview/scholarly-tauthesis/0.8.0/template/images/README.md
packages/preview/scholarly-tauthesis/0.8.0/template/images/tau-logo-fin-eng.svg
packages/preview/scholarly-tauthesis/0.8.0/template/main.typ
packages/preview/scholarly-tauthesis/0.8.0/template/meta.typ
packages/preview/scholarly-tauthesis/0.8.0/template/preamble.typ
packages/preview/scholarly-tauthesis/0.8.0/thumbnail.png
packages/preview/scholarly-tauthesis/0.8.0/typst.toml"#;
        assert_eq!(
            super::parse_diff_tree_paths(output),
            [
                "packages/preview/scholarly-tauthesis/0.8.0/.gitattributes",
                "packages/preview/scholarly-tauthesis/0.8.0/.gitignore",
                "packages/preview/scholarly-tauthesis/0.8.0/LICENSE",
                "packages/preview/scholarly-tauthesis/0.8.0/README.md",
                "packages/preview/scholarly-tauthesis/0.8.0/tauthesis.typ",
                "packages/preview/scholarly-tauthesis/0.8.0/template/bibliography.bib",
                "packages/preview/scholarly-tauthesis/0.8.0/template/code/README.md",
                "packages/preview/scholarly-tauthesis/0.8.0/template/code/square.jl",
                "packages/preview/scholarly-tauthesis/0.8.0/template/content/01.typ",
                "packages/preview/scholarly-tauthesis/0.8.0/template/content/02.typ",
                "packages/preview/scholarly-tauthesis/0.8.0/template/content/03.typ",
                "packages/preview/scholarly-tauthesis/0.8.0/template/content/04.typ",
                "packages/preview/scholarly-tauthesis/0.8.0/template/content/A.typ",
                "packages/preview/scholarly-tauthesis/0.8.0/template/content/README.md",
                "packages/preview/scholarly-tauthesis/0.8.0/template/content/abstract.typ",
                "packages/preview/scholarly-tauthesis/0.8.0/template/content/glossary.typ",
                "packages/preview/scholarly-tauthesis/0.8.0/template/content/preface.typ",
                "packages/preview/scholarly-tauthesis/0.8.0/template/content/tekoalyn-kaytto.typ",
                "packages/preview/scholarly-tauthesis/0.8.0/template/content/tiivistelmä.ty",
                "packages/preview/scholarly-tauthesis/0.8.0/template/content/use-of-ai.typ",
                "packages/preview/scholarly-tauthesis/0.8.0/template/images/README.md",
                "packages/preview/scholarly-tauthesis/0.8.0/template/images/tau-logo-fin-eng.svg",
                "packages/preview/scholarly-tauthesis/0.8.0/template/main.typ",
                "packages/preview/scholarly-tauthesis/0.8.0/template/meta.typ",
                "packages/preview/scholarly-tauthesis/0.8.0/template/preamble.typ",
                "packages/preview/scholarly-tauthesis/0.8.0/thumbnail.png",
                "packages/preview/scholarly-tauthesis/0.8.0/typst.toml"
            ]
            .iter()
            .map(PathBuf::from)
            .collect::<Vec<_>>()
        )
    }
}
