pub mod vfs;

use std::{
   error, fmt,
   fs::{self, File},
   io,
};

use arborium::Highlighter;
use camino::{Utf8Path, Utf8PathBuf};
use jiff::Timestamp;
use log::{debug, trace};
use miette::{Diagnostic, Report};
use minijinja::value::Serde;
use rayon::{iter::Either, prelude::*};
use thiserror::Error;

use crate::{
   archive::{self, Archive},
   canonicalized::Canonicalized,
   collection,
   data::{
      config::{self, Config, ConfigData},
      item::cascade::Cascade,
   },
   datetime::Date,
   light_dark, live_reload,
   page::{self, Item, Kind, RenderInfo, Source},
   path::{
      CONTENT_DIR, ContentPath, DATA_FILE, STATIC_DIR, STYLES_DIR, SitePath, UI_DIR,
   },
   spacewell::spacewell,
   style, templates,
};

use vfs::{Provenance, Vfs};

pub fn build_in(directory: Canonicalized) -> Result<(), Error> {
   build_from_config(&directory, Mode::Build)
}

pub fn build_from_config(directory: &Canonicalized, mode: Mode) -> Result<(), Error> {
   let config = Config::in_dir(directory)?;
   build(directory, config, mode, None)
}

fn highlighting_css(
   settings: &config::SyntaxHighlighting,
   mode: style::OutputMode,
) -> Result<String, Error> {
   let themes = arborium::theme::builtin::all();
   let theme = |name: &str| {
      themes
         .iter()
         .find(|theme| theme.name == name)
         .ok_or_else(|| Error::HighlightingTheme {
            name: name.to_owned(),
         })
   };
   let light = theme(&settings.light)?;
   let dark = theme(&settings.dark)?;
   let css = light_dark::Config { light, dark }.to_css();
   style::convert_css(&css, mode).map_err(Error::from)
}

pub fn styles_for_site(
   directory: &Canonicalized,
   mode: style::OutputMode,
) -> Result<String, Error> {
   let cfg = Config::in_dir(directory)?;
   let stylesheet = SitePath::root_stylesheet().to_absolute(directory.as_ref());
   if !stylesheet.is_file() {
      return Err(Error::NoRootStylesheet {
         directory: directory.as_ref().to_owned(),
      });
   }

   let mut css = style::convert(&stylesheet, mode)?;
   if let Some(settings) = &cfg.data().syntax_highlighting {
      css.push('\n');
      css.push_str(&highlighting_css(settings, mode)?);
   }
   Ok(css)
}

