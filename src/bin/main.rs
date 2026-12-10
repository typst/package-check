use std::env::{self, VarError};
use std::ops::DerefMut;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::Parser;
use tracing_subscriber::EnvFilter;
use typst_package_check::check::codes::{Code, process_diagnostics};
use typst_package_check::check::{TryExt, all_checks};
use typst_package_check::github::AppState;
use typst_package_check::github::api::app::ApplicationId;
use typst_package_check::github::api::pr::PullRequestEvent;
use typst_package_check::github::api::{InstallationId, RepositoryId};
use typst_package_check::github::git::PackagesRepo;
use typst_package_check::workspace::{System, SystemPackages, Workspace};
use typst_package_check::{cli, github, json};

#[derive(clap::Parser)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(clap::Subcommand, Clone)]
enum Commands {
    /// Check a local package at the specified version. To be run in
    /// typst/packages/packages or your own repository.
    Check(CheckCommand),
    /// Output the version of Typst bundled with this application.
    TypstVersion,
    /// Output the version of this application.
    Version,
    /// List all overridable lints.
    Lints,
    /// Check the any modified package, and report the results as a GitHub check.
    ///
    /// This command assumes to be run in GitHub Action and to have access to some
    /// GitHub specific environment variables. It is only meant to be used to lint
    /// PRs submitted to typst/packages, the `check` subcommand is more suitable to
    /// use in CI for your own repositories.
    Action,
}

/// Check a local package at the specified version. To be run in
/// typst/packages/packages or your own repository.
#[derive(clap::Args, Clone)]
struct CheckCommand {
    /// Packages to check. Either the name of a directory with a typst.toml
    /// manifest (to run in your own repository), or a package specification
    /// in the @preview/name:version format (to run in the packages
    /// directory of typst/packages).
    packages: Vec<String>,

    /// Custom path to the local packages, defaults to system-dependent
    /// location. Use `unset` to not search local packages at all.
    #[clap(long, env = "TYPST_PACKAGE_PATH")]
    package_path: Option<PathBuf>,

    /// Custom path to the package cache, defaults to system-dependent location.
    /// Use `unset` to not search the packages cache at all.
    #[clap(long, env = "TYPST_PACKAGE_CACHE_PATH")]
    package_cache_path: Option<PathBuf>,

    /// Ensures system fonts won't be searched.
    #[clap(long, env = "TYPST_IGNORE_SYSTEM_FONTS")]
    ignore_system_fonts: bool,

    /// Skip lints that require network access.
    #[clap(long)]
    offline: bool,

    /// Filter the list of printed diagnostics.
    #[clap(long, value_enum, default_value_t)]
    show: Show,

    /// Coloring.
    #[clap(long, value_enum, default_value_t)]
    color: clap::ColorChoice,

    /// Whether to generate JSON(L) output.
    ///
    /// The output is an object on one line per package with the following keys:
    ///   - "denied": [Diagnostic] // regular emitted diagnostics
    ///   - "allowed": [Diagnostic] // diagnostics that have been
    ///
    /// `Diagnostic` has the following keys:
    ///   - "kind": "error"|"warning"|"note"
    ///   - "code": str
    ///   - "message": str
    ///   - "hints": [str]?
    ///   - "location": Location?
    ///
    /// `Location` has the following keys:
    ///   - "file": str
    ///   - "from": LineCol
    ///   - "to": LineCol
    ///
    /// `LineCol` has the following keys:
    ///   - "line": int // 1-indexed
    ///   - "column": int  // 1-indexed character (not byte) count
    ///
    /// In case checking a package fails with a fatal error, another object with
    /// the following keys is written:
    ///   - "fatal": FatalError
    ///
    /// `FatalError` has the following keys:
    ///   - "code": str
    ///   - "message": str
    #[clap(long, verbatim_doc_comment)]
    json: bool,

    /// Don't exit immediately after one package emits a warning or error.
    #[clap(long)]
    keep_going: bool,
}

#[derive(clap::ValueEnum, Default, Copy, Clone, Eq, PartialEq)]
enum Show {
    /// These are the regular emitted diagnostics.
    #[default]
    Denied,
    /// These are the diagnostics that were supressed due to the
    /// `[tool.package-check.lint]` configuration.
    Allowed,
    /// Print all diagonstics, including ones that were allowed.
    All,
}

