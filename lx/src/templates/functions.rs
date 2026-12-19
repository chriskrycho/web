use std::{cmp::Ordering, fmt, sync::Arc};

use minijinja::{
   State, Value,
   value::{DynObject, Object, ObjectRepr, Rest, Serde, ValueOrKwargs},
};
use serde::{Deserialize, Serialize, ser::SerializeStruct};

use crate::data::{
   config::Config,
   image::Image,
   item::{Book, MusicalWork, Rendered},
};
use crate::{
   archive::Order,
   datetime::{Date, DateFormat},
   page::{Item, ItemContent, OutputPaths},
};

pub(crate) fn add_all(env: &mut minijinja::Environment<'_>) {
   let order = std::collections::BTreeMap::from([
      (String::from("OldFirst"), Order::OldFirst),
      (String::from("NewFirst"), Order::NewFirst),
   ]);
   let date_format = std::collections::BTreeMap::from([
      (String::from("Rfc3339"), DateFormat::Rfc3339),
      (String::from("Nice"), DateFormat::Nice),
   ]);
   env.add_global("Order", Value::from(Serde(order)));
   env.add_global("DateFormat", Value::from(Serde(date_format)));
   env.add_function("label_for", label_for);
   env.add_function("resolved_title", resolved_title);
   env.add_function("resolved_image", resolved_image);
   env.add_function("description", description);
   env.add_function("url_for", url_for);
   env.add_function("fdbg", fancy_debug);
   env.add_filter("sort_items", sort_items);
}

fn resolved_title(page_title: Option<String>, site_title: String) -> String {
   match page_title {
      Some(page_title) => {
         if page_title != site_title {
            page_title + " | " + &site_title
         } else {
            page_title
         }
      }
      None => site_title.clone(),
   }
}

fn url_for(Serde(path): Serde<OutputPaths>, Serde(config): Serde<Config>) -> String {
   path.full_url(&config)
}

// TODO: I should be able to assume collections are already sorted! There is
// no reason *ever* to manually sort them in-template; at most I would want to
// *reverse* the sort, but a pre-sorted collection type should make it cheap
// to do that with an iterator that can just use `Iterator::rev()`. This is a
// classic LLM pessimization, in other words.
//
// Additionally, items should be `Item` or a “view” thereof, *not* an arbitrary
// `Value` on which we need to perform this kind of operation. Supporting the
// above trivially is one of the very reasons we should go that way!
fn sort_items(
   items: Value,
   Serde(order): Serde<Order>,
) -> Result<Value, minijinja::Error> {
   let pairs = items
      .as_object()
      .and_then(|items| items.try_iter_pairs())
      .ok_or_else(|| {
         minijinja::Error::new(
            minijinja::ErrorKind::InvalidOperation,
            "sort_items expects a collection item map",
         )
      })?;
   let mut items = pairs
      .map(|(_, item)| {
         let date = item.get_attr("date")?;
         let date = if date.is_none() { None } else { Some(date) };
         let path = item.get_attr("path")?.to_string();
         Ok((date, path, item))
      })
      .collect::<Result<Vec<_>, minijinja::Error>>()?;

   items.sort_by(|(left_date, left_path, _), (right_date, right_path, _)| {
      let dates = match (left_date, right_date) {
         (None, None) => std::cmp::Ordering::Equal,
         (None, Some(_)) => std::cmp::Ordering::Less,
         (Some(_), None) => std::cmp::Ordering::Greater,
         (Some(left), Some(right)) => {
            left.partial_cmp(right).unwrap_or(std::cmp::Ordering::Equal)
         }
      };
      let dates = match order {
         Order::OldFirst => dates,
         Order::NewFirst => dates.reverse(),
      };
      dates.then_with(|| left_path.cmp(right_path))
   });

   Ok(items
      .into_iter()
      .map(|(_, _, item)| item)
      .collect::<Vec<_>>()
      .into())
}

impl Serialize for Item<'_> {
   fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
   where
      S: serde::Serializer,
   {
      let mut item = serializer.serialize_struct("Item", 3)?;
      item.serialize_field("title", &self.title())?;
      item.serialize_field("path", self.output_paths())?;
      let date = match &self.content {
         ItemContent::Post(post) => Some(&post.date),
         ItemContent::Page(_) | ItemContent::Raw(_) => None,
      };
      item.serialize_field("date", &date)?;
      item.end()
   }
}

