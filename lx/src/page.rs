use crate::{
   archive::Archive,
   data::{
      config::ConfigData,
      item::{self, Metadata, cascade::Cascade, serial},
   },
   datetime::Date,
   path::ContentPath,
   templates,
};
use arborium::Highlighter;
use camino::{Utf8Path, Utf8PathBuf};
use json_feed::Author;
use lx_md::{self, RenderError, ToRender};
use miette::Diagnostic;
use miette::{NamedSource, SourceSpan};
use minijinja::Environment;
use serde::{Deserialize, Serialize};
use slug::slugify;
use std::{cmp::Ordering, error, sync::Arc};
use std::{fmt, hash::Hash};
use thiserror::Error;
use uuid::Uuid;

pub fn prepare<'e>(
   source: &'e Source,
   cascade: &Cascade,
   config: &ConfigData,
) -> Result<Prepared<'e>, Failure> {
   prepare_inner(source, cascade, config).map_err(|error| Failure {
      path: source.failure_path(),
      source: Box::new(error),
   })
}

fn prepare_inner<'e>(
   source: &'e Source,
   cascade: &Cascade,
   config: &ConfigData,
) -> Result<Prepared<'e>, Error> {
   match &source.kind {
      Kind::Markdown => Ok(Prepared::page(prepare_markdown(source, cascade, config)?)),

      Kind::Templated(_) => {
         Ok(Prepared::page(prepare_template(source, cascade, config)?))
      }

      Kind::Raw => Ok(Prepared::Raw(source)),
   }
}

fn prepare_markdown<'e>(
   source: &'e Source,
   cascade: &Cascade,
   config: &ConfigData,
) -> Result<PreparedPage<'e>, Error> {
   let prepared = lx_md::prepare(&source.contents)?;

   let metadata = prepared.metadata.ok_or(Error::MissingMetadata)?;

   let item_metadata = serial::Item::try_parse(
      &metadata.src,
      source.path.as_ref(),
      Arc::clone(&source.contents),
      metadata.offset,
   )?;

   let (data, date, output_paths) =
      Metadata::resolved(item_metadata, source, cascade, config)?;

   if data.title.is_none() {
      return Err(item::Error::MissingRequiredField { name: "title" }.into());
   }

   Ok(PreparedPage {
      source,
      data,
      date,
      output_paths,
      body: Body::Markdown(prepared.to_render),
   })
}

fn prepare_template<'e>(
   source: &'e Source,
   cascade: &Cascade,
   config: &ConfigData,
) -> Result<PreparedPage<'e>, Error> {
   let front_matter = PreparedTemplate::parse(&source.contents)?;

   let item_metadata = match front_matter.metadata {
      Some(MetadataSource { src, offset }) => serial::Item::try_parse(
         src,
         source.path.as_ref(),
         Arc::clone(&source.contents),
         offset,
      )?,
      None => serial::Item::default(),
   };

   let (data, date, output_paths) =
      Metadata::resolved(item_metadata, source, cascade, config)?;

   Ok(PreparedPage {
      source,
      data,
      date,
      output_paths,
      body: Body::Template(front_matter.body),
   })
}

/// Comparable to `lx_md::Prepared`’s split between metadata and ready-to-render Markdown
/// source content.
struct PreparedTemplate<'s> {
   metadata: Option<MetadataSource<'s>>,
   body: &'s str,
}

/// As with `PreparedTemplate`, the similarity to `lx_md::MetadataSource` is of course
/// intentional. This is the same thing, but with `&str` instead of the `CowStr`.
struct MetadataSource<'s> {
   /// The text that makes up the (possible) metadata source, _i.e._, the text between
   /// two `---` strings.
   src: &'s str,
   /// Offset to the start of the text in the source from which it is derived.
   offset: usize,
}

impl<'s> PreparedTemplate<'s> {
   fn parse(source: &'s str) -> Result<Self, Error> {
      let mut lines = source.split_inclusive('\n');
      let opening = lines.next().unwrap_or(source);

      if !is_fence_line(opening) {
         return Ok(Self {
            metadata: None,
            body: source,
         });
      }

      let metadata_start = opening.len();
      let mut offset = metadata_start;

      for line in lines {
         let end = offset + line.len();

         if is_fence_line(line) {
            let text = &source[metadata_start..offset];

            return Ok(Self {
               metadata: (!text.trim().is_empty()).then_some(MetadataSource {
                  src: text,
                  offset: metadata_start,
               }),
               body: &source[end..],
            });
         }

         offset = end;
      }

      Err(Error::UnclosedFrontMatter)
   }
}

fn is_fence_line(line: &str) -> bool {
   line.strip_suffix('\n').unwrap_or(line) == "---"
}

