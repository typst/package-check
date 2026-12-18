use std::path::{Path, PathBuf};

use typst::diag::FileError;
use typst::syntax::{FileId, RootedPath, VirtualPath};
use typst_kit::files::FsRoot;

use crate::check::Result;
use crate::check::codes::Code;
use crate::check::diagnostics::Diagnostic;

/// A file inside a package.
pub type PackageFile = PackagePath<true>;

/// A directory inside a package.
pub type PackageDir = PackagePath<false>;

/// A path inside a package that allows either retrieving the full or the
/// package-relative path.
#[derive(Debug, Clone, Eq, PartialEq, Hash)]
pub struct PackagePath<const FILE: bool = true> {
    full_path: PathBuf,
    /// The virtual path relative to the package directory.
    relative: VirtualPath,
}

impl<const FILE: bool> PackagePath<FILE> {
    /// Create a new package path from the package dir and a full path that has
    /// to start with the package directory.
    pub fn from_fs_path(package_dir: &FsRoot, full_path: PathBuf) -> Result<Self> {
        let relative = VirtualPath::virtualize(package_dir.path(), &full_path).map_err(|err| {
            Diagnostic::error(Code::FsPath)
                .with_message(format!("Invalid path `{}` ({err})", full_path.display()))
        })?;

        Ok(Self {
            full_path,
            relative,
        })
    }

    /// Create a new package path from the package directory and a virtual path
    /// within the directory.
    pub fn from_virtual<T: AsRef<str>>(
        package_dir: &FsRoot,
        virtual_path: T,
    ) -> std::result::Result<Self, String> {
        let relative = VirtualPath::new(virtual_path).map_err(|err| err.to_string())?;
        if FILE && relative.is_root() {
            return Err(FileError::IsDirectory.to_string());
        }
        let full_path = relative
            .realize(package_dir.path())
            .map_err(|err| err.to_string())?;
        Ok(Self {
            full_path,
            relative,
        })
    }

    /// The full path, not necessarily absolute, but it will resolve the file
    /// from the current directory.
    pub fn full(&self) -> &Path {
        self.full_path.as_ref()
    }

    /// The path relative to the package directory.
    pub fn relative(&self) -> &Path {
        self.relative.get_without_slash().as_ref()
    }

    /// Create a virtual path from [`Self::relative()`].
    pub fn virtual_path(&self) -> VirtualPath {
        self.relative.clone()
    }
}

impl PackageFile {
    /// The [`FileId`] of the package relative path.
    pub fn file_id(&self) -> FileId {
        FileId::new(RootedPath::new(
            typst::syntax::VirtualRoot::Project,
            self.virtual_path(),
        ))
    }

    pub fn file_name(&self) -> &str {
        self.relative.file_name().unwrap()
    }

    pub fn extension(&self) -> Option<&str> {
        self.relative.extension()
    }
}

impl Ord for PackagePath {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.full().cmp(other.full())
    }
}

impl PartialOrd for PackagePath {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn from_virtual() {
        #[track_caller]
        fn test_relative(root: &str, relative: &str) {
            let path = PackageFile::from_virtual(&FsRoot::new(root.into()), relative).unwrap();
            assert_eq!(path.full(), "/root/path/to/package/src/thing.typ");
            assert_eq!(path.relative(), "src/thing.typ");
        }

        test_relative("/root/path/to/package/", "/src/thing.typ");
        test_relative("/root/path/to/package/", "src/thing.typ");
        test_relative("/root/path/to/package", "/src/thing.typ");
        test_relative("/root/path/to/package", "src/thing.typ");
    }

    #[test]
    fn from_virtual_errors() {
        #[track_caller]
        fn test_relative(relative: &str, expected: &'static str) {
            let error = PackageFile::from_virtual(&FsRoot::new("/".into()), relative).unwrap_err();
            assert_eq!(expected, error);
        }

        test_relative("../thing.typ", "path escapes project root");
        test_relative("a/../../thing.typ", "path escapes project root");
    }

    #[test]
    fn from_full() {
        #[track_caller]
        fn test_full(root: &str, full: &str) {
            let path = PackageFile::from_fs_path(&FsRoot::new(root.into()), full.into()).unwrap();
            assert_eq!(path.full(), "/root/path/to/package/src/thing.typ");
            assert_eq!(path.relative(), "src/thing.typ");
        }

        test_full(
            "/root/path/to/package/",
            "/root/path/to/package/src/thing.typ",
        );
        test_full(
            "/root/path/to/package",
            "/root/path/to/package/src/thing.typ",
        );
    }
}
