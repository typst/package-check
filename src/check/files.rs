use std::collections::HashSet;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use typst::World;
use typst::syntax::{FileId, RootedPath, VirtualPath};
use typst_kit::files::FsRoot;
use walkdir::WalkDir;

use crate::check::codes::Code;
use crate::check::diagnostics::{Diagnostic, Docs, Label, Result};
use crate::check::manifest::Manifest;
use crate::check::path::PackagePath;
use crate::check::readme::Readme;
use crate::check::{Diagnostics, Exclude, imports, kebab_case};
use crate::world::SystemWorld;

pub struct Files {
    pub ignored: Ignored,
    pub exclude: Exclude,
    pub all: Vec<(PackagePath, Size)>,
    pub bundle_size: Size,
    pub archive_size: Size,
}

impl Files {
    pub fn iter(&self) -> impl Iterator<Item = (PackagePath<&Path>, bool, bool, Size)> {
        self.all.iter().map(|(path, size)| {
            let excluded = self.exclude.matches_file(path);
            let ignored = self.ignored.matches_file(path);
            (path.as_ref(), excluded, ignored, *size)
        })
    }
}

/// Files that are ignored due to bundling rules.
#[derive(Clone)]
pub struct Ignored {
    /// Package relative files paths.
    files: HashSet<PathBuf>,
}

impl Ignored {
    pub fn empty() -> Self {
        Self {
            files: HashSet::new(),
        }
    }

    pub fn insert(&mut self, file: PackagePath) {
        self.files.insert(file.relative().to_owned());
    }

    /// Whether the package file path is ignored.
    pub fn matches_file<T: AsRef<Path>>(&self, path: &PackagePath<T>) -> bool {
        self.matches_relative_file(path.relative())
    }

    /// Whether the package relative file path is ignored.
    pub fn matches_relative_file(&self, relative_path: impl AsRef<Path>) -> bool {
        self.files.contains(relative_path.as_ref())
    }
}

/// A size in bytes.
#[derive(Debug, Default, Copy, Clone, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct Size(u64);

impl Size {
    pub const LARGE_FILE: Self = Self(1024 * 1024);
    pub const MAX_BUNDLE: Self = Self(15 * 1024 * 1024);
    pub const MAX_ARCHIVE: Self = Self(2 * Self::MAX_BUNDLE.0);
}

impl std::fmt::Display for Size {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        const KB: u64 = 1024;
        const MB: u64 = 1024 * KB;
        match self.0 {
            ..KB => write!(f, "{}", self.0),
            KB..MB => write!(f, "{}kb", self.0 / KB),
            MB.. => write!(f, "{}mb", self.0 / MB),
        }
    }
}

/// Creates a directory iterator with the same settings as the package bundler.
pub fn walk(dir: &Path) -> ignore::Walk {
    ignore::WalkBuilder::new(dir)
        .sort_by_file_name(|a, b| a.cmp(b))
        // Disable non-local ignore features
        .parents(false)
        .require_git(false)
        .git_global(false)
        .git_exclude(false)
        // Keep local ignore features for now.
        .git_ignore(true)
        .ignore(true)
        .hidden(true)
        .build()
}

/// First collect and sort the files. Then generate diagnostics.
pub fn collect(diags: &mut Diagnostics, package_dir: &FsRoot, manifest: &Manifest) -> Files {
    let res = check_special_files(diags, package_dir);
    diags.maybe_emit(res);

    // The bundler enables some local ignore features, which can be confusing.
    // Collect the list of files the bundler would consider bundling, without
    // the exclude globs. Use it to determine if a file is ignored.
    let without_ignored = walk(package_dir.path())
        .flatten()
        .filter_map(|ch| ch.file_type()?.is_file().then(|| ch.into_path()))
        .collect::<HashSet<_>>();

    let mut files = Files {
        ignored: Ignored::empty(),
        exclude: manifest.package.exclude.val.clone(),
        all: Vec::new(),
        bundle_size: Size(0),
        archive_size: Size(0),
    };
    for ch in WalkDir::new(package_dir.path()).into_iter().flatten() {
        let Ok(metadata) = ch.metadata() else {
            continue;
        };
        if !metadata.is_file() {
            continue;
        }

        let file_path = PackagePath::from_full(package_dir, ch.into_path());
        let excluded = files.exclude.matches_file(&file_path);
        let ignored = !without_ignored.contains(file_path.full());
        let size = Size(metadata.len());

        files.archive_size.0 += metadata.len();
        if !excluded && !ignored {
            files.bundle_size.0 += metadata.len();
        }

        if ignored {
            files.ignored.insert(file_path.clone());
        }
        files.all.push((file_path, size));
    }

    files.all.sort();

    if files.archive_size > Size::MAX_ARCHIVE {
        Diagnostic::error(Code::SizeArchive(()))
            .with_message(format!(
                "The package archive is too large ({}).",
                files.archive_size
            ))
            .with_hint(
                "The archive contains all submitted files, \
                also the ones in the `exclude` list.",
            )
            .with_docs_link(Docs::SIZE)
            .emit(diags);
    }
    if files.bundle_size > Size::MAX_BUNDLE {
        Diagnostic::error(Code::SizeBundle(()))
            .with_message(format!(
                "The package bundle is too large ({}).",
                files.bundle_size
            ))
            .with_hint(
                "Bundle files are the submitted files \
                without the ones in the `exclude` list.",
            )
            .with_hint("Consider using the `exclude` list to reduce the size of the bundle")
            .with_docs_link(Docs::SIZE)
            .with_docs_link(Docs::WHAT_TO_EXCLUDE)
            .emit(diags);
    }

    files
}

