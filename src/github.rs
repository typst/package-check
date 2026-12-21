use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fmt::Write;
use std::io::Write as _;
use std::path::{Component, Path, PathBuf};

use codespan_reporting::files::Files;
use indexmap::map::Entry;
use indexmap::{IndexMap, IndexSet};
use jwt_simple::prelude::*;
use tracing::{debug, warn};
use typst::syntax::VirtualRoot;
use typst::syntax::package::{PackageSpec, PackageVersion, VersionlessPackageSpec};

use crate::check::codes::{self, Code, CodeType, Output};
use crate::check::diagnostics::{Diagnostic, Docs, Severity};
use crate::check::{Result, TryExt, all_checks};
use crate::cli;
use crate::github::api::app::{Application, ApplicationId};
use crate::github::api::check::{Annotation, AnnotationLevel, CheckRun, CheckRunOutput};
use crate::github::api::pr::{Comment, PullRequest, PullRequestUpdate};
use crate::github::api::{AuthInstallation, AuthJwt, GitHub, RepositoryId};
use crate::github::git::PackagesRepo;
use crate::workspace::{FsPackagesExt, Workspace};
use crate::world::SystemWorld;

pub mod api;
pub mod git;

const MAX_ANNOTATIONS: usize = 50;
const COMMENT_TAG_AUTHOR: &str = "<!-- package-check-comment-author -->";
const COMMENT_TAG_EXPLANATION: &str = "<!-- package-check-comment-explanation -->";
const COMMENT_TAG_REVIEW: &str = "<!-- package-check-comment-review -->";

/// Application configuration, read from .env file.
#[derive(Clone)]
pub struct AppState {
    pub private_key: String,
    pub app: ApplicationId,
    pub workspace: Workspace,
}

impl AppState {
    #[expect(clippy::result_unit_err)]
    pub fn github_api_client(&self) -> std::result::Result<GitHub<AuthJwt>, ()> {
        let Ok(private_key) = RS256KeyPair::from_pem(&self.private_key) else {
            warn!("The private key in the .env file cannot be parsed as PEM.");
            return Err(());
        };

        let claims = Claims::create(Duration::from_mins(10)).with_issuer(self.app.id);
        let Ok(token) = private_key.sign(claims) else {
            warn!("Couldn't sign JWT claims.");
            return Err(());
        };

        Ok(GitHub {
            auth: AuthJwt(token),
            req: reqwest::Client::new(),
        })
    }
}

struct Context {
    repo: RepositoryId,
    pr: PullRequest,
    app: Application,
    previous_comments: Vec<Comment>,
}

pub async fn run_action(
    workspace: &Workspace,
    packages_repo: &PackagesRepo,
    api_client: &GitHub<AuthInstallation>,
    repo: RepositoryId,
    pr: PullRequest,
    app: Application,
) -> Result<()> {
    let kind = check_pr(workspace, packages_repo, api_client, &repo, &pr).await?;

    // Fetch some more information.
    let previous_comments = api_client
        .list_pr_comments(&repo, pr.number)
        .await
        .map_err(|err| {
            Diagnostic::error(Code::GithubApiPullCommentsList).with_message(format!(
                "Failed to fetch comments for #{}: {err:?}",
                pr.number,
            ))
        })?;
    let ctx = Context {
        repo,
        pr,
        app,
        previous_comments,
    };

    // Update PR
    update_pr(api_client, &ctx, &kind).await?;

    // Review comment
    post_review_comment(api_client, &ctx, &kind).await?;

    // Authors comment
    if let PrKind::Packages(_, other_versions, different_authors, _) = kind {
        post_different_authors_comment(api_client, &ctx, different_authors).await?;
        post_name_explanation_comment(api_client, &ctx, &other_versions).await?;
    }

    Ok(())
}

#[derive(Debug)]
struct Touched {
    outside_of_packages: bool,
    /// Files that are withing `packages/`, but not recognized as package files.
    misplaced_package_files: IndexSet<PathBuf>,
    packages: IndexSet<PackageSpec>,
}

impl Touched {
    pub fn inside_of_packages(&self) -> bool {
        !self.misplaced_package_files.is_empty() || !self.packages.is_empty()
    }
}