pub enum Body<'e> {
   Markdown(ToRender<'e>),
   Template(&'e str),
}

pub enum Prepared<'e> {
   Page(Box<PreparedPage<'e>>),
   Raw(&'e Source),
}

impl<'e> Prepared<'e> {
   fn page(page: PreparedPage<'e>) -> Self {
      Prepared::Page(Box::new(page))
   }
}

impl<'e> Prepared<'e> {
   pub fn process(
      self,
      highlighter: &mut Highlighter,
      postprocess: impl Fn(
         &str,
         &Metadata,
      ) -> Result<String, Box<dyn std::error::Error + Send + Sync>>,
   ) -> Result<Processed, Failure> {
      let path = match &self {
         Prepared::Page(page) => page.source.failure_path(),
         Prepared::Raw(source) => source.failure_path(),
      };

      match self {
         Prepared::Page(page) => {
            let PreparedPage {
               source: _,
               data,
               date,
               output_paths,
               body,
            } = *page;

            let content = match body {
               Body::Markdown(to_render) => {
                   lx_md::emit(to_render, Some(highlighter), |text| {
                      postprocess(text, &data)
                   })
                   .map(Content::FromMd)
                   .map_err(|source| Failure {
                      path,
                      source: Box::new(Error::RenderMarkdown {
                         source: MarkdownRenderFailure::new(source),
                      }),
                   })?
                }

               Body::Template(template) => postprocess(template, &data)
                  .map(Content::FromTemplate)
                  .map_err(|source| Failure {
                     path,
                     source: Box::new(Error::Postprocess { source }),
                  })?,
            };

            Ok(Processed::item(content, date, data, output_paths))
         }

         Prepared::Raw(source) => Ok(Processed::Raw {
            content: source.contents.to_string(),
         }),
      }
   }
}

pub struct PreparedPage<'e> {
   source: &'e Source,

   /// The fully-parsed metadata associated with the item.
   data: Metadata,

   /// The date and time of the item, if any.
   date: Option<Date>,

   output_paths: OutputPaths,

   body: Body<'e>,
}

pub enum Processed {
   Item(Box<ProcessedItem>),
   Raw { content: String },
}

impl Processed {
   fn item(
      content: Content,
      date: Option<Date>,
      data: Metadata,
      output_paths: OutputPaths,
   ) -> Processed {
      Processed::Item(Box::new(ProcessedItem {
         content,
         date,
         data,
         output_paths,
      }))
   }
}

pub struct ProcessedItem {
   content: Content,
   date: Option<Date>,
   data: Metadata,
   output_paths: OutputPaths,
}

#[derive(Debug)]
pub enum Content {
   FromMd(lx_md::Rendered),
   FromTemplate(String),
}

impl AsRef<str> for Content {
   fn as_ref(&self) -> &str {
      match self {
         Content::FromMd(rendered_md) => rendered_md.html(),
         Content::FromTemplate(body) => body,
      }
   }
}

impl serde::Serialize for Content {
   fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
   where
      S: serde::Serializer,
   {
      serializer.serialize_str(self.as_ref())
   }
}

/// Source data for a file: where it came from, and its original contents.
#[derive(Clone, Debug, Serialize)]
pub struct Source {
   /// Original source location for the file.
   pub path: ContentPath,
   /// Original contents of the file.
   #[serde(serialize_with = "serialize_arc_str")]
   pub contents: Arc<str>,
   /// What kind of file are we working with?
   pub kind: Kind,
}

fn serialize_arc_str<S>(value: &Arc<str>, serializer: S) -> Result<S::Ok, S::Error>
where
   S: serde::Serializer,
{
   serializer.serialize_str(value)
}

impl Source {
   fn failure_path(&self) -> Utf8PathBuf {
      self.path.to_site_path().as_path().to_owned()
   }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub enum Kind {
   Markdown,
   Templated(ContentPath),
   Raw,
}

impl From<&ContentPath> for Kind {
   fn from(path: &ContentPath) -> Self {
      let path_ref = path.as_ref();
      let extensions: Vec<&str> = path_ref
         .file_name()
         .map(|file_name| file_name.split('.').skip(1).collect())
         .unwrap_or_default();

      if extensions.last() == Some(&"md") {
         Kind::Markdown
      } else if extensions.contains(&"lx") {
         let mut file_name =
            Utf8PathBuf::from(path_ref.file_prefix().unwrap_or_default());
         let extension = Utf8PathBuf::from(
            extensions
               .into_iter()
               .filter(|&ext| ext != "lx")
               .collect::<Vec<_>>()
               .join("."),
         );
         file_name.add_extension(&extension);
         Kind::Templated(path.with_file_name(file_name))
      } else {
         Kind::Raw
      }
   }
}

/// A unique identifier for an item (page, post, etc.).
#[derive(Debug, Hash, PartialEq, Eq, PartialOrd, Deserialize, Serialize, Clone)]
pub struct Id(Uuid);

impl fmt::Display for Id {
   fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
      write!(f, "{}", self.0)
   }
}

#[derive(Debug)]
pub struct Item<'s> {
   source: &'s Source,
   pub url: String,
   pub output_path: Utf8PathBuf,
   pub content: ItemContent,
}

#[derive(Debug)]
pub enum ItemContent {
   Page(Page),
   Post(Post),
   Raw(String),
}

impl AsRef<str> for ItemContent {
   fn as_ref(&self) -> &str {
      match self {
         Self::Page(page) => page.content.as_ref(),
         Self::Post(post) => post.page.content.as_ref(),
         Self::Raw(source) => source,
      }
   }
}

/// A fully resolved representation of a page.
///
/// In this struct, the metadata has been parsed and resolved, and the content has been
/// converted from Markdown to HTML and preprocessed with both the templating engine and
/// my typography tooling. It is ready to render into the target layout template specified
/// by its [`Metadata`] and then to print to the file system.
#[derive(Debug, Serialize)]
pub struct Page {
   pub id: Id,

   /// The fully parsed metadata associated with the page.
   pub data: Metadata,

   /// The fully rendered contents of the page.
   pub content: Content,
}

/// A `Post` is simply a [`Page`] that has a date.
#[derive(Debug, PartialEq, Eq, Hash, Serialize)]
pub struct Post {
   pub page: Page,
   pub date: Date,
}

impl<'s> Item<'s> {
   pub fn from_processed(
      rendered: Processed,
      source: &'s Source,
      config: &ConfigData,
   ) -> Result<Item<'s>, Failure> {
      // TODO: use explicit ID if supplied.
      let source_path: &Utf8Path = source.path.as_ref();
      let id = Id(Uuid::new_v5(
         &Uuid::NAMESPACE_OID,
         source_path.as_str().as_bytes(),
      ));

      let (content, output_paths) = match rendered {
         Processed::Item(item) => {
            let ProcessedItem {
               content,
               date,
               data,
               output_paths,
            } = *item;

            let page = Page { id, content, data };

            let content = match date {
               Some(date) => ItemContent::Post(Post { date, page }),
               None => ItemContent::Page(page),
            };

            (content, output_paths)
         }
         Processed::Raw { content } => {
            let output_paths =
               OutputPaths::new(None, source).map_err(|error| Failure {
                  path: source.failure_path(),
                  source: Box::new(error),
               })?;
            (ItemContent::Raw(content), output_paths)
         }
      };

      Ok(Item {
         source,
         url: output_paths.full_url(config),
         output_path: output_paths.file,
         content,
      })
   }

   pub fn render(&self, env: &Environment, info: &RenderInfo) -> Result<String, Failure> {
      match &self.content {
         ItemContent::Page(page) | ItemContent::Post(Post { page, .. }) => {
            match &page.data.layout {
               Some(layout) => Context::new(self, info).render(env, layout),
               None => Context::new(self, info).render_free(env, &page.content),
            }
            .map_err(|source| {
               let (template, span) = match &source {
                  templates::Error::Render { template, span, .. } => {
                     (Some(template.clone()), Some(*span))
                  }
                  _ => (None, None),
               };

               Error::RenderTemplate {
                  path: self.source.failure_path(),
                  source: Box::new(source),
                  template,
                  span,
               }
            })
         }

         ItemContent::Raw(body) => Ok(body.clone()),
      }
      .map_err(|error| Failure {
         path: self.source.failure_path(),
         source: Box::new(error),
      })
   }

   pub fn produces_html(&self) -> bool {
      match &self.source.kind {
         Kind::Markdown => true,
         Kind::Templated(path) => path
            .as_ref()
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("html")),
         Kind::Raw => false,
      }
   }

   pub fn source(&self) -> &Source {
      self.source
   }

   pub fn title(&self) -> Option<&str> {
      self.data()?.title.as_deref()
   }

   pub fn data(&self) -> Option<&Metadata> {
      match &self.content {
         ItemContent::Page(page) => Some(&page.data),
         ItemContent::Post(post) => Some(&post.page.data),
         ItemContent::Raw(_) => None,
      }
   }
}

pub struct RenderInfo<'a> {
   pub config: &'a ConfigData,
   pub archive: &'a Archive<'a>,
   pub built_at: Date,
   pub collections: std::collections::BTreeMap<String, crate::collection::Collection<'a>>,
}

