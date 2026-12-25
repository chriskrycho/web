//! Implement Markdown transformation as a two-pass operation.
//!
//! - [`first_pass`]:
//!     - extract metadata (exposed to callers)
//!     - extract footnotes (managed wholly internally)
//! - [`second_pass`]: Perform "transform" operations using the result of (1):
//!     - Rewrite the text of the document using a supplied templating language,
//!       if any (notably: applying this *only* to text nodes!).
//!     - Apply syntax highlighting.
//!     - Emit footnotes.

mod first_pass;
mod second_pass;

use std::collections::HashMap;
use std::fmt::Debug;

use arborium::Highlighter;
use lazy_static::lazy_static;
pub use pulldown_cmark::Options;
use pulldown_cmark::{CowStr, Event, MetadataBlockKind, Parser, Tag, TagEnd, html};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use first_pass::FirstPass;
use second_pass::second_pass;

/// A footnote definition can have any arbitrary sequence of `pulldown_cmark::Event`s
/// in it, excepting other footnotes definitions. However, that scenario *should* be
/// forbidden by both `pulldown_cmark` itself *and* the event handling.
type FootnoteDefinitions<'e> = HashMap<CowStr<'e>, Vec<Event<'e>>>;

#[derive(Error, Debug)]
pub enum PrepareError {
   #[error("tried to use TOML for metadata")]
   UsedToml,

   #[error("failed to extract metadata section")]
   MetadataExtraction,

   #[error("could not prepare Markdown: {state} is invalid in {context}")]
   State { state: String, context: String },

   #[error("could not prepare Markdown content section")]
   Content {
      #[from]
      source: first_pass::Error,
   },
}

// The structure here lets the caller have access to the extracted metadata
// string (we do not need the parsed or rendered metadata) during the
// preparation pass, but only provides the `ToRender` type opaquely, so that it
// can only be used as the type-safe requirement for calling `render`.
pub struct Prepared<'e> {
   pub metadata: Option<MetadataSource<'e>>,
   pub to_render: ToRender<'e>,
}

#[derive(Debug)]
pub struct MetadataSource<'s> {
   pub src: CowStr<'s>,
   pub offset: usize,
}

pub struct ToRender<'e> {
   first_pass_events: Vec<first_pass::Event<'e>>,
   footnote_definitions: FootnoteDefinitions<'e>,
}

#[derive(Error, Debug)]
pub enum Error {
   #[error(transparent)]
   Prepare {
      #[from]
      source: PrepareError,
   },
   #[error(transparent)]
   Render {
      #[from]
      source: RenderError,
   },
}

lazy_static! {
   static ref OPTIONS: Options = {
      let mut opts = Options::all();
      opts.set(Options::ENABLE_OLD_FOOTNOTES, false);
      opts.set(Options::ENABLE_FOOTNOTES, true);
      opts.set(Options::ENABLE_SMART_PUNCTUATION, false);
      opts
   };
}

pub fn render(
   src: &str,
   highlighter: Option<&mut Highlighter>,
   rewrite: impl Fn(&str) -> Result<String, Box<dyn std::error::Error + Send + Sync>>,
) -> Result<(Option<String>, Rendered), Error> {
   let prepared = prepare(src)?;
   let rendered = emit(prepared.to_render, highlighter, rewrite)?;

   // TODO: return named types instead of anonymous tuple values. Maybe just attach the
   // metadata to the `Rendered` type?
   Ok((
      prepared.metadata.map(|metadata| metadata.src.to_string()),
      rendered,
   ))
}

pub fn emit(
   to_render: ToRender,
   highlighter: Option<&mut Highlighter>,
   rewrite: impl Fn(&str) -> Result<String, Box<dyn std::error::Error + Send + Sync>>,
) -> Result<Rendered, RenderError> {
   let ToRender {
      first_pass_events,
      footnote_definitions,
   } = to_render;

   let events = second_pass(
      footnote_definitions,
      highlighter,
      first_pass_events,
      rewrite,
   )
   .map_err(RenderError::from)?;

   let mut content = String::new();
   html::push_html(&mut content, events);

   Ok(Rendered(content))
}

