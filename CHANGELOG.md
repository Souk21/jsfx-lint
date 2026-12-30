## 0.4.0

### Lints
- Add `loop_as_condition`, `overwritten_memory_write`, `shift_out_of_range` and `unchanged_slider_notified`. They are described in [LINTS.md](docs/LINTS.md).

## 0.3.0

### Breaking changes
- `config.toml` is no longer read. Use `--lint <name>=<severity>` instead, e.g. `--lint arg_never_read=silent`.
- The exit code is now `1` if there are errors, and `2` if the file could not be linted. Warnings and style issues don't change it.
- Lint names are now displayed after the severity, e.g. `warning[arg_never_read]: ...`.

### Editors
- Add a language server (`jsfx-lint --lsp`), with diagnostics, quick fixes, completion, hover, navigation, renaming, inlay hints and more. See [LANGUAGE_SERVER.md](docs/LANGUAGE_SERVER.md).
- Add [JSFX+ for VS Code](editors/vscode/README.md), an extension based on it. If [JSFX+](https://github.com/Souk21/jsfx-plus) is installed in REAPER, it can also show the values of running effects, recompile them on save, and run code in them.

### Lints
- Add `gfx_blit_draws_nothing`, `import_unreadable`, `import_without_section`, `malformed_filename`, `mixed_and_or`, `preprocessor_error`, `string_handle_comparison`, `unknown_option` and `unreachable_code`. They are described in [LINTS.md](docs/LINTS.md).
- `overwriting_arg` only reports arguments that are always overwritten before being read.
- `unknown_function` suggests the closest function name.

### Improvements
- Better messages and recovery for syntax errors, including unclosed strings and brackets.
- Names (variables, instances, `global()`, etc.) and sliders are handled more like in REAPER.
- Update the list of builtin functions and variables.
- Add ARM builds for Linux and macOS.

### Fixes
- Fix crashes on invalid code.
- Fix files that import each other, or themselves.
- Fix imports from the REAPER `Effects` directory on Windows.
- Fix false positives of `slider_out_of_range` on reversed sliders (e.g. `<1,0,1>`).

## 0.2.0
- Add lint names to issue output.

## 0.1.0
- Initial release of the project.