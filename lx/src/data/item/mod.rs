pub mod cascade;
pub mod serial;

use std::{collections::HashMap, fmt, path::StripPrefixError};

use camino::{Utf8Path, Utf8PathBuf};
use serde::{Deserialize, Serialize};
use slug::slugify;
use thiserror::Error;

use super::{config::Config, image::Image};
use crate::{
   archive::Archive,
   datetime::{self, Date},
   page::{self, Item, ItemContent, Kind},
};

use self::cascade::Cascade;

/// Parse a date as written in content, resolving local dates in the configured time zone.
fn parse_date(raw: String, config: &Config) -> Result<Date, Error> {
   datetime::parse(&raw, &config.time_zone)
      .map_err(|source| Error::InvalidDate { raw, source })
}

/// Shared data for both [`Post`]s and [`Page`]s.
#[derive(Debug, Serialize, Deserialize)]
pub struct Metadata {
   /// The title of the item.
   pub title: Option<String>,

   /// The path to this piece of content.
   pub slug: Slug,

   /// Which layout should be used to render this? Optional because it’s possible for the
   /// answer to be “none”: in the case of a standalone, non-`.lx.<something>` template,
   /// I will render it but *not* supply a layout for it; it will just be its own layout.
   pub layout: Option<String>,

   pub book: Option<Book>,
   pub featured: bool,
   pub image: Option<Image>, // TODO: make it `Image`, not `Option`, and generate it.

   /// For link items, the URL to the “target” post.
   pub link: Option<String>,
   pub qualifiers: Qualifiers,
   pub series: Option<serial::Series>,
   pub subscribe: Option<serial::Subscribe>,
   pub subtitle: Option<Rendered>,
   pub summary: Option<Rendered>,
   pub tags: Vec<String>,
   pub thanks: Option<Rendered>,
   pub updated: Vec<Update>,
   pub work: Option<MusicalWork>,
}

impl Metadata {
   pub fn resolved(
      item: serial::Item,
      source: &page::Source,
      cascade: &Cascade,
      config: &Config,
   ) -> Result<(Self, Option<Date>), Error> {
      // Note: the ordering throughout this method is intentional: it minimizes the
      // number of moves and copies required!

      let date = item.date.map(|raw| parse_date(raw, config)).transpose()?;

      let _started = item
         .started
         .map(|raw| parse_date(raw, config))
         .transpose()?;

      let permalink = item.permalink.map(|permalink| {
         permalink
            .trim_start_matches('/')
            .trim_end_matches('/')
            .to_string()
      });

      let dir = source.path.parent().ok_or_else(|| Error::BadPermalink {
         reason: format!("Missing parent for file at {}", source.path),
         source: None,
      })?;

      let work = MusicalWork::resolved(item.work, cascade.work_in(dir))?;

      let title = work.as_ref().map(|work| work.title.clone()).or(item.title);

      let render = |s: String| Rendered::markdown(&s, None);

      let metadata = Metadata {
         title,
         slug: {
            let slug_path = match &source.kind {
               Kind::Templated(path) => path,
               Kind::Markdown | Kind::Raw => &source.path,
            };
            Slug::new(permalink.as_deref(), slug_path)?
         },
         subtitle: item.subtitle.map(render).transpose()?,
         link: item.link, // I don’t *think* this makes sense to have in the cascade.
         layout: item
            .layout
            .or(cascade.layout_in(dir))
            .or_else(|| config.default_layout.to_owned()),
         summary: item.summary.map(render).transpose()?,
         qualifiers: {
            let from_item = item.qualifiers.unwrap_or_default();
            let from_cascade = cascade.qualifiers_in(dir).unwrap_or_default();

            Qualifiers {
               audience: from_item.audience.or(from_cascade.audience),
               epistemic: from_item.epistemic.or(from_cascade.epistemic),
               context: from_item.context.or(from_cascade.context),
               discusses: {
                  let discusses = from_item
                     .discusses
                     .iter()
                     .chain(from_cascade.discusses.iter())
                     .map(String::as_str)
                     .collect::<Vec<_>>();

                  nice_list(&discusses)
                     .map(|formatted| format!("{DISCUSSES} {formatted}"))
               },
               disclosure: from_item.disclosure.or(from_cascade.disclosure),
               retraction: from_item.retraction.or(from_cascade.retraction),
            }
         },
         updated: item.updated.into_iter().try_fold(
            Vec::new(),
            |mut acc, serial::Update { at, changes }| match at {
               Some(at) => {
                  acc.push(Update {
                     at: parse_date(at, config)?,
                     changes,
                  });
                  Ok(acc)
               }
               None => Err(Error::bad_field(FieldError::Update)),
            },
         )?,
         thanks: item
            .thanks
            .or(cascade.thanks_in(dir))
            .map(render)
            .transpose()?,
         tags: {
            let mut tags = item.tags.unwrap_or_default();
            tags.extend(cascade.tags_in(dir));
            tags
         },
         featured: item.featured,
         image: item.image.or(cascade.image_in(dir)).map(Image::from),
         book: item.book.or(cascade.book_in(dir)).map(Book::from),
         series: item.series.or(cascade.series_in(dir)),
         subscribe: cascade.subscribe_in(dir),
         work,
      };

      Ok((metadata, date))
   }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Rendered {
   source: String,
   html: String,
}

impl Rendered {
   fn markdown(
      src: &str,
      highlighter: Option<&mut arborium::Highlighter>,
   ) -> Result<Rendered, Error> {
      lx_md::render(src, highlighter, |s| Ok(s.to_string()))
         .map(|(_, rendered)| Rendered {
            source: src.to_owned(),
            html: rendered.html().to_string(),
         })
         .map_err(Error::from)
   }

