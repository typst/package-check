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
            // Check the package spec.
            if let Some(spec) = world.package_spec()
                && import_spec.versionless() == spec.versionless()
            {
                // A mismatched version of *this* package is imported.
                if import_spec.version != spec.version {
                    Diagnostic::error(Code::ImportMismatchedSelf)
                        .with_message(format!("Mismatched self import `{import_spec}`."))
                        .with_hint(format!("Expected version `{}`.", spec.version))
                        .with_label(Label::for_span(world, import.span()))
                        .emit(diags);
                }
            } else {
                // Outdated dependencies aren't really an issue, so only emit note.
                if let Some(packages) = world.workspace().system().data()
                    && let Some(latest_version) =
                        packages.latest_version(&import_spec.versionless())
                    && latest_version > import_spec.version
                {
                    Diagnostic::note(Code::ImportOutdatedDependency(eco_format!("{import_spec}")))
                        .with_message(format!("Outdated package import `{import_spec}`."))
                        .with_hint(format!("The latest version is `{latest_version}`"))
                        .with_label(Label::for_span(world, import.span()))
                        .emit(diags);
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
