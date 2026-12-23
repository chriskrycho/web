//! Manage the “data cascade”, i.e. data provided at various points in the
//! project hierarchy, which can then be merged with the metadata for a given
//! post.

use std::collections::HashMap;

use camino::Utf8Path;
use log::trace;

use crate::{
   data::image::serial::Image,
   path::{ContentPath, DATA_FILE},
};

use super::serial::*;

pub struct Cascade<'p> {
   inner: HashMap<&'p ContentPath, Ambient>,
}

impl<'p> Cascade<'p> {
   pub fn new<F, E>(
      paths: impl IntoIterator<Item = &'p ContentPath>,
      mut load: F,
   ) -> Result<Self, E>
   where
      F: FnMut(&ContentPath) -> Result<Ambient, E>,
   {
      let mut cascade = Cascade {
         inner: HashMap::new(),
      };

      for path in paths {
         let metadata = load(path)?;
         cascade.add_at(path, metadata);
      }

      Ok(cascade)
   }

   pub fn add_at(&mut self, path: &'p ContentPath, value: Ambient) -> &mut Self {
      trace!("Inserting {:?} at {}", value, path);
      if let Some(existing) = self.inner.insert(path, value) {
         panic!(
            "Bug: inserting data into `Cascade` for existing key: {key}.\nExisting data: {existing:?}",
            key = path
         );
      }
      self
   }

   pub fn layout_for(&self, p: &ContentPath) -> Option<String> {
      trace!("resolving layout for content at '{p}'");
      self.find_map(p.as_ref(), &|m| m.layout.clone())
   }

   pub fn qualifiers_for(&self, p: &ContentPath) -> Option<Qualifiers> {
      self.find_map(p.as_ref(), &|m| m.qualifiers.clone())
   }

   pub fn thanks_for(&self, p: &ContentPath) -> Option<String> {
      self.find_map(p.as_ref(), &|m| m.thanks.clone())
   }

   pub fn tags_for(&self, p: &ContentPath) -> Vec<String> {
      self
         .find_map(p.as_ref(), &|m| m.tags.clone())
         .unwrap_or_default()
   }

   pub fn subscribe_for(&self, p: &ContentPath) -> Option<Subscribe> {
      self.find_map(p.as_ref(), &|m| m.subscribe.clone())
   }

   pub fn image_for(&self, p: &ContentPath) -> Option<Image> {
      self.find_map(p.as_ref(), &|m| m.image.clone())
   }

   pub fn book_for(&self, p: &ContentPath) -> Option<Book> {
      self.find_map(p.as_ref(), &|m| m.book.clone())
   }

   pub fn series_for(&self, p: &ContentPath) -> Option<Series> {
      self.find_map(p.as_ref(), &|m| m.series.clone())
   }

   pub fn work_for(&self, p: &ContentPath) -> Option<MusicalWork> {
      self.find_map(p.as_ref(), &|m| m.work.clone())
   }

   fn find_map<'a, T, F>(&'a self, path: &Utf8Path, f: &F) -> Option<T>
   where
      F: Fn(&'a Ambient) -> Option<T>,
   {
      let parent = path.parent()?;
      let data_file = parent.join(DATA_FILE);
      self
         .inner
         .get(data_file.as_path())
         .and_then(f)
         .or(self.find_map(parent, f))
   }
}

#[cfg(test)]
mod tests {
   use super::*;
   use crate::path::SitePath;

   fn content_path(path: &str) -> ContentPath {
      let site_path = SitePath::new(Utf8Path::new(path)).unwrap();
      ContentPath::try_from(&site_path).unwrap()
   }

   fn empty<'p>() -> Cascade<'p> {
      Cascade::new(&[], |_| Ok::<_, ()>(Ambient::default())).unwrap()
   }

   #[test]
   fn data_files_are_keyed_by_content_relative_directory() {
      let paths = [
         content_path("content/_data.lx.yaml"),
         content_path("content/nested/_data.lx.yaml"),
      ];
      let cascade = Cascade::new(&paths, |path| {
         Ok::<_, ()>(Ambient {
            layout: Some(path.to_string()),
            ..Default::default()
         })
      })
      .unwrap();

      assert_eq!(
         cascade.layout_for(&content_path("content/nested/child.md")),
         Some("nested/_data.lx.yaml".into())
      );
      assert_eq!(
         cascade.layout_for(&content_path("content/top.md")),
         Some("_data.lx.yaml".into())
      );
   }

   #[test]
   fn direct_lookup_finds_entry() {
      let data_file = content_path("content/_data.lx.yaml");
      let mut cascade = empty();
      cascade.add_at(
         &data_file,
         Ambient {
            layout: Some("index.hbs".into()),
            ..Default::default()
         },
      );

      assert_eq!(
         cascade.layout_for(&content_path("content/page.md")),
         Some("index.hbs".into())
      );
   }

   #[test]
   fn nested_lookup_finds_entry() {
      let data_file = content_path("content/nested/_data.lx.yaml");
      let mut cascade = empty();
      cascade.add_at(
         &data_file,
         Ambient {
            layout: Some("index.hbs".into()),
            ..Default::default()
         },
      );

      assert_eq!(
         cascade.layout_for(&content_path("content/nested/path.md")),
         Some("index.hbs".into())
      );
   }

   #[test]
   fn direct_nesting_takes_last() {
      let nested_data = content_path("content/nested/_data.lx.yaml");
      let root_data = content_path("content/_data.lx.yaml");
      let mut cascade = empty();
      cascade.add_at(
         &nested_data,
         Ambient {
            thanks: Some("To cool people".into()),
            ..Default::default()
         },
      );

      cascade.add_at(
         &root_data,
         Ambient {
            thanks: Some("To lame people".into()),
            ..Default::default()
         },
      );

      assert_eq!(
         cascade.thanks_for(&content_path("content/nested/path.md")),
         Some("To cool people".into())
      );
   }

   #[test]
   fn no_entry_is_none() {
      let cascade = empty();
      assert_eq!(cascade.layout_for(&content_path("content/path.md")), None);
   }

   #[test]
   fn no_matching_path_is_none() {
      let data_file = content_path("content/some/path/_data.lx.yaml");
      let mut cascade = empty();
      cascade.add_at(
         &data_file,
         Ambient {
            thanks: Some("to cool people".into()),
            ..Default::default()
         },
      );
      assert_eq!(
         cascade.thanks_for(&content_path("content/other/path.md")),
         None
      );
   }

   #[test]
   fn no_matching_entry_is_none() {
      let data_file = content_path("content/path/_data.lx.yaml");
      let mut cascade = empty();
      cascade.add_at(
         &data_file,
         Ambient {
            thanks: Some("to cool people".into()),
            ..Default::default()
         },
      );
      assert_eq!(
         cascade.layout_for(&content_path("content/path/other.md")),
         None
      );
   }
}