   pub fn plain(&self) -> String {
      // TODO: at construction above, create a plain text version as well as an HTML
      // version of the text.
      self.source.clone()
   }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Update {
   pub at: Date,
   pub changes: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, Hash, PartialEq, Eq)]
pub enum Slug {
   Permalink(String),
   FromPath(Utf8PathBuf),
}

impl Slug {
   /// Attempt to build a slug given:
   ///
   /// - the item permalink, if any
   /// - the path to the item
   ///
   /// # Errors
   ///
   /// This function will return an error if .
   fn new(permalink: Option<&str>, source: &Utf8Path) -> Result<Slug, Error> {
      match permalink {
         Some(s) => Ok(Slug::Permalink(s.to_owned())),

         None => {
            let start = source.parent().ok_or_else(|| Error::BadPermalink {
               reason: format!("missing parent on '{source}'?!?"),
               source: None,
            })?;

            let prefix = source.file_prefix().ok_or_else(|| Error::BadPermalink {
               reason: format!("missing file stem on '{source}'?!?"),
               source: None,
            })?;

            let extension = source
               .file_name()
               .map(|name| &name[prefix.len()..])
               .unwrap_or_default();

            let marker = if prefix.starts_with('.') { "." } else { "" };
            let stem = prefix.strip_prefix('.').unwrap_or(prefix);

            let slug = marker.to_owned() + &slugify(stem) + extension;

            Ok(Slug::FromPath(start.join(slug)))
         }
      }
   }

