use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use typst::syntax::{FileId, PathError, RootedPath, VirtualPath};
use typst_kit::files::FsRoot;

/// A path inside a package that allows either retrieving the full or the
/// package-relative path.
#[derive(Debug, Copy, Clone, Eq, PartialEq, Hash)]
pub struct PackagePath<T = PathBuf> {
    offset: usize,
    full_path: T,
}

impl PackagePath<PathBuf> {
    /// Create a new package path from the package directory and a relative path
    /// within the directory.
    pub fn from_relative<T: AsRef<str>>(
        package_dir: &FsRoot,
        relative_path: T,
    ) -> Result<Self, PathError> {
        let relative_path = VirtualPath::new(relative_path.as_ref())?;

        let full_path = package_dir.path().join(relative_path.get_without_slash());
        let offset = package_dir.path().components().count();
        Ok(Self { offset, full_path })
    }
}

impl<T: AsRef<Path>> PackagePath<T> {
    /// Create a new package path from the package dir and a full path that has
    /// to start with the package directory.
    #[track_caller]
    pub fn from_full(package_dir: &FsRoot, full_path: T) -> Self {
        let path = full_path.as_ref();

        path.strip_prefix(package_dir.path())
            .expect("full path must start with the pacakge directory");

        let offset = package_dir.path().components().count();
        Self { offset, full_path }
    }

    /// The full path, not necessarily absolute, but it will resolve the file
    /// from the current directory.
    pub fn full(&self) -> &Path {
        self.full_path.as_ref()
    }

    /// The path relative to the package directory.
    pub fn relative(&self) -> &Path {
        let mut components = self.full_path.as_ref().components();
        for _ in 0..self.offset {
            components.next();
        }
        components.as_path()
    }

    pub fn file_name(&self) -> &OsStr {
        self.full()
            .file_name()
            .expect("package path must be file or directory within a package")
    }

    pub fn extension(&self) -> Option<&OsStr> {
        self.full().extension()
    }

    /// The [`FileId`] of the package relative path.
    pub fn file_id(&self) -> FileId {
        FileId::new(RootedPath::new(
            typst::syntax::VirtualRoot::Project,
            self.virtual_path(),
        ))
    }

    /// Create a virtual path from [`Self::relative()`].
    pub fn virtual_path(&self) -> VirtualPath {
        VirtualPath::new(self.relative().to_str().unwrap()).unwrap()
    }

    pub fn to_owned(&self) -> PackagePath<PathBuf> {
        PackagePath {
            offset: self.offset,
            full_path: self.full_path.as_ref().to_owned(),
        }
    }

    pub fn as_ref(&self) -> PackagePath<&Path> {
        PackagePath {
            offset: self.offset,
            full_path: self.full_path.as_ref(),
        }
    }
}

impl<T: Ord> Ord for PackagePath<T> {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.full_path.cmp(&other.full_path)
    }
}

impl<T: Ord> PartialOrd for PackagePath<T> {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn from_relative() {
        #[track_caller]
        fn test_relative(root: &str, relative: &str) {
            let path = PackagePath::from_relative(&FsRoot::new(root.into()), relative).unwrap();
            assert_eq!(path.full(), "/root/path/to/package/src/thing.typ");
            assert_eq!(path.relative(), "src/thing.typ");
        }

        test_relative("/root/path/to/package/", "/src/thing.typ");
        test_relative("/root/path/to/package/", "src/thing.typ");
        test_relative("/root/path/to/package", "/src/thing.typ");
        test_relative("/root/path/to/package", "src/thing.typ");
    }

    #[test]
    fn from_relative_errors() {
        #[track_caller]
        fn test_relative(relative: &str, expected: PathError) {
            let error = PackagePath::from_relative(&FsRoot::new("/".into()), relative).unwrap_err();
            assert_eq!(expected, error);
        }

        test_relative("../thing.typ", PathError::Escapes);
        test_relative("a/../../thing.typ", PathError::Escapes);
    }

    #[test]
    fn from_full() {
        #[track_caller]
        fn test_full(root: &str, full: &str) {
            let path = PackagePath::from_full(&FsRoot::new(root.into()), full);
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