enum Context<'a, 's> {
   Page(PageContext<'a, 's>),
   Post(PostContext<'a, 's>),
   Raw(RawContext<'s>),
}

#[derive(Serialize)]
struct PageContext<'a, 's> {
   content: &'s str,
   data: &'s Metadata,
   item: &'s Item<'s>,
   source: &'s Source,
   config: &'s ConfigData,
   build_date: &'s Date,
   archive: &'s Archive<'a>,
   collections: &'s std::collections::BTreeMap<String, crate::collection::Collection<'a>>,
}

#[derive(Serialize)]
struct PostContext<'a, 's> {
   content: &'s str,
   date: &'s Date,
   data: &'s Metadata,
   item: &'s Item<'s>,
   source: &'s Source,
   config: &'s ConfigData,
   build_date: &'s Date,
   archive: &'s Archive<'a>,
   collections: &'s std::collections::BTreeMap<String, crate::collection::Collection<'a>>,
}

#[derive(Serialize)]
struct RawContext<'s> {
   content: &'s str,
   item: &'s Item<'s>,
   source: &'s Source,
   config: &'s ConfigData,
   build_date: &'s Date,
   collections: &'s std::collections::BTreeMap<String, crate::collection::Collection<'s>>,
}

impl<'a, 's> Context<'a, 's> {
   fn new(item: &'s Item<'s>, render_info: &'s RenderInfo<'a>) -> Context<'a, 's> {
      match &item.content {
         ItemContent::Page(page) => Context::Page(PageContext {
            content: page.content.as_ref(),
            data: &page.data,
            item,
            source: item.source(),
            config: render_info.config,
            build_date: &render_info.built_at,
            archive: render_info.archive,
            collections: &render_info.collections,
         }),
         ItemContent::Post(post) => Context::Post(PostContext {
            content: post.page.content.as_ref(),
            date: &post.date,
            data: &post.page.data,
            item,
            source: item.source(),
            config: render_info.config,
            build_date: &render_info.built_at,
            archive: render_info.archive,
            collections: &render_info.collections,
         }),
         ItemContent::Raw(content) => Context::Raw(RawContext {
            content: content.as_ref(),
            item,
            source: item.source(),
            config: render_info.config,
            build_date: &render_info.built_at,
            collections: &render_info.collections,
         }),
      }
   }

   fn render(&self, env: &Environment, layout: &str) -> Result<String, templates::Error> {
      match self {
         Context::Page(ctx) => templates::render(env, layout, ctx),
         Context::Post(ctx) => templates::render(env, layout, ctx),
         Context::Raw(ctx) => templates::render(env, layout, ctx),
      }
   }

   fn render_free(
      &self,
      env: &Environment<'_>,
      content: &Content,
   ) -> Result<String, templates::Error> {
      match self {
         Context::Page(ctx) => templates::render_free(content, env, ctx),
         Context::Post(ctx) => templates::render_free(content, env, ctx),
         Context::Raw(ctx) => templates::render_free(content, env, ctx),
      }
   }
}

// NOTE: the following all assume stable, unique identifiers for pages. The existing
//   implementation *does* handle this because it creates a v5 UUID from the path to the
//   file, which by definition must be unique (you cannot have two files with the same
//   path in any file system I know of!), but this only holds as long as that does.
impl PartialEq for Page {
   fn eq(&self, other: &Self) -> bool {
      self.id == other.id
   }
}

impl Eq for Page {}

impl Hash for Page {
   fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
      self.id.hash(state);
   }
}

impl PartialOrd for Post {
   fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
      Some(self.cmp(other))
   }
}

impl Ord for Post {
   fn cmp(&self, other: &Self) -> Ordering {
      self.date.cmp(&other.date)
   }
}

#[derive(Debug, Serialize)]
pub struct PostLink<'a> {
   anchor_title: String,
   item: &'a Item<'a>,
}

impl PartialEq for PostLink<'_> {
   fn eq(&self, other: &Self) -> bool {
      self.anchor_title == other.anchor_title && self.item.url == other.item.url
   }
}

impl Eq for PostLink<'_> {}

impl Hash for PostLink<'_> {
   fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
      self.anchor_title.hash(state);
      self.item.url.hash(state);
   }
}

impl<'a> From<&'a Item<'a>> for PostLink<'a> {
   fn from(item: &'a Item<'a>) -> PostLink<'a> {
      PostLink {
         anchor_title: match item.data().and_then(|data| data.link.as_deref()) {
            Some(url) => format!("link to {url}"),
            None => String::from("post permalink"),
         },
         item,
      }
   }
}

/// The top-level error type for the . Makes sure that every
#[derive(Debug, Error, Diagnostic)]
#[error("{path}")]
#[diagnostic(forward(source))]
pub struct Failure {
   pub path: Utf8PathBuf,
   pub source: Box<Error>,
}

#[derive(Error, Debug, Diagnostic)]
pub enum Error {
   #[error("could not prepare Markdown for parsing")]
   Preparation {
      #[from]
      source: lx_md::Error,
   },

   #[error("no metadata")]
   MissingMetadata,

   #[error(transparent)]
   #[diagnostic(transparent)]
   MetadataParsing {
      #[from]
      source: serial::ItemParseError,
   },

   #[error("could not resolve metadata")]
   MetadataResolution {
      #[from]
      source: item::Error,
   },

    #[error(transparent)]
    #[diagnostic(transparent)]
    RenderMarkdown {
       #[from]
       source: MarkdownRenderFailure,
    },

   #[error("front matter fence is never closed")]
   UnclosedFrontMatter,

   #[error("output '{path}' ends in '.htm'")]
   #[diagnostic(help("write it as '{suggestion}' instead"))]
   UnsupportedHtmlExtension {
      path: Utf8PathBuf,
      suggestion: Utf8PathBuf,
   },

   #[error("could not render template for item at {path}")]
   RenderTemplate {
      path: Utf8PathBuf,
      source: Box<templates::Error>,
      #[source_code]
      template: Option<NamedSource<Arc<str>>>,
      #[label]
      span: Option<SourceSpan>,
   },

   #[error("error rendering Jinja template")]
   Postprocess {
      source: Box<dyn error::Error + Send + Sync>,
   },
}

#[derive(Debug)]
pub struct MarkdownRenderFailure {
   source: RenderError,
   causes: Vec<MarkdownRenderCause>,
}

impl MarkdownRenderFailure {
   pub fn new(source: RenderError) -> Self {
      let mut causes = Vec::new();
      let mut current = error::Error::source(&source);

      while let Some(cause) = current {
         causes.push(MarkdownRenderCause(cause.to_string()));
         current = cause.source();
      }

      Self { source, causes }
   }
}

impl fmt::Display for MarkdownRenderFailure {
   fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
      self.source.fmt(formatter)
   }
}

impl error::Error for MarkdownRenderFailure {
   fn source(&self) -> Option<&(dyn error::Error + 'static)> {
      Some(&self.source)
   }
}