   pub fn from_path(source: &Utf8Path) -> Result<Slug, Error> {
      Slug::new(None, source)
   }
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Qualifiers {
   pub audience: Option<String>,
   pub epistemic: Option<String>,
   pub context: Option<String>,
   pub discusses: Option<String>,
   pub disclosure: Option<String>,
   pub retraction: Option<serial::Retraction>,
}

impl Qualifiers {
   pub fn needs_to_render(&self) -> bool {
      self.audience.is_some()
         || self.epistemic.is_some()
         || self.context.is_some()
         || self.discusses.is_some()
         || self.disclosure.is_some()
         || self.retraction.is_some()
   }
}

#[derive(Debug, Serialize, Deserialize, PartialEq)]
pub struct Book {
   title: Option<String>,
   author: Option<String>,
   /// Year is a `String`, rather than something like a `u16`, because years
   /// are a lot more complicated than a number represents. If I write "400
   /// B.C.", for example, the system should still work.
   year: Option<String>,
   editors: Option<String>,
   translators: Option<String>,
   cover: Option<Image>,
   link: Option<String>,
   pub review: Option<serial::Review>,
}

impl Book {
   #[allow(dead_code)] // till I use it!
   fn as_view<'a, I: IntoIterator<Item = &'a Item<'a>>>(
      &'a self,
      items: I,
   ) -> Result<BookView<'a>, Box<dyn std::error::Error>> {
      let posts = items.into_iter().filter_map(|item| match &item.content {
         ItemContent::Post(post) => Some(post),
         _ => None,
      });
      let matching_posts = posts.filter(|post| {
         post
            .page
            .data
            .book
            .as_ref()
            .is_some_and(|book| book == self)
      });
      let archive = Archive::new(matching_posts)?;

      Ok(BookView {
         book: self,
         archive,
      })
   }
}

impl From<serial::Book> for Book {
   fn from(
      serial::Book {
         title,
         author,
         year,
         editors,
         translators,
         cover,
         link,
         review,
      }: serial::Book,
   ) -> Self {
      Book {
         title,
         author: author.map(|a| a.to_string()),
         year,
         editors: editors.map(|e| e.to_string()),
         translators: translators.map(|t| t.to_string()),
         cover: cover.map(Image::from),
         link,
         review,
      }
   }
}

#[allow(dead_code)] // till I use it!
#[derive(Debug, Serialize)]
struct BookView<'a> {
   book: &'a Book,
   archive: Archive<'a>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct MusicalWork {
   /// The title of the work.
   pub title: String,

   /// An intentionally unformatted string describing the instrumentation.
   pub instrumentation: String,

   /// How long is the piece?
   pub duration: String,

   /// A subtitle for the work, if any.
   pub subtitle: Option<String>,

   // TODO: parse this, at minimum into a known-valid form (`\d{4}`).
   /// When the work was published.
   pub date: String,

   /// Where to listen to the work. Optional because it may not be included (at
   /// least: so I presently suppose!).
   pub listen: Option<Listen>,

   /// A video of the work to embed.
   pub video: Option<Video>,
}

