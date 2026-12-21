use std::fmt::Write as _;
use std::ops::Range;
use std::str::Utf8Error;

use codespan_reporting::files::Files;
use codespan_reporting::term;
use termcolor::{Color, ColorSpec, WriteColor};
use tracing::error;
use typst::World;
use typst::diag::FileError;
use typst::syntax::FileId;
use typst::syntax::{Lines, VirtualRoot};

use crate::check::codes::{CodeType, Output, Overridable, SelectorType};
use crate::check::diagnostics::{Diagnostic, Docs, Severity};
use crate::workspace::SpecOrPath;
use crate::world::SystemWorld;

#[derive(Copy, Clone, Eq, PartialEq)]
pub enum Show {
    Denied,
    Allowed,
    All,
}

impl Show {
    fn allowed(self) -> bool {
        match self {
            Show::Allowed | Show::All => true,
            Show::Denied => false,
        }
    }

    fn denied(self) -> bool {
        match self {
            Show::Denied | Show::All => true,
            Show::Allowed => false,
        }
    }
}

/// Print a check header for a package to the writer.
pub fn write_header(
    mut w: impl WriteColor,
    spec_or_path: &SpecOrPath,
    show: Show,
) -> std::io::Result<()> {
    w.set_color(
        ColorSpec::new()
            .set_bold(true)
            .set_intense(true)
            .set_fg(Some(Color::Green)),
    )?;
    w.write_all(b"Checking ")?;
    w.reset()?;

    match spec_or_path {
        SpecOrPath::Spec(spec, dir) => {
            writeln!(w, "{spec}")?;

            w.set_color(
                ColorSpec::new()
                    .set_intense(true)
                    .set_fg(Some(Color::Black)),
            )?;
            if let Some(dir) = dir {
                writeln!(w, "  (resolved path `{}`)", dir.path().display())?;
            }
            w.reset()?;
        }
        SpecOrPath::Path(dir) => writeln!(w, "`{}`", dir.path().display())?,
    }

    if show == Show::Allowed {
        w.set_color(
            ColorSpec::new()
                .set_intense(true)
                .set_fg(Some(Color::Black)),
        )?;
        writeln!(w, "  (only showing allowed diagnostics)")?;
        w.reset()?;
    }

    Ok(())
}

/// Print output to the writer.
pub fn write_output(
    mut w: impl WriteColor,
    world: &SystemWorld,
    output: &Output,
    show: Show,
) -> std::io::Result<()> {
    if show.allowed() {
        for diag in output.allowed.all().rev() {
            write_diagnostic(&mut w, world, diag, true)?;
        }
    }

    if show.denied() {
        for diag in output.denied.all().rev() {
            write_diagnostic(&mut w, world, diag, false)?;
        }
    }

    write_allowed_count(&mut w, output, show, Severity::Error)?;
    w.write_all(b", ")?;
    write_allowed_count(&mut w, output, show, Severity::Warning)?;
    w.write_all(b", and ")?;
    write_allowed_count(&mut w, output, show, Severity::Note)?;
    w.write_all(b"\n")?;

    if output.has_overridable() {
        w.set_color(
            ColorSpec::new()
                .set_bold(true)
                .set_intense(true)
                .set_fg(Some(Color::Cyan)),
        )?;
        w.write_all(b"hint")?;
        w.reset()?;
        w.write_all(b": Some diagnostics are overridable. See: ")?;
        w.set_color(ColorSpec::new().set_underline(true))?;
        writeln!(w, "{}", Docs::PACKAGE_CHECK_LINTS)?;
        w.reset()?;
    }

    w.write_all(b"\n")?;

    Ok(())
}

fn write_allowed_count(
    mut w: impl WriteColor,
    output: &Output,
    show: Show,
    severity: Severity,
) -> std::io::Result<()> {
    let denied = output.denied.get(severity).len();
    let mut allowed = output.allowed.get(severity).len();

    write!(w, "{denied}")?;

    if show.allowed() && allowed > 0 {
        w.set_color(
            ColorSpec::new()
                .set_intense(true)
                .set_fg(Some(Color::Black)),
        )?;
        write!(w, "[+{allowed} allowed]")?;
        w.reset()?;
    } else {
        allowed = 0;
    }

    let plural = if denied + allowed != 1 { "s" } else { "" };
    write!(w, " {severity}{plural}")?;

    Ok(())
}

