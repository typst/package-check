# Typst package check

A linter for Typst packages.

## Installation and running

You can install this tool with Cargo:

```bash
cargo install --git https://github.com/typst/package-check.git
typst-package-check check my-package
```

You can also run it with Nix:

```bash
nix run github:typst/package-check -- check my-package
```

Finally a Docker image is available:

```bash
docker run -v .:/data ghcr.io/typst/package-check check
```

When running with Docker, The tool will be run inside the `/data` directory.

## Usage

### Check command

The basic usage to check a package is:
```sh
typst-package-check check path/to/package
```
If no path is specified, the current directory is checked.

The `--package-path` and `--package-cache-path` options, analogous to the
`typst` compiler, exist to control how packages are resolved.

To check a package inside a local clone of the `typst/packages` repository, you
can set the `--package-path` to the `packages` directory inside the repository
and pass a package specification:
```sh
typst-package-check check --package-path=typst/packages/packages @preview/name:version
```

### Action command

The package check can also be run inside a GitHub action to report diagnostics
as GitHub annotations, make automatic comments and manage PR labels. This
action is only intended to be used on the `typst/packages` repository and may
not be usable to check packages in other repositories.

The action requires additional setup:
- A GitHub application with
  - A private key
  - The following permissions:
      - `checks:write`
      - `issues:write`
      - `pull_request:write`
- An installation of the GitHub application with access to the repository

The following environment variables are used for configuration. They are all
mandatory when running the action. A `.env` file is supported.

- `PACKAGES_DIR` or `GITHUB_WORKSPACE` (automatically set in the runner), path
  to a local clone of `typst/packages`
- `GITHUB_APP_IDENTIFIER`, the ID of the GitHub app submitting reviews.
- `GITHUB_PRIVATE_KEY`, the private key of the GitHub app, in PEM format,
  directly in the environment variable, not a path to an external file.
  Note that you can (and probably should) use double-quotes in the `.env` file
  for multi-line variables.
- `GITHUB_INSTALLATION`, the installation ID of the GitHub app. Get this from
  the URL in the configuration menu of your app installation.

Finally run this command:
```bash
typst-package-check action
```
