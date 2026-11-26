use indexmap::IndexMap;
use smallvec::SmallVec;
use typst::diag::{Severity, SourceDiagnostic};
use typst::ecow::EcoVec;
use typst::foundations::{Output, Target};
use typst_bundle::Bundle;
use typst_html::HtmlDocument;
use typst_layout::PagedDocument;

use crate::check::Diagnostics;
use crate::check::codes::Code;
use crate::check::diagnostics::{Diagnostic, Label};
use crate::check::manifest::{Manifest, PackageCheck};
use crate::world::SystemWorld;

pub fn check(diags: &mut Diagnostics, manifest: &Manifest, world: &SystemWorld) {
    // Avoid noisy diagnostics, if the user didn't specify any other targets.
    let omit_target = manifest
        .targets()
        .iter()
        .map(|t| t.val)
        .eq([PackageCheck::DEFAULT_TARGET]);

    let mut deduped: IndexMap<SourceDiagnostic, SmallVec<[Target; 3]>> = IndexMap::new();
    for target in manifest.targets() {
        let (errors, warnings) = match target.val {
            Target::Paged => compile::<PagedDocument>(world),
            Target::Html => compile::<HtmlDocument>(world),
            Target::Bundle => compile::<Bundle>(world),
        };
        for diag in errors.into_iter().chain(warnings) {
            deduped.entry(diag).or_default().push(target.val);
        }
    }

    diags.emit_many(convert_diagnostics(world, omit_target, deduped));
}

fn compile<T: Output>(world: &SystemWorld) -> (EcoVec<SourceDiagnostic>, EcoVec<SourceDiagnostic>) {
    let result = typst::compile::<T>(world);
    (result.output.err().unwrap_or_default(), result.warnings)
}

fn convert_diagnostics<'a>(
    world: &'a SystemWorld,
    omit_target: bool,
    diags: IndexMap<SourceDiagnostic, SmallVec<[Target; 3]>>,
) -> impl Iterator<Item = Diagnostic> + 'a {
    const IGNORED: [&str; 3] = [
        "unknown font family:",
        "html export is under active development and incomplete",
        "bundle export is experimental",
    ];

    diags
        .into_iter()
        .filter(|(d, _)| !IGNORED.iter().any(|ignored| d.message.starts_with(ignored)))
        .map(move |(diagnostic, targets)| {
            let severity = diagnostic.severity.into();
            let code = match diagnostic.severity {
                Severity::Error => Code::CompileError,
                Severity::Warning => Code::CompileWarning(diagnostic.message.clone()),
            };

            let targets = std::fmt::from_fn(|f| {
                if omit_target {
                    return Ok(());
                }
                f.write_str("[")?;
                for (i, target) in targets.iter().enumerate() {
                    if i > 0 {
                        f.write_str(", ")?;
                    }
                    f.write_str(match target {
                        Target::Paged => "paged",
                        Target::Html => "html",
                        Target::Bundle => "bundle",
                    })?
                }
                f.write_str("]")
            });
            Diagnostic::new(severity, code)
                .with_message(format!(
                    "Compile {severity}{targets}:\n{}",
                    diagnostic.message
                ))
                .with_hints(diagnostic.hints.iter().map(|s| s.v.to_string()))
                .with_label(Label::for_span(world, diagnostic.span))
        })
}