fn touched(git_repo: &PackagesRepo) -> Result<Touched> {
    let touched_files = git_repo.files_touched_by("HEAD")?;

    let mut outside_of_packages = false;
    let mut misplaced_package_files = IndexSet::new();
    let mut packages = touched_files
        .into_iter()
        .filter_map(|file| {
            touched_package(&file)
                .map_err(|err| match err {
                    Some(misplaced) => {
                        misplaced_package_files.insert(misplaced);
                    }
                    None => outside_of_packages = true,
                })
                .ok()
        })
        .collect::<IndexSet<_>>();

    misplaced_package_files.sort();
    packages.sort_by_key(|spec| (spec.name.clone(), spec.version));

    Ok(Touched {
        outside_of_packages,
        misplaced_package_files,
        packages,
    })
}

fn touched_package(file: &Path) -> std::result::Result<PackageSpec, Option<PathBuf>> {
    let mut i = 0;
    let mut components = file.components();
    let mut next = || {
        components.next().map(|c| {
            i += 1;
            c.as_os_str()
                .to_str()
                .expect("git output has been parsed as a string")
        })
    };
    let misplaced = |i| {
        let dots = (file.components().count() > i).then_some(Component::Normal(OsStr::new("...")));
        Err(Some(file.components().take(i).chain(dots).collect()))
    };

    let Some("packages") = next() else {
        return Err(None);
    };
    let Some(namespace @ "preview") = next() else {
        return misplaced(i);
    };

    let Some(name) = next() else {
        return misplaced(i);
    };

    let Some(version) = next().and_then(|v| v.parse().ok()) else {
        return misplaced(i);
    };
    // Version must be a directory.
    if components.next().is_none() {
        return misplaced(i);
    }

    Ok(PackageSpec {
        namespace: namespace.into(),
        name: name.into(),
        version,
    })
}

enum PrKind {
    /// No changes at all.
    Empty,
    /// Changes only outside of the `packages/` directory.
    Meta,
    /// Changes both inside and outside of the `packages/` directory.
    Mixed(Touched),
    /// Changes inside the `packages/` directory, but only misplaced files.
    Misplaced(IndexSet<PathBuf>),
    /// Changes inside the `packages/` directory, with at least one correctly
    /// placed package.
    Packages(
        Touched,
        OtherPackageVersions,
        DifferentPackageAuthors,
        Vec<CheckedPackage>,
    ),
}
impl PrKind {
    /// The PR in its current state is invalid. Either because it changes too
    /// many things, or because it adds files in locations that aren't allowed.
    fn is_invalid(&self) -> bool {
        match self {
            PrKind::Empty => false,
            PrKind::Meta => false,
            PrKind::Mixed(_) => true,
            PrKind::Misplaced(_) => true,
            PrKind::Packages(touched, ..) => !touched.misplaced_package_files.is_empty(),
        }
    }
}

async fn check_pr(
    workspace: &Workspace,
    packages_repo: &PackagesRepo,
    api_client: &GitHub<AuthInstallation>,
    repo: &RepositoryId,
    pr: &PullRequest,
) -> Result<PrKind> {
    debug!("Checking PR {}", pr.number);

    let touched = touched(packages_repo)?;
    debug!("Touched: {touched:#?}");

    if touched.outside_of_packages {
        return if touched.inside_of_packages() {
            Ok(PrKind::Mixed(touched))
        } else {
            Ok(PrKind::Meta)
        };
    } else if touched.packages.is_empty() {
        return if touched.misplaced_package_files.is_empty() {
            Ok(PrKind::Empty)
        } else {
            Ok(PrKind::Misplaced(touched.misplaced_package_files))
        };
    }

    let other_versions = other_package_versions(workspace, &touched)?;
    debug!("Other package versions: {other_versions:#?}");

    let different_authors =
        different_package_authors(api_client, packages_repo, pr, repo, &other_versions).await?;
    debug!("Different authors: {different_authors:#?}");

    // Run checks in parallel.
    let mut tasks = Vec::with_capacity(touched.packages.len());
    for package in touched.packages.iter().cloned() {
        let workspace = workspace.clone();
        tasks.push(tokio::task::spawn(check_package(workspace, package)));
    }

    let mut checks = Vec::with_capacity(touched.packages.len());
    for (package, task) in touched.packages.iter().zip(tasks) {
        let (output, check_run_output) = task.await.unwrap();
        let success = output.as_ref().is_some_and(|o| o.passed());

        // Directly create the concluded check run, because sometimes newly
        // created runs aren't found by the API. Running checks for a
        // package doesn't take very long, compared to checking out the
        // repo, so this isn't really perceivable.
        debug!("Creating check run, success: {success}, output: {check_run_output:?}");
        let run = api_client
            .create_check_run(
                repo,
                package.to_string(),
                &pr.head.sha,
                success,
                check_run_output,
            )
            .await
            .error(
                Code::GithubApiCheckRunCreate,
                "Failed to create a new check run",
            )?;

        debug!("{package}: run = {run:#?}, output = {output:#?}");
        checks.push(CheckedPackage { run, output });
    }

    Ok(PrKind::Packages(
        touched,
        other_versions,
        different_authors,
        checks,
    ))
}