pub fn prepare(src: &str) -> Result<Prepared<'_>, Error> {
   let parser = Parser::new_ext(src, *OPTIONS).into_offset_iter();

   let mut state = FirstPass::new();

   // TODO: rewrite all these `bad_prepare_state` calls into actual specific errors from
   // the enum above!
   for (event, range) in parser {
      match event {
         Event::Start(Tag::MetadataBlock(kind)) => match state {
            FirstPass::Initial(initial) => {
               state = FirstPass::ExtractingMetadata(initial.parsing_metadata(kind))
            }
            _ => return bad_prepare_state(&event, &state),
         },

         Event::End(TagEnd::MetadataBlock(_)) => match state {
            FirstPass::ExtractedMetadata(metadata) => {
               state = FirstPass::Content(metadata.start_content())
            }
            _ => return bad_prepare_state(&event, &state),
         },

         Event::Text(ref text) => match state {
            FirstPass::Initial(initial) => {
               state = FirstPass::Content(initial.start_content());
            }

            FirstPass::ExtractingMetadata(parsing) => match parsing.kind() {
               MetadataBlockKind::YamlStyle => {
                  state = FirstPass::ExtractedMetadata(
                     parsing.parsed(text.clone(), range.start),
                  );
               }

               MetadataBlockKind::PlusesStyle => {
                  return Err(Error::from(PrepareError::UsedToml));
               }
            },

            FirstPass::Content(ref mut content) => {
               content.handle(event).map_err(PrepareError::from)?
            }

            _ => return bad_prepare_state(&event, &state),
         },

         other => match state {
            FirstPass::Initial(initial) => {
               let mut content = initial.start_content();
               content.handle(other).map_err(PrepareError::from)?;
               state = FirstPass::Content(content);
            }

            FirstPass::Content(ref mut content) => {
               content.handle(other).map_err(PrepareError::from)?
            }

            _ => return bad_prepare_state(&other, &state),
         },
      }
   }

   let parsed = state.finalize().map_err(PrepareError::from)?;

   Ok(Prepared {
      metadata: parsed.metadata,
      to_render: ToRender {
         first_pass_events: parsed.events,
         footnote_definitions: parsed.footnote_definitions,
      },
   })
}

#[derive(Error, Debug)]
#[error("could not render Markdown content")]
pub struct RenderError {
   #[from]
   source: second_pass::Error,
}

/// The result of successfully rendering content: HTML. It can be extracted via
/// the `.html()` method.
#[derive(Debug, Serialize, Deserialize)]
#[repr(transparent)]
pub struct Rendered(String);

impl Rendered {
   #[inline(always)]
   pub fn html(&self) -> &str {
      self.0.as_str()
   }
}

impl From<String> for Rendered {
   fn from(value: String) -> Self {
      Self(value)
   }
}

fn bad_prepare_state<T>(state: &impl Debug, context: &impl Debug) -> Result<T, Error> {
   Err(Error::from(PrepareError::State {
      state: format!("{state:?}"),
      context: format!("{context:?}"),
   }))
}

#[cfg(test)]
mod tests {
   use super::render;
   use arborium::Highlighter;
   use indoc::indoc;

   fn render_html(src: &str) -> String {
      let (_, rendered) = render(src, Some(&mut Highlighter::new()), |text| {
         Ok(text.to_string())
      })
      .unwrap();
      rendered.html().to_string()
   }