#[derive(Debug)]
struct FormattedDate {
   date: Arc<Date>,
   format: DateFormat,
}

impl Object for Date {
   fn repr(self: &Arc<Self>) -> ObjectRepr {
      ObjectRepr::Plain
   }

   fn call(
      self: &Arc<Self>,
      _state: &mut State<'_, '_>,
      args: &[Value],
   ) -> Result<Value, minijinja::Error> {
      let [format] = args else {
         return Err(minijinja::Error::new(
            minijinja::ErrorKind::InvalidOperation,
            "date formatting expects one DateFormat",
         ));
      };
      let format = DateFormat::deserialize(format.clone()).map_err(|source| {
         minijinja::Error::new(minijinja::ErrorKind::InvalidOperation, source.to_string())
      })?;
      Ok(Value::from_object(FormattedDate {
         date: self.clone(),
         format,
      }))
   }

   fn call_method(
      self: &Arc<Self>,
      _state: &mut State<'_, '_>,
      name: &str,
      _args: &[Value],
   ) -> Result<Value, minijinja::Error> {
      match name {
         "to_rfc3339" => Ok(Value::from_object(FormattedDate {
            date: self.clone(),
            format: DateFormat::Rfc3339,
         })),
         _ => Err(minijinja::Error::new(
            minijinja::ErrorKind::UnknownMethod,
            name.to_owned(),
         )),
      }
   }

   fn custom_cmp(self: &Arc<Self>, other: &DynObject) -> Option<Ordering> {
      Some(self.as_ref().cmp(other.downcast_ref::<Self>()?))
   }

   fn render(self: &Arc<Self>, f: &mut fmt::Formatter<'_>) -> fmt::Result {
      self.format(DateFormat::Rfc3339, f)
   }
}

impl Object for FormattedDate {
   fn repr(self: &Arc<Self>) -> ObjectRepr {
      ObjectRepr::Plain
   }

   fn render(self: &Arc<Self>, f: &mut fmt::Formatter<'_>) -> fmt::Result {
      self.date.format(self.format, f)
   }
}

impl From<Date> for Value {
   fn from(value: Date) -> Self {
      Value::from_object(value)
   }
}

impl Serialize for Date {
   fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
   where
      S: serde::Serializer,
   {
      Value::from_object(self.clone()).serialize(serializer)
   }
}

// TODO: generate image when it is not present and don’t fall back to config
// value; that will make it so there is no need to set it.
fn resolved_image(from_page: Serde<Option<Image>>, from_config: Serde<Image>) -> String {
   from_page
      .0
      .map(|image| image.url().to_string())
      .unwrap_or(from_config.0.url().to_string())
}

/// The subset of page metadata `description` needs.
///
/// MiniJinja cannot deserialize the `ObjectRepr::Plain` dates in `Metadata`, so functions
/// used in templates take small input structs that omit them.
#[derive(serde::Deserialize)]
struct DescriptionData {
   summary: Option<Rendered>,
   book: Option<Book>,
   subtitle: Option<Rendered>,
}

/// The subset of page metadata `label_for` needs.
#[derive(serde::Deserialize)]
struct LabelData {
   work: Option<MusicalWork>,
   tags: Vec<String>,
}

fn description(Serde(page_data): Serde<DescriptionData>, content: &str) -> String {
   page_data
      .summary
      .map(|summary| summary.plain())
      .or(
         page_data
            .book
            .and_then(|book| book.review.map(|review| review.to_string())),
      )
      .or(page_data.subtitle.map(|subtitle| subtitle.plain()))
      .unwrap_or_else(|| truncate(&nanohtml2text::html2text(content)))
}

fn truncate(content: &str) -> String {
   // TODO: strip the tags!
   if content.len() > 155 {
      let mut truncated = String::from(content);
      truncated.truncate(155);
      truncated += "…";
      truncated
   } else {
      content.to_string()
   }
}

fn fancy_debug(name: Option<&str>, args: Rest<ValueOrKwargs>) -> String {
   let title = name.map(|n| format!("<p>{n}:</p>")).unwrap_or_default();
   let args = args.into_values();
   let args = if args.is_empty() {
      "{no args!}".to_string()
   } else if args.len() == 1 {
      format!("{:#?}", args[0])
   } else {
      format!("{:#?}", &args[..])
   };

   format!("{title}<pre><code>{args}</code></pre>")
}

