use std::fmt::Display;
use std::range::Range;

use typst::ecow::EcoVec;
use typst::syntax::{DiagSpan, FileId, RootedPath, VirtualRoot};
use typst::{World, WorldExt};

use crate::check::codes::Code;
use crate::check::path::PackagePath;
use crate::check::toml::{TomlKey, TomlPath};

pub type Result<T> = std::result::Result<T, Diagnostic>;

pub trait TryExt<T> {
    fn error(self, code: Code, message: impl Into<String>) -> Result<T>;
}

impl<T, E: Display> TryExt<T> for std::result::Result<T, E> {
    fn error(self, code: Code, message: impl Into<String>) -> Result<T> {
        match self {
            std::result::Result::Ok(t) => Ok(t),
            std::result::Result::Err(err) => Err(Diagnostic::error(code)
                .with_message(message)
                .with_hint(err.to_string())),
        }
    }
}

impl<T> TryExt<T> for Option<T> {
    fn error(self, code: Code, message: impl Into<String>) -> Result<T> {
        match self {
            Option::Some(t) => Ok(t),
            Option::None => Err(Diagnostic::error(code).with_message(message)),
        }
    }
}

pub type EmittableResult<'d, T> = std::result::Result<T, EmittableDiagnostic<'d>>;

pub trait MaybeEmit<T> {
    fn maybe_emit(self) -> Option<T>;
}

impl<T> MaybeEmit<T> for EmittableResult<'_, T> {
    fn maybe_emit(self) -> Option<T> {
        match self {
            Ok(val) => Some(val),
            Err(e) => {
                e.diags.emit(e.diag);
                None
            }
        }
    }
}

pub struct EmittableDiagnostic<'d> {
    diags: &'d mut Diagnostics,
    diag: Diagnostic,
}

impl<'d> EmittableDiagnostic<'d> {
    pub fn new(diags: &'d mut Diagnostics, diag: Diagnostic) -> Self {
        Self { diags, diag }
    }
}

impl From<EmittableDiagnostic<'_>> for Diagnostic {
    fn from(value: EmittableDiagnostic<'_>) -> Self {
        value.diag
    }
}

#[derive(Default, Debug)]
pub struct Diagnostics {
    errors: Vec<Diagnostic>,
    warnings: Vec<Diagnostic>,
    notes: Vec<Diagnostic>,
}

impl Diagnostics {
    pub fn maybe_emit<T>(&mut self, maybe_err: Result<T>) -> Option<T> {
        match maybe_err {
            Ok(v) => Some(v),
            Err(e) => {
                self.emit(e);
                None
            }
        }
    }

    pub fn emit(&mut self, d: Diagnostic) {
        tracing::debug!("Emitting: {:?}", &d);
        match d.severity {
            Severity::Error => self.errors.push(d),
            Severity::Warning => self.warnings.push(d),
            Severity::Note => self.notes.push(d),
        }
    }

    pub fn emit_many(&mut self, ds: impl IntoIterator<Item = Diagnostic>) {
        for d in ds {
            self.emit(d)
        }
    }

    pub fn split_off<F>(&mut self, mut f: F) -> Self
    where
        F: FnMut(&Diagnostic) -> bool,
    {
        let mut split_off = Self::default();

        let mut split = |diags: &mut Vec<Diagnostic>| {
            *diags = std::mem::take(diags)
                .into_iter()
                .filter_map(|diag| match f(&diag) {
                    false => Some(diag),
                    true => {
                        split_off.emit(diag);
                        None
                    }
                })
                .collect();
        };

        split(&mut self.errors);
        split(&mut self.warnings);
        split(&mut self.notes);

        split_off
    }

    pub fn extend(&mut self, mut other: Self, dir_prefix: &PackagePath) {
        let fix_labels = |diag: &mut Diagnostic| {
            if let Some(label) = &mut diag.label
                && *label.file.root() == VirtualRoot::Project
            {
                let path = dir_prefix
                    .virtual_path()
                    .join(label.file.vpath().get_without_slash())
                    .expect("joining two virutal paths shouldn't fail");
                label.file = FileId::new(RootedPath::new(VirtualRoot::Project, path))
            }
        };

        other.errors.iter_mut().for_each(fix_labels);
        self.errors.extend(other.errors);

        other.warnings.iter_mut().for_each(fix_labels);
        self.warnings.extend(other.warnings);

        other.notes.iter_mut().for_each(fix_labels);
        self.notes.extend(other.notes);
    }

    pub fn errors(&self) -> &[Diagnostic] {
        &self.errors
    }

    pub fn warnings(&self) -> &[Diagnostic] {
        &self.warnings
    }