fn is_root_style(directory: &Utf8Path, path: &Utf8Path) -> bool {
   !path
      .file_name()
      .expect("all CSS files have file names")
      .starts_with('_')
      && path.parent() == Some(directory.join(STYLES_DIR).as_path())
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Mode {
   Build,
   Serve,
}

// TODO: further split this apart.
pub fn build(
   directory: &Canonicalized,
   config: Config,
   mode: Mode,
   reusable_vcs: Option<&mut Vfs>,
) -> Result<(), Error> {
   debug!("Building in {directory}");

   let mut local_only_vfs = Vfs::new();
   let vfs = reusable_vcs.unwrap_or(&mut local_only_vfs);

   clear_output_dir(config.data(), mode)?;

   let mut config = config;
   if mode == Mode::Serve {
      config.set_url("");
   }

   let input_dir = directory.as_ref();
   let site_files = SiteFiles::in_dir(input_dir)?;
   trace!("Site files: {site_files}");
   let highlighting_css = config
      .data()
      .syntax_highlighting
      .as_ref()
      .map(|settings| highlighting_css(settings, style::OutputMode::Dev))
      .transpose()?;

   trace!("all templates: {:?}", site_files.templates);

   let mut jinja_env = templates::load(site_files.templates, |path| {
      let site_ui_dir = input_dir.join(UI_DIR);
      if path.starts_with(&site_ui_dir) {
         Ok(path.strip_prefix(&site_ui_dir).unwrap())
      } else {
         Err(Error::TemplatePath {
            path: path.to_owned(),
         })?
      }
   })?;
   minijinja_contrib::add_to_environment(&mut jinja_env);

   fs::create_dir_all(&config.data().output).map_err(|source| Error::CreateDir {
      path: config.data().output.clone(),
      source,
   })?;

   let sources = load_sources(&site_files.content, input_dir)?;

   debug!("loaded {count} pages", count = sources.len());

   let cascade = Cascade::new(&site_files.data, |path| {
      let path = path.to_absolute(input_dir);
      let fd = File::open(&path).map_err(|source| Error::OpenFile {
         source,
         file: path.clone(),
      })?;
      serde_yaml::from_reader(&fd)
         .map_err(|source| Error::ParseMetadata { source, file: path })
   })?;

   let (errors, prepared_pages): (Vec<_>, Vec<_>) = sources
      .par_iter()
      .map(|source| {
         page::prepare(source, &cascade, config.data()).map(|prepared| (prepared, source))
      })
      .partition_map(Either::from);

   if !errors.is_empty() {
      return Err(Error::preparing_page(errors));
   }

   debug!("prepared {count} pages", count = prepared_pages.len());

   let highlighter = Highlighter::new();

   let (errors, items): (Vec<_>, Vec<_>) = prepared_pages
      .into_par_iter()
      .map(|(prepared, source)| {
         prepared
            .process(&mut highlighter.fork(), |text, metadata| {
               let after_jinja = jinja_env
                  .render_str(text, Serde(metadata))
                  .map_err(|source| Error::rewrite(source, text))?;
               let well_spaced = spacewell(&after_jinja)?.into_owned();
               Ok(well_spaced)
            })
            .and_then(|processed| Item::from_processed(processed, source, config.data()))
      })
      .partition_map(Either::from);

   if !errors.is_empty() {
      return Err(Error::rendering_pages(errors));
   }

   // TODO: build taxonomies.
   // TODO: Identify the taxonomical system I want to use for the site(s)!
   let built_at =
      Date::from(Timestamp::now().to_zoned_datetime(config.data().time_zone.clone()));
   let archive = Archive::new(items.iter()).map_err(Error::from)?;
   let render_info = RenderInfo {
      config: config.data(),
      built_at,
      archive: &archive,
      collections: collection::from_items(&items),
   };

   let styles = site_files
      .styles
      .iter()
      // only build the “root” files
      .filter(|path| is_root_style(input_dir, path))
      .cloned()
      .collect::<Vec<_>>();

   for static_file in &site_files.static_files {
      let relative_path = static_file
         .strip_prefix(input_dir.join(STATIC_DIR))
         .map_err(|_| Error::StripPrefix {
            prefix: input_dir.to_owned(),
            path: static_file.clone(),
         })?;

      vfs.insert(relative_path, Provenance::Static(static_file.clone()))?;
   }

   for item in &items {
      let provenance =
         Provenance::Content(item.source().path.to_site_path().as_path().to_owned());
      vfs.insert(&item.output_path, provenance)?;
   }

   for css_file in &styles {
      let relative_path = css_file
         .strip_prefix(input_dir.join(STYLES_DIR))
         .map_err(|_| Error::StripPrefix {
            prefix: input_dir.to_owned(),
            path: css_file.clone(),
         })?
         .with_extension("css");

      vfs.insert(&relative_path, Provenance::Style(css_file.clone()))?;
   }

   if highlighting_css.is_some() {
      vfs.insert(
         Utf8Path::new("highlighting.css"),
         Provenance::GeneratedStyle(config.at().to_absolute(input_dir)),
      )?;
   }

   debug!("Copying {} static files", site_files.static_files.len());
   for static_file in site_files.static_files.iter() {
      let relative_path = static_file
         .strip_prefix(input_dir.join(STATIC_DIR))
         .map_err(|_| Error::StripPrefix {
            prefix: input_dir.to_owned(),
            path: static_file.clone(),
         })?;
      let path = config.data().output.join(relative_path);
      copy(static_file, &path)?;
   }

   // TODO: this can and probably should use async?
   for item in &items {
      let path = config.data().output.join(&item.output_path);

      trace!(
         "writing page {} to {}",
         item.title().unwrap_or("<untitled>"),
         path
      );
      let containing_dir = path
         .parent()
         .unwrap_or_else(|| panic!("{path} should have a containing dir!"));

      fs::create_dir_all(containing_dir).map_err(|e| Error::CreateOutputDirectory {
         path: containing_dir.to_owned(),
         source: e,
      })?;

      let mut rendered = item.render(&jinja_env, &render_info)?;

      if item.produces_html() {
         live_reload::inject_for(mode, &mut rendered).map_err(|source| {
            Error::LiveReload {
               path: path.clone(),
               source,
            }
         })?;
      }

      emit(&path, &rendered)?;
   }

   for css_file in styles {
      trace!("building CSS for {css_file}");
      let converted = style::convert(&css_file, style::OutputMode::Dev)?;
      let relative_path =
         css_file
            .strip_prefix(input_dir.join(STYLES_DIR))
            .map_err(|_| Error::StripPrefix {
               prefix: input_dir.to_owned(),
               path: css_file.clone(),
            })?;

      let path = config
         .data()
         .output
         .join(relative_path)
         .with_extension("css");
      emit(&path, &converted)?;
   }

   if let Some(css) = highlighting_css {
      emit(&config.data().output.join("highlighting.css"), css)?;
   }

   Ok(())
}

fn clear_output_dir(config: &ConfigData, _mode: Mode) -> Result<(), Error> {
   // TODO: only do this if in `Mode::Build`; in `Mode::Serve`, clear in-memory cache
   //   instead.
   debug!("Removing output directory {}", config.output);
   if let Err(io_err) = fs::remove_dir_all(&config.output)
      && io_err.kind() != io::ErrorKind::NotFound
   {
      Err(Error::RemoveDir {
         source: io_err,
         path: config.output.clone(),
      })
   } else {
      Ok(())
   }
}

fn copy(from: &Utf8Path, to: &Utf8Path) -> Result<(), Error> {
   let output_dir = to.parent().expect("must have a real parent");
   fs::create_dir_all(output_dir).map_err(|source| Error::CreateOutputDirectory {
      path: output_dir.to_owned(),
      source,
   })?;
   fs::copy(from, to).map_err(|source| Error::CopyFile {
      from: from.to_owned(),
      to: to.to_owned(),
      source,
   })?;
   Ok(())
}

fn emit(path: &Utf8Path, content: impl AsRef<[u8]>) -> Result<(), Error> {
   let output_dir = path.parent().expect("must have a real parent");
   fs::create_dir_all(output_dir).map_err(|source| Error::CreateOutputDirectory {
      path: output_dir.to_owned(),
      source,
   })?;
   fs::write(path, content).map_err(|source| Error::WriteFile {
      path: path.to_owned(),
      source,
   })?;
   Ok(())
}

fn load_sources<S>(source_files: S, site_root: &Utf8Path) -> Result<Vec<Source>, Error>
where
   S: IntoIterator,
   S::Item: AsRef<Utf8Path>,
{
   let mut sources = Vec::new();
   let mut errors = Vec::new();
   for path in source_files {
      let path = path.as_ref();
      let site_path = SitePath::from_absolute(site_root, path)?;
      let content_path = ContentPath::try_from(&site_path)?;
      match fs::read_to_string(path) {
         Ok(contents) => sources.push(Source {
            kind: Kind::from(&content_path),
            path: content_path,
            contents: contents.into(),
         }),
         Err(e) => errors.push(ContentError {
            path: path.to_owned(),
            source: e,
         }),
      }
   }

   if errors.is_empty() {
      Ok(sources)
   } else {
      Err(Error::Content(errors))
   }
}

#[derive(Error, Debug, Diagnostic)]
pub enum Error {
   #[error(transparent)]
   LoadTemplates {
      #[from]
      source: templates::Error,
   },

   #[error("could not rewrite the page text with minijinja")]
   Rewrite {
      text: String,
      source: minijinja::Error,
   },

   #[error("failed to read file '{file}'")]
   OpenFile {
      source: io::Error,
      file: Utf8PathBuf,
   },

   #[error("could not parse metadata from '{file}'")]
   ParseMetadata {
      source: serde_yaml::Error,
      file: Utf8PathBuf,
   },

   #[error("could not load site config")]
   Config {
      #[from]
      source: config::Error,
   },

   #[error("could not load one or more site content sources")]
   Content(Vec<ContentError>),

   #[error(transparent)]
   #[diagnostic(transparent)]
   Item(#[from] page::Failure),

   #[error(transparent)]
   Page(PageError),

   #[error("could not create output directory '{path}'")]
   CreateOutputDirectory {
      path: Utf8PathBuf,
      source: io::Error,
   },

   #[error("could not copy from {from} to {to}")]
   CopyFile {
      from: Utf8PathBuf,
      to: Utf8PathBuf,
      source: io::Error,
   },

   #[error("could not write to {path}")]
   WriteFile {
      path: Utf8PathBuf,
      source: io::Error,
   },

   #[error("bad glob pattern: '{pattern}'")]
   GlobPattern {
      pattern: String,
      source: glob::PatternError,
   },

   #[error(transparent)]
   Glob { source: glob::GlobError },

   #[error(
      "the site has no content directory at '{path}'; create it and add content to build the site"
   )]
   MissingContentDir { path: Utf8PathBuf },

   #[error("found no content in '{path}'; add content to build the site")]
   EmptyContentDir { path: Utf8PathBuf },

   #[error("could not walk the content directory")]
   ContentWalk { source: ignore::Error },

   // Doesn't bother with the source error because it's [`std::path::StripPrefixError`],
   // which is fundamentally uninteresting (it's just a tuple struct with a private
   // internal `()` so it cannot be constructed other than by `strip_prefix`, and `camino`
   // delegates to it.
   #[error("could not strip prefix '{prefix}' from path '{path}'")]
   StripPrefix {
      prefix: Utf8PathBuf,
      path: Utf8PathBuf,
   },

   #[error("error compiling CSS")]
   Styles {
      #[from]
      source: style::Error,
   },

   #[error("site directory '{directory}' has no _styles/style.css stylesheet")]
   NoRootStylesheet { directory: Utf8PathBuf },

   #[error("invalid syntax highlighting theme name: {name}")]
   HighlightingTheme { name: String },

   #[error(transparent)]
   Archive {
      #[from]
      source: archive::Error,
   },

   #[error("invalid template path {path}")]
   TemplatePath { path: Utf8PathBuf },

   #[error("could not delete directory '{path}'")]
   RemoveDir {
      path: Utf8PathBuf,
      source: io::Error,
   },

   #[error("could not create directory '{path}'")]
   CreateDir {
      path: Utf8PathBuf,
      source: io::Error,
   },

   #[error(transparent)]
   Path(#[from] crate::path::Error),

   #[error(transparent)]
   NonUtf8Path {
      #[from]
      source: camino::FromPathBufError,
   },

   #[error("could not inject live reload into '{path}'")]
   LiveReload {
      path: Utf8PathBuf,
      source: live_reload::Error,
   },

   #[error(transparent)]
   Vfs(#[from] vfs::Error),
}

impl Error {
   fn rewrite(
      source: minijinja::Error,
      text: &str,
   ) -> Box<dyn error::Error + Send + Sync> {
      Box::new(Error::Rewrite {
         source,
         text: text.to_owned(),
      })
   }

   fn preparing_page(errors: Vec<page::Failure>) -> Error {
      Error::Page(PageError {
         errors: errors.into_iter().map(PageFailure::from).collect(),
         kind: PageErrorKind::Prepare,
      })
   }

   fn rendering_pages(errors: Vec<page::Failure>) -> Error {
      Error::Page(PageError {
         errors: errors.into_iter().map(PageFailure::from).collect(),
         kind: PageErrorKind::Render,
      })
   }
}

#[derive(Debug, Clone, Copy)]
enum PageErrorKind {
   Prepare,
   Render,
}

fn page_error_summary(kind: &PageErrorKind, count: usize) -> String {
   let pages = if count == 1 { "page" } else { "pages" };

   match kind {
      PageErrorKind::Prepare => {
         format!("could not prepare {count} {pages} for rendering")
      }
      PageErrorKind::Render => format!("could not render {count} {pages}"),
   }
}

#[derive(Error, Debug)]
#[error("{}", page_error_summary(.kind, .errors.len()))]
pub struct PageError {
   errors: Vec<PageFailure>,
   kind: PageErrorKind,
}

impl miette::Diagnostic for PageError {
   fn related<'a>(
      &'a self,
   ) -> Option<Box<dyn Iterator<Item = &'a dyn miette::Diagnostic> + 'a>> {
      Some(Box::new(
         self
            .errors
            .iter()
            .map(|error| error as &dyn miette::Diagnostic),
      ))
   }
}

#[derive(Debug)]
struct PageFailure {
   path: Utf8PathBuf,
   source: Box<page::Error>,
}

impl From<page::Failure> for PageFailure {
   fn from(failure: page::Failure) -> Self {
      Self {
         path: failure.path,
         source: failure.source,
      }
   }
}

impl std::fmt::Display for PageFailure {
   fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
      self.path.fmt(f)
   }
}