impl MusicalWork {
   fn resolved(
      from_item: Option<serial::MusicalWork>,
      from_cascade: Option<serial::MusicalWork>,
   ) -> Result<Option<MusicalWork>, Error> {
      Ok(match (from_item, from_cascade) {
         (Some(from_item), Some(from_cascade)) => {
            let title = from_item
               .title
               .or(from_cascade.title)
               .ok_or(FieldError::Work(WorkError::Title, WorkMissingFrom::Both))?;

            let subtitle = from_item.subtitle.or(from_cascade.subtitle);

            let date = from_item
               .date
               .or(from_cascade.date)
               .ok_or(FieldError::Work(WorkError::Date, WorkMissingFrom::Both))?;

            let duration = from_item
               .duration
               .or(from_cascade.duration)
               .ok_or(FieldError::Work(WorkError::Duration, WorkMissingFrom::Both))?;

            let instrumentation = from_item
               .instrumentation
               .or(from_cascade.instrumentation)
               .ok_or(FieldError::Work(
                  WorkError::Instrumentation,
                  WorkMissingFrom::Both,
               ))?;

            let listen = from_item.listen.or(from_cascade.listen).map(Listen::from);
            let video = from_item.video.or(from_cascade.video).map(Video::from);

            Some(MusicalWork {
               title,
               date,
               duration,
               instrumentation,
               subtitle,
               listen,
               video,
            })
         }

         (Some(from_item), None) => {
            let title = from_item
               .title
               .ok_or(FieldError::Work(WorkError::Title, WorkMissingFrom::Item))?;

            let date = from_item
               .date
               .ok_or(FieldError::Work(WorkError::Date, WorkMissingFrom::Item))?;

            let duration = from_item
               .duration
               .ok_or(FieldError::Work(WorkError::Duration, WorkMissingFrom::Item))?;

            let instrumentation = from_item.instrumentation.ok_or(FieldError::Work(
               WorkError::Instrumentation,
               WorkMissingFrom::Item,
            ))?;

            Some(MusicalWork {
               title,
               subtitle: from_item.subtitle,
               date,
               duration,
               instrumentation,
               listen: from_item.listen.map(Listen::from),
               video: from_item.video.map(Video::from),
            })
         }

         (None, Some(from_cascade)) => {
            let title = from_cascade.title.ok_or(Error::bad_field(FieldError::Work(
               WorkError::Title,
               WorkMissingFrom::Cascade,
            )))?;

            let date = from_cascade.date.ok_or(Error::bad_field(FieldError::Work(
               WorkError::Date,
               WorkMissingFrom::Cascade,
            )))?;

            let duration =
               from_cascade
                  .duration
                  .ok_or(Error::bad_field(FieldError::Work(
                     WorkError::Duration,
                     WorkMissingFrom::Cascade,
                  )))?;

            let instrumentation =
               from_cascade
                  .instrumentation
                  .ok_or(Error::bad_field(FieldError::Work(
                     WorkError::Instrumentation,
                     WorkMissingFrom::Cascade,
                  )))?;

            Some(MusicalWork {
               title,
               subtitle: from_cascade.subtitle,
               date,
               duration,
               instrumentation,
               listen: from_cascade.listen.map(Listen::from),
               video: from_cascade.video.map(Video::from),
            })
         }
         (None, None) => None,
      })
   }
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Listen {
   #[serde(default)]
   buy: HashMap<String, String>,

   #[serde(default)]
   stream: HashMap<String, String>,
}

impl From<serial::Listen> for Listen {
   fn from(serial::Listen { buy, stream }: serial::Listen) -> Self {
      Listen { buy, stream }
   }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "kind")]
pub enum Video {
   YouTube { id: String },
   YouTubePlaylist { id: String },
   Url { url: String },
}

impl From<serial::Video> for Video {
   fn from(value: serial::Video) -> Self {
      match value {
         serial::Video::YouTube { yt } => Video::YouTube { id: yt },
         serial::Video::YouTubePlaylist { pl } => Video::YouTubePlaylist { id: pl },
         serial::Video::Url { url } => Video::Url { url },
      }
   }
}

#[derive(Error, Debug)]
pub enum Error {
   #[error("missing required field '{name}'")]
   MissingRequiredField { name: &'static str },

   #[error("bad field data")]
   BadField {
      #[from]
      source: FieldError,
   },

   #[error("bad permalink: '{reason}'")]
   BadPermalink {
      reason: String,
      source: Option<StripPrefixError>,
   },

   #[error("invalid date '{raw}'")]
   InvalidDate { raw: String, source: jiff::Error },

   #[error(transparent)]
   Markdown {
      #[from]
      source: lx_md::Error,
   },
}

impl Error {
   fn bad_field(source: FieldError) -> Error {
      Error::BadField { source }
   }
}

#[derive(Error, Debug)]
pub enum FieldError {
   #[error("missing `updated.at` field")]
   Update,

   #[error("missing `{0}` in {1}")]
   Work(WorkError, WorkMissingFrom),
}

#[derive(Debug)]
pub enum WorkError {
   Title,
   Instrumentation,
   Date,
   Duration,
}

impl fmt::Display for WorkError {
   fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
      match self {
         WorkError::Title => write!(f, "title"),
         WorkError::Instrumentation => write!(f, "instrumentation"),
         WorkError::Date => write!(f, "date"),
         WorkError::Duration => write!(f, "duration"),
      }
   }
}

#[derive(Debug)]
pub enum WorkMissingFrom {
   Item,
   Cascade,
   Both,
}