fn label_for(Serde(page_data): Serde<LabelData>, content: &str) -> Label {
   Label::new(page_data, content)
}

/// Data for the `twitter:(label|data)(1|2)` meta tags.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
enum Label {
   Post {
      tags: Vec<String>,
      length: ApproximateLength,
   },
   Work {
      duration: String,
      instrumentation: String,
   },
   Custom {
      label1: String,
      data1: String,
      label2: String,
      data2: String,
   },
}

impl Label {
   pub fn new(page_data: LabelData, content: &str) -> Label {
      if let Some(work) = page_data.work {
         Label::Work {
            duration: work.duration,
            instrumentation: work.instrumentation,
         }
      } else {
         Label::Post {
            length: ApproximateLength::from(content),
            tags: page_data.tags,
         }
      }
   }

   // Might later decide to do something more meaningful than Author/Composer
   // here given it’s pretty obviously just me on my own site?
   pub fn label1(&self) -> &str {
      match self {
         Label::Post { .. } => "Tags",
         Label::Work { .. } => "Instrumentation",
         Label::Custom { label1, .. } => label1.as_str(),
      }
   }

   pub fn data1(&self) -> String {
      match self {
         Label::Post { tags, .. } => tags.join(","),
         Label::Work {
            instrumentation, ..
         } => instrumentation.to_owned(),
         Label::Custom { data1, .. } => data1.clone(),
      }
   }

   pub fn label2(&self) -> &str {
      match self {
         Label::Post { .. } => "Length",
         Label::Work { .. } => "Duration",
         Label::Custom { label2, .. } => label2.as_str(),
      }
   }

   pub fn data2(&self) -> String {
      match self {
         Label::Post { length, .. } => length.to_string(),
         Label::Work { duration, .. } => duration.clone(),
         Label::Custom { data2, .. } => data2.clone(),
      }
   }
}

impl Object for Label {
   fn call_method(
      self: &Arc<Label>,
      _state: &mut State<'_, '_>,
      name: &str,
      _args: &[Value],
   ) -> Result<Value, minijinja::Error> {
      match name {
         "label1" => Ok(self.label1().into()),
         "data1" => Ok(self.data1().into()),
         "label2" => Ok(self.label2().into()),
         "data2" => Ok(self.data2().into()),
         _ => Err(minijinja::Error::new(
            minijinja::ErrorKind::UnknownMethod,
            name.to_owned(),
         )),
      }
   }
}

impl From<Label> for Value {
   fn from(value: Label) -> Self {
      Value::from_object(value)
   }
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct ApproximateLength {
   rounded: u64,
}

impl From<&str> for ApproximateLength {
   fn from(source: &str) -> Self {
      let actual = count_md::count(source);

      let rounded = if actual < 100 {
         (actual / 10) * 10
      } else if actual < 1_000 {
         (actual / 50) * 50
      } else {
         (actual / 100) * 100
      };

      ApproximateLength { rounded }
   }
}

impl fmt::Display for ApproximateLength {
   fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
      let formatted = {
         let formatted_number = self.rounded.to_string();
         if formatted_number.len() <= 3 {
            formatted_number
         } else {
            formatted_number
               .chars()
               .rev()
               .enumerate()
               .fold(String::new(), |mut s, (idx, c)| {
                  if idx > 0 && idx % 3 == 0 {
                     s.push(',');
                  }
                  s.push(c);
                  s
               })
               .chars()
               .rev()
               .collect()
         }
      };

      write!(f, "About {formatted} words")
   }
}

#[cfg(test)]
mod tests {
   use camino::Utf8Path;

   use super::*;
   use crate::page::{Kind, Source};

   fn config() -> Config {
      serde_yaml::from_str(
         "url: https://example.com\nrepo: https://example.com/repo\ntitle: Example\ndescription: Example\nauthor:\n  name: Example\n  email: hello@example.com\n  links: {}\noutput: public\ntime_zone: America/Denver\nimage:\n  url: https://example.com/image.png\n",
      )
      .unwrap()
   }

   #[test]
   fn url_for_joins_the_config_url_and_path() {
      let source = Source {
         path: "content/ignored.md".into(),
         contents: "".into(),
         kind: Kind::Markdown,
      };
      let path =
         OutputPaths::new(Some("essays/foo"), &source, Utf8Path::new("content")).unwrap();

      assert_eq!(
         url_for(Serde(path), Serde(config())),
         "https://example.com/essays/foo/"
      );
   }
}
