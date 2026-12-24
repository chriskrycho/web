use camino::{Utf8Path, Utf8PathBuf};
use jiff::tz::TimeZone;
use log::debug;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::image::Image;
use crate::path::SitePath;

fn deserialize_time_zone<'de, D>(deserializer: D) -> Result<TimeZone, D::Error>
where
   D: Deserializer<'de>,
{
   let name = String::deserialize(deserializer)?;
   TimeZone::get(&name).map_err(serde::de::Error::custom)
}

fn serialize_time_zone<S>(time_zone: &TimeZone, serializer: S) -> Result<S::Ok, S::Error>
where
   S: Serializer,
{
   serializer.serialize_str(time_zone.iana_name().unwrap_or("UTC"))
}

#[derive(Debug)]
pub struct Config {
   at: SitePath,
   data: ConfigData,
}

impl Config {
   pub fn at(&self) -> &SitePath {
      &self.at
   }

   pub fn data(&self) -> &ConfigData {
      &self.data
   }

   pub fn set_url(&mut self, new_url: impl Into<String>) {
      self.data.url = new_url.into();
   }
}

impl Config {
   pub fn in_dir<D: AsRef<Utf8Path>>(dir: D) -> Result<Config, Error> {
      let dir = dir.as_ref();
      debug!("source path: {dir}");

      let path = SitePath::config();
      let absolute_path = path.to_absolute(dir);
      debug!("config path: {absolute_path}");

      let serial_cfg = serial::Config::from_file(&absolute_path)?;
      let config = ConfigData {
         url: serial_cfg.url,
         repo: serial_cfg.repo,
         title: serial_cfg.title.to_string(),
         subtitle: serial_cfg.subtitle,
         description: serial_cfg.description,
         author: serial_cfg.author,
         output: serial_cfg.output,
         time_zone: serial_cfg.time_zone,
         image: Image::from(serial_cfg.image),
         default_layout: serial_cfg.default_layout,
         nav: serial_cfg.nav,
         syntax_highlighting: serial_cfg.syntax_highlighting,
      };
      Ok(Config {
         at: path,
         data: config,
      })
   }
}

#[derive(Serialize, Deserialize, Debug)]
pub struct ConfigData {
   pub url: String,
   pub repo: String,
   pub title: String,
   pub subtitle: Option<String>,
   pub description: String,
   pub author: serial::Author,
   pub output: Utf8PathBuf,
   /// The IANA time zone in which local (offset-less) content dates are resolved.
   /// Required.
   #[serde(
      deserialize_with = "deserialize_time_zone",
      serialize_with = "serialize_time_zone",
      alias = "timezone"
   )]
   pub time_zone: TimeZone,
   pub image: Image,
   #[serde(default)]
   pub default_layout: Option<String>,
   pub nav: Option<Nav>,
   pub syntax_highlighting: Option<SyntaxHighlighting>,
}

#[derive(Serialize, Deserialize, Debug, PartialEq, Eq, Clone)]
pub struct SyntaxHighlighting {
   pub light: String,
   pub dark: String,
}

#[derive(Debug, thiserror::Error)]
#[error(transparent)]
pub struct Error {
   #[from]
   source: serial::Error,
}

pub use serial::Nav;

pub mod serial {
   use std::{collections::HashMap, fmt::Display};

   use camino::{Utf8Path, Utf8PathBuf};
   use normalize_path::NormalizePath as _;
   use serde::{Deserialize, Serialize};
   use thiserror::Error;

   use crate::data::email::Email;

   #[derive(Deserialize, Debug)]
   pub struct Config {
      pub url: String,
      pub repo: String,
      pub title: Title,
      pub subtitle: Option<String>,
      pub description: String,
      pub author: Author,
      pub output: Utf8PathBuf,
      /// The IANA time zone in which local (offset-less) content dates are resolved.
      /// Required.
      #[serde(deserialize_with = "super::deserialize_time_zone", alias = "timezone")]
      pub time_zone: jiff::tz::TimeZone,
      pub image: crate::data::image::serial::Image,
      #[serde(default)]
      pub default_layout: Option<String>,
      pub nav: Option<Nav>,
      pub syntax_highlighting: Option<super::SyntaxHighlighting>,
   }

