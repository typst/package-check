use std::borrow::Borrow;

use indexmap::IndexMap;
use smallvec::SmallVec;
use typst::diag::{Severity, SourceDiagnostic};
use typst::ecow::{EcoString, EcoVec};
use typst::foundations::{Output, Target};
use typst::syntax::{SyntaxMode, VirtualRoot};
use typst::{World, WorldExt};
use typst_bundle::Bundle;
use typst_html::HtmlDocument;
use typst_layout::PagedDocument;

use crate::check::Diagnostics;
use crate::check::codes::Code;
use crate::check::diagnostics::{Diagnostic, Docs, Label};
use crate::check::manifest::{Manifest, PackageCheck};

pub fn check(diags: &mut Diagnostics, manifest: &Manifest, world: &impl World, comp: Compile) {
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

    let iter = deduped
        .iter()
        .map(|(diag, targets)| (diag, (!omit_target).then_some(targets.as_slice())));
    diags.emit_many(
        convert_diagnostics(world, comp, iter).map(|diag| match comp {
            Compile::Entrypoint => diag,
            Compile::ReadmeExample(..) => diag.with_hint(
                "If this example isn't supposed to be compiled, \
                 you can tag it as `no-run` or `ignore`",
            ),
        }),
    );
}

fn compile<T: Output>(world: &impl World) -> (EcoVec<SourceDiagnostic>, EcoVec<SourceDiagnostic>) {
    let result = typst::compile::<T>(world);
    (result.output.err().unwrap_or_default(), result.warnings)
}

#[derive(Copy, Clone)]
pub enum Compile {
    /// Package or template.
    Entrypoint,
    /// A readme example.
    ReadmeExample(SyntaxMode, bool),
}

impl Compile {
    fn error(self) -> Code {
        match self {
            Compile::Entrypoint => Code::CompileError,
            Compile::ReadmeExample(..) => Code::ReadmeExampleError,
        }
    }

    fn warning(self, message: EcoString) -> Code {
        match self {
            Compile::Entrypoint => Code::CompileWarning(message),
            Compile::ReadmeExample(..) => Code::ReadmeExampleWarning(message),
        }
    }
}

impl std::fmt::Display for Compile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Compile::Entrypoint => "Compile",
            Compile::ReadmeExample(mode, _) => match mode {
                SyntaxMode::Markup => "Readme example",
                SyntaxMode::Math => "Readme math example",
                SyntaxMode::Code => "Readme code example",
            },
        })
    }
}

pub fn convert_diagnostics<'a, W, I, D>(
    world: &'a W,
    comp: Compile,
    diags: I,
) -> impl Iterator<Item = Diagnostic> + use<'a, W, I, D>
where
    W: World,
    I: IntoIterator<Item = (D, Option<&'a [Target]>)>,
    D: Borrow<SourceDiagnostic>,
{
    const IGNORED: [&str; 3] = [
        "unknown font family:",
        "html export is under active development and incomplete",
        "bundle export is experimental",
    ];

    diags.into_iter().filter_map(move |(diag, targets)| {
        let diag = diag.borrow();
        if IGNORED
            .iter()
            .any(|ignored| diag.message.starts_with(ignored))
        {
            return None;
        }

        let severity = diag.severity.into();
        let code = match diag.severity {
            Severity::Error => comp.error(),
            Severity::Warning => comp.warning(diag.message.clone()),
        };

        let targets = std::fmt::from_fn(|f| {
            let Some(targets) = targets else {
                return Ok(());
            };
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

        let trace = diag.trace.iter().filter_map(|point| {
            let id = point.span.id()?;
            let range = world.range(point.span)?;
            let name = if let VirtualRoot::Package(package) = id.root() {
                format!("{package}{}", id.vpath().get_with_slash())
            } else {
                id.vpath().get_without_slash().into()
            };
            let file = world.file(id).ok()?;
            let lines = file.lines().ok()?;
            let line_nr = lines.byte_to_line(range.start)? + 1;
            let col_nr = lines.byte_to_column(range.start)? + 1;
            Some(format!("{} at {name}:{line_nr}:{col_nr}", point.v))
        });

        let mut diag = Diagnostic::new(severity, code)
            .with_message(format!("{comp} {severity}{targets}:\n{}", diag.message))
            .with_trace(trace)
            .with_hints(diag.hints.iter().map(|s| s.v.to_string()))
            .with_label(Label::for_span(world, diag.span));

        match comp {
            Compile::Entrypoint => (),
            Compile::ReadmeExample(_, inferred) => {
                if inferred {
                    diag = diag.with_hint(
                        "This code block was inferred to be Typst markup \
                             because no language tag was specified.",
                    )
                }
                diag = diag.with_docs_link(Docs::DOCS_README_EXAMPLES)
            }
        };

        Some(diag)
    })
}
