use crate::check::codes::Code;
use crate::check::compile::Compile;
use crate::check::diagnostics::Diagnostic;
use crate::check::files::Files;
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

    // Collect and parse files.
    let manifest = manifest::check(&mut diags, &package_dir, package_spec)?;
    let readme = readme::check(&mut diags, &package_dir);
    let files = files::collect(&mut diags, &package_dir, &manifest);
    let worlds = Worlds::new(workspace, &package_dir, &manifest, &files);

    // Compile package, template, and examples.
    compile::check(&mut diags, &manifest, &worlds.package, Compile::Entrypoint);
    if let Some(world) = &worlds.template {
        let mut template_diags = Diagnostics::default();
        compile::check(&mut template_diags, &manifest, world, Compile::Entrypoint);

        let template_dir = manifest.template_path().expect("template dir");
        diags.extend(template_diags, template_dir);
    }

    // Readme examples may read excluded files directly, but not through the
    // package world.
    let worlds = worlds.map(|w| w.for_examples());
    for example in readme.iter().flat_map(|r| r.examples.iter()) {
        readme::check_example(&mut diags, &manifest, &worlds.package, example);
    }

    // Clear the exclude, so reading excluded/ignored files doesn't error.
    let worlds = worlds.map(|w| w.with_empty_exclude_and_ignore());

    files::check(&mut diags, &worlds.package, &manifest, &readme, &files);

    let checks = Checks {
        worlds,
        manifest,
        readme,
        files,
    };
    Ok((checks, diags))
}
