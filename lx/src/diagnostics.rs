use std::io::IsTerminal;

use miette::{GraphicalReportHandler, GraphicalTheme, Report};

pub trait IntoReports {
   fn into_reports(self) -> Vec<Report>;
}

impl IntoReports for Report {
   fn into_reports(self) -> Vec<Report> {
      vec![self]
   }
}

impl IntoReports for Vec<Report> {
   fn into_reports(self) -> Vec<Report> {
      self
   }
}

pub fn render(errors: impl IntoReports, ctx: Context) -> String {
   render_reports(&errors.into_reports(), ctx)
}

pub fn render_reports(reports: &[Report], ctx: Context) -> String {
   match ctx {
      Context::Tty { color_safe: true } => {
         Context::graphical(GraphicalTheme::unicode(), reports)
      }

      Context::Tty { color_safe: false } | Context::Json => {
         Context::graphical(GraphicalTheme::unicode_nocolor(), reports)
      }
   }
}

/// Where will the diagnostic be rendered?
///
/// Used to determine how to render it: graphically or not, with color or not, etc.
#[derive(Debug, Clone, Copy)]
pub enum Context {
   Tty { color_safe: bool },
   Json,
}

impl Context {
   /// Construct a Context for TTY that handles checking for color output safely.
   pub fn tty() -> Context {
      let color_safe =
         std::io::stderr().is_terminal() && std::env::var_os("NO_COLOR").is_none();

      Context::Tty { color_safe }
   }

   fn graphical(theme: GraphicalTheme, reports: &[Report]) -> String {
      let handler =
         GraphicalReportHandler::new_themed(theme).with_show_related_as_nested(true);
      let mut rendered = String::new();

      for (index, report) in reports.iter().enumerate() {
         if index > 0 {
            rendered.push('\n');
         }

         handler
            .render_report(&mut rendered, report.as_ref())
            .expect("writing to a String cannot fail");
      }

      rendered
   }
}

#[cfg(test)]
mod tests {
   use std::sync::Arc;

   use camino::{Utf8Path, Utf8PathBuf};

   use super::*;
   use crate::{build, page, templates};

   fn render_template_error() -> build::Error {
      page::Failure {
         path: Utf8PathBuf::from("content/post.md"),
         source: Box::new(page::Error::RenderTemplate {
            path: Utf8PathBuf::from("post/index.html"),
            source: Box::new(templates::Error::Render {
               layout: String::from("post.jinja"),
               source: minijinja::Error::new(
                  minijinja::ErrorKind::InvalidOperation,
                  "boom",
               ),
               template: miette::NamedSource::new(
                  "post.jinja",
                  Arc::<str>::from("template {{ boom }}\n"),
               ),
               span: (12, 4).into(),
            }),
            template: None,
            span: None,
         }),
      }
      .into()
   }

   const PLAIN: &str = concat!(
      "  × content/post.md\n",
      "  ├─▶ could not render template for item at post/index.html\n",
      "  ├─▶ could not render template 'post.jinja'\n",
      "  ╰─▶ invalid operation: boom\n",
   );

   #[test]
    fn renders_a_message_and_its_cause_once() {
       let rendered = render(
          Report::new(render_template_error()),
          Context::Tty { color_safe: false },
       );

       assert_eq!(rendered, PLAIN);
    }

    #[test]
    fn renders_the_cause_of_a_markdown_postprocessing_error() {
       let mut env = minijinja::Environment::new();
       env.set_undefined_behavior(minijinja::UndefinedBehavior::Strict);
       let markdown = lx_md::prepare("{{ contact }}").unwrap();
       let render_error = lx_md::emit(markdown.to_render, None, |text| {
          let source = env.render_str(text, ()).unwrap_err();
          Err(Box::new(crate::build::Error::Rewrite {
             source,
             text: text.to_owned(),
          }) as Box<dyn std::error::Error + Send + Sync>)
       })
       .unwrap_err();
       let failure = page::Failure {
          path: Utf8PathBuf::from("content/pages/Contact.md"),
          source: Box::new(page::Error::RenderMarkdown {
             source: page::MarkdownRenderFailure::new(render_error),
          }),
       };

       let rendered = render(
          Report::new(failure),
          Context::Tty { color_safe: false },
       );

       let lines = rendered.lines().map(str::trim).collect::<Vec<_>>();
       assert!(
          lines
             .iter()
             .any(|line| line.ends_with("could not render Markdown content")),
          "expected a separate Markdown-rendering diagnostic in:\n{rendered}"
       );
       assert!(
          lines
             .iter()
             .any(|line| line.ends_with("Could not postprocess text")),
          "expected a separate postprocessing diagnostic in:\n{rendered}"
       );
       assert!(
          lines.iter().any(|line| line.contains("undefined value")),
          "expected the MiniJinja cause in:\n{rendered}"
       );
       assert!(
          !rendered.contains("could not render Markdown content:"),
          "the cause chain should not be flattened into the Markdown error:\n{rendered}"
       );
    }

    #[test]
    fn tty_context_styles_only_when_color_is_safe() {
       let styled = render(
          Report::new(render_template_error()),
          Context::Tty { color_safe: true },
      );

      assert!(styled.contains('\u{1b}'));
   }

   #[test]
   fn renders_the_fix_for_a_bad_extension() {
      let failure = page::Failure {
         path: Utf8PathBuf::from("content/pages/404.md"),
         source: Box::new(page::Error::UnsupportedHtmlExtension {
            path: Utf8PathBuf::from("404.htm"),
            suggestion: Utf8PathBuf::from("404.html"),
         }),
      };

      assert_eq!(
         render(Report::new(failure), Context::Tty { color_safe: false }),
         concat!(
            "  × content/pages/404.md\n",
            "  ╰─▶ output '404.htm' ends in '.htm'\n",
            "  help: write it as '404.html' instead\n",
         )
      );
   }

   #[test]
   fn renders_a_snippet_for_bad_front_matter() {
      let contents: Arc<str> = "---\ntitle: [unclosed\n---\n\nBody.\n".into();

      let parse_error = crate::data::item::serial::Item::try_parse(
         "title: [unclosed\n",
         Utf8Path::new("content/bad.md"),
         Arc::clone(&contents),
         4,
      )
      .expect_err("invalid YAML must fail");

      let failure = page::Failure {
         path: Utf8PathBuf::from("content/bad.md"),
         source: Box::new(page::Error::MetadataParsing {
            source: parse_error,
         }),
      };

      let rendered = render(Report::new(failure), Context::Tty { color_safe: false });

      assert_eq!(
         rendered,
         concat!(
            "  × content/bad.md\n",
            "  ├─▶ could not parse YAML metadata\n",
            "  ╰─▶ title: invalid type: sequence, expected a string at line 1 column 8\n",
            "   ╭─[content/bad.md:2:8]\n",
            " 1 │ ---\n",
            " 2 │ title: [unclosed\n",
            "   ·        ─────────\n",
            " 3 │ ---\n",
            "   ╰────\n",
         )
      );
   }

   #[test]
   fn json_context_renders_plain_text() {
      let rendered = render(Report::new(render_template_error()), Context::Json);

      assert_eq!(rendered, PLAIN);
   }
}