    pub fn notes(&self) -> &[Diagnostic] {
        &self.notes
    }

    pub fn get(&self, severity: Severity) -> &[Diagnostic] {
        match severity {
            Severity::Error => &self.errors,
            Severity::Warning => &self.warnings,
            Severity::Note => &self.notes,
        }
    }

    pub fn all(&self) -> impl DoubleEndedIterator<Item = &Diagnostic> {
        self.errors
            .iter()
            .chain(self.warnings.iter())
            .chain(self.notes.iter())
    }

    pub fn len(&self) -> usize {
        self.errors.len() + self.warnings.len() + self.notes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[must_use = "make sure to `emit()` the diagnostic"]
#[derive(Debug, Eq, PartialEq)]
pub struct Diagnostic {
    pub severity: Severity,
    pub code: Code,
    pub label: Option<Label>,
    pub message: String,
    /// The trace, hints, and doc links.
    additional: EcoVec<String>,
    /// The index at which the trace points end and the first first hint starts.
    trace_end: usize,
    /// The index of the first hint that is a docs link.
    docs_links_start: usize,
}

impl Diagnostic {
    pub fn new(severity: Severity, code: Code) -> Self {
        Self {
            severity,
            code,
            label: None,
            message: String::new(),
            additional: EcoVec::new(),
            trace_end: 0,
            docs_links_start: 0,
        }
    }

    pub fn error(code: Code) -> Self {
        Self::new(Severity::Error, code)
    }

    pub fn warn(code: Code) -> Self {
        Self::new(Severity::Warning, code)
    }

    pub fn note(code: Code) -> Self {
        Self::new(Severity::Note, code)
    }

    pub fn with_message(mut self, message: impl Into<String>) -> Self {
        self.message = message.into();
        self
    }

    pub fn with_label(mut self, label: impl Into<Option<Label>>) -> Self {
        self.label = label.into();
        self
    }

    pub fn with_trace(mut self, trace: impl IntoIterator<Item = String>) -> Self {
        for hint in trace {
            self.additional.insert(self.trace_end, hint);
            self.trace_end += 1;
            self.docs_links_start += 1;
        }
        self
    }

    pub fn with_hints(mut self, hints: impl IntoIterator<Item = String>) -> Self {
        for hint in hints {
            self.additional.insert(self.docs_links_start, hint);
            self.docs_links_start += 1;
        }
        self
    }

    pub fn with_hint(mut self, hint: impl Into<String>) -> Self {
        self.additional
            .insert(self.docs_links_start, hint.into());
        self.docs_links_start += 1;
        self
    }

    pub fn with_docs_link(mut self, link: &'static str) -> Self {
        self.additional.push(format!("See {link}"));
        self
    }

    /// Whether the hints contain any doc links.
    pub fn has_docs_links(&self) -> bool {
        self.docs_links_start < self.additional.len()
    }

    /// Returns an iterator over the hints and any [`Self::docs_links`].
    pub fn trace(&self) -> impl Iterator<Item = &str> {
        self.additional[..self.trace_end].iter().map(String::as_str)
    }

    /// Returns an iterator over the hints and any [`Self::docs_links`].
    pub fn hints(&self) -> impl Iterator<Item = &str> {
        self.additional[self.trace_end..].iter().map(String::as_str)
    }

    pub fn emit(self, diags: &mut Diagnostics) {
        diags.emit(self);
    }

    /// Combine the message and hints.
    pub fn format_message_with_hints(&self) -> String {
        let mut buf = format!("{}\n", self.message);
        for point in self.trace() {
            write_multiline(&mut buf, point, "= ", "  ").ok();
        }
        for hint in self.hints() {
            write_multiline(&mut buf, hint, "= hint: ", "  ").ok();
        }
        buf
    }
}

pub fn write_multiline(
    mut f: impl std::fmt::Write,
    message: &str,
    first_prefix: &'static str,
    other_prefixes: &'static str,
) -> std::fmt::Result {
    for (i, line) in message.lines().enumerate() {
        let prefix = if i == 0 { first_prefix } else { other_prefixes };
        writeln!(f, "{prefix}{line}")?;
    }
    Ok(())
}

impl From<&Diagnostic> for codespan_reporting::diagnostic::Diagnostic<FileId> {
    fn from(diag: &Diagnostic) -> Self {
        codespan_reporting::diagnostic::Diagnostic {
            severity: diag.severity.into(),
            code: Some(diag.code.ty().to_string()),
            message: diag.message.clone(),
            labels: diag
                .label
                .map(|l| codespan_reporting::diagnostic::Label::primary(l.file, l.range))
                .into_iter()
                .collect(),
            notes: diag
                .trace()
                .map(String::from)
                .chain(diag.hints().map(|hint| format!("hint: {hint}")))
                .collect(),
        }
    }
}

#[derive(Debug, Copy, Clone, Eq, PartialEq, Ord, PartialOrd)]
pub enum Severity {
    Error,
    Warning,
    Note,
}

impl Severity {
    pub fn as_str(self) -> &'static str {
        match self {
            Severity::Error => "error",
            Severity::Warning => "warning",
            Severity::Note => "note",
        }
    }
}

impl std::fmt::Display for Severity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl From<typst::diag::Severity> for Severity {
    fn from(value: typst::diag::Severity) -> Self {
        match value {
            typst::diag::Severity::Error => Self::Error,
            typst::diag::Severity::Warning => Self::Warning,
        }
    }
}

impl From<Severity> for codespan_reporting::diagnostic::Severity {
    fn from(value: Severity) -> Self {
        match value {
            Severity::Error => codespan_reporting::diagnostic::Severity::Error,
            Severity::Warning => codespan_reporting::diagnostic::Severity::Warning,
            Severity::Note => codespan_reporting::diagnostic::Severity::Note,
        }
    }
}

#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub struct Label {
    pub file: FileId,
    pub range: Range<usize>,
}