#[derive(Debug, Default)]
struct OtherPackageVersions(IndexMap<VersionlessPackageSpec, IndexSet<PackageVersion>>);

impl OtherPackageVersions {
    fn has_updated_package(&self) -> bool {
        self.0.iter().any(|(_, other)| !other.is_empty())
    }

    fn has_new_package(&self) -> bool {
        self.0.iter().any(|(_, other)| other.is_empty())
    }

    fn iter(&self) -> impl Iterator<Item = (&VersionlessPackageSpec, &IndexSet<PackageVersion>)> {
        self.0.iter()
    }
}

/// Package versions that haven't been added in this PR.
fn other_package_versions(
    workspace: &Workspace,
    touched: &Touched,
) -> Result<OtherPackageVersions> {
    let mut other_package_versions = IndexMap::new();

    // Read all package versions.
    for package in touched.packages.iter() {
        if let Entry::Vacant(vacant) = other_package_versions.entry(package.versionless()) {
            let repo_packages = workspace.system().data().unwrap();
            let versions = repo_packages.list_versions(&package.versionless());
            vacant.insert(versions);
        }
    }

    // Filter out packages that have been touched.
    for touched in touched.packages.iter() {
        let versions = &mut other_package_versions[&touched.versionless()];
        versions.shift_remove(&touched.version);
    }

    Ok(OtherPackageVersions(other_package_versions))
}

type DifferentPackageAuthors = IndexMap<String, Vec<(PackageSpec, usize)>>;

/// Packages that have previously been published by different authors.
async fn different_package_authors(
    api_client: &GitHub<AuthInstallation>,
    git_repo: &PackagesRepo,
    pr: &PullRequest,
    repository: &RepositoryId,
    other_versions: &OtherPackageVersions,
) -> Result<DifferentPackageAuthors> {
    let mut different_authors = DifferentPackageAuthors::default();
    for (package, versions) in other_versions.iter() {
        let Some(&latest) = versions.last() else {
            continue;
        };

        let manifest_path = format!(
            "packages/{}/{}/{latest}/typst.toml",
            package.namespace, package.name
        );
        let previous_commit = git_repo.commit_for_file(manifest_path.as_ref())?;
        debug!("Found previous commit: {previous_commit}");

        let previous_prs = api_client
            .prs_for_commit(repository, &previous_commit)
            .await
            .error(Code::GithubApiCommitPulls, "Failed to get PR for commit")?;

        if let Some(previous_pr) = previous_prs.into_iter().next() {
            debug!(
                "Found previous PR: #{} (author: {})",
                previous_pr.number, previous_pr.user.login
            );

            // TODO: Handle github organizations?
            let prev_author = previous_pr.user.login;
            if prev_author != pr.user.login {
                different_authors
                    .entry(prev_author)
                    .or_default()
                    .push((package.clone().at(latest), previous_pr.number));
            }
        }
    }

    Ok(different_authors)
}