   impl Config {
      pub fn from_file(path: &Utf8Path) -> Result<Config, Error> {
         let data = std::fs::read_to_string(path).map_err(|source| Error::BadFile {
            path: path.to_owned(),
            source,
         })?;

         let mut config: Config =
            serde_yaml::from_str(&data).map_err(|source| Error::YamlParsing {
               path: path.to_owned(),
               source,
            })?;

         if let Some(syntax_highlighting) = &config.syntax_highlighting {
            for name in [&syntax_highlighting.light, &syntax_highlighting.dark] {
               if !arborium::theme::builtin::all()
                  .iter()
                  .any(|theme| theme.name == *name)
               {
                  return Err(Error::InvalidSyntaxThemeName {
                     name: name.to_owned(),
                  });
               }
            }
         }

         config.output = path
            .parent()
            .unwrap_or_else(|| panic!("config file at {path} will have a parent dir",))
            .join(&config.output)
            .as_std_path()
            .normalize()
            .try_into()?;

         Ok(config)
      }
   }

   #[derive(Serialize, Deserialize, Debug)]
   pub struct Title {
      pub(crate) normal: String,
      pub(crate) stylized: Option<String>,
   }

   impl Display for Title {
      fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
         f.write_str(self.stylized.as_ref().unwrap_or(&self.normal))
      }
   }

   #[derive(Serialize, Deserialize, Debug)]
   pub struct Author {
      pub name: String,
      pub email: Email,
      pub links: HashMap<String, String>,
   }

   #[derive(Serialize, Deserialize, Debug)]
   #[serde(untagged)]
   pub enum Nav {
      Old(#[serde(default)] Vec<NavItem>),

      New {
         #[serde(default)]
         primary: Vec<NavItem>,

         #[serde(default)]
         secondary: Vec<NavItem>,
      },
   }

   #[derive(Serialize, Deserialize, Debug)]
   #[serde(untagged, rename_all = "snake_case")]
   pub enum NavItem {
      Separator,
      Page { title: String, path: String },
   }

   #[derive(Error, Debug)]
   pub enum Error {
      #[error("could not read file '{path}'")]
      BadFile {
         path: Utf8PathBuf,
         source: std::io::Error,
      },

      #[error("could not parse {path} as YAML")]
      YamlParsing {
         path: Utf8PathBuf,
         source: serde_yaml::Error,
      },

      #[error("invalid syntax highlighting theme name: {name}")]
      InvalidSyntaxThemeName { name: String },

      #[error(transparent)]
      NonUtf8Path {
         #[from]
         source: camino::FromPathBufError,
      },
   }
}

#[cfg(test)]
mod tests {
   use std::{
      fs,
      sync::atomic::{AtomicUsize, Ordering},
   };

   use super::*;
   use crate::path::CONFIG_FILE;

   static NEXT_CONFIG: AtomicUsize = AtomicUsize::new(0);

   /// Write a test config to the tmp FS and return the path to its containing
   /// directory.
   fn test_config(contents: &str) -> Utf8PathBuf {
      let id = NEXT_CONFIG.fetch_add(1, Ordering::Relaxed);
      let directory =
         std::env::temp_dir().join(format!("lx-config-test-{}-{id}", std::process::id()));
      fs::create_dir_all(&directory).unwrap();
      let path = directory.join(CONFIG_FILE);
      fs::write(&path, contents).unwrap();
      let dir = path.parent().unwrap().to_owned();
      Utf8PathBuf::from_path_buf(dir).unwrap()
   }

   #[test]
   fn loads_syntax_highlighting_theme_names_from_site_config() {
      let config_dir = test_config(
         r#"
url: https://example.com/
repo: https://example.com/repo
title: { normal: Example }
description: Example site
author:
  name: Example
  email: example@example.com
  links: {}
output: public
time_zone: UTC
image: example.png
syntax_highlighting:
  light: Alabaster
  dark: Catppuccin Mocha
"#,
      );

      let config = Config::in_dir(&config_dir).unwrap();

      assert_eq!(config.at().as_path(), Utf8Path::new(CONFIG_FILE));
      assert_eq!(
         config.data().syntax_highlighting,
         Some(SyntaxHighlighting {
            light: "Alabaster".to_owned(),
            dark: "Catppuccin Mocha".to_owned(),
         })
      );
      fs::remove_dir_all(config_dir).unwrap();
   }

   #[test]
   fn rejects_unknown_syntax_highlighting_theme_names() {
      let config_dir = test_config(
         r#"
url: https://example.com/
repo: https://example.com/repo
title: { normal: Example }
description: Example site
author:
  name: Example
  email: example@example.com
  links: {}
output: public
time_zone: UTC
image: example.png
syntax_highlighting:
  light: Not a theme
  dark: Catppuccin Mocha
"#,
      );
      let error = Config::in_dir(&config_dir).unwrap_err();

      assert_eq!(
         error.to_string(),
         "invalid syntax highlighting theme name: Not a theme"
      );
      fs::remove_dir_all(config_dir).unwrap();
   }
}