impl std::error::Error for PageFailure {}

impl miette::Diagnostic for PageFailure {
   fn related<'a>(
      &'a self,
   ) -> Option<Box<dyn Iterator<Item = &'a dyn miette::Diagnostic> + 'a>> {
      Some(Box::new(std::iter::once(
         self.source.as_ref() as &dyn miette::Diagnostic
      )))
   }
}

impl crate::diagnostics::IntoReports for Error {
   fn into_reports(self) -> Vec<Report> {
      match self {
         Error::Page(page_error) => vec![Report::new(page_error)],

         Error::Content(errors) => errors.into_iter().map(Report::new).collect(),

         other => vec![Report::new(other)],
      }
   }
}

#[derive(Error, Debug, Diagnostic)]
#[error("Could not load file {path}")]
pub struct ContentError {
   source: io::Error,
   path: Utf8PathBuf,
}

struct SiteFiles {
   content: Vec<Utf8PathBuf>,
   data: Vec<ContentPath>,
   templates: Vec<Utf8PathBuf>,
   static_files: Vec<Utf8PathBuf>,
   styles: Vec<Utf8PathBuf>,
}

impl SiteFiles {
   fn in_dir(in_dir: &Utf8Path) -> Result<SiteFiles, Error> {
      let content_dir = in_dir.join(CONTENT_DIR);
      trace!("content_dir: {content_dir}");

      let data = resolved_paths_for(&format!("{content_dir}/**/{DATA_FILE}"))?
         .into_iter()
         .map(|path| {
            let site_path = SitePath::from_absolute(in_dir, &path)?;
            Ok(ContentPath::try_from(&site_path)?)
         })
         .collect::<Result<Vec<_>, Error>>()?;
      let content = content_files(&content_dir)?;

      let site_files = SiteFiles {
         content,
         data,
         templates: resolved_paths_for(&format!("{in_dir}/{UI_DIR}/**/*.jinja"))?,
         static_files: resolved_paths_for(&format!("{in_dir}/{STATIC_DIR}/**/*"))?,
         styles: resolved_paths_for(&format!("{in_dir}/{STYLES_DIR}/**/*.css"))?,
      };

      Ok(site_files)
   }
}