async fn update_pr(
    api_client: &GitHub<AuthInstallation>,
    ctx: &Context,
    kind: &PrKind,
) -> Result<()> {
    // Update title
    let mut title = None;
    if let PrKind::Packages(touched, ..) = &kind {
        let mut expected = String::new();
        for (i, p) in touched.packages.iter().enumerate() {
            if i > 0 {
                let last = i == touched.packages.len() - 1;
                expected.push_str(if last { " and " } else { ", " });
            }

            write!(expected, "{}:{}", p.name, p.version).ok();
        }

        if ctx.pr.title != expected {
            title = Some(expected);
        }
    }

    // Update labels
    let mut has_new_packages = false;
    let mut has_updated_packages = false;
    let mut has_staff_override = false;
    let mut has_non_kebab_case_override = false;
    let mut waiting_on_review = false;
    let mut waiting_on_author = None;
    match kind {
        PrKind::Empty | PrKind::Meta => {}
        PrKind::Mixed(_) | PrKind::Misplaced(_) => {
            waiting_on_author = Some(true);
        }
        PrKind::Packages(touched, other_versions, _, checks) => {
            has_new_packages = other_versions.has_new_package();
            has_updated_packages = other_versions.has_updated_package();

            for output in checks.iter().filter_map(|c| c.output.as_ref()) {
                has_staff_override |= output.has_staff_override();
                has_non_kebab_case_override |= output.has_non_kebab_case_override();
            }

            let no_misplaced = touched.misplaced_package_files.is_empty();
            let all_passed = checks.iter().all(|c| c.passed());
            waiting_on_review = no_misplaced && all_passed;
            waiting_on_author = Some(!waiting_on_review);
        }
    }

    let labels = {
        let mut labels = IndexSet::from_iter(ctx.pr.labels.iter().map(|l| l.name.clone()));

        // Make sure the managed labels are ordered the same way.
        let mut i = 0;
        let mut set_label = |label: &str, insert| {
            labels.shift_remove(label);
            if insert {
                labels.shift_insert(i, label.to_owned());
                i += 1;
            }
        };
        set_label("invalid", kind.is_invalid());
        set_label("meta", matches!(kind, PrKind::Meta));
        set_label("new", has_new_packages);
        set_label("update", has_updated_packages);
        set_label("staff-override", has_staff_override);
        set_label("override", has_non_kebab_case_override);
        set_label("waiting-on-review", waiting_on_review);
        if let Some(waiting) = waiting_on_author {
            set_label("waiting-on-author", waiting);
        }

        let changed = ctx.pr.labels.iter().map(|l| &l.name).ne(labels.iter());
        changed.then_some(labels)
    };

    debug!("Updating PR metadata, expected title: {title:?}, expected labels: {labels:?}");
    // Only update the PR, if needed.
    if title.is_some() || labels.is_some() {
        api_client
            .update_pull_request(
                &ctx.repo,
                ctx.pr.number,
                PullRequestUpdate { title, labels },
            )
            .await
            .error(Code::GithubApiPullUpdate, "Failed to update pull request")?;
    }

    Ok(())
}

/// Delete the previous review comment and post a new one.
async fn post_review_comment(
    api_client: &GitHub<AuthInstallation>,
    ctx: &Context,
    kind: &PrKind,
) -> Result<()> {
    let comment = match kind {
        PrKind::Empty => None,
        PrKind::Meta => None,
        PrKind::Mixed(touched) => {
            let message = String::from(
                "This PR does too many things.\n\
                 A PR should either change `packages/`, \
                 or the rest of the repository, but not both.\n",
            );

            Some((message, &touched.misplaced_package_files))
        }
        PrKind::Misplaced(misplaced) => Some(("".to_string(), misplaced)),
        PrKind::Packages(touched, _, _, checks) => {
            let misplaced = &touched.misplaced_package_files;

            let mut message = String::new();
            if checks.iter().all(|c| c.passed()) {
                if misplaced.is_empty() {
                    message.push_str("All good! A human being will review this PR soon.");
                }
            } else {
                message.push_str(
                    "The automatic package-check failed.\n\
                     There are some issues with these packages:\n",
                );

                for check in checks {
                    if !check.passed() {
                        writeln!(
                            message,
                            "- [{name}](https://github.com/{repo}/pull\
                             /{pr}/checks?check_run_id={id})",
                            name = check.run.name,
                            repo = ctx.repo,
                            pr = ctx.pr.number,
                            id = check.run.id,
                        )
                        .ok();
                    }
                }

                message.push_str(
                    "\nPlease take a look at the failing checks and deal with the errors and warnings.\n\
                     Once the automated checks pass a human being will review this PR.\n\n\
                     If you think there is an issue with the package check, please write \
                     a message and ping us by including `@typst/package-review`\n",
                );
            }

            Some((message, misplaced))
        }
    };

    // Add note about misplaced files.
    let comment = comment.map(|(mut message, misplaced)| {
        if !misplaced.is_empty() {
            message.push_str(
                "\nThere are misplaced files in the packages directory. \
                 Package files should be placed under `packages/preview/<name>/<version>/`.\n\
                 <details>\n\
                 <summary>Incorrectly placed files:</summary>\n\n",
            );
            for file in misplaced.iter() {
                writeln!(message, "  - `{}`", file.display()).ok();
            }
            message.push_str("</details>\n");
        }

        message
    });

    let previous_comments = ctx.previous_comments.iter().filter(|comment| {
        ctx.app.is_user(&comment.user)
            && comment.body.trim().starts_with(COMMENT_TAG_REVIEW)
            && comment.minimized.is_none()
    });
    for comment in previous_comments {
        debug!(
            "Minimizing old review comment, id: {:?}, node id: {:?}",
            comment.id, comment.node_id
        );
        api_client.minimize_comment(&comment).await.error(
            Code::GithubApiPullCommentsMinimize,
            "Failed to minimize previous PR review comment",
        )?;
    }

    // Post new comment.
    if let Some(message) = comment {
        debug!("Posting review comment, message: {message:?}");
        api_client
            .post_pr_comment(
                &ctx.repo,
                ctx.pr.number,
                format!("{COMMENT_TAG_REVIEW}\n{message}"),
            )
            .await
            .error(
                Code::GithubApiPullCommentsPost,
                "Failed to post PR review comment",
            )?;
    }

    Ok(())
}

