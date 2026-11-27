use typst::World;
use typst::ecow::eco_format;
use typst::foundations::PathOrStr;
use typst::syntax::Source;
use typst::syntax::ast::{self, AstNode, ModuleImport};
use typst::syntax::package::PackageSpec;
use typst_kit::files::FsRoot;

use crate::check::codes::Code;
use crate::check::diagnostics::{Diagnostic, Docs, Label};
use crate::check::path::PackagePath;
use crate::check::{Diagnostics, files};
use crate::workspace::Workspace;
use crate::world::SystemWorld;

pub fn check(
    diags: &mut Diagnostics,
    workspace: &Workspace,
    world: &SystemWorld,
    package_dir: &FsRoot,
) -> crate::check::Result<()> {
    for ch in files::walk(package_dir.path()).flatten() {
        let Ok(meta) = ch.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }

        let path = PackagePath::from_full(package_dir, ch.path());
        if path.extension().is_some_and(|ext| ext == "typ") {
            let source = world.lookup(path.file_id()).map_err(|err| {
                Diagnostic::error(Code::Io)
                    .with_message(format!("Can't read source file ({err})"))
                    .with_label(Label::new(path.file_id(), 0..0))
            })?;
            check_source(diags, workspace, world, &source);
        }
    }

    Ok(())
}

pub fn check_source(
    diags: &mut Diagnostics,
    workspace: &Workspace,
    world: &SystemWorld,
    source: &Source,
) {
    let imports = source
        .root()
        .children()
        .filter_map(|ch| ch.cast::<ModuleImport>());
    for import in imports {
        let ast::Expr::Str(source_str) = import.source() else {
            continue;
        };

        let source_str = source_str.get();
        if let Ok(import_spec) = source_str.parse::<PackageSpec>() {
            // Check that the package spec is up-to-date
            if let Some(packages) = workspace.system().data()
                && let Some(latest_version) = packages.latest_version(&import_spec.versionless())
                && latest_version > import_spec.version
            {
                // Generate an error if an old version of the package is imported.
                // For other packages this usually isn't an issue, so only notify
                // package authors.
                match world.package_spec() {
                    Some(spec) if import_spec.versionless() == spec.versionless() => {
                        Diagnostic::error(Code::ImportOutdatedSelf)
                            .with_message(
                                "This import seems to use an older version of the package.",
                            )
                            .with_label(Label::for_span(world, import.span()))
                            .emit(diags);
                    }
                    _ => {
                        Diagnostic::note(Code::ImportOutdatedDependency(eco_format!(
                            "{import_spec}"
                        )))
                        .with_message("This import seems to use an older version of the package.")
                        .with_label(Label::for_span(world, import.span()))
                        .emit(diags);
                    }
                }
            }
        } else {
            // Check if the path references the package main path.
            if world.root().is_package()
                && let Ok(imported_path) = PathOrStr::Str(source_str.into()).resolve(source.id())
                && imported_path == *world.main()
            {
                Diagnostic::warn(Code::ImportRelative)
                    .with_message(
                        "This import should use the package specification, \
                     not a relative path.",
                    )
                    .with_docs_link(Docs::SPEC_IMPORTS)
                    .with_label(Label::for_span(world, import.span()))
                    .emit(diags);
            }
        }
    }
}