impl fmt::Display for SiteFiles {
   fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
      // Yes, I could do these alignments with format strings; maybe at some
      // point I will switch to that.
      writeln!(f)?;
      writeln!(f, "  content files:{}", display_paths(&self.content))?;
      writeln!(f, "  data files:{}", display_paths(&self.data))?;
      writeln!(f, "  style files:{}", display_paths(&self.styles))?;
      writeln!(f, "  template files:{}", display_paths(&self.templates))?;
      Ok(())
   }
}

fn display_paths<T: fmt::Display>(paths: &[T]) -> String {
   if paths.is_empty() {
      return String::from(" (none)");
   }

   let sep = String::from("\n      ");
   let path_strings = paths
      .iter()
      .map(ToString::to_string)
      .collect::<Vec<_>>()
      .join(&sep);

   sep + &path_strings
}

fn content_files(content_dir: &Utf8Path) -> Result<Vec<Utf8PathBuf>, Error> {
   if !content_dir.is_dir() {
      return Err(Error::MissingContentDir {
         path: content_dir.to_owned(),
      });
   }

   let mut files = Vec::new();

   // Allow hidden files; leave all the other default filters in place.
   for entry in ignore::WalkBuilder::new(content_dir).hidden(false).build() {
      let entry = entry.map_err(|source| Error::ContentWalk { source })?;

      if entry
         .file_type()
         .is_some_and(|file_type| file_type.is_file())
      {
         let path = Utf8PathBuf::try_from(entry.into_path())?;

         if path.file_name() != Some(DATA_FILE) {
            files.push(path);
         }
      }
   }

   if files.is_empty() {
      return Err(Error::EmptyContentDir {
         path: content_dir.to_owned(),
      });
   }

   files.sort();
   Ok(files)
}

