# Integration tests

The integration test suite can be run with the following `cargo` alias:
```bash
cargo testit
```

## Snapshots

The reference outputs are in `tests/ref/`. To add a package to test, create an
empty file in this directory, named `NAMESPACE+NAME+VERSION.json`. If the
namespace is `@preview`, the tool will fetch the package from Universe. It can
also be `local`, in which case the package source will be read from the
`tests/local` directory.

To update a reference output use the `--update` option. You can also pass
`--update=choice` to review the diff of every package that has been changed.
