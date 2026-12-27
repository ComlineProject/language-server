# Published reports

This branch is written by CI only; don't push to it by hand. It holds the
latest verification reports of `master`, which the
[Comline Observatory](https://comlineproject.github.io/observatory/) charts
from this branch's history. `.github/workflows/reports.yml` writes them on
every push to `master`:

- `language-server.size.json`: bytes and gzip bytes of `comline-lsp`, built for
  x86_64 Linux with the `release` profile (LTO, stripped).
- `language-server.coverage.json`: line and function coverage of the server's
  own tests.
- `language-server.compile.json`: how long a clean release build takes, its
  dependencies included.

Each report names the `master` commit it measured. Every publish is one commit
here, so `git log -- language-server.size.json` is the series. The publishing
step is langsframew's `publish-report` action.