fn resolved_paths_for(glob_src: &str) -> Result<Vec<Utf8PathBuf>, Error> {
   glob::glob(glob_src)
      .map_err(|source| Error::GlobPattern {
         pattern: glob_src.to_string(),
         source,
      })?
      .try_fold(Vec::new(), |mut good, result| match result {
         Ok(path) => {
            good.push(Utf8PathBuf::try_from(path)?);
            Ok(good)
         }
         Err(source) => Err(Error::Glob { source }),
      })
      .map(|paths| paths.into_iter().filter(|path| path.is_file()).collect())
}

#[cfg(test)]
mod tests {
   use std::sync::atomic::{AtomicUsize, Ordering};

   use indoc::formatdoc;

   use super::*;

   #[test]
   fn content_walk_skips_hidden_ignored_and_data_files() {
      let site = Site::new();

      site.write("_ui/base.jinja", "{{ content }}");
      site.write("content/index.md", "---\ntitle: Index\n---\nbody");
      site.write("content/.hidden.file", "---\ntitle: Hidden\n---\nbody");
      site.write("content/ignored.md", "---\ntitle: Ignored\n---\nbody");
      site.write("content/.ignore", "ignored.md\n.ignore");
      site.write(&format!("content/nested/{DATA_FILE}"), "title: Nested");

      site.build();

      assert_eq!(site.outputs(), vec![".hidden.file", "index.html"]);
   }