/// Ping authors that released the previous package versions, if not already
/// done for the PR.
///
/// This is tracked using by tagging comments made by the package check with
/// markdown comments in a specific format.
async fn post_different_authors_comment(
    api_client: &GitHub<AuthInstallation>,
    ctx: &Context,
    mut different_authors: DifferentPackageAuthors,
) -> Result<()> {
    let mut pinged_author_packages = HashSet::new();
    for comment in ctx.previous_comments.iter() {
        if !ctx.app.is_user(&comment.user) {
            continue;
        }
        let Some(comment) = comment.body.trim().strip_prefix(COMMENT_TAG_AUTHOR) else {
            continue;
        };
        let list = comment
            .trim()
            .lines()
            .next()
            .and_then(|line| line.trim().strip_prefix("<!--")?.strip_suffix("-->"))
            .error(
                Code::GithubApiPullCommentsTag,
                "Expected comment tag with list of packages",
            )?;

        for package in list.split_whitespace() {
            let spec = package.parse::<PackageSpec>().error(
                Code::GithubApiPullCommentsTag,
                "Invalid package spec in comment tag",
            )?;
            pinged_author_packages.insert(spec);
        }
    }
    debug!("Already pinged author packages: {pinged_author_packages:#?}");

    // Filter out packages, for which an author has already been pinged.
    different_authors.retain(|_, packages| {
        packages.retain(|(package, _)| !pinged_author_packages.contains(package));
        !packages.is_empty()
    });

    if !different_authors.is_empty() {
        different_authors.sort_keys();

        // Tags
        let mut message = format!("{COMMENT_TAG_AUTHOR}\n<!--");
        for (p, _) in different_authors.values().flatten() {
            write!(message, " {p}").ok();
        }
        message.push_str(" -->\n");

        // Message
        for (author, packages) in different_authors.iter() {
            writeln!(message, "@{author} You released these packages:").ok();
            for (package, pr_nr) in packages.iter() {
                writeln!(
                    message,
                    "- [{package}](https://github.com/{}/pull/{pr_nr})",
                    ctx.repo
                )
                .ok();
            }
            message.push('\n');
        }

        message.push_str(
            "If you want this update to be merged, \
             please leave a comment stating so. \
             Without your permission, the pull request \
             will not be merged.\n",
        );

        debug!("Posting author comment, message: {message:?}");
        api_client
            .post_pr_comment(&ctx.repo, ctx.pr.number, message)
            .await
            .error(
                Code::GithubApiPullCommentsPost,
                "Failed to post PR author comment",
            )?;
    }

    Ok(())
}

