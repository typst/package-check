use std::path::PathBuf;
use std::sync::{Arc, LazyLock};

use indexmap::IndexSet;
use typst::syntax::package::{PackageSpec, PackageVersion, VersionlessPackageSpec};
use typst_kit::files::FsRoot;
use typst_kit::fonts::FontStore;
use typst_kit::packages::FsPackages;

/// The input to check. Either a spec and the resolved directory, or a package
/// directory.
pub enum SpecOrPath {
    Spec(PackageSpec, Option<FsRoot>),
    Path(FsRoot),
}

/// System configuration.
pub struct System {
    pub package_path: Option<PathBuf>,
    pub package_cache_path: Option<PathBuf>,
    pub system_fonts: bool,
}

impl Default for System {
    fn default() -> Self {
        Self {
            package_path: SystemPackages::data_dir(),
            package_cache_path: SystemPackages::cache_dir(),
            system_fonts: true,
        }
    }
}

impl System {
    pub const SANDBOXED: Self = Self {
        package_path: None,
        package_cache_path: None,
        system_fonts: false,
    };
}

/// Relevant workspace directories.
#[derive(Clone)]
pub struct Workspace(Arc<WorkspaceInner>);

struct WorkspaceInner {
    packages: SystemPackages,
    fonts: LazyLock<FontStore, Box<dyn Fn() -> FontStore + Send + Sync>>,
}

impl Workspace {
    pub fn new(system: System) -> Self {
        Self(Arc::new(WorkspaceInner {
            fonts: LazyLock::new(Box::new(move || discover_fonts(system.system_fonts))),
            packages: SystemPackages {
                data: system.package_path.map(FsPackages::new),
                cache: system.package_cache_path.map(FsPackages::new),
            },
        }))
    }

    /// System wide installed packages.
    pub fn system(&self) -> &SystemPackages {
        &self.0.packages
    }

    /// Metadata about discovered fonts and lazily loaded fonts.
    pub fn fonts(&self) -> &FontStore {
        &self.0.fonts
    }

    /// Try to resolve the spec in the local package path.
    pub fn resolve_spec_or_path(&self, spec_or_path: &str) -> SpecOrPath {
        if let Ok(spec) = spec_or_path.parse::<PackageSpec>() {
            self.resolve_spec(spec)
        } else {
            SpecOrPath::Path(FsRoot::new(spec_or_path.into()))
        }
    }

    /// Try to resolve the spec in the local package path.
    pub fn resolve_spec(&self, spec: PackageSpec) -> SpecOrPath {
        let dir = (self.system().data()).and_then(|data| data.obtain(&spec));
        SpecOrPath::Spec(spec, dir)
    }
}

/// System wide installed package locations that the compiler searches.
#[derive(Clone)]
pub struct SystemPackages {
    data: Option<FsPackages>,
    cache: Option<FsPackages>,
}

impl SystemPackages {
    /// Locally installed packages, by default: [`FsPackages::system_data()`]
    pub fn data(&self) -> Option<&FsPackages> {
        self.data.as_ref()
    }

    /// Cached Universe packages, by default: [`FsPackages::system_cache()`]
    pub fn cache(&self) -> Option<&FsPackages> {
        self.cache.as_ref()
    }

    pub fn data_dir() -> Option<PathBuf> {
        dirs::data_dir().map(|path| path.join("typst/packages"))
    }

    pub fn cache_dir() -> Option<PathBuf> {
        dirs::cache_dir().map(|path| path.join("typst/packages"))
    }
}

pub trait FsPackagesExt {
    /// List all available versions.
    fn list_versions(&self, spec: &VersionlessPackageSpec) -> IndexSet<PackageVersion>;
}

impl FsPackagesExt for FsPackages {
    fn list_versions(&self, spec: &VersionlessPackageSpec) -> IndexSet<PackageVersion> {
        let subdir = format!("{}/{}", spec.namespace, spec.name);
        let mut versions = std::fs::read_dir(self.path().join(&subdir))
            .into_iter()
            .flatten()
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.path())
            .filter_map(|path| path.file_name()?.to_string_lossy().parse().ok())
            .collect::<IndexSet<_>>();

        versions.sort();

        versions
    }
}

fn discover_fonts(system_fonts: bool) -> FontStore {
    let mut fonts = FontStore::new();
    fonts.extend(typst_kit::fonts::embedded());

    if system_fonts {
        fonts.extend(typst_kit::fonts::system());
    }

    fonts
}