/// Print output to the writer.
pub fn write_diagnostic(
    mut writer: impl WriteColor,
    world: &SystemWorld,
    diagnostic: &Diagnostic,
    allowed: bool,
) -> std::io::Result<()> {
    if allowed {
        writer.set_color(ColorSpec::new().set_bold(true).set_fg(Some(Color::Cyan)))?;
        writer.write_all(b"[allowed] ")?;
        writer.reset()?;
    } else if diagnostic.code.ty().overridable() != Overridable::Never {
        writer.set_color(ColorSpec::new().set_bold(true).set_fg(Some(Color::Cyan)))?;
        writer.write_all(b"[overridable] ")?;
        writer.reset()?;
    }

    // Temporary buffer, in case resolving the label fails.
    let mut w = match writer.supports_color() {
        true => termcolor::Buffer::ansi(),
        false => termcolor::Buffer::no_color(),
    };

    let config = term::Config {
        tab_width: 2,
        ..Default::default()
    };

    let mut diag = diagnostic.into();
    if let Err(err) = term::emit_to_write_style(&mut w, &config, world, &diag) {
        if let CodespanError::Io(io) = err {
            return Err(io);
        }

        // Formatting diagnostics should only fail, if there was an
        // issue reading the file or the span of inside the file.
        error!("Failed to resolve label ({err}):\n{diag:#?}");
        if let Some(label) = diagnostic.label {
            add_filename_to_message(&mut w, &mut diag.message, label.file);
        }
        diag.labels.clear();
        w.clear();

        if let Err(err) = term::emit_to_write_style(&mut w, &config, world, &diag) {
            match err {
                CodespanError::Io(err) => return Err(err),
                _ => panic!("unexpected error writing diagnostic ({err})"),
            }
        }
    }

    writer.write_all(w.as_slice())?;

    Ok(())
}

/// Add the filename to the diagnostic message directly.
fn add_filename_to_message(w: impl WriteColor, message: &mut String, file: FileId) {
    if w.supports_color() {
        message.push_str("\n \x1b[36m┌─\x1b[0m ");
    } else {
        message.push_str("\n ┌─ ");
    }
    write!(message, "{}", file_name(file)).ok();
    if w.supports_color() {
        message.push_str("\n \x1b[36m│\x1b[0m");
    } else {
        message.push_str("\n │");
    }
}

/// Print this diagnostic as a fatal error to the writer.
pub fn write_fatal_error(mut w: impl WriteColor, diag: &Diagnostic) -> std::io::Result<()> {
    w.set_color(
        ColorSpec::new()
            .set_bold(true)
            .set_intense(true)
            .set_fg(Some(Color::Red)),
    )?;
    write!(w, "fatal error [{}]", diag.code.ty())?;
    w.reset()?;
    if let Some(label) = diag.label {
        write!(w, " in `{}`", label.file.vpath().get_without_slash())?;
    }
    writeln!(w, ": {}", diag.format_message_with_hints())
}

pub fn write_lints(mut w: impl WriteColor) -> std::io::Result<()> {
    writeln!(w, "These are all overridable lints.")?;
    w.write_all(b"See: ")?;
    w.set_color(ColorSpec::new().set_underline(true))?;
    writeln!(w, "{}", Docs::PACKAGE_CHECK_LINTS)?;
    w.reset()?;

    for (ty, scope) in [
        (SelectorType::Project, "Project"),
        (SelectorType::File, "File"),
        (SelectorType::Text, "Text"),
    ] {
        writeln!(w, "\n{scope} level")?;

        for code in CodeType::variants() {
            if code.overridable().selector_type() == Some(ty) {
                w.set_color(ColorSpec::new().set_fg(Some(Color::Cyan)))?;
                writeln!(w, "  {code}")?;
                w.reset()?;
            }
        }
    }

    Ok(())
}