   #[test]
   fn raw_content_is_copied_verbatim() {
      let site = Site::new();
      let source = "{\n  \"a\": 1\n}\n";
      site.write("content/data/thing.json", source);

      site.build();

      let copied = fs::read_to_string(site.root.join("public/data/thing.json")).unwrap();
      assert_eq!(copied, source);
   }

   #[test]
   fn build_emits_syntax_highlighting_stylesheet_from_site_config() {
      let site = Site::new();
      let config_path = site.root.join("config.lx.yaml");
      let mut config = fs::read_to_string(&config_path).unwrap();
      config.push_str(
         "\nsyntax_highlighting:\n  light: Alabaster\n  dark: Catppuccin Mocha\n",
      );
      site.write("config.lx.yaml", &config);
      site.write("content/data.json", "{}");

      site.build();

      let css = fs::read_to_string(site.root.join("public/highlighting.css")).unwrap();
      assert!(css.contains("a-k") && css.contains("light-dark("));
   }

   #[test]
   fn build_rejects_a_static_file_colliding_with_generated_highlighting_css() {
      let site = Site::new();
      let config_path = site.root.join("config.lx.yaml");
      let mut config = fs::read_to_string(&config_path).unwrap();
      config.push_str(
         "\nsyntax_highlighting:\n  light: Alabaster\n  dark: Catppuccin Mocha\n",
      );
      site.write("config.lx.yaml", &config);
      site.write("content/data.json", "{}");
      site.write("_static/highlighting.css", "body { color: red; }");

      let error = site.try_build().unwrap_err();

      assert!(matches!(
         error,
         Error::Vfs(vfs::Error::DuplicateOutput {
            existing: Provenance::Static(_),
            incoming: Provenance::GeneratedStyle(_),
            ..
         })
      ));
   }

   #[test]
   fn styles_for_site_config_includes_root_and_theme_css() {
      let site = Site::new();
      let config_path = site.root.join("config.lx.yaml");
      let mut config = fs::read_to_string(&config_path).unwrap();
      config.push_str(
         "\nsyntax_highlighting:\n  light: Alabaster\n  dark: Catppuccin Mocha\n",
      );
      site.write("config.lx.yaml", &config);
      site.write("_styles/style.css", "body { color: red; }");
      let directory = Canonicalized::try_from(site.root.clone()).unwrap();

      let css = styles_for_site(&directory, style::OutputMode::Dev).unwrap();

      assert!(css.contains("body"));
      assert!(css.contains("a-k") && css.contains("light-dark("));
   }

   #[test]
   fn build_from_config_uses_theme_names_from_the_latest_config_file() {
      let site = Site::new();
      let config_path = site.root.join("config.lx.yaml");
      let mut config = fs::read_to_string(&config_path).unwrap();
      config.push_str(
         "\nsyntax_highlighting:\n  light: Alabaster\n  dark: Catppuccin Mocha\n",
      );
      site.write("config.lx.yaml", &config);
      site.write("content/data.json", "{}");
      let directory = Canonicalized::try_from(site.root.clone()).unwrap();

      build_from_config(&directory, Mode::Build).unwrap();
      let first = fs::read_to_string(site.root.join("public/highlighting.css")).unwrap();

      config = config
         .replace("Alabaster", "Rustdoc Light")
         .replace("Catppuccin Mocha", "Rustdoc Ayu");
      site.write("config.lx.yaml", &config);
      build_from_config(&directory, Mode::Build).unwrap();
      let second = fs::read_to_string(site.root.join("public/highlighting.css")).unwrap();

      assert_ne!(first, second);
   }

   #[test]
   fn build_requires_a_content_directory() {
      let site = Site::new();

      assert!(matches!(
         site.try_build(),
         Err(Error::MissingContentDir { .. })
      ));
   }

   #[test]
   fn build_requires_content_in_the_content_directory() {
      let site = Site::new();
      site.mkdir(CONTENT_DIR);

      assert!(matches!(
         site.try_build(),
         Err(Error::EmptyContentDir { .. })
      ));
   }

   #[test]
   fn build_rejects_content_that_is_only_data_files_or_ignored() {
      let site = Site::new();
      site.write("content/nested/_data.lx.yaml", "title: Nested");

      assert!(matches!(
         site.try_build(),
         Err(Error::EmptyContentDir { .. })
      ));

      let site = Site::new();
      site.write("content/ignored.md", "---\ntitle: Ignored\n---\nbody");
      site.write("content/.ignore", "*.md\n.ignore");

      assert!(matches!(
         site.try_build(),
         Err(Error::EmptyContentDir { .. })
      ));
   }

