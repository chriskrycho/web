# Handoff: error handling

## Status

Landed, in order:

- `13ef5b20` `lx: fix/standardize error handling` — no message interpolates its own `source`; quote/grammar fixes; dropped fields carried instead of dropped.
- `80cf63fe` `lx: switch to using miette for nicer error printing` — `anyhow` removed; miette + `Context`; `main` renders diagnostics and exits 1.
- `7cc98975` `lx: properly report composite errors and grouping all errors per page` — `IntoReports`, typed CLI error, `page::Failure` with the source path, one block per failing page.
- `80624c27` `lx: forward diagnostics; add diagnostic help for .htm` — `#[diagnostic(forward(source))]` on `Failure`, `#[diagnostic(transparent)]` on `build::Error::Item`, `help:` for `.htm`.
- `8f73bf4f` `lx: track source offsets for YAML metadata extraction for error reporting` — `Source.contents: Arc<str>`, exact front-matter offsets, YAML snippets.

All five are committed; this document is the only pending change. Verify with:

```
cargo test
cargo fmt --check
cargo clippy --all-targets -p lx -p lx-md   # one pre-existing `useless_vec` in a page.rs test
cargo run -- publish sites/v6               # exits 0
```

## Decisions (settled)

- `thiserror` for domain errors, `miette` for rendering, no `anyhow` anywhere.
- No error codes and no warning severity: this is a personal tool; anything worth reporting is an error.
- Report every failure, not just the first.
- `diagnostics::Context` names the destination and decides styling: `Tty { color_safe }` (styled/unstyled graphical) and `Json` (plain text, no ANSI, safe to put in a payload). `Context::tty()` is the only place that reads `stderr().is_terminal()` and `NO_COLOR`.
- The boundary is fully typed: `main() -> ExitCode`, `run() -> Result<(), Error>` with a private CLI `Error`; no `Report` in `run`.
- One error becomes many reports through `diagnostics::IntoReports`; each type implements it where it lives.
- A failing page is `page::Failure { path, source: page::Error }` — the path is the header, the error is the cause. It is also the future home of `help`, `source_code`, and the label/span.
- Snippet sources are the real files, shared as `Arc<str>`; offsets are exact, not searched.

## Architecture map

