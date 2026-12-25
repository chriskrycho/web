use std::io::{Read, Write};

use serde_yaml::Value;

use crate::spacewell::spacewell;

pub struct Include {
   pub metadata: bool,
   pub wrapping_html: bool,
}

pub fn convert(
   mut input: Box<dyn Read>,
   output: &mut Box<dyn Write>,
   include: Include,
) -> Result<(), Error> {
   let mut src = String::new();
   input
      .read_to_string(&mut src)
      .map_err(|source| Error::ReadBuffer { source })?;

   let (meta, rendered) =
      lx_md::render(&src, Some(&mut arborium::Highlighter::new()), |s| {
         Ok(spacewell(s)?.into_owned())
      })
      .map_err(Error::from)?;

   // TODO: in the case of wrapping HTML, the question is what I want this *for*. In the
   //   case of BBEdit or Marked or similar, I actually just want to be able to separately
   //   generate the CSS to a specified location!
   if include.wrapping_html {
      write(
         r#"<html>
          <head>
              <link rel="stylesheet" href="/light.css" media="(prefers-color-scheme: light)" />
              <link rel="stylesheet" href="/dark.css" media="(prefers-color-scheme: dark)" />
          </head>
          <body>"#,
         output,
      )?;
   }

   if include.metadata
      && let Some(metadata) = meta
   {
      let metadata_table = match serde_yaml::from_str::<Value>(&metadata)? {
         // Allowed, carry on. Uses `value` so that `yaml_to_value` below can simply be
         // a recursive function, with no special casing for `value`; I handle that
         // here.
         value @ Value::Mapping(_) => Ok(value),

         // Not allowed!
         Value::Null => Err(Error::CouldNotRenderYamlMetadata {
            kind: InvalidKind::Null,
            src: "null".to_string(),
         }),
         Value::Bool(src) => Err(Error::CouldNotRenderYamlMetadata {
            kind: InvalidKind::Bool,
            src: src.to_string(),
         }),
         Value::Number(src) => Err(Error::CouldNotRenderYamlMetadata {
            kind: InvalidKind::Number,
            src: src.to_string(),
         }),
         Value::String(src) => Err(Error::CouldNotRenderYamlMetadata {
            kind: InvalidKind::String,
            src,
         }),
         Value::Sequence(src) => Err(Error::CouldNotRenderYamlMetadata {
            kind: InvalidKind::Sequence,
            src: format!("{src:?}"),
         }),
         Value::Tagged(src) => Err(Error::CouldNotRenderYamlMetadata {
            kind: InvalidKind::Tagged,
            src: format!("{src:?}"),
         }),
      }?;

      yaml_to_html(&metadata_table, output)?;
   }

   write(rendered.html(), output)?;

   if include.wrapping_html {
      write("</body></html>", output)?;
   }

   Ok(())
}

fn write(src: &str, dest: &mut Box<dyn Write>) -> Result<(), Error> {
   dest
      .write_all(src.as_bytes())
      .map_err(|source| Error::WriteBuffer { source })
}

fn yaml_to_html(source: &Value, output: &mut Box<dyn Write>) -> Result<(), Error> {
   match source {
      Value::Null => write("(null)", output),
      Value::Bool(bool) => write(&bool.to_string(), output),
      Value::Number(number) => write(&number.to_string(), output),
      // TODO: this could be more elegantly done with a re-export of the simpler renderer!
      Value::String(string) => write(
         lx_md::render(string, Some(&mut arborium::Highlighter::new()), |s| {
            Ok(spacewell(s)?.into_owned())
         })
         .expect("Any basic YAML string can be rendered")
         .1
         .html(),
         output,
      ),
      Value::Sequence(values) => {
         write("<ul>", output)?;
         for value in values {
            write("<li>", output)?;
            yaml_to_html(value, output)?;
            write("</li>", output)?;
         }
         write("</ul>", output)?;
         Ok(())
      }
      Value::Mapping(mapping) => {
         write("<table>", output)?;
         for (key, value) in mapping {
            write("<tr>", output)?;
            write("<th scope=\"row\">", output)?;
            yaml_to_html(key, output)?;
            write("</th>", output)?;
            write("<td>", output)?;
            yaml_to_html(value, output)?;
            write("</td>", output)?;
            write("</tr>", output)?;
         }
         write("</table>", output)?;
         Ok(())
      }
      Value::Tagged(tagged_value) => write(&format!("{tagged_value:?}"), output),
   }
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
   #[error("could not read buffer")]
   ReadBuffer { source: std::io::Error },

   #[error("could not write to buffer")]
   WriteBuffer { source: std::io::Error },

   #[error(transparent)]
   CouldNotParseYaml {
      #[from]
      source: serde_yaml::Error,
   },

   #[error(transparent)]
   Render {
      #[from]
      source: lx_md::Error,
   },

   #[error(
      "Could not render YAML metadata as an HTML table. Instead of a table it was a {kind}: {src}"
   )]
   CouldNotRenderYamlMetadata { kind: InvalidKind, src: String },
}

#[derive(Debug)]
pub enum InvalidKind {
   Null,
   Bool,
   Number,
   String,
   Sequence,
   Tagged,
}

impl std::fmt::Display for InvalidKind {
   fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
      let kind = match self {
         Self::Null => "null",
         Self::Bool => "boolean",
         Self::Number => "number",
         Self::String => "string",
         Self::Sequence => "sequence",
         Self::Tagged => "tagged value",
      };

      write!(f, "{kind}")
   }
}

#[cfg(test)]
mod tests {
   use std::io::{self, Cursor};
   use std::sync::{Arc, Mutex};

   use super::*;

   struct SharedBuffer(Arc<Mutex<Vec<u8>>>);

   impl Write for SharedBuffer {
      fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
         self.0.lock().unwrap().extend_from_slice(buf);
         Ok(buf.len())
      }

      fn flush(&mut self) -> io::Result<()> {
         Ok(())
      }
   }

   #[test]
   fn convert_applies_spacewell_to_markdown_text() {
      let buffer = Arc::new(Mutex::new(Vec::new()));
      let mut writer: Box<dyn Write> = Box::new(SharedBuffer(Arc::clone(&buffer)));
      convert(
         Box::new(Cursor::new(
            "Wait—what? J.R.R. Tolkien, pp. 10–20".as_bytes(),
         )),
         &mut writer,
         Include {
            metadata: false,
            wrapping_html: false,
         },
      )
      .unwrap();

      assert_eq!(
         String::from_utf8(buffer.lock().unwrap().clone()).unwrap(),
         "<p>Wait&hairsp;&mdash;&hairsp;what? J.&hairsp;R.&hairsp;R. Tolkien, pp. <dash-wrap>10&thinsp;&ndash;&thinsp;20</dash-wrap></p>\n"
      );
   }
}
