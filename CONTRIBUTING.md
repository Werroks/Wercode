# Contributing to Wercode

Thank you for wanting to help. Bug reports, ideas and fixes are all welcome.

## Reporting a bug or suggesting an idea

Open an [issue](https://github.com/Werroks/Wercode/issues/new/choose) and pick the form
that fits. For a bug, say which version of Wercode you have (Settings → Updates shows it),
your system and your shell, and what to do to see it happen.

A screenshot helps a lot. Before you attach one, check that it shows nothing you would
rather keep to yourself, such as a user name in a terminal prompt or a folder path.

A security problem should not go into a public issue: see [SECURITY.md](SECURITY.md).

## Sending a change

1. For anything bigger than a small fix, open an issue first, so we can agree on the
   approach before you spend time on it.
2. Fork the repository, make your change on a branch and open a pull request to `main`.
3. Run `cargo test` before you send it. The tests open real windows and shells without
   showing them; CI runs them on Windows, macOS and Linux.

The rules the code follows:

- Every text the user sees goes through `t("…")`, `tf("… {name}", …)` or `tn(…)` from
  `core::i18n`, as one whole sentence, and gets a line in each of `crates/core/locales/*.toml`.
  If you cannot translate it, put the English text there and say so in the pull request.
- Wercode runs on Windows, macOS and Linux. Platform code sits behind `cfg`, with an
  implementation or an honest fallback for each system.
- Plain Ctrl keys belong to the shell; Wercode's own shortcuts use Ctrl+Shift and are bound
  in `crates/app/src/keymap.rs` only.
- Tests and documentation use placeholder paths such as `C:\Users\me\project`.

[CLAUDE.md](CLAUDE.md) describes the layout of the code and the things that bite.

Every pull request is read and merged by the maintainer. By sending one you agree that your
contribution is licensed like the rest of Wercode: under the MIT licence or the Apache
licence 2.0, at the user's choice.