   #[test]
   fn highlights_selected_lines_with_or_without_syntax_highlighting() {
      assert_eq!(
         render_html(indoc! {r#"
            ```rust:1,3-4
               fn main() {}

               fn main() {}
               fn main() {}
            ```
         "#}),
         indoc! {r#"
            <pre lang="rust"><code class="rust"><mark>   <a-k>fn</a-k> <a-f>main</a-f><a-p>()</a-p> <a-p>{}</a-p></mark>

            <mark>   <a-k>fn</a-k> <a-f>main</a-f><a-p>()</a-p> <a-p>{}</a-p></mark>
            <mark>   <a-k>fn</a-k> <a-f>main</a-f><a-p>()</a-p> <a-p>{}</a-p></mark></code></pre>
         "#}
         .trim_end(),
      );

      assert_eq!(
         render_html(indoc! {r#"
            ```not-a-language:1,3-4
            first
            second
              third
            fourth
            ```
         "#}),
         indoc! {r#"
            <pre lang="not-a-language"><code class="not-a-language"><mark>first</mark>
            second
            <mark>  third</mark>
            <mark>fourth</mark>
            </code></pre>
         "#}
         .trim_end(),
      );
   }

   #[test]
   fn highlights_requested_typescript_lines_and_preserves_multiline_tokens() {
      assert_eq!(
         render_html(indoc! {r#"
            ```ts:1,4,8-9
            import Result, { ok, err } from "true-myth/result";

            function foo(bar: string): Result<number, Error> {
               return bar.length > 0 ? ok(bar.length) : err(new Error("empty string"));
            }

            foo("lol").match({
              Ok: (n) => { console.log(n); },
              Err: (e) => { console.error(e); },
            });
            ```
         "#}),
         indoc! {r#"
            <pre lang="ts"><code class="ts"><mark><a-k>import</a-k> <a-t>Result</a-t><a-p>,</a-p> <a-p>{</a-p> <a-v>ok</a-v><a-p>,</a-p> <a-v>err</a-v> <a-p>}</a-p> <a-k>from</a-k> <a-s>&quot;true-myth/result&quot;</a-s><a-p>;</a-p></mark>

            <a-k>function</a-k> <a-f>foo</a-f><a-p>(</a-p><a-v>bar</a-v>: <a-t>string</a-t><a-p>)</a-p>: <a-t>Result</a-t><a-p>&lt;</a-p><a-t>number</a-t><a-p>,</a-p> <a-t>Error</a-t><a-p>&gt;</a-p> <a-p>{</a-p>
            <mark>   <a-k>return</a-k> <a-v>bar</a-v><a-p>.</a-p><a-pr>length</a-pr> <a-o>&gt;</a-o> <a-n>0</a-n> ? <a-f>ok</a-f><a-p>(</a-p><a-v>bar</a-v><a-p>.</a-p><a-pr>length</a-pr><a-p>)</a-p> : <a-f>err</a-f><a-p>(</a-p><a-k>new</a-k> <a-t>Error</a-t><a-p>(</a-p><a-s>&quot;empty string&quot;</a-s><a-p>));</a-p></mark>
            <a-p>}</a-p>

            <a-f>foo</a-f><a-p>(</a-p><a-s>&quot;lol&quot;</a-s><a-p>).</a-p><a-f>match</a-f><a-p>({</a-p>
            <mark>  <a-f>Ok</a-f>: <a-p>(</a-p><a-v>n</a-v><a-p>)</a-p> <a-o>=&gt;</a-o> <a-p>{</a-p> <a-v>console</a-v><a-p>.</a-p><a-f>log</a-f><a-p>(</a-p><a-v>n</a-v><a-p>);</a-p> <a-p>},</a-p></mark>
            <mark>  <a-f>Err</a-f>: <a-p>(</a-p><a-v>e</a-v><a-p>)</a-p> <a-o>=&gt;</a-o> <a-p>{</a-p> <a-v>console</a-v><a-p>.</a-p><a-f>error</a-f><a-p>(</a-p><a-v>e</a-v><a-p>);</a-p> <a-p>},</a-p></mark>
            <a-p>});</a-p></code></pre>
         "#}
         .trim_end(),
      );

      assert_eq!(
         render_html(indoc! {r#"
            ```ts:2
            const before = 1;
            /* selected
             * continuation
             */
            const after = 2;
            ```
         "#}),
         indoc! {r#"
            <pre lang="ts"><code class="ts"><a-k>const</a-k> <a-v>before</a-v> <a-o>=</a-o> <a-n>1</a-n><a-p>;</a-p>
            <mark><a-c>/* selected</a-c></mark>
            <a-c> * continuation</a-c>
            <a-c> */</a-c>
            <a-k>const</a-k> <a-v>after</a-v> <a-o>=</a-o> <a-n>2</a-n><a-p>;</a-p></code></pre>
         "#}
         .trim_end(),
      );
   }

   #[test]
   fn marks_trailing_blank_lines_with_syntax_highlighting() {
      let html = render_html("```rust:2\nfn main() {}\n\n```\n");

      assert!(html.ends_with("\n<mark></mark></code></pre>"), "{html}");
   }

   #[test]
   fn escapes_html_in_empty_fenced_code_blocks() {
      let html = render_html("```\n<?\n```\n");

      assert_eq!(html, "<pre lang=\"\"><code class=\"\">&lt;?\n</code></pre>");
   }

   #[test]
   fn escapes_html_in_unsupported_fenced_code_blocks() {
      let html = render_html("```wat\n<?\n```\n");

      assert_eq!(
         html,
         "<pre lang=\"wat\"><code class=\"wat\">&lt;?\n</code></pre>"
      );
   }

   #[test]
   fn escapes_ampersands_in_markdown_text() {
      assert_eq!(
         render_html("Links &c. and R&D"),
         "<p>Links &amp;c. and R&amp;D</p>\n"
      );
   }

   #[test]
   fn leaves_smart_punctuation_for_the_rewrite() {
      assert_eq!(render_html("\"hello\" -- ..."), "<p>\"hello\" -- ...</p>\n");
   }

   #[test]
   fn preserves_html_markup_produced_by_rewrite_while_escaping_text() {
      let (_, rendered) = render("R&D — ok", Some(&mut Highlighter::new()), |text| {
         Ok(text.replace('—', "<dash-wrap>&thinsp;&mdash;&thinsp;</dash-wrap>"))
      })
      .unwrap();

      assert_eq!(
         rendered.html(),
         "<p>R&amp;D <dash-wrap>&thinsp;&mdash;&thinsp;</dash-wrap> ok</p>\n"
      );
   }

   #[test]
   fn rejects_malformed_line_selectors() {
      for selector in ["abc", "0", "3-1", "1,"] {
         let src = format!("```rust:{selector}\nfn main() {{}}\n```\n");
         let result = render(&src, Some(&mut Highlighter::new()), |text| {
            Ok(text.to_string())
         });

         assert!(
            result.is_err(),
            "expected selector `{selector}` to be rejected"
         );
      }
   }

   #[test]
   fn preserves_highlighter_html_for_supported_code_blocks() {
      let html = render_html("```rust\nfn main() {}\n```\n");

      assert_eq!(
         html,
         "<pre lang=\"rust\"><code class=\"rust\"><a-k>fn</a-k> <a-f>main</a-f><a-p>()</a-p> <a-p>{}</a-p></code></pre>"
      );
   }

   #[test]
   fn renders_standalone_image_with_url_as_figure() {
      let expected = concat!(
         "<figure>\n",
         "  <img src=\"https://example.com/image.jpeg\" />\n",
         "</figure>"
      );

      for src in [
         "![](https://example.com/image.jpeg)\n",
         "![][image]\n\n[image]: https://example.com/image.jpeg\n",
      ] {
         assert_eq!(render_html(src), expected, "source: {src}");
      }
   }

   #[test]
   fn renders_standalone_image_with_title_as_figure() {
      let expected = concat!(
         "<figure>\n",
         "  <img src=\"https://example.com/image.jpeg\" title=\"title text\" />\n",
         "</figure>"
      );

      for src in [
         "![](https://example.com/image.jpeg \"title text\")\n",
         "![][image]\n\n[image]: https://example.com/image.jpeg \"title text\"\n",
      ] {
         assert_eq!(render_html(src), expected, "source: {src}");
      }
   }

   #[test]
   fn renders_standalone_image_with_alt_as_figure() {
      let expected = concat!(
         "<figure>\n",
         "  <img src=\"https://example.com/image.jpeg\" />\n",
         "  <figcaption>alt text</figcaption>\n",
         "</figure>"
      );

      for src in [
         "![alt text](https://example.com/image.jpeg)\n",
         "![alt text][image]\n\n[image]: https://example.com/image.jpeg\n",
      ] {
         assert_eq!(render_html(src), expected, "source: {src}");
      }
   }

   #[test]
   fn renders_standalone_image_with_title_and_alt_as_figure() {
      let expected = concat!(
         "<figure>\n",
         "  <img src=\"https://example.com/image.jpeg\" title=\"title text\" />\n",
         "  <figcaption>alt text</figcaption>\n",
         "</figure>"
      );

      for src in [
         "![alt text](https://example.com/image.jpeg \"title text\")\n",
         "![alt text][image]\n\n[image]: https://example.com/image.jpeg \"title text\"\n",
      ] {
         assert_eq!(render_html(src), expected, "source: {src}");
      }
   }

   #[test]
   fn renders_markdown_in_figure_alt_text() {
      assert_eq!(
         render_html(
            "![*emphatic* alt text](https://example.com/image.jpeg \"title text\")\n"
         ),
         concat!(
            "<figure>\n",
            "  <img src=\"https://example.com/image.jpeg\" title=\"title text\" />\n",
            "  <figcaption><em>emphatic</em> alt text</figcaption>\n",
            "</figure>"
         )
      );
   }
}
