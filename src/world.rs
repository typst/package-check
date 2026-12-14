//! Typst World.
//!
//! Most of this module is copied from typst-cli.

use std::path::{Path, PathBuf};

use tracing::{Level, debug, span};
use typst::Features;
use typst::diag::{FileError, FileResult, PackageError, PackageResult};
use typst::ecow::EcoString;
use typst::foundations::Duration;
use typst::foundations::{Bytes, Datetime};
use typst::syntax::package::PackageSpec;
use typst::syntax::{FileId, RootedPath, Source, VirtualPath, VirtualRoot};
use typst::text::{Font, FontBook};
use typst::utils::LazyHash;
use typst::{Library, LibraryExt, World};
use typst_kit::files::{FileLoader, FileStore, FsRoot};

use crate::check::Exclude;
use crate::check::files::Ignored;
use crate::workspace::Workspace;

/// A world that provides access to the operating system.
pub struct ExampleWorld<'a> {
    /// The original system world.
    world: &'a SystemWorld,
    source: Source,
}

impl<'a> ExampleWorld<'a> {
    pub fn new(world: &'a SystemWorld, source: Source) -> Self {
        Self { world, source }
    }
}

impl World for ExampleWorld<'_> {
    fn library(&self) -> &LazyHash<Library> {
        self.world.library()
    }

    fn book(&self) -> &LazyHash<FontBook> {
        self.world.book()
    }

    fn main(&self) -> FileId {
        self.source.id()
    }

    fn source(&self, id: FileId) -> FileResult<Source> {
        if id == self.source.id() {
            Ok(self.source.clone())
        } else {
            self.world.source(id)
        }
    }

    fn file(&self, id: FileId) -> FileResult<Bytes> {
        if id == self.source.id() {
            Ok(Bytes::from_string(self.source.clone()))
        } else {
            self.world.file(id)
        }
    }

    fn font(&self, index: usize) -> Option<Font> {
        self.world.font(index)
    }

    fn today(&self, offset: Option<Duration>) -> Option<Datetime> {
        self.world.today(offset)
    }
}

/// A world that provides access to the operating system.
pub struct SystemWorld {
    /// The input path.
    main: FileId,
    /// Typst's standard library.
    library: LazyHash<Library>,
    /// Maps file ids to source files and buffers.
    files: FileStore<CheckedLoader>,
    /// The current datetime if requested. This is stored here to ensure it is
    /// always the same within one compilation.
    /// Reset between compilations if not [`Now::Fixed`].
    now: typst_kit::datetime::Time,
}

impl SystemWorld {
    /// Create a new system world.
    pub fn new(
        input: VirtualPath,
        workspace: Workspace,
        root: WorldRoot,
        features: Features,
        package_spec: Option<PackageSpec>,
        exclude: Exclude,
        ignored: Ignored,
    ) -> Self {
        let main = FileId::new(RootedPath::new(VirtualRoot::Project, input));
        let library = Library::builder().with_features(features).build();
        let loader = CheckedLoader {
            workspace,
            root,
            package_spec,
            example: false,
            exclude,
            ignored,
        };
        Self {
            main,
            library: LazyHash::new(library),
            files: FileStore::new(loader),
            now: typst_kit::datetime::Time::system(),
        }
    }

    /// Allow reading excluded files, if they're directly accessed from the
    /// files.
    pub fn for_examples(mut self) -> Self {
        self.files.loader_mut().example = true;
        // Reset the file store, so the new rules will apply.
        self.files.reset();
        self
    }

    /// Set empty [`Exclude`] and [`Ignored`], which will allow reading all
    /// files.
    pub fn with_empty_exclude_and_ignore(mut self) -> Self {
        self.files.loader_mut().example = false;
        self.files.loader_mut().exclude = Exclude::empty();
        self.files.loader_mut().ignored = Ignored::empty();
        // Reset the file store, so the new rules will apply.
        self.files.reset();
        self
    }

    /// The root relative to which absolute paths are resolved.
    pub fn root(&self) -> &WorldRoot {
        &self.files.loader().root
    }

    pub fn workspace(&self) -> &Workspace {
        &self.files.loader().workspace
    }

    pub fn package_spec(&self) -> Option<&PackageSpec> {
        self.files.loader().package_spec.as_ref()
    }
}

impl World for SystemWorld {
    fn library(&self) -> &LazyHash<Library> {
        &self.library
    }

    fn book(&self) -> &LazyHash<FontBook> {
        self.files.loader().workspace.fonts().book()
    }

    fn main(&self) -> FileId {
        self.main
    }

    fn source(&self, id: FileId) -> FileResult<Source> {
        self.files.source(id)
    }