impl From<Show> for cli::Show {
    fn from(value: Show) -> Self {
        match value {
            Show::Denied => cli::Show::Denied,
            Show::Allowed => cli::Show::Allowed,
            Show::All => cli::Show::All,
        }
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    if env::var("IGNORE_DOTENV").is_err() {
        dotenvy::dotenv().ok();
    }

    if std::env::var("LOG_STYLE").as_deref().unwrap_or("human") == "json" {
        tracing_subscriber::fmt()
            .with_env_filter(EnvFilter::from_default_env())
            .event_format(tracing_subscriber::fmt::format::json())
            .init();
    } else {
        tracing_subscriber::fmt()
            .with_env_filter(EnvFilter::from_default_env())
            .init();
    }

    let args = Cli::parse();
    match args.command {
        Commands::Check(cmd) => return run_cli(cmd).await,
        Commands::TypstVersion => {
            let version = typst_utils::version();
            println!(
                "{}.{}.{}",
                version.major(),
                version.minor(),
                version.patch()
            )
        }
        Commands::Version => {
            println!("{}", option_env!("CARGO_PKG_VERSION").unwrap_or("n/a"))
        }
        Commands::Lints => lints_help(),
        Commands::Action => run_action().await,
    }

    ExitCode::SUCCESS
}

async fn run_cli(mut cmd: CheckCommand) -> ExitCode {
    if cmd.packages.is_empty() {
        cmd.packages.push(".".into());
    }

    let unset_path = |p: PathBuf| (&p != "unset").then_some(p);
    let workspace = Workspace::new(System {
        package_path: cmd
            .package_path
            .map(unset_path)
            .unwrap_or_else(SystemPackages::data_dir),
        package_cache_path: cmd
            .package_cache_path
            .map(unset_path)
            .unwrap_or_else(SystemPackages::cache_dir),
        system_fonts: !cmd.ignore_system_fonts,
    });

    let color = match cmd.color {
        clap::ColorChoice::Auto => termcolor::ColorChoice::Auto,
        clap::ColorChoice::Always => termcolor::ColorChoice::Always,
        clap::ColorChoice::Never => termcolor::ColorChoice::Never,
    };
    let stdout = termcolor::BufferWriter::stdout(color);

    let mut exit_code: Option<u8> = None;
    for spec_or_path in cmd.packages.iter() {
        let spec_or_path = workspace.resolve_spec_or_path(spec_or_path);

        if !cmd.json {
            let mut buf = stdout.buffer();
            let mut buf = typst_utils::defer(&mut buf, |buf| stdout.print(buf).unwrap());
            cli::write_header(buf.deref_mut(), &spec_or_path, cmd.show.into()).unwrap();
        }

        let mut buf = stdout.buffer();
        let mut buf = typst_utils::defer(&mut buf, |buf| stdout.print(buf).unwrap());

        let res = all_checks(&workspace, spec_or_path, cmd.offline).await;
        match res {
            Ok((checks, diags)) => {
                let world = &checks.worlds.package;
                let output = process_diagnostics(&checks, diags);
                if cmd.json {
                    json::write_output(buf.deref_mut(), world, &output).unwrap();
                } else {
                    cli::write_output(buf.deref_mut(), world, &output, cmd.show.into()).unwrap();
                }

                if !output.denied.errors().is_empty() {
                    exit_code = Some(1);
                } else if !output.denied.warnings().is_empty() {
                    exit_code = exit_code.or(Some(2));
                }
            }
            Err(err) => {
                if cmd.json {
                    json::write_fatal_error(buf.deref_mut(), &err).unwrap();
                } else {
                    cli::write_fatal_error(buf.deref_mut(), &err).unwrap();
                }
                exit_code = Some(1);
            }
        }

        if !cmd.keep_going
            && let Some(code) = exit_code
        {
            return ExitCode::from(code);
        }
    }

    if let Some(code) = exit_code {
        return ExitCode::from(code);
    }

    ExitCode::SUCCESS
}

pub fn lints_help() {
    let stdout = termcolor::BufferWriter::stdout(termcolor::ColorChoice::Auto);
    let mut buf = stdout.buffer();
    let mut buf = typst_utils::defer(&mut buf, |buf| stdout.print(buf).unwrap());
    cli::write_lints(buf.deref_mut()).unwrap();
}

pub async fn run_action() {
    let packages_repo = PackagesRepo::open(
        std::env::var("PACKAGES_DIR")
            .unwrap_or_else(|_| require_env_var("GITHUB_WORKSPACE"))
            .into(),
    );

    let state = AppState {
        private_key: require_env_var("GITHUB_PRIVATE_KEY").replace('&', "\n"),
        app: ApplicationId {
            id: require_env_var("GITHUB_APP_IDENTIFIER")
                .parse()
                .expect("GITHUB_APP_IDENTIFIER should be a valid application ID"),
        },
        workspace: Workspace::new(System {
            // Resolve packages inside the `typst/packages` repository.
            package_path: Some(packages_repo.dir().join("packages")),
            ..System::SANDBOXED
        }),
    };
    let install = InstallationId {
        id: require_env_var("GITHUB_INSTALLATION")
            .parse()
            .expect("GITHUB_INSTALLATION should be a valid installation ID"),
    };
    let repository = RepositoryId::new(require_env_var("GITHUB_REPOSITORY")).unwrap();

    let api_client = state.github_api_client().unwrap();
    let app = api_client.get_authenticated_application().await.unwrap();
    let api_client = api_client
        .auth_installation(&install, &repository)
        .await
        .unwrap();

    let event = std::fs::read_to_string(
        std::env::var("GITHUB_EVENT_PATH").expect("This command should be run in GitHub Actions"),
    )
    .error(Code::GithubActionsEventIo, "Failed to read event metadata")
    .unwrap();
    let event: PullRequestEvent = serde_json::from_str(&event)
        .error(Code::GithubActionsEventInvalid, "Invalid event JSON")
        .unwrap();

    github::run_action(
        &state.workspace,
        &packages_repo,
        &api_client,
        repository,
        event.pull_request,
        app,
    )
    .await
    .unwrap();
}

fn require_env_var(key: &str) -> String {
    match std::env::var(key) {
        Ok(var) => var,
        Err(VarError::NotPresent) => panic!("environment variable `{key}` should be set"),
        Err(VarError::NotUnicode(_)) => panic!("environment variable `{key}` isn't valid UTF-8"),
    }
}
