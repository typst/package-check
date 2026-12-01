use typst::World;
use typst::ecow::eco_format;
use typst::foundations::PathOrStr;
use typst::syntax::SyntaxNode;
use typst::syntax::ast::{self, AstNode, ModuleImport};
use typst::syntax::package::PackageSpec;

use crate::check::Diagnostics;
use crate::check::codes::Code;
use crate::check::diagnostics::{Diagnostic, Docs, Label};
use crate::world::SystemWorld;

pub fn check_ast(diags: &mut Diagnostics, world: &SystemWorld, node: &SyntaxNode) {
    let imports = node.children().filter_map(|ch| ch.cast::<ModuleImport>());
    for import in imports {
        let ast::Expr::Str(source_str) = import.source() else {
            continue;
        };

        let source_str = source_str.get();
        if let Ok(import_spec) = source_str.parse::<PackageSpec>() {
            // Check that the package spec is up-to-date
            if let Some(packages) = world.workspace().system().data()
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
                && let Ok(imported_path) =
                    PathOrStr::Str(source_str.into()).resolve_if_some(import.span().id())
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