impl Label {
    pub fn new(file: FileId, range: impl Into<Range<usize>>) -> Self {
        Self {
            file,
            range: range.into(),
        }
    }

    /// Create a label for a span.
    pub fn for_span(world: &impl World, span: impl Into<DiagSpan>) -> Option<Self> {
        let span = span.into();
        Some(Label::new(span.id()?, world.range(span)?))
    }
}

/// Having this as a struct, not a module, is more convenient for auto-imports.
pub struct Docs;

macro_rules! docs {
    ($base:literal; $($name:ident = $path:literal)+) => {
        impl Docs {
            $(pub const $name: &str = concat!($base, $path);)+

            pub const ALL: &[&str] = &[
                $(Self::$name,)+
            ];
        }
    }
}

docs! {
    "https://github.com/typst/packages/blob/c18e586/docs/";

    MANIFEST               = "manifest.md"
    PACKAGE                = "manifest.md#package-metadata"
    NAMING_RULES           = "manifest.md#naming-rules"
    DESCRIPTION            = "manifest.md#writing-a-good-description"
    TEMPLATE               = "manifest.md#templates"
    THIRD_PARTY_META       = "manifest.md#third-party-metadata"
    PACKAGE_CHECK          = "manifest.md#package-check"
    PACKAGE_CHECK_LINTS    = "manifest.md#lints"
    PACKAGE_CHECK_TARGETS  = "manifest.md#targets"
    WHAT_TO_EXCLUDE        = "tips.md#what-to-commit-what-to-exclude"
    SPEC_IMPORTS           = "typst.md#use-package-specifications-in-imports"
    CODE_STYLE             = "typst.md#writing-high-quality-typst-files"
    LICENSE                = "licensing.md"
    DOCS                   = "documentation.md"
    DOCS_README_EXAMPLES   = "documentation.md#examples"
    DOCS_LINKING_RESOURCES = "documentation.md#linking-resources"
    DOCS_IMAGE_ALT         = "documentation.md#alternative-descriptions-for-images"
    DOCS_GFM               = "documentation.md#differences-from-standard-markdown"
    FONTS_NOT_ALLOWED      = "resources.md#fonts-are-not-supported-in-packages"
    SIZE                   = "files.md#package-size"
}

impl Docs {
    pub fn for_manifest_path(path: &TomlPath) -> &'static str {
        match path.root() {
            "package" => Docs::PACKAGE,
            "template" => Docs::TEMPLATE,
            "tool" => {
                if path.nth(1).and_then(TomlKey::str) == Some("package-check") {
                    if path.nth(2).and_then(TomlKey::str) == Some("targets") {
                        Docs::PACKAGE_CHECK_TARGETS
                    } else if path.nth(2).and_then(TomlKey::str) == Some("lints") {
                        Docs::PACKAGE_CHECK_LINTS
                    } else {
                        Docs::PACKAGE_CHECK
                    }
                } else {
                    Docs::THIRD_PARTY_META
                }
            }
            _ => Docs::MANIFEST,
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::check::diagnostics::Docs;

    #[tokio::test]
    async fn validate_urls() {
        let tasks = Docs::ALL
            .iter()
            .map(|url| {
                tokio::task::spawn(async move {
                    reqwest::get(*url)
                        .await
                        .and_then(|res| res.error_for_status())
                        .unwrap();
                })
            })
            .collect::<Vec<_>>();
        for task in tasks {
            task.await.unwrap();
        }
    }
}