- `lx/src/diagnostics.rs`
  - `trait IntoReports { fn into_reports(self) -> Vec<Report>; }`, implemented for `Report` and `Vec<Report>`.
  - `render(errors: impl IntoReports, ctx: Context) -> String` and `render_reports(&[Report], ctx) -> String` (the borrowed form exists because `Report` isn't `Clone` and the dev server renders one report twice).
  - `Context::{Tty { color_safe }, Json}`; `Context::graphical` holds the rendering loop.
- `lx/src/build.rs`
  - `Error` derives `Diagnostic`; aggregates are `Page(PageError)` and `Content(Vec<ContentError>)`; `Item(#[from] page::Failure)` is `#[diagnostic(transparent)]`.
  - `PageError { errors: Vec<page::Failure>, kind }`, `PageErrorKind::{Prepare, Render}`, `into_errors()`; summary pluralises through `page_error_summary`.
  - `impl diagnostics::IntoReports for Error`: `Page` → one summary report (`Report::msg`) plus one report per `Failure`; `Content` → one report per `ContentError`; everything else → one report.
- `lx/src/page.rs`
  - `Failure { path, source: Error }`, `#[error("{path}")]`, `#[diagnostic(forward(source))]`; applied in `prepare`, `Prepared::process`, `Item::from_processed`, `Item::render`.
  - `Error` derives `Diagnostic`. `UnsupportedHtmlExtension { path, suggestion }` carries `#[diagnostic(help("write it as '{suggestion}' instead"))]`; `suggestion` is `path.with_extension("html")`.
  - `Source { path, contents: Arc<str>, kind }`; `Source` is `Serialize` only (it is never deserialised) with `#[serde(serialize_with = "serialize_arc_str")]`.
- `lx/src/main.rs`
  - Private `Error` deriving `Diagnostic` with `#[from]` for `build::Error`, `server::Error`, `canonicalized::InvalidDir`, `style::Error`, `camino::FromPathBufError`, `log::SetLoggerError`, plus `MissingSourceDirectory` and the existing CLI variants.
  - `impl diagnostics::IntoReports for Error`: `Build` delegates to `build::Error::into_reports`, everything else wraps once.
- `lx/src/data/item/serial.rs`
  - `ItemParseError { #[source_code] src: NamedSource<Arc<str>>, #[label] span, source: serde_yaml::Error }`.
  - `Item::try_parse(src, path, file: Arc<str>, offset)`; `location_span` maps serde_yaml's 1-based line/column to a span in the file.
  - `page::Error::MetadataParsing` is `#[diagnostic(transparent)]`, so the snippet reaches `Failure`.
- `lx/crates/markdown`
  - `prepare` uses `Parser::new_ext(...).into_offset_iter()`; the metadata text's range start is threaded through `ExtractedMetadata`/`Content` and exposed as `Prepared.metadata_offset`.

## What's left

1. **B4b: template snippets.** Not started.
   - No feature flag is needed for line-level spans: `minijinja::Error::name()`/`line()` are set unconditionally (`minijinja-2.24.0/src/vm/mod.rs:1147`), and the text is `env.get_template(name)?.source()`. Exact expression ranges would need minijinja's `debug` feature plus `Environment::set_debug(true)` (`Error::range()`/`template_source()` are `#[cfg(feature = "debug")]`).
   - Open: attach the snippet to `templates::Error::Render` (built in `templates::render`, where `env` is in scope; needs optional fields + a hand-written `Diagnostic`) or to `page::Failure` (one mechanism for both phases, but changes `Failure`'s shape).
   - Open: the file shown would be the template name as loaded (`post.jinja`, relative to `_ui`), since the site root isn't threaded into the renderer yet.
2. **B5: spans tier 2** — page-level errors raised from values we hold: the `.htm` permalink (highlight the `permalink:` value rather than only the output name), the unclosed front-matter fence, missing required fields.
3. **B6: polish** — paths relative to the site root (currently absolute); `--verbose` showing the full chain; the dev server's browser payload (see `todo!()` at `server.rs:354`); possibly collapse `render_reports`/`render` into one entry point.

## Loose ends worth knowing

- `feed::Error::Json(String)` is the one cause that cannot be a `source`: `json-feed`'s builder returns `Result<_, String>` (`type Error = String`). Fixing it means giving that crate a real error type.
- `archive::Error::BadMonth(#[from] MonthOutOfRange)` is unreachable: jiff months are 1..=12 and `Month::try_from` cannot fail at that call site. `BadMonth`/`MonthOutOfRange` could be deleted in favour of `Month::new`.
- `build::Error::Item(page::Failure)` is currently unused by `build`'s own flow; it exists for `?` conversions and the renderer.
- `server.rs` rebuild failures render twice (JSON payload + log) because `Report` isn't `Clone`; the log line currently reads `rebuild failed:` followed by the rendered block.
- `server.rs` still has the `todo!()` for sending failure details to the browser, and no persistent error state in the UI.
- `RenderTemplate { path }` is the **output** path (from `Item::path`, a `RootedPath`), not the source path; the source path is `Failure.path`.

## Gotchas learned

- miette drops the footer (where `help:` lives) for nested causes (`graphical.rs:405-406`), so advice must sit on the top-level report — hence `Failure` using `#[diagnostic(forward(source))]` rather than relying on the inner error being a cause.
- `#[error(transparent)]` forwards `source()` to the *inner's* source, so a transparent wrapper does not print the inner message twice. `#[diagnostic(transparent)]`/`#[diagnostic(forward(field))]` are separate and are what forward `help`/`source_code`/`labels`.
- `NamedSource<S: SourceCode + 'static>` and `SourceCode: Send + Sync`: `Arc<str>` is required, `Rc` is impossible; rayon's `R: Send` on the prepare/render passes requires the same.
- `Report` is not `Clone`; `Report::downcast::<E>()` exists if a concrete error is needed at the boundary.
- serde_yaml locations are 1-based; the snippet's line numbers come from the file, not from the YAML slice.
- Contexts serialise `Source`, so `serde`'s `rc` feature is not enabled; the one field that needs it uses `serialize_with`.

## Reproduction sites

Recreate under `/tmp` (each is a copy of `sites/v6` with `find ... -name .DS_Store -delete`):

- `/tmp/lx-err`: `content/pages/404.md` with `permalink: 404.htm` → help line.
- `/tmp/lx-multi`: six broken pages covering `permalink: 404.htm`, `title: [unclosed`, missing `title`, `date: not-a-date`, no front matter, and an unclosed `.lx.html` fence → six blocks.
- `/tmp/lx-lx`: a `.lx.html` with `title: [unclosed` → templated front-matter snippet.
- `/tmp/lx-render`: pages with `layout: missing-*.jinja` → render-phase chain with the source file as the header.