/// Request a package name explanation.
async fn post_name_explanation_comment(
    api_client: &GitHub<AuthInstallation>,
    ctx: &Context,
    other_versions: &OtherPackageVersions,
) -> Result<()> {
    if !other_versions.has_new_package() {
        debug!("The PR doesn't require a package name explanation");
        return Ok(());
    }
    let body = ctx.pr.body.as_deref().unwrap_or_default();
    if body.contains("- Explanation:") && !body.contains("`YOUR EXPLANATION`") {
        debug!("The PR description has a package name explanation");
        return Ok(());
    }

    let previous_comment = ctx.previous_comments.iter().any(|comment| {
        ctx.app.is_user(&comment.user) && comment.body.trim().starts_with(COMMENT_TAG_EXPLANATION)
    });
    if previous_comment {
        debug!("Already posted explanation comment");
        return Ok(());
    }

    let message = format!(
        "{COMMENT_TAG_EXPLANATION}\n\
             This PR adds new packages, please provide an explanation for the package name:\n\
             > Please write one or two sentences explaining:\n\
             > 1. the name of your package, if necessary, e.g:\n\
             >   > Pergamon was an ancient Greek city state in Asia Minor. \
                 Its library was second only to the Library of Alexandria around 200 BC.\n\
             > 2. why it isn't too canonical/descriptive and complies \
                 with the naming rules, e.g:\n\
             >   - The name is a related but creative term\n\
             >   - The name is a neologism combining the words … and …\n\
             >   - The name contains a non-descriptive prefix\n\
             >   - The package is official ⇒ an email needs to be sent to hello@typst.app\n",
    );

    debug!("Posting explanation comment, message: {message:?}");
    api_client
        .post_pr_comment(&ctx.repo, ctx.pr.number, message)
        .await
        .error(
            Code::GithubApiPullCommentsPost,
            "Failed to post PR explanation comment",
        )
}

#[derive(Debug)]
struct CheckedPackage {
    run: CheckRun,
    output: Option<Output>,
}

impl CheckedPackage {
    fn passed(&self) -> bool {
        self.output.as_ref().is_some_and(|o| o.passed())
    }
}

async fn check_package(
    workspace: Workspace,
    spec: PackageSpec,
) -> (Option<Output>, CheckRunOutput) {
    let spec_or_path = workspace.resolve_spec(spec.clone());
    let res = all_checks(&workspace, spec_or_path, false).await;

    match res {
        Ok((checks, diags)) => {
            let output = codes::process_diagnostics(&checks, diags);

            // Diagnostics that can't be attached to a file (for instance because
            // they have no label or point to a directory) are listed in the
            // summary instead, so that they don't silently disappear.
            let mut annotations = Vec::new();
            let mut suppressed = Vec::new();
            let mut unplaced = Vec::new();

            let world = &checks.worlds.package;
            for diag in output.denied.all() {
                if annotations.len() == MAX_ANNOTATIONS {
                    suppressed.push(diag);
                    continue;
                }
                match diagnostic_to_annotation(world, &spec, diag) {
                    Some(annotation) => annotations.push(annotation),
                    None => unplaced.push(diag),
                }
            }

            let title = if output.denied.is_empty() {
                "All good!".to_owned()
            } else {
                let mut title = String::new();
                for severity in [Severity::Error, Severity::Warning, Severity::Note] {
                    if !title.is_empty() {
                        title.push_str(", ");
                    }
                    let num = output.denied.get(severity).len();
                    write!(title, "{num} {severity}{}", plural(num)).ok();
                }
                title
            };
            let check_run_output = CheckRunOutput {
                title,
                summary: summary(world, &output, &suppressed, &unplaced),
                annotations,
            };

            (Some(output), check_run_output)
        }
        Err(err) => {
            let check_run_output = CheckRunOutput {
                title: format!("Fatal error [{}]", err.code.ty()),
                summary: format!(
                    "The following error was encountered:\n\n{}",
                    err.format_message_with_hints()
                ),
                annotations: Vec::new(),
            };

            (None, check_run_output)
        }
    }
}

struct Summary {
    message: String,
}

impl Summary {
    const MAX_LEN: usize = u16::MAX as usize;

    const NOT_ALL: &str = "\n--- Not all diagnostics are shown ---\n";
    const KEBAB_CASE_HIDDEN: &str = "\n--- Kebab-case diagnostics are hidden ---\n";
    const TRUNCATED: &str = "\n--- Summary has been truncated ---\n";

    const REQUIRED: usize = Self::NOT_ALL.len() + Self::TRUNCATED.len();

    pub fn build(build: impl FnOnce(&mut Summary) -> std::result::Result<(), ()>) -> String {
        let mut summary = Self {
            message: String::new(),
        };

        if build(&mut summary).is_err() {
            summary.message.push_str(Self::TRUNCATED);
        }

        summary.message
    }