impl fmt::Display for WorkMissingFrom {
   fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
      match self {
         WorkMissingFrom::Item => write!(f, "item (not present in cascade)"),
         WorkMissingFrom::Cascade => write!(f, "cascade (not present on item)"),
         WorkMissingFrom::Both => write!(f, "both item and cascade"),
      }
   }
}

fn nice_list<I, S>(strings: I) -> Option<String>
where
   I: IntoIterator<Item = S>,
   S: fmt::Display,
{
   // Might be a thing to think about cleaning up later to reduce allocations,
   // but honestly, I don't think it will matter very often!
   let strings = strings.into_iter().collect::<Vec<_>>();
   match strings.len() {
      0 => None,
      1 => Some(strings[0].to_string()),
      2 => Some(format!("{} and {}", strings[0], strings[1])),
      _ => {
         let (last, init) = strings.split_last().unwrap();
         Some(format!(
            "{}, and {last}",
            init.iter().fold(String::new(), |acc, s| {
               if acc.is_empty() {
                  s.to_string()
               } else {
                  acc + ", " + &s.to_string()
               }
            })
         ))
      }
   }
}

const DISCUSSES: &str = "<b>Heads up:</b> this post directly discusses";

#[cfg(test)]
mod tests {
   use super::*;

   #[test]
   fn slug_from_explicit_permalink() {
      let permalink = "Hello There";
      let source = Utf8PathBuf::default();

      assert_eq!(
         Slug::new(Some(permalink), &source).unwrap(),
         Slug::Permalink(String::from(permalink)),
         "The provided permalink is always respected"
      );
   }

   #[test]
   fn slug_from_simple_relative_path_with_simple_title() {
      let source = Utf8PathBuf::from("a/b/c/q.md");
      let expected = Utf8PathBuf::from("a/b/c/q.md");

      assert_eq!(Slug::new(None, &source).unwrap(), Slug::FromPath(expected));
   }

   #[test]
   fn slug_from_simple_relative_path_with_complicated_title() {
      let source = Utf8PathBuf::from("a/b/c/Q R S.adoc");
      let expected = Utf8PathBuf::from("a/b/c/q-r-s.adoc");

      assert_eq!(Slug::new(None, &source).unwrap(), Slug::FromPath(expected));
   }

   #[test]
   fn slug_from_complex_relative_path_with_simple_title() {
      let source = Utf8PathBuf::from("a/B C/d/q.rs");
      let expected = Utf8PathBuf::from("a/B C/d/q.rs");

      assert_eq!(Slug::new(None, &source).unwrap(), Slug::FromPath(expected));
   }

   #[test]
   fn slug_preserves_a_leading_dot() {
      let source = Utf8PathBuf::from("a/b/c/.hidden.file");
      let expected = Utf8PathBuf::from("a/b/c/.hidden.file");

      assert_eq!(Slug::new(None, &source).unwrap(), Slug::FromPath(expected));

      let source = Utf8PathBuf::from("a/b/c/.Hidden File.md");
      let expected = Utf8PathBuf::from("a/b/c/.hidden-file.md");

      assert_eq!(Slug::new(None, &source).unwrap(), Slug::FromPath(expected));
   }

   #[test]
   fn slug_from_complex_relative_path_with_complex_title() {
      let source = Utf8PathBuf::from("a/B C/d/Q R S.lx.neato");
      let expected = Utf8PathBuf::from("a/B C/d/q-r-s.lx.neato");

      assert_eq!(Slug::new(None, &source).unwrap(), Slug::FromPath(expected));
   }

   #[test]
   fn nice_list_formatting() {
      assert_eq!(
         nice_list(["a", "b", "c"]),
         Some(String::from("a, b, and c"))
      );
      assert_eq!(nice_list(["a", "b"]), Some(String::from("a and b")));
      assert_eq!(nice_list(["a"]), Some(String::from("a")));
      assert_eq!(nice_list(Vec::<String>::new()), None);
   }
}