impl Diagnostic for MarkdownRenderFailure {
   fn related<'a>(
      &'a self,
   ) -> Option<Box<dyn Iterator<Item = &'a dyn Diagnostic> + 'a>> {
      Some(Box::new(
         self.causes
            .iter()
            .map(|cause| cause as &dyn Diagnostic),
      ))
   }
}

#[derive(Debug)]
struct MarkdownRenderCause(String);

impl fmt::Display for MarkdownRenderCause {
   fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
      formatter.write_str(&self.0)
   }
}

impl error::Error for MarkdownRenderCause {}

impl Diagnostic for MarkdownRenderCause {}

/// Relative output “rooted” in the content directory. Provides a single home
/// for all logic about where item output goes. When writing item output, there
/// is no need to recompute, because everything here has been “parsed” at
/// construction time.
#[derive(Debug, Deserialize, Serialize, Clone, Hash, PartialEq, Eq)]
pub struct OutputPaths {
   url: String,
   file: Utf8PathBuf,
}

impl OutputPaths {
   pub fn new(permalink: Option<&str>, source: &Source) -> Result<OutputPaths, Error> {
      /// The path for a file relative to the root_dir, which is what I need to be able
      /// to determine the correct output location on disk.
      ///
      /// _N.b._: This represents the path for the route, not for the input.
      struct RoutePath {
         /// Relative path from the root.
         from_root: Utf8PathBuf,
         /// Will the *output* be a directory-style path/route, or a standalone file?
         is_directory: bool,
      }

      let route_path = match permalink {
         // If I specify a permalink in the metadata, that defines the output locations.
         Some(permalink) => {
            // TODO: make permalink handling parse the specified permalink during
            //   metadata parsing so that I can skip the `.trim_*_matches` bits here.
            let relative =
               Utf8PathBuf::from(permalink.trim_start_matches('/').trim_end_matches('/'));
            let is_directory = relative.extension().is_none();
            RoutePath {
               from_root: relative,
               is_directory,
            }
         }

         // Otherwise, build the output locations depending on the input type, using the
         // source path.
         None => {
            let source_path = match &source.kind {
               Kind::Templated(path) => path,
               Kind::Markdown | Kind::Raw => &source.path,
            };

            let source_parent = source_path.parent();
            let source_path = source_path.as_ref();

            // Get the path prefix rather than using `.extension` to handle `.lx.<ext>`
            // correctly, because the effective extension for *me* includes `.lx`.
            let prefix =
               source_path
                  .file_prefix()
                  .ok_or_else(|| item::Error::BadPermalink {
                     reason: format!("missing file prefix on '{source_path}'?!?"),
                     source: None,
                  })?;

            let extension = source_path
               .file_name()
               .map(|name| &name[prefix.len()..])
               .unwrap_or_default();

            let leading = if prefix.starts_with('.') { "." } else { "" };
            let stem = prefix.strip_prefix('.').unwrap_or(prefix);
            let slug = format!("{leading}{name}{extension}", name = slugify(stem));

            let relative = source_parent.join(&slug);

            // For content (Markdown), the output is always mapped `foo/bar/baz.md` ->
            // `foo/bar/baz`, and there will be a corresponding `index.html` emitted,
            // except for Markdown named `index.md`, which maps directly to `index.html`.
            let is_markdown = source.kind == Kind::Markdown;
            let is_index = slug == "index.md";

            let from_root = if is_markdown {
               relative.with_extension(if is_index { "html" } else { "" })
            } else {
               relative
            };

            RoutePath {
               from_root,
               is_directory: is_markdown && !is_index,
            }
         }
      };

      /// A known resolution of the “route” for a given item given the [`RoutePath`]
      /// computed above.
      enum Route {
         /// `foo/bar`, always ultimately built as `foo/bar/index.html`
         Directory(Utf8PathBuf),
         /// `foo/bar/baz.extension`
         File(Utf8PathBuf),
      }

      let route = if route_path.is_directory {
         Route::Directory(route_path.from_root)
      } else if route_path.from_root.file_name() == Some("index.html") {
         Route::Directory(
            route_path
               .from_root
               .parent()
               .unwrap_or(Utf8Path::new(""))
               .to_owned(),
         )
      } else {
         let file = route_path.from_root;
         if source.kind != Kind::Raw
            && file
               .extension()
               .is_some_and(|ext| ext.eq_ignore_ascii_case("htm"))
         {
            return Err(Error::UnsupportedHtmlExtension {
               path: file.clone(),
               suggestion: file.with_extension("html"),
            });
         }
         Route::File(file)
      };

      let output_paths = match route {
         Route::Directory(dir) => OutputPaths {
            file: dir.join("index.html"),
            url: {
               let mut url = dir.into_string();
               if !url.ends_with('/') {
                  url.push('/');
               }
               url
            },
         },
         Route::File(file) => OutputPaths {
            url: file.to_string(),
            file,
         },
      };

      Ok(output_paths)
   }

   /// Given a config, generate the (canonicalized) URL for the rooted path
   pub fn full_url(&self, config: &ConfigData) -> String {
      format!(
         "{}/{}",
         config.url.trim_end_matches('/'),
         self.url.as_str().trim_start_matches('/')
      )
   }
}

/// Convenience to allow `From` for `FeedItem`.
pub struct PostAndConfig<'p, 'c>(pub &'p Post, pub PostInfo<'p>, pub &'c ConfigData);

pub struct PostInfo<'a> {
   pub item: &'a Item<'a>,
}

impl From<PostAndConfig<'_, '_>> for json_feed::FeedItem {
   fn from(PostAndConfig(post, info, _config): PostAndConfig) -> Self {
      json_feed::FeedItem {
         id: post.page.id.to_string(),
         url: Some(info.item.url.clone()),
         external_url: None, // TODO: support for page.link etc.
         title: post.page.data.title.clone(),
         content_text: None, // TODO: use this for microblogging?
         content_html: Some(post.page.content.as_ref().to_string()),
         summary: post
            .page
            .data
            .summary
            .as_ref()
            .map(|summary| summary.plain()),
         image: post
            .page
            .data
            .image
            .as_ref()
            .map(|image| image.url().to_string()),
         banner_image: None, // TODO: add support for these if I care?
         date_published: Some(post.date.to_rfc3339()),
         date_modified: post
            .page
            .data
            .updated
            .last()
            .map(|update| update.at.to_rfc3339()),
         author: Some(Author::All {
            avatar: "https://cdn.chriskrycho.com/images/avatars/2024%20600%C3%97600.jpeg"
               .to_string(),
            name: "Chris Krycho".to_string(),
            url: "https://www.chriskrycho.com".to_string(),
         }),
         tags: Some(post.page.data.tags.clone()),
         attachments: None,
      }
   }
}

#[cfg(test)]
mod tests {
   use indoc::indoc;
   use minijinja::Environment;

   use super::*;
   use crate::{datetime, path::SitePath};

