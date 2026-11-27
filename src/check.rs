use crate::check::codes::Code;
use crate::check::diagnostics::Diagnostic;
use crate::check::files::{Files, Ignored};
use crate::check::manifest::{Manifest, Worlds};
use crate::check::readme::Readme;
use crate::workspace::{SpecOrPath, Workspace};

pub mod codes;
mod compile;
pub mod diagnostics;
pub mod files;
mod imports;
mod kebab_case;
mod manifest;
mod path;
mod readme;
mod toml;
pub mod urls;

pub use diagnostics::{Diagnostics, Result, TryExt};
pub use manifest::Exclude;

pub struct Checks {
    pub worlds: Worlds,
    pub manifest: Manifest,
    pub readme: Option<Readme>,
    pub files: Files,
}

pub async fn all_checks(
    workspace: &Workspace,
    spec_or_path: SpecOrPath,
    offline: bool,
) -> Result<(Checks, Diagnostics)> {
    let (checks, mut diags) = offline_checks(workspace, spec_or_path)?;
    if !offline {
        // TODO: consider checking a fixed number of readme links.
        urls::check(&mut diags, &checks.manifest).await;
    }

    diags.sort();

    Ok((checks, diags))
}

pub fn offline_checks(
    workspace: &Workspace,
    spec_or_path: SpecOrPath,
) -> Result<(Checks, Diagnostics)> {
    let mut diags = Diagnostics::default();

    let (package_spec, package_dir) = match spec_or_path {
        SpecOrPath::Path(dir) => (None, dir),
        SpecOrPath::Spec(spec, Some(dir)) => (Some(spec), dir),
        SpecOrPath::Spec(spec, None) => {
            let hint = if workspace.system().data().is_none() {
                Some("The local package path is unset".to_string())
            } else {
                None
            };
            return Err(Diagnostic::error(Code::SpecResolve)
                .with_message(format!("Failed to resolve package specification `{spec}`"))
                .with_hints(hint));
        }
    };

    let (manifest, worlds) =
        manifest::check(workspace, &package_dir, &mut diags, package_spec.as_ref())?;

    let res = readme::check(workspace, &worlds.package, &mut diags);
    let readme = diags.maybe_emit(res);

    let files = files::check(&mut diags, &package_dir, &manifest, &readme);

    let mut worlds = worlds.map(|w| w.with_ignored(files.ignored.clone()));

    compile::check(&mut diags, &manifest, &worlds.package);
    kebab_case::check_project(&mut worlds.package, &mut diags);
    if let Some(template_world) = &mut worlds.template {
        let mut template_diags = Diagnostics::default();
        compile::check(&mut template_diags, &manifest, template_world);
        kebab_case::check_project(template_world, &mut template_diags);

        let template_dir = template_world
            .root()
            .relative_template_dir()
            .expect("template dir");
        diags.extend(template_diags, template_dir);
    }

    // Clear the exclude, so reading excluded files doesn't error. Otherwise
    // checking or later on reading some files to report diagnostics might fail.
    let worlds = worlds.map(|w| {
        w.with_exclude(Exclude::empty())
            .with_ignored(Ignored::empty())
    });

    let res = imports::check(&mut diags, workspace, &worlds.package, &package_dir);
    diags.maybe_emit(res);

    diags.sort();

    let checks = Checks {
        worlds,
        manifest,
        readme,
        files,
    };
    Ok((checks, diags))
}