   #[test]
   fn build_rejects_duplicate_outputs() {
      let site = Site::new();

      site.write("content/foo.json", "{}");
      site.write("_static/foo.json", "{}");

      let error = site.try_build().unwrap_err();

      assert!(matches!(
         error,
         Error::Vfs(vfs::Error::DuplicateOutput {
            existing: vfs::Provenance::Static(_),
            incoming: vfs::Provenance::Content(_),
            ..
         })
      ));
   }

   #[test]
   fn build_rejects_a_stylesheet_colliding_with_a_static_file() {
      let site = Site::new();

      site.write("content/notes.txt", "hi");
      site.write("_static/main.css", "body { color: red; }");
      site.write("_styles/main.css", "body { color: blue; }");

      let error = site.try_build().unwrap_err();

      assert!(matches!(
         error,
         Error::Vfs(vfs::Error::DuplicateOutput {
            existing: vfs::Provenance::Static(_),
            incoming: vfs::Provenance::Style(_),
            ..
         })
      ));
   }

   #[test]
   fn build_rejects_a_stylesheet_colliding_with_content() {
      let site = Site::new();

      site.write("content/main.css", "body { color: red; }");
      site.write("_styles/main.css", "body { color: blue; }");

      let error = site.try_build().unwrap_err();

      assert!(matches!(
         error,
         Error::Vfs(vfs::Error::DuplicateOutput {
            existing: vfs::Provenance::Content(_),
            incoming: vfs::Provenance::Style(_),
            ..
         })
      ));
   }

   #[test]
   fn build_rejects_conflicting_outputs() {
      let site = Site::new();

      site.write("_ui/base.jinja", "{{ content }}");
      site.write("content/foo", "raw");
      site.write("content/foo.md", "---\ntitle: Foo\n---\nbody");

      assert!(matches!(
         site.try_build(),
         Err(Error::Vfs(vfs::Error::ConflictingOutputs { .. }))
      ));
   }

   #[test]
   fn rebuild_reports_preserve_each_page_failure() {
      let error = Error::preparing_page(vec![
         page::Failure {
            path: Utf8PathBuf::from("content/a.md"),
            source: Box::new(page::Error::MissingMetadata),
         },
         page::Failure {
            path: Utf8PathBuf::from("content/b.md"),
            source: Box::new(page::Error::MissingMetadata),
         },
      ]);

      let reports = crate::server::rebuild_error_reports(error);
      assert_eq!(reports.len(), 1);
      let tty = crate::diagnostics::render_reports(
         &reports,
         crate::diagnostics::Context::Tty { color_safe: false },
      );
      let json =
         crate::diagnostics::render_reports(&reports, crate::diagnostics::Context::Json);

      let expected = concat!(
         "  × could not prepare 2 pages for rendering\n",
         "  ├─▶   × content/a.md\n",
         "  │     ╰─▶   × no metadata\n",
         "  ╰─▶   × content/b.md\n",
         "        ╰─▶   × no metadata\n",
      );
      assert_eq!(tty, expected);
      assert_eq!(json, expected);
   }

   #[test]
   fn template_render_errors_include_the_template_source() {
      let site = Site::new();
      site.write("_ui/feed.jinja", "{% include \"base.jinja\" %}\n");
      site.write("_ui/base.jinja", "before\n{{ item.potato() }}\nafter\n");
      site.write("content/feed.lx.xml", "---\nlayout: feed.jinja\n---\nbody");

      let directory = Canonicalized::try_from(site.root.clone()).unwrap();
      let config = Config::in_dir(&directory).unwrap();
      let error = build(&directory, config, Mode::Build, None).unwrap_err();
      let rendered = crate::diagnostics::render(error, crate::diagnostics::Context::Json);

      assert!(rendered.contains("base.jinja:2"), "{rendered}");
      assert!(rendered.contains("{{ item.potato() }}"), "{rendered}");
   }

   #[test]
   fn serve_builds_use_root_relative_urls() {
      let site = Site::new();
      site.write(
         "_ui/base.jinja",
         "<body>{{ item.url }}|{{ config.url }}</body>",
      );
      site.write("content/a.md", "---\ntitle: A\n---\nbody");

      site.build();
      let built = fs::read_to_string(site.root.join("public/a/index.html")).unwrap();
      assert_eq!(
         built,
         "<body>https://example.com/a/|https://example.com</body>"
      );

      site.serve();
      let served = fs::read_to_string(site.root.join("public/a/index.html")).unwrap();
      assert!(served.contains("<body>/a/|"));
      assert!(!served.contains("https://example.com"));
   }