   fn content_path(path: &str) -> ContentPath {
      let site_path = SitePath::new(Utf8Path::new(path)).unwrap();
      ContentPath::try_from(&site_path).unwrap()
   }

   fn source(path: &str, contents: &str) -> Source {
      let path = content_path(path);
      Source {
         kind: Kind::from(&path),
         path,
         contents: contents.into(),
      }
   }

   fn cascade<'p>() -> Cascade<'p> {
      Cascade::new(&[], |_| Ok::<_, ()>(serial::Ambient::default())).unwrap()
   }

   fn config() -> ConfigData {
      serde_yaml::from_str(indoc! {r#"
         url: https://example.com
         repo: https://example.com/repo
         title: Example
         description: Example
         author:
           name: Example
           email: hello@example.com
           links: {}
         output: public
         time_zone: America/Denver
         image:
           url: https://example.com/image.png
      "#})
      .unwrap()
   }

   fn post(name: &str, date: &str) -> Source {
      source(
         &format!("content/{name}.md"),
         &format!("---\ntitle: {name}\ndate: {date}\n---\nbody"),
      )
   }

   fn item<'e>(source: &'e Source, cascade: &Cascade) -> Item<'e> {
      item_with(source, cascade, &config())
   }

   fn item_with<'e>(
      source: &'e Source,
      cascade: &Cascade,
      config: &ConfigData,
   ) -> Item<'e> {
      prepare(source, cascade, config)
         .unwrap()
         .process(&mut Highlighter::new(), |text, _| Ok(text.to_owned()))
         .and_then(|processed| Item::from_processed(processed, source, config))
         .unwrap()
   }

   fn item_with_jinja<'e>(
      source: &'e Source,
      cascade: &Cascade,
      config: &ConfigData,
      env: &Environment,
   ) -> Item<'e> {
      prepare(source, cascade, config)
         .unwrap()
         .process(&mut Highlighter::new(), |text, metadata| {
            env.render_str(text, minijinja::value::Serde(metadata))
               .map_err(|source| {
                  Box::new(source) as Box<dyn std::error::Error + Send + Sync>
               })
         })
         .and_then(|processed| Item::from_processed(processed, source, config))
         .unwrap()
   }

   fn config_with_default_layout(layout: &str) -> ConfigData {
      let mut config = config();
      config.default_layout = Some(String::from(layout));
      config
   }

   fn body<'a>(item: &'a Item<'a>) -> &'a str {
      match &item.content {
         ItemContent::Page(page) => page.content.as_ref(),
         ItemContent::Post(post) => post.page.content.as_ref(),
         ItemContent::Raw(content) => content.as_ref(),
      }
   }

   fn kind(path: &str) -> Kind {
      Kind::from(&content_path(path))
   }

   fn assert_templated(source: &str, output: &str) {
      assert_eq!(kind(source), Kind::Templated(content_path(output)));
   }

   fn output_path(source: &Source, cascade: &Cascade) -> String {
      item(source, cascade).output_path.to_string()
   }

   fn render_info<'a>(
      config: &'a ConfigData,
      archive: &'a Archive<'a>,
   ) -> RenderInfo<'a> {
      RenderInfo {
         config,
         built_at: datetime::parse("2024-01-01T00:00:00+00:00", &config.time_zone)
            .unwrap(),
         archive,
         collections: std::collections::BTreeMap::new(),
      }
   }

   #[test]
   fn classifies_markdown_as_primary_content() {
      assert_eq!(kind("content/index.md"), Kind::Markdown);
      assert_eq!(kind("content/essays/jj init.md"), Kind::Markdown);
   }

   #[test]
   fn markdown_wins_over_explicit_templating() {
      assert_eq!(kind("content/foo.lx.md"), Kind::Markdown);
   }

   #[test]
   fn classifies_terminal_lx_as_templated() {
      assert_templated("content/standalone.lx", "content/standalone");
   }

   #[test]
   fn classifies_lx_in_extension_chain_as_templated() {
      assert_templated("content/feed.lx.xml", "content/feed.xml");
      assert_templated("content/foo.bar.lx.xml", "content/foo.bar.xml");
      assert_templated(
         "content/foo.lx.fancy.extension.chain",
         "content/foo.fancy.extension.chain",
      );
   }

   #[test]
   fn does_not_mistake_a_named_stem_for_an_lx_extension() {
      assert_eq!(kind("content/lx.xml"), Kind::Raw);
      assert_eq!(kind("content/md"), Kind::Raw);
   }

   #[test]
   fn classifies_everything_else_as_raw() {
      assert_eq!(kind("content/foo.xml"), Kind::Raw);
      assert_eq!(kind("content/foo.html"), Kind::Raw);
      assert_eq!(kind("content/data.json"), Kind::Raw);
      assert_eq!(kind("content/extensionless"), Kind::Raw);
   }

   #[test]
   fn removes_every_intermediate_lx() {
      assert_templated("content/foo.lx.lx.xml", "content/foo.xml");
      assert_templated("content/nested/thing.lx.json", "content/nested/thing.json");
   }

   #[test]
   fn preserves_lx_outside_extension_positions() {
      assert_templated("content/foo.lxml.lx.xml", "content/foo.lxml.xml");
      assert_templated("content/a.lx.b/foo.lx.xml", "content/a.lx.b/foo.xml");
      assert_templated(
         "content/my-cool-thing.lx.lx.lx.so-lx-tastic.cool",
         "content/my-cool-thing.so-lx-tastic.cool",
      );
   }

   #[test]
   fn templated_metadata_output_paths_from_its_output_path() {
      let source = source("content/feed.lx.xml", "body");
      let item = item(&source, &cascade());

      assert_eq!(item.output_path, "feed.xml");
      assert_eq!(item.url, "https://example.com/feed.xml");
   }

   #[test]
   fn permalink_overrides_every_other_slug_source() {
      let markdown = source(
         "content/journal/Hello World.md",
         "---\ntitle: Hello\npermalink: /hello/\n---\nbody",
      );
      assert_eq!(
         item(&markdown, &cascade()).url,
         "https://example.com/hello/"
      );

      let templated = source("content/feed.lx.xml", "---\npermalink: /feed\n---\nbody");
      assert_eq!(
         item(&templated, &cascade()).url,
         "https://example.com/feed/"
      );
   }

   #[test]
   fn output_paths_parse_file_and_url_once() {
      let paths = |permalink: Option<&str>, path: &str, kind: Kind| {
         let source = Source {
            path: content_path(path),
            contents: "".into(),
            kind,
         };
         OutputPaths::new(permalink, &source).unwrap()
      };

      let markdown = paths(None, "content/journal/Hello World.md", Kind::Markdown);
      assert_eq!(markdown.file, "journal/hello-world/index.html");
      assert_eq!(markdown.url, "journal/hello-world/");

      let templated = paths(
         None,
         "content/feed.lx.xml",
         Kind::Templated(content_path("content/feed.xml")),
      );
      assert_eq!(templated.file, "feed.xml");
      assert_eq!(templated.url, "feed.xml");

      let raw = paths(None, "content/data.json", Kind::Raw);
      assert_eq!(raw.file, "data.json");
      assert_eq!(raw.url, "data.json");
   }

   #[test]
   fn output_paths_respect_permalinks() {
      let paths = |permalink: &str| {
         let source = Source {
            path: content_path("content/journal/Hello World.md"),
            contents: "".into(),
            kind: Kind::Markdown,
         };
         OutputPaths::new(Some(permalink), &source).unwrap()
      };

      let directory = paths("/hello/");
      assert_eq!(directory.file, "hello/index.html");
      assert_eq!(directory.url, "hello/");

      let file = paths("404.html");
      assert_eq!(file.file, "404.html");
      assert_eq!(file.url, "404.html");

      let root = paths("/");
      assert_eq!(root.file, "index.html");
      assert_eq!(root.url, "/");
   }

   #[test]
   fn output_paths_reject_htm_outputs_for_rendered_content() {
      let source = |path: &str, kind: Kind| Source {
         path: content_path(path),
         contents: "".into(),
         kind,
      };

      let markdown = OutputPaths::new(
         Some("404.htm"),
         &source("content/ignored.md", Kind::Markdown),
      );
      assert!(matches!(
         markdown,
         Err(Error::UnsupportedHtmlExtension {
            path,
            suggestion,
         }) if path == "404.htm" && suggestion == "404.html"
      ));

      let templated = OutputPaths::new(
         None,
         &source(
            "content/feed.lx.HTM",
            Kind::Templated(content_path("content/feed.HTM")),
         ),
      );
      assert!(matches!(
         templated,
         Err(Error::UnsupportedHtmlExtension {
            path,
            suggestion,
         }) if path == "feed.HTM" && suggestion == "feed.html"
      ));

      let raw = OutputPaths::new(None, &source("content/page.htm", Kind::Raw)).unwrap();
      assert_eq!(raw.file, "page.htm");
   }

   #[cfg(test)]
   mod permalinks {
      use super::*;

      #[test]
      fn without_an_extension_are_directory_routes() {
         let markdown = source(
            "content/journal/Hello World.md",
            "---\ntitle: Hello\npermalink: /foo\n---\nbody",
         );
         assert_eq!(output_path(&markdown, &cascade()), "foo/index.html");

         let markdown = source(
            "content/journal/Hello World.md",
            "---\ntitle: Hello\npermalink: /foo/\n---\nbody",
         );
         assert_eq!(output_path(&markdown, &cascade()), "foo/index.html");

         let templated =
            source("content/thing.lx.html", "---\npermalink: /foo/\n---\nbody");
         assert_eq!(output_path(&templated, &cascade()), "foo/index.html");

         // This is weird and if I ever do it something has *probably* gone sideways, but
         // it should work!
         let templated =
            source("content/thing.lx.xml", "---\npermalink: /foo/\n---\nbody");
         assert_eq!(output_path(&templated, &cascade()), "foo/index.html");
      }

      #[test]
      fn naming_a_file_are_written_verbatim() {
         let markdown = source(
            "content/pages/404.md",
            "---\ntitle: Lost\npermalink: 404.html\n---\nbody",
         );
         assert_eq!(output_path(&markdown, &cascade()), "404.html");

         let templated = source(
            "content/feed.lx.xml",
            "---\npermalink: /feed.xml\n---\nbody",
         );
         assert_eq!(output_path(&templated, &cascade()), "feed.xml");

         let templated = source(
            "content/thing.lx.html",
            "---\npermalink: other.html\n---\nbody",
         );
         assert_eq!(output_path(&templated, &cascade()), "other.html");
      }
   }

   #[test]
   fn markdown_outputs_index_html_inside_its_directory() {
      let source = source(
         "content/journal/Hello World.md",
         "---\ntitle: Hello\n---\nbody",
      );

      assert_eq!(
         output_path(&source, &cascade()),
         "journal/hello-world/index.html"
      );
   }

   #[test]
   fn markdown_named_index_outputs_its_directory_index_html() {
      let nested = source("content/some-path/index.md", "---\ntitle: Index\n---\nbody");
      let nested = item(&nested, &cascade());
      assert_eq!(nested.output_path, "some-path/index.html");
      assert_eq!(nested.url, "https://example.com/some-path/");

      let root = source("content/index.md", "---\ntitle: Index\n---\nbody");
      let root = item(&root, &cascade());
      assert_eq!(root.output_path, "index.html");
      assert_eq!(root.url, "https://example.com/");
   }

   #[test]
   fn templated_outputs_directly_at_its_derived_path() {
      let feed = source("content/feed.lx.xml", "---\nlayout: feed.jinja\n---\nbody");
      assert_eq!(output_path(&feed, &cascade()), "feed.xml");

      let standalone = source("content/standalone.lx", "body");
      assert_eq!(output_path(&standalone, &cascade()), "standalone");

      let nested = source("content/nested/thing.lx.json", "body");
      assert_eq!(output_path(&nested, &cascade()), "nested/thing.json");
   }

   #[test]
   fn templated_html_without_a_permalink_outputs_at_its_derived_path() {
      let templated = source(
         "content/thing.lx.html",
         "---\nlayout: page.jinja\n---\nbody",
      );
      assert_eq!(output_path(&templated, &cascade()), "thing.html");

      let standalone = source("content/thing.html.lx", "body");
      assert_eq!(output_path(&standalone, &cascade()), "thing.html");
   }

   #[test]
   fn rejects_templated_outputs_ending_in_htm() {
      let lower = source("content/feed.lx.htm", "body");
      assert!(matches!(
         prepare(&lower, &cascade(), &config()),
         Err(Failure { source, .. })
            if matches!(source.as_ref(), Error::UnsupportedHtmlExtension { .. })
      ));

      let upper = source("content/feed.lx.HTM", "body");
      assert!(matches!(
         prepare(&upper, &cascade(), &config()),
         Err(Failure { source, .. })
            if matches!(source.as_ref(), Error::UnsupportedHtmlExtension { .. })
      ));

      let html = source("content/page.lx.html", "body");
      assert!(prepare(&html, &cascade(), &config()).is_ok());

      let permalink =
         source("content/feed.lx.xml", "---\npermalink: feed.htm\n---\nbody");
      assert!(matches!(
         prepare(&permalink, &cascade(), &config()),
         Err(Failure { source, .. })
            if matches!(source.as_ref(), Error::UnsupportedHtmlExtension { .. })
      ));
   }

   #[test]
   fn rejects_a_markdown_permalink_ending_in_htm() {
      let page = source(
         "content/pages/404.md",
         "---\ntitle: Lost\npermalink: 404.htm\n---\nbody",
      );

      assert!(matches!(
         prepare(&page, &cascade(), &config()),
         Err(Failure { source, .. })
            if matches!(source.as_ref(), Error::UnsupportedHtmlExtension { .. })
      ));
   }

   #[test]
   fn source_paths_are_relative_to_their_content_path() {
      let source = source("content/journal/Hello.md", "---\ntitle: Hello\n---\nbody");
      let item = item(&source, &cascade());

      let path: &Utf8Path = item.source().path.as_ref();
      assert_eq!(path, Utf8Path::new("journal/Hello.md"));
   }

   #[test]
   fn raw_outputs_at_its_source_path() {
      let source = source("content/data.json", "{}");

      assert_eq!(output_path(&source, &cascade()), "data.json");
   }

   #[test]
   fn prepares_raw_sources_without_rendering() {
      let source = source("content/data.json", "{}");
      let raw = item(&source, &cascade());

      assert!(matches!(raw.content, ItemContent::Raw(_)));
      assert_eq!(body(&raw), "{}");
   }

   #[test]
   fn parses_fenced_front_matter() {
      let source = source(
         "content/feed.lx.xml",
         "---\nlayout: feed.jinja\ntitle: Feed\n---\nbody",
      );
      let item = item(&source, &cascade());
      let data = item.data().unwrap();

      assert_eq!(data.title.as_deref(), Some("Feed"));
      assert_eq!(data.layout.as_deref(), Some("feed.jinja"));
      assert_eq!(body(&item), "body");
   }

   #[test]
   fn absent_fence_treats_the_whole_source_as_body() {
      let source = source("content/body.lx", "just a body");
      let item = item(&source, &cascade());
      let data = item.data().unwrap();

      assert_eq!(data.title, None);
      assert_eq!(data.layout, None);
      assert_eq!(body(&item), "just a body");
   }

   #[test]
   fn empty_front_matter_is_an_empty_mapping() {
      let source = source("content/empty.lx", "---\n---\nbody");
      let item = item(&source, &cascade());

      assert_eq!(item.title(), None);
      assert_eq!(body(&item), "body");
   }

   #[test]
   fn preserves_multiline_bodies() {
      let source = source(
         "content/multiline.lx",
         "---\nlayout: base.jinja\n---\nhello\nworld\n",
      );
      let item = item(&source, &cascade());

      assert_eq!(body(&item), "hello\nworld\n");
   }

   #[test]
   fn renders_layouts_with_build_context() {
      let sources = [
         post("a", "2022-01-01T00:00:00-05:00"),
         post("b", "2023-01-01T00:00:00-05:00"),
      ];
      let data_file = content_path("content/_data.lx.yaml");
      let mut cascade = cascade();
      cascade.add_at(
         &data_file,
         serial::Ambient {
            layout: Some("wrapper.jinja".into()),
            ..Default::default()
         },
      );

      let items: Vec<_> = sources.iter().map(|s| item(s, &cascade)).collect();
      let archive = Archive::new(items.iter()).unwrap();
      let config = config();
      let info = render_info(&config, &archive);
      assert_eq!(items[0].url, "https://example.com/a/");

      let mut env = Environment::new();
      env.add_template(
         "wrapper.jinja",
         "{{ content }}|{{ build_date }}|{{ archive | length }}|{{ item.url }}",
      )
      .unwrap();

      assert_eq!(
         items[0].render(&env, &info).unwrap(),
         "<p>body</p>\n|2024-01-01T00:00:00+00:00|2|https://example.com/a/"
      );
   }

   #[test]
   fn item_data_is_attached_when_rendered() {
      let env = {
         let mut env = Environment::new();
         env.add_template("wrapper.jinja", "{{ item.data.title }}")
            .unwrap();
         env
      };
      let config = config_with_default_layout("wrapper.jinja");
      let source = source("content/journal/Hello.md", "---\ntitle: Hello\n---\nbody");
      let item = item_with(&source, &cascade(), &config);
      let archive = Archive::new(Vec::new()).unwrap();
      let info = render_info(&config, &archive);

      assert_eq!(item.render(&env, &info).unwrap(), "Hello");
   }

   #[test]
   fn pass_through_layout_renders_only_the_body() {
      let env = templates::load(Vec::<Utf8PathBuf>::new(), |path| Ok(path)).unwrap();
      let config = config();

      let source = source(
         "content/journal/Hello.md",
         indoc! {r#"
            ---
            title: Hello
            layout: PASS_THROUGH
            ---
            body
         "#},
      );

      let item = item(&source, &cascade());
      let archive = Archive::new(Vec::new()).unwrap();
      let info = render_info(&config, &archive);

      assert_eq!(item.render(&env, &info).unwrap(), "<p>body</p>\n");
   }

   #[test]
   fn renders_with_the_configured_default_layout() {
      let mut env = Environment::new();
      env.add_template(
         "wrapper.jinja",
         indoc! {r#"
            <wrap>{{ content }}</wrap>
         "#},
      )
      .unwrap();
      let config = config_with_default_layout("wrapper.jinja");

      let source = source(
         "content/page.md",
         indoc! {r#"
            ---
            title: Page
            ---
            body
         "#},
      );
      let item = item_with(&source, &cascade(), &config);
      let archive = Archive::new(vec![]).unwrap();
      let info = render_info(&config, &archive);

      assert_eq!(
         item.render(&env, &info).unwrap(),
         indoc! {r#"
            <wrap><p>body</p>
            </wrap>"#}
      );
   }

   #[test]
   fn configured_pass_through_default_renders_only_the_body() {
      let env = templates::load(Vec::<Utf8PathBuf>::new(), |path| Ok(path)).unwrap();
      let config = config_with_default_layout(templates::PASS_THROUGH);

      let source = source(
         "content/page.md",
         indoc! {r#"
            ---
            title: Page
            ---
            body
         "#},
      );

      let item = item_with(&source, &cascade(), &config);
      let archive = Archive::new(Vec::new()).unwrap();
      let info = render_info(&config, &archive);

      assert_eq!(item.render(&env, &info).unwrap(), "<p>body</p>\n");
   }

   #[test]
   fn templated_content_uses_the_configured_default_layout() {
      let mut env = Environment::new();
      env.add_template(
         "wrapper.jinja",
         indoc! {r#"
            <wrap>{{ content }}</wrap>
         "#},
      )
      .unwrap();

      let config = config_with_default_layout("wrapper.jinja");

      let source = source(
         "content/thing.lx.xml",
         indoc! {r#"
            ---
            title: Thing
            ---
            <feed/>
         "#},
      );

      let item = item_with(&source, &cascade(), &config);
      let archive = Archive::new(Vec::new()).unwrap();
      let info = render_info(&config, &archive);

      assert_eq!(
         item.render(&env, &info).unwrap(),
         indoc! {r#"
            <wrap><feed/>
            </wrap>"#}
      );
   }

   #[test]
   fn pass_through_renders_the_body_without_the_configured_default_layout() {
      let mut env = templates::load(Vec::<Utf8PathBuf>::new(), |path| Ok(path)).unwrap();
      env.add_template(
         "base.jinja",
         indoc! {r#"
            WRAP[{{ content }}]
         "#},
      )
      .unwrap();
      let config = config_with_default_layout("base.jinja");

      let source = source(
         "content/greeting.lx.html",
         indoc! {r#"
            ---
            title: A Greeting
            layout: PASS_THROUGH
            ---
            <html>
              <head>
                <title>{{title}}</title>
              </head>
              <body>
                <h1>{{title}}</h1>
                <p>Hello! Ahoy! HEY!</p>
              </body>
            </html>
         "#},
      );

      let item = item_with_jinja(&source, &cascade(), &config, &env);
      let archive = Archive::new(Vec::new()).unwrap();
      let info = render_info(&config, &archive);

      assert_eq!(
         item.render(&env, &info).unwrap(),
         indoc! {r#"
            <html>
              <head>
                <title>A Greeting</title>
              </head>
              <body>
                <h1>A Greeting</h1>
                <p>Hello! Ahoy! HEY!</p>
              </body>
            </html>"#}
      );
   }

   #[test]
   fn pass_through_markdown_renders_embedded_jinja() {
      let env = templates::load(Vec::<Utf8PathBuf>::new(), |path| Ok(path)).unwrap();
      let config = config();

      let source = source(
         "content/greeting.md",
         indoc! {r#"
            ---
            title: A Greeting
            layout: PASS_THROUGH
            ---
            # {{title}}

            Hello, {{ 1 + 1 }}!
         "#},
      );

      let item = item_with_jinja(&source, &cascade(), &config, &env);
      let archive = Archive::new(Vec::new()).unwrap();
      let info = render_info(&config, &archive);

      assert_eq!(
         item.render(&env, &info).unwrap(),
         indoc! {r#"
            <h1>A Greeting</h1>
            <p>Hello, 2!</p>
         "#}
      );
   }

   #[test]
   fn pass_through_markdown_does_not_render_jinja_code() {
      let env = templates::load(Vec::<Utf8PathBuf>::new(), |path| Ok(path)).unwrap();
      let config = config();

      let source = source(
         "content/greeting.md",
         indoc! {r#"
            ---
            title: A Greeting
            layout: PASS_THROUGH
            ---
            # {{title}}

            An example:

            ```jinja
            <html>
              <body>
                <h1>{{title}}</h1>
              </body>
            </html>
            ```
         "#},
      );

      let item = item_with_jinja(&source, &cascade(), &config, &env);
      let archive = Archive::new(Vec::new()).unwrap();
      let info = render_info(&config, &archive);

      assert_eq!(
         item.render(&env, &info).unwrap(),
         indoc! {r#"
            <h1>A Greeting</h1>
            <p>An example:</p>
            <pre lang="jinja"><code class="jinja">&lt;html&gt;
              &lt;body&gt;
                &lt;h1&gt;{{title}}&lt;/h1&gt;
              &lt;/body&gt;
            &lt;/html&gt;
            </code></pre>"#}
      );
   }

   #[test]
   fn default_layout_markdown_does_not_render_jinja_code() {
      let mut env = templates::load(Vec::<Utf8PathBuf>::new(), |path| Ok(path)).unwrap();
      env.add_template(
         "base.jinja",
         indoc! {r#"
            <html><body>{{ content }}</body></html>
         "#},
      )
      .unwrap();
      let config = config_with_default_layout("base.jinja");

      let source = source(
         "content/greeting.md",
         indoc! {r#"
            ---
            title: A Greeting
            ---
            # {{title}}

            An example:

            ```jinja
            <html>
              <body>
                <h1>{{title}}</h1>
              </body>
            </html>
            ```
         "#},
      );

      let item = item_with_jinja(&source, &cascade(), &config, &env);
      let archive = Archive::new(Vec::new()).unwrap();
      let info = render_info(&config, &archive);

      assert_eq!(
         item.render(&env, &info).unwrap(),
         indoc! {r#"
            <html><body><h1>A Greeting</h1>
            <p>An example:</p>
            <pre lang="jinja"><code class="jinja">&lt;html&gt;
              &lt;body&gt;
                &lt;h1&gt;{{title}}&lt;/h1&gt;
              &lt;/body&gt;
            &lt;/html&gt;
            </code></pre></body></html>"#}
      );
   }

   #[test]
   fn renders_a_standalone_body_template_without_a_layout() {
      let source = source(
         "content/standalone.lx",
         "---\ntitle: Standalone\n---\nHello, {{ data.title }}!",
      );
      let item = item(&source, &cascade());
      let archive = Archive::new(Vec::new()).unwrap();
      let config = config();
      let info = render_info(&config, &archive);

      assert_eq!(
         item.render(&Environment::new(), &info).unwrap(),
         "Hello, Standalone!"
      );
   }

   #[test]
   fn applies_spacewell_to_rendered_metadata_markdown() {
      let source = source(
         "content/page.md",
         "---\ntitle: Page\nsubtitle: A—B J.R.R.\nsummary: pp. 10–20\n---\nbody",
      );
      let item = item(&source, &cascade());

      let subtitle =
         serde_json::to_value(item.data().unwrap().subtitle.as_ref()).unwrap();
      assert_eq!(
         subtitle["html"],
         "<p>A\u{200A}—\u{200A}B J.\u{200A}R.\u{200A}R.</p>\n"
      );

      let summary = serde_json::to_value(item.data().unwrap().summary.as_ref()).unwrap();
      assert_eq!(
         summary["html"],
         "<p>pp. <dash-wrap>10\u{2009}–\u{2009}20</dash-wrap></p>\n"
      );
   }

   #[test]
   fn rejects_malformed_yaml() {
      let source = source("content/bad.lx", "---\nnot: valid: yaml\n---\nbody");

      assert!(matches!(
         prepare(&source, &cascade(), &config()),
         Err(Failure { source, .. })
            if matches!(source.as_ref(), Error::MetadataParsing { .. })
      ));
   }

   #[test]
   fn rejects_an_unclosed_fence() {
      let source = source("content/unclosed.lx", "---\nlayout: base.jinja\nbody");

      assert!(matches!(
         prepare(&source, &cascade(), &config()),
         Err(Failure { source, .. })
            if matches!(source.as_ref(), Error::UnclosedFrontMatter)
      ));
   }

   #[test]
   fn rejects_front_matter_that_is_not_a_mapping() {
      let source = source("content/sequence.lx", "---\n- one\n- two\n---\nbody");

      assert!(matches!(
         prepare(&source, &cascade(), &config()),
         Err(Failure { source, .. })
            if matches!(source.as_ref(), Error::MetadataParsing { .. })
      ));
   }

   #[test]
   fn resolves_a_local_date_in_the_configured_time_zone() {
      let source = source(
         "content/local.md",
         "---\ntitle: Local\ndate: 2025-06-23 18:55\n---\nbody",
      );
      let item = item(&source, &cascade());

      let ItemContent::Post(post) = &item.content else {
         panic!("expected a post, got a page or raw content");
      };

      assert_eq!(post.date.to_rfc3339(), "2025-06-23T18:55:00-06:00");
   }
}