    fn file(&self, id: FileId) -> FileResult<Bytes> {
        self.files.file(id)
    }

    fn font(&self, index: usize) -> Option<Font> {
        self.files.loader().workspace.fonts().font(index)
    }

    fn today(&self, offset: Option<Duration>) -> Option<Datetime> {
        self.now.today(offset)
    }
}

/// A [`FileLoader`] that checks for excluded and ignored files.
struct CheckedLoader {
    /// The workspace in which the package is checked.
    workspace: Workspace,
    /// The root relative to which absolute paths are resolved.
    root: WorldRoot,
    /// The package specification of the currently checked package.
    package_spec: Option<PackageSpec>,
    /// The `VirtualRoot::Project` is an example: allow reading excluded files
    /// from here.
    example: bool,
    /// Files that are considered excluded and should not be read from.
    exclude: Exclude,
    /// Files that are ignored, due to bundling rules.
    ignored: Ignored,
}

impl FileLoader for CheckedLoader {
    fn load(&self, id: FileId) -> FileResult<Bytes> {
        let path = self.resolve_system_path(id)?;
        read_from_disk(&path).map(Bytes::new)
    }
}

impl CheckedLoader {
    fn resolve_system_path(&self, id: FileId) -> FileResult<PathBuf> {
        let _ = span!(Level::DEBUG, "Path resolution").enter();
        debug!("File ID = {:?}", id);

        // Determine the root path relative to which the file path will be resolved.
        let mut resolved = None;
        let root = match id.root() {
            VirtualRoot::Project => self.root.world_dir(),
            VirtualRoot::Package(spec) => {
                // If the current package is imported, return the package dir
                // directly, otherwise try to find the package in the workspace.
                if self.package_spec.as_ref() == Some(spec) {
                    self.root.package_dir()
                } else {
                    let root = resolve_root(&self.workspace, spec).map_err(FileError::Package)?;
                    resolved.insert(root)
                }
            }
        };

        let realized_path = id.vpath().realize(root.path()).map_err(FileError::from)?;

        // NOTE: This only checks for excluded files or the checked package, not
        // all packages. Though such issues will most likely be discovered
        // during package development.
        if let Ok(relative_path) = realized_path.strip_prefix(self.root.package_dir().path()) {
            let may_read_excluded = self.example && *id.root() == VirtualRoot::Project;
            if !may_read_excluded && self.exclude.matches_relative_file(relative_path) {
                debug!("This file is excluded");
                return Err(FileError::Other(Some(
                    "This file exists but is excluded from your package.".into(),
                )));
            }

            if self.ignored.matches_relative_file(relative_path) {
                debug!("This file is ignored");
                return Err(FileError::Other(Some(
                    "This file exists but is ignored from your package.".into(),
                )));
            }
        }

        debug!("Resolved to {}", realized_path.display());
        Ok(realized_path)
    }
}

#[derive(Clone)]
pub enum WorldRoot {
    Package(FsRoot),
    Template { package: FsRoot, template: FsRoot },
}

impl WorldRoot {
    pub fn is_package(&self) -> bool {
        matches!(self, Self::Package(..))
    }

    /// Returns the directory of the package this world lives in.
    pub fn package_dir(&self) -> &FsRoot {
        match self {
            WorldRoot::Package(path) => path,
            WorldRoot::Template { package, .. } => package,
        }
    }

    /// Returns the root of the world, either the template directory if this is
    /// a template root, otherwise the package directory.
    pub fn world_dir(&self) -> &FsRoot {
        match self {
            WorldRoot::Package(path) => path,
            WorldRoot::Template { template, .. } => template,
        }
    }
}

/// Try to find a pacakge in the workspace package paths.
fn resolve_root(workspace: &Workspace, spec: &PackageSpec) -> PackageResult<FsRoot> {
    if let Some(data) = workspace.system().data()
        && let Some(root) = data.obtain(spec)
    {
        return Ok(root);
    }

    if let Some(cache) = workspace.system().cache()
        && let Some(root) = cache.obtain(spec)
    {
        return Ok(root);
    }

    Err(PackageError::NetworkFailed(Some(EcoString::from(
        "All packages are supposed to be present in the \
         `packages` repository, or in the local cache.",
    ))))
}

/// Read a file from disk.
fn read_from_disk(path: &Path) -> FileResult<Vec<u8>> {
    let f = |e| FileError::from_io(e, path);
    if std::fs::metadata(path).map_err(f)?.is_dir() {
        Err(FileError::IsDirectory)
    } else {
        std::fs::read(path).map_err(f)
    }
}