pub fn check(
    diags: &mut Diagnostics,
    world: &SystemWorld,
    manifest: &Manifest,
    readme: &Option<Readme>,
    files: &Files,
) {
    let template_dir = manifest.template_path();

    for (file_path, excluded, ignored, size) in files.iter() {
        warn_ignored_files(diags, file_path.as_ref(), excluded, ignored);
        forbid_font_files(diags, file_path.as_ref());
        exclude_large_files(diags, file_path.as_ref(), excluded, size);
        exclude_examples_and_tests(diags, template_dir, file_path.as_ref(), excluded);
        dont_exclude_template_files(diags, template_dir, file_path.as_ref(), excluded);
        link_manuals(diags, readme, file_path.as_ref(), excluded);

        if !ignored
            && file_path.extension().is_some_and(|ext| ext == "typ")
            && let Ok(source) = world.source(file_path.file_id())
        {
            imports::check_ast(diags, world, source.root());
            kebab_case::check_ast(diags, world, source.root(), false);
        }
    }
}

fn warn_ignored_files(
    diags: &mut Diagnostics,
    file_path: PackagePath<&Path>,
    excluded: bool,
    ignored: bool,
) {
    if excluded || !ignored {
        return;
    }

    // Don't emit noisy warnings for common hidden files that won't be a problem
    // when missing from the bundle.
    const COMMON: [&str; 6] = [
        ".gitattributes",
        ".gitignore",
        ".gitkeep",
        ".ignore",
        ".keep",
        ".typstignore",
    ];
    if COMMON.map(OsStr::new).contains(&file_path.file_name()) {
        return;
    }

    let (reason, hint) = if file_path.file_name().as_encoded_bytes().starts_with(b".") {
        (
            ".\nIt's ignored, because it is hidden: the file name starts with a `.`.",
            "If not, consider removing the file.",
        )
    } else {
        (
            " because of an ignore file, such as `.gitignore` or `.ignore`.",
            "If not, consider removing it or updating the ignore file.",
        )
    };

    Diagnostic::warn(Code::FilesIgnored)
        .with_message(format!(
            "This file won't be present in the bundled package{reason}"
        ))
        .with_hint(format!(
            "If this is intentional and the file is used for documentation \
             and linked in the readme, consider explicitly adding it to the \
             `exclude` list.\n {hint}"
        ))
        .with_docs_link(Docs::WHAT_TO_EXCLUDE)
        .with_label(Label::new(file_path.file_id(), 0..0))
        .emit(diags);
}

fn exclude_large_files(
    diags: &mut Diagnostics,
    path: PackagePath<&Path>,
    excluded: bool,
    size: Size,
) {
    if path.extension().is_some_and(|ext| ext == "wasm") {
        // Don't suggest to exclude WASM files, they are generally necessary
        // for the package to work.
        return;
    }

    if size >= Size::LARGE_FILE && !excluded {
        Diagnostic::warn(Code::SizeLarge(path.virtual_path()))
            .with_message(format!("This file is quite large ({size}).",))
            .with_hint(
                "If it is not required to use the package, \
                 i.e. it is a documentation file, or part of an example, \
                 it should be added to `exclude` in your `typst.toml`.",
            )
            .with_label(Label::new(path.file_id(), 0..0))
            .with_docs_link(Docs::WHAT_TO_EXCLUDE)
            .with_docs_link(Docs::SIZE)
            .emit(diags);
    }
}

fn exclude_examples_and_tests(
    diags: &mut Diagnostics,
    template_dir: Option<&PackagePath>,
    path: PackagePath<&Path>,
    excluded: bool,
) {
    // Don't exclude template files, even if they contain "example" or "test" in their name.
    if excluded || template_dir.is_some_and(|dir| path.full().starts_with(dir.full())) {
        return;
    }

    let file_name = path.file_name().to_string_lossy();
    let mut file_diag = |diag: Diagnostic| {
        diag.with_docs_link(Docs::WHAT_TO_EXCLUDE)
            .with_label(Label::new(path.file_id(), 0..0))
            .emit(diags)
    };
    if file_name.contains("example") {
        file_diag(
            Diagnostic::warn(Code::ExcludeExample(path.virtual_path())).with_message(
                "This file seems to be an example, and should probably \
                 be added to `exclude` in your `typst.toml`.",
            ),
        );
    } else if file_name.contains("test") {
        file_diag(
            Diagnostic::warn(Code::ExcludeTest(path.virtual_path())).with_message(
                "This file seems to be a test, and should probably \
                 be added to `exclude` in your `typst.toml`.",
            ),
        );
    }
}

fn dont_exclude_template_files(
    diags: &mut Diagnostics,
    template_dir: Option<&PackagePath>,
    path: PackagePath<&Path>,
    excluded: bool,
) {
    if !template_dir.is_some_and(|dir| path.full().starts_with(dir.full())) {
        return;
    }

    // For build artifacts, ask the package author to delete them.
    let ext = path.extension().and_then(|e| e.to_str());
    if matches!(ext, Some("pdf" | "png" | "svg")) && path.full().with_extension("typ").exists() {
        Diagnostic::error(Code::FilesCompilationArtifact(path.virtual_path()))
            .with_message(
                "This file is a compiled document and should \
                 not be included in the template. \
                 Please delete it.",
            )
            .with_docs_link(Docs::WHAT_TO_EXCLUDE)
            .with_label(Label::new(path.file_id(), 0..0))
            .emit(diags);
        return;
    }

    // For other files, check that they are indeed not excluded.
    if excluded {
        Diagnostic::error(Code::ExcludeTemplate)
            .with_message("This file is part of the template and should not be excluded.")
            .with_docs_link(Docs::WHAT_TO_EXCLUDE)
            .with_label(Label::new(path.file_id(), 0..0))
            .emit(diags);
    }
}

fn forbid_font_files(diags: &mut Diagnostics, path: PackagePath<&Path>) {
    let Some(ext) = path.extension().and_then(OsStr::to_str) else {
        return;
    };
    const EXTENSIONS: [&str; 4] = ["otf", "ttf", "woff", "woff2"];
    if !EXTENSIONS.contains(&ext.to_lowercase().as_str()) {
        return;
    }

    Diagnostic::error(Code::FilesFonts)
        .with_message(
            "Font files are not allowed.\n\n\
             Delete them and instruct your users to install them manually, \
             in your README and/or in a documentation comment.",
        )
        .with_docs_link(Docs::FONTS_NOT_ALLOWED)
        .with_label(Label::new(path.file_id(), 0..0))
        .emit(diags);
}

fn link_manuals(
    diags: &mut Diagnostics,
    readme: &Option<Readme>,
    path: PackagePath<&Path>,
    excluded: bool,
) {
    let Some(readme) = readme.as_ref() else {
        return;
    };

    let name = path.file_name().to_string_lossy().to_lowercase();

    const MANUAL_FILES: [&str; 4] = ["manual.pdf", "doc.pdf", "docs.pdf", "documentation.pdf"];
    if MANUAL_FILES.contains(&name.as_str())
        && readme.linked_files.iter().all(|l| l.full() != path.full())
    {
        let hint = (!excluded)
            .then(|| "It should also be added to `exclude` in your `typst.toml`.".into());

        Diagnostic::warn(Code::FilesManualUnlinked(path.virtual_path()))
            .with_message(
                "This file seems to be a manual/documentation, but isn't linked in the readme. \
                 It will be inacessible on Typst Universe.",
            )
            .with_hints(hint)
            .with_docs_link(Docs::WHAT_TO_EXCLUDE)
            .with_label(Label::new(path.file_id(), 0..0))
            .emit(diags);
    }
}

fn check_special_files(diags: &mut Diagnostics, package_dir: &FsRoot) -> Result<()> {
    let mut entries = std::fs::read_dir(package_dir.path())
        .map_err(|err| {
            Diagnostic::error(Code::Io)
                .with_message(format!("Failed to read package directory ({err})"))
        })?
        .flatten()
        .filter(|ch| ch.file_type().is_ok_and(|ft| ft.is_file()))
        .map(|e| PathBuf::from(e.file_name()))
        .collect::<Vec<_>>();
    entries.sort();

    for file_name in entries.iter() {
        let Some(stem) = file_name.file_stem() else {
            continue;
        };
        let stem_uppercase = stem.to_string_lossy().to_ascii_uppercase();

        let label_for_file = || {
            let file_id = FileId::new(RootedPath::new(
                typst::syntax::VirtualRoot::Project,
                VirtualPath::new(file_name.to_str().unwrap()).unwrap(),
            ));
            Label::new(file_id, 0..0)
        };

        if matches!(stem_uppercase.as_str(), "LICENSE" | "LICENCE") && file_name != "LICENSE" {
            Diagnostic::error(Code::FilesLicenseName)
                .with_message(
                    "This file should be named `LICENSE`, \
                     all uppercase and without a file extension.",
                )
                .with_docs_link(Docs::LICENSE)
                .with_label(label_for_file())
                .emit(diags);
        } else if stem_uppercase == "README" && file_name != "README.md" {
            let hint = file_name
                .extension()
                .is_none_or(|ext| !ext.eq_ignore_ascii_case("md"))
                .then(|| "READMEs must be formatted in Markdown".to_string());

            Diagnostic::error(Code::FilesReadmeName)
                .with_message(
                    "This file should be named `README.md`, \
                     all uppercase and with the `.md` file extension.",
                )
                .with_hints(hint)
                .with_docs_link(Docs::DOCS)
                .with_label(label_for_file())
                .emit(diags);
        }
    }

    Ok(())
}
