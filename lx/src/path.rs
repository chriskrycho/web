use std::{borrow::Borrow, fmt};

use camino::{Utf8Component, Utf8Path, Utf8PathBuf};
use log::trace;
use serde::Serialize;
use thiserror::Error;

pub(crate) const CONFIG_FILE: &str = "config.lx.yaml";
pub(crate) const DATA_FILE: &str = "_data.lx.yaml";

pub(crate) const CONTENT_DIR: &str = "content";
pub(crate) const UI_DIR: &str = "_ui";
pub(crate) const STATIC_DIR: &str = "_static";
pub(crate) const STYLES_DIR: &str = "_styles";

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(transparent)]
pub struct SitePath(Utf8PathBuf);

impl SitePath {
   pub fn new(path: &Utf8Path) -> Result<Self, Error> {
      let mut normalized = Utf8PathBuf::new();
      for component in path.components() {
         match component {
            Utf8Component::Normal(part) => normalized.push(part),
            Utf8Component::CurDir => {}
            Utf8Component::ParentDir => {
               return Err(Error::ParentComponent(path.to_owned()));
            }
            Utf8Component::RootDir | Utf8Component::Prefix(_) => {
               return Err(Error::Absolute(path.to_owned()));
            }
         }
      }

      if normalized.as_str().is_empty() {
         Err(Error::Empty)
      } else {
         Ok(SitePath(normalized))
      }
   }

   pub fn from_absolute(site_root: &Utf8Path, path: &Utf8Path) -> Result<Self, Error> {
      let relative = path
         .strip_prefix(site_root)
         .map_err(|_| Error::OutsideSite {
            root: site_root.to_owned(),
            path: path.to_owned(),
         })?;
      Self::new(relative)
   }

   pub fn as_path(&self) -> &Utf8Path {
      &self.0
   }

   pub(crate) fn config() -> Self {
      SitePath(Utf8PathBuf::from(CONFIG_FILE))
   }

   pub(crate) fn root_stylesheet() -> Self {
      let mut path = Utf8PathBuf::from(STYLES_DIR);
      path.push("style.css");
      SitePath(path)
   }

   pub fn to_absolute(&self, site_root: &Utf8Path) -> Utf8PathBuf {
      site_root.join(&self.0)
   }

   pub fn is_public(&self) -> bool {
      let out = self.as_path().starts_with("public");
      trace!("checking whether {self} is in public: {out}");
      out
   }
}

impl fmt::Display for SitePath {
   fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
      f.write_str(self.0.as_str())
   }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(transparent)]
pub struct ContentPath(Utf8PathBuf);

impl ContentPath {
   pub fn to_site_path(&self) -> SitePath {
      let mut path = Utf8PathBuf::from(CONTENT_DIR);
      path.push(&self.0);
      SitePath(path)
   }

   pub fn to_absolute(&self, site_root: &Utf8Path) -> Utf8PathBuf {
      self.to_site_path().to_absolute(site_root)
   }

   pub fn parent(&self) -> &Utf8Path {
      self
         .0
         .parent()
         .expect("a normalized, non-empty path has a parent")
   }

   pub(crate) fn with_file_name(&self, file_name: impl AsRef<str>) -> ContentPath {
      let file_name = file_name.as_ref();
      let mut components = Utf8Path::new(file_name).components();
      match (components.next(), components.next()) {
         (Some(Utf8Component::Normal(_)), None) => {
            ContentPath(self.0.with_file_name(file_name))
         }
         _ => panic!("invalid file name '{file_name}'"),
      }
   }
}

impl AsRef<Utf8Path> for ContentPath {
   fn as_ref(&self) -> &Utf8Path {
      &self.0
   }
}

impl Borrow<Utf8Path> for &ContentPath {
   fn borrow(&self) -> &Utf8Path {
      self.as_ref()
   }
}

impl TryFrom<&SitePath> for ContentPath {
   type Error = Error;

   fn try_from(path: &SitePath) -> Result<Self, Self::Error> {
      let relative = path
         .as_path()
         .strip_prefix(CONTENT_DIR)
         .map_err(|_| Error::OutsideContent(path.as_path().to_owned()))?;
      if relative.as_str().is_empty() {
         Err(Error::Empty)
      } else {
         Ok(ContentPath(relative.to_owned()))
      }
   }
}

impl fmt::Display for ContentPath {
   fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
      f.write_str(self.0.as_str())
   }
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum Error {
   #[error("path is empty")]
   Empty,

   #[error("path '{0}' is absolute")]
   Absolute(Utf8PathBuf),

   #[error("path '{0}' contains a parent directory component")]
   ParentComponent(Utf8PathBuf),

   #[error("path '{0}' is not under the content directory")]
   OutsideContent(Utf8PathBuf),

   #[error("path '{path}' is not under site root '{root}'")]
   OutsideSite {
      root: Utf8PathBuf,
      path: Utf8PathBuf,
   },
}

#[cfg(test)]
mod tests {
   use super::*;

   fn site(path: &str) -> &Utf8Path {
      Utf8Path::new(path)
   }

   #[test]
   fn site_path_normalizes_roots_and_rejects_nonsense() {
      let root = site("/site");
      let normalized = SitePath::new(site("content//essays/./hello.md")).unwrap();
      assert_eq!(normalized.as_path(), site("content/essays/hello.md"));
      let path = SitePath::from_absolute(root, site("/site/content/a.md")).unwrap();
      assert_eq!(path.as_path(), site("content/a.md"));
      assert_eq!(path.to_absolute(root), site("/site/content/a.md"));
      let reject = |path: &str| SitePath::new(site(path)).unwrap_err();
      assert_eq!(reject(""), Error::Empty);
      assert!(matches!(reject("/content/a.md"), Error::Absolute(_)));
      assert!(matches!(
         reject("content/../secret"),
         Error::ParentComponent(_)
      ));
      assert!(matches!(
         SitePath::from_absolute(root, site("/other/a.md")),
         Err(Error::OutsideSite { .. })
      ));
   }

   #[test]
   fn content_path_is_derived_from_site_path() {
      let root = site("/site");
      let site_path = SitePath::new(site("content/essays/hello.md")).unwrap();
      let content_path = ContentPath::try_from(&site_path).unwrap();
      assert_eq!(content_path.as_ref(), site("essays/hello.md"));
      assert_eq!(content_path.to_site_path(), site_path);
      assert_eq!(
         content_path.to_absolute(root),
         site("/site/content/essays/hello.md")
      );
      assert_eq!(content_path.to_string(), "essays/hello.md");

      assert_eq!(content_path.parent(), site("essays"));
      assert_eq!(
         content_path.with_file_name("hello.xml").as_ref(),
         site("essays/hello.xml")
      );

      let top_level =
         ContentPath::try_from(&SitePath::new(site("content/hello.md")).unwrap())
            .unwrap();
      assert_eq!(top_level.parent(), site(""));
      assert_eq!(
         top_level.with_file_name("hello.xml").as_ref(),
         site("hello.xml")
      );

      assert!(matches!(
         ContentPath::try_from(&SitePath::new(site("public/a.md")).unwrap()),
         Err(Error::OutsideContent(_))
      ));
      assert!(matches!(
         ContentPath::try_from(&SitePath::new(site(CONTENT_DIR)).unwrap()),
         Err(Error::Empty)
      ));
   }

   #[test]
   #[should_panic(expected = "invalid file name")]
   fn content_path_with_file_name_rejects_empty_name() {
      let path = ContentPath::try_from(&SitePath::new(site("content/hello.md")).unwrap())
         .unwrap();
      path.with_file_name("");
   }
}