   #[test]
   fn build_applies_spacewell_after_jinja() {
      let site = Site::new();
      site.write("_ui/base.jinja", "{{ content }}");
      site.write(
         "content/greeting.md",
         "---\ntitle: A—B\n---\n{{title}} J.R.R. Tolkien, pp. 10–20 and said \"hello\" 'quietly'.",
      );

      site.build();

      let rendered =
         fs::read_to_string(site.root.join("public/greeting/index.html")).unwrap();
      assert_eq!(
         rendered,
         "<p>A&hairsp;&mdash;&hairsp;B J.&hairsp;R.&hairsp;R. Tolkien, pp. <dash-wrap>10&thinsp;&ndash;&thinsp;20</dash-wrap> and said <open-quote type=\"double\">“</open-quote>hello<close-quote type=\"double\">”</close-quote> <open-quote type=\"single\">‘</open-quote>quietly<close-quote type=\"single\">’</close-quote>.</p>\n"
      );
   }

   #[test]
   fn live_reload_applies_only_to_html_outputs() {
      let site = Site::new();

      site.write("_ui/base.jinja", "<html><body>{{ content }}</body></html>");
      site.write("_ui/feed.jinja", "<feed>{{ content }}</feed>");
      site.write("_ui/page.jinja", "<html><body>{{ content }}</body></html>");
      site.write("content/index.md", "---\ntitle: Index\n---\nbody");
      site.write("content/feed.lx.xml", "---\nlayout: feed.jinja\n---\nbody");
      site.write("content/page.lx.html", "---\nlayout: page.jinja\n---\nbody");
      site.write("content/robots.html", "<html><body>raw</body></html>");

      site.serve();

      let rendered =
         |path: &str| fs::read_to_string(site.root.join("public").join(path)).unwrap();

      assert!(rendered("index.html").contains("live-reload.js"));
      assert!(rendered("page.html").contains("live-reload.js"));
      assert!(!rendered("feed.xml").contains("live-reload.js"));
      assert!(!rendered("robots.html").contains("live-reload.js"));
   }

   struct Site {
      root: Utf8PathBuf,
   }

   impl Site {
      fn new() -> Self {
         static COUNTER: AtomicUsize = AtomicUsize::new(0);
         let root = Utf8PathBuf::from_path_buf(std::env::temp_dir())
            .unwrap()
            .join(format!(
               "lx-{}-{}",
               std::process::id(),
               COUNTER.fetch_add(1, Ordering::Relaxed)
            ));
         fs::create_dir_all(&root).unwrap();

         let site = Site { root };

         site.write(
            "config.lx.yaml",
            &formatdoc! {r#"
               url: https://example.com
               repo: https://example.com/repo
               title: {{ normal: Example }}
               description: Example
               author:
                  name: Example
                  email: hello@example.com
                  links: {{}}
               output: {}/public
               time_zone: America/Denver
               image:
                  url: https://example.com/image.png
               default_layout: base.jinja
               "#,
               site.root
            },
         );

         site
      }

      fn mkdir(&self, path: &str) {
         fs::create_dir_all(self.root.join(path)).unwrap();
      }

      fn write(&self, path: &str, contents: &str) {
         let path = self.root.join(path);
         fs::create_dir_all(path.parent().unwrap()).unwrap();
         fs::write(&path, contents).unwrap();
      }

      fn build(&self) {
         self.build_in(Mode::Build).unwrap();
      }

      fn serve(&self) {
         self.build_in(Mode::Serve).unwrap();
      }

      fn try_build(&self) -> Result<(), Error> {
         self.build_in(Mode::Build)
      }

      fn build_in(&self, mode: Mode) -> Result<(), Error> {
         let directory = Canonicalized::try_from(self.root.clone()).unwrap();
         let config = Config::in_dir(&directory).unwrap();
         build(&directory, config, mode, None)
      }

      fn outputs(&self) -> Vec<String> {
         let mut paths = Vec::new();
         let mut dirs = vec![self.root.join("public")];

         while let Some(dir) = dirs.pop() {
            for entry in fs::read_dir(&dir).unwrap() {
               let path = Utf8PathBuf::from_path_buf(entry.unwrap().path()).unwrap();
               if path.is_dir() {
                  dirs.push(path);
               } else {
                  paths.push(
                     path
                        .strip_prefix(self.root.join("public"))
                        .unwrap()
                        .to_string(),
                  );
               }
            }
         }

         paths.sort();
         paths
      }
   }

   impl Drop for Site {
      fn drop(&mut self) {
         fs::remove_dir_all(&self.root).unwrap();
      }
   }
}