type CodespanResult<T> = Result<T, CodespanError>;
type CodespanError = codespan_reporting::files::Error;

impl<'a> Files<'a> for SystemWorld {
    type FileId = FileId;
    type Name = String;
    type Source = Lines<String>;

    fn name(&'a self, id: FileId) -> CodespanResult<Self::Name> {
        Ok(file_name(id))
    }

    fn source(&'a self, id: FileId) -> CodespanResult<Self::Source> {
        lines(self, id)
    }

    fn line_index(&'a self, id: FileId, given: usize) -> CodespanResult<usize> {
        let lines = lines(self, id)?;
        lines
            .byte_to_line(given)
            .ok_or_else(|| CodespanError::IndexTooLarge {
                given,
                max: lines.len_bytes(),
            })
    }

    fn line_range(&'a self, id: FileId, given: usize) -> CodespanResult<Range<usize>> {
        let lines = lines(self, id)?;
        lines
            .line_to_range(given)
            .ok_or_else(|| CodespanError::LineTooLarge {
                given,
                max: lines.len_lines(),
            })
    }

    fn column_number(&'a self, id: FileId, _: usize, given: usize) -> CodespanResult<usize> {
        let lines = lines(self, id)?;
        lines.byte_to_column(given).ok_or_else(|| {
            let max = lines.len_bytes();
            if given <= max {
                CodespanError::InvalidCharBoundary { given }
            } else {
                CodespanError::IndexTooLarge { given, max }
            }
        })
    }
}

fn file_name(id: FileId) -> String {
    let vpath = id.vpath();
    if let VirtualRoot::Package(package) = id.root() {
        format!("{package}{}", vpath.get_with_slash())
    } else {
        vpath.get_without_slash().into()
    }
}

fn lines(world: &SystemWorld, id: FileId) -> CodespanResult<Lines<String>> {
    let file = world.file(id).map_err(|err| match err {
        FileError::NotFound(_) => CodespanError::FileMissing,
        other => CodespanError::Io(std::io::Error::other(other)),
    })?;

    match file.lines() {
        Ok(lines) => Ok(lines),
        Err(Utf8Error { .. }) => {
            // HACK: Allow reporting errors on files that are not UTF-8. The
            // error range should always be 0..0 for this to work.
            Ok(Lines::new(String::new()))
        }
    }
}

#[cfg(test)]
mod tests {
    use typst::Features;
    use typst::syntax::{FileId, RootedPath, VirtualPath, VirtualRoot};
    use typst_kit::files::FsRoot;

    use crate::check::Exclude;
    use crate::check::codes::Code;
    use crate::check::diagnostics::{Diagnostic, Label};
    use crate::check::files::Ignored;
    use crate::cli::write_diagnostic;
    use crate::workspace::{System, Workspace};
    use crate::world::SystemWorld;

    #[test]
    fn invalid_label() {
        let mut buf = termcolor::Buffer::no_color();
        let diag = Diagnostic::error(Code::SrcKebabCase("_abc".into()))
            .with_message("Not kebab case")
            .with_hint("Very useful")
            .with_label(Label::new(
                FileId::new(RootedPath::new(
                    VirtualRoot::Project,
                    VirtualPath::new("file/that/doesn't/exist.typ").unwrap(),
                )),
                0..0,
            ));
        let world = SystemWorld::new(
            VirtualPath::new("main.typ").unwrap(),
            Workspace::new(System::SANDBOXED),
            crate::world::WorldRoot::Package(FsRoot::new("tests/local".into())),
            Features::none(),
            None,
            Exclude::empty(),
            Ignored::empty(),
        );
        write_diagnostic(&mut buf, &world, &diag, true).unwrap();
        let message = String::from_utf8(buf.into_inner()).unwrap();
        pretty_assertions::assert_eq!(
            "[allowed] error[src/kebab-case]: Not kebab case\n \
              ┌─ file/that/doesn't/exist.typ\n \
              │\n \
              = hint: Very useful\n\n",
            message,
        );
    }
}