    pub fn write(&mut self, write: impl FnOnce(&mut String)) -> std::result::Result<(), ()> {
        let start = self.message.len();

        write(&mut self.message);

        if self.message.len() + Summary::TRUNCATED.len() > Summary::MAX_LEN {
            self.message.truncate(start);
            return Err(());
        }

        Ok(())
    }

    pub fn section<'a>(
        &'a mut self,
        write: impl FnOnce(&mut String),
        trailer: &'static str,
    ) -> std::result::Result<Section<'a>, ()> {
        let start = self.message.len();

        write(&mut self.message);

        if self.message.len() + trailer.len() + Self::REQUIRED > Self::MAX_LEN {
            self.message.truncate(start);
            return Err(());
        }

        Ok(Section {
            summary: self,
            trailer,
        })
    }
}

struct Section<'a> {
    summary: &'a mut Summary,
    trailer: &'static str,
}

impl Section<'_> {
    pub fn write(&mut self, write: impl FnOnce(&mut String)) -> std::result::Result<(), ()> {
        let summary = &mut self.summary;
        let start = summary.message.len();

        write(&mut summary.message);

        if summary.message.len() + self.trailer.len() + Summary::REQUIRED > Summary::MAX_LEN {
            summary.message.truncate(start);
            summary.message.push_str(Summary::NOT_ALL);
            return Err(());
        }

        Ok(())
    }

    pub fn push(&mut self, s: &str) -> std::result::Result<(), ()> {
        self.write(|summary| summary.push_str(s))
    }
}

impl Drop for Section<'_> {
    fn drop(&mut self) {
        self.summary.message.push_str(self.trailer);
    }
}

/// Builds the summary of the check run.
fn summary(
    world: &SystemWorld,
    output: &Output,
    suppressed: &[&Diagnostic],
    unplaced: &[&Diagnostic],
) -> String {
    let errors = output.denied.errors().len();
    let warnings = output.denied.warnings().len();
    let notes = output.denied.notes().len();

    Summary::build(|summary| {
        summary.write(|summary| {
            writeln!(
                summary,
                "Our bots have automatically run some checks on your packages. \
                 They found {errors} error{}, {warnings} warning{}, and {notes} note{}.\n",
                plural(errors),
                plural(warnings),
                plural(notes),
            )
            .ok();

            if !output.passed() {
                writeln!(
                    summary,
                    "Please either fix all errors and warnings, or explicitly \
                     allow them in the `typst.toml` manifest using the \
                     `[tool.package-check.lints]` configuration.\n\
                     See: {}\n",
                    Docs::PACKAGE_CHECK_LINTS,
                )
                .ok();

                summary.push_str(
                    "Once the automated checks pass, a human being will review the package.\n\
                     If you think there is an issue with the package check, please write \
                     a message and ping us by including `@typst/package-review`.\n",
                );
            } else {
                summary.push_str("A human being will review the package soon.\n");
            }
        })?;

        if !unplaced.is_empty() {
            let mut section = summary.section(
                |summary| {
                    summary.push_str(
                        "\n<details open>\n\
                         <summary>There are a few diagnostics which we could \
                         not show inline with your changes. These are listed here:</summary>\n\n",
                    );
                },
                "</details>\n",
            )?;

            for diag in unplaced {
                section.push(&format_diagnostic(world, diag, false))?;
            }
        }

        if !suppressed.is_empty() {
            let mut section = summary.section(
                |summary| {
                    let num = suppressed.len();
                    let plural = if num == 1 { " was" } else { "s were" };
                    writeln!(
                        summary,
                        "\n<details>\n\
                         <summary>Only the first {MAX_ANNOTATIONS} annotations are shown. \
                         {num} additional annotation{plural} suppressed:</summary>\n\n",
                    )
                    .ok();
                },
                "</details>\n",
            )?;

            for diag in suppressed {
                section.push(&format_diagnostic(world, diag, false))?;
            }
        }

        if !output.allowed.is_empty() {
            let mut section = summary.section(
                |summary| {
                    let num = output.allowed.len();
                    let plural = if num == 1 { " was" } else { "s were" };
                    writeln!(
                        summary,
                        "\n\n<details>\n\
                         <summary>{num} diagnostic{plural} allowed:</summary>\n\n",
                    )
                    .ok();
                },
                "</details>\n",
            )?;

            // Print count of diagnostic types.
            section.push("## By type\n")?;
            let mut counts: BTreeMap<CodeType, usize> = BTreeMap::new();
            for diag in output.allowed.all() {
                *counts.entry(diag.code.ty()).or_default() += 1;
            }
            for (ty, count) in counts {
                section.write(|summary| {
                    writeln!(summary, "- `{ty}` {count} time{}", plural(count)).ok();
                })?;
            }

            // Print allowed diagnostics, while they won't exceed the check-run summary size limit.
            section.push("\n## List\n")?;
            let mut kebab_case_hidden = false;
            for diag in output.allowed.all() {
                // Kebab case diagnostics aren't that interesting.
                if diag.code.ty() == CodeType::SrcKebabCase {
                    kebab_case_hidden = true;
                    continue;
                }
                section.push(&format_diagnostic(world, diag, true))?;
            }
            if kebab_case_hidden {
                section.push(Summary::KEBAB_CASE_HIDDEN)?;
            }
        }

        Ok(())
    })
}

fn format_diagnostic(world: &SystemWorld, diag: &Diagnostic, allowed: bool) -> String {
    let mut buf = termcolor::Buffer::no_color();
    buf.write_all(b"````\n").ok();
    cli::write_diagnostic(&mut buf, world, diag, allowed).unwrap();
    buf.write_all(b"````\n").ok();
    String::from_utf8(buf.into_inner()).unwrap()
}

fn diagnostic_to_annotation(
    world: &SystemWorld,
    package: &PackageSpec,
    diag: &Diagnostic,
) -> Option<Annotation> {
    let label = diag.label?;
    let start_line = world.line_index(label.file, label.range.start).ok()?;
    let end_line = world.line_index(label.file, label.range.end).ok()?;
    let (start_column, end_column) = if start_line == end_line {
        let start = world
            .column_number(label.file, start_line, label.range.start)
            .ok();
        let end = world
            .column_number(label.file, start_line, label.range.end)
            .ok();
        (start, end)
    } else {
        (None, None)
    };
    let package = match label.file.root() {
        VirtualRoot::Package(p) => p,
        VirtualRoot::Project => package,
    };
    let message = diag.format_message_with_hints();
    Some(Annotation {
        path: Path::new("packages")
            .join(package.namespace.to_string())
            .join(package.name.to_string())
            .join(package.version.to_string())
            .join(label.file.vpath().get_without_slash())
            .to_str()?
            .to_owned(),
        // Lines are 1-indexed on GitHub but not for codespan
        start_line: start_line + 1,
        end_line: end_line + 1,
        start_column,
        end_column,
        annotation_level: match diag.severity {
            Severity::Note => AnnotationLevel::Notice,
            Severity::Warning => AnnotationLevel::Warning,
            Severity::Error => AnnotationLevel::Failure,
        },
        title: {
            let overridable = if diag.code.data().is_some() {
                "[overridable] "
            } else {
                ""
            };
            Some(format!("{overridable}{}", diag.code.ty()))
        },
        message,
    })
}

fn plural(n: usize) -> &'static str {
    if n == 1 { "" } else { "s" }
}

#[cfg(test)]
mod tests {
    use crate::github::Summary;

    #[test]
    fn normal_summary() {
        let summary = Summary::build(|summary| {
            let mut section = summary.section(
                |summary| {
                    summary.push_str("<details>\n<summary>Diagnostics:</summary>\n\n");
                },
                "</details>\n",
            )?;

            section.push("error: something went wrong\n")?;

            Ok(())
        });

        pretty_assertions::assert_eq!(
            "<details>\n<summary>Diagnostics:</summary>\n\n\
             error: something went wrong\n\
             </details>\n",
            summary
        );
    }

    #[test]
    fn truncate_summary() {
        let summary = Summary::build(|summary| {
            let mut section = summary.section(
                |summary| {
                    summary.push_str("<details>\n<summary>Diagnostics:</summary>\n\n");
                },
                "</details>\n",
            )?;

            section.push("error: something went wrong\n")?;
            section.push(&"a".repeat(Summary::MAX_LEN))?;

            Ok(())
        });

        pretty_assertions::assert_eq!(
            "<details>\n<summary>Diagnostics:</summary>\n\n\
             error: something went wrong\n\
             \n--- Not all diagnostics are shown ---\n\
             </details>\n\
             \n--- Summary has been truncated ---\n",
            summary
        );
    }
}
