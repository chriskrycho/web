//! Rewrite the text of the document using a supplied templating language, if
//! any (notably: applying this *only* to text nodes!).
//!
//! - Apply syntax highlighting.
//! - Emit footnotes.

use std::error;
use std::fmt::Write;
use std::num::{NonZeroUsize, ParseIntError};
use std::ops::RangeInclusive;

use arborium::Highlighter;
use log::{debug, error};
use pulldown_cmark::{CodeBlockKind, CowStr, Tag, TagEnd};
use thiserror::Error;
use unindent::unindent;

use super::FootnoteDefinitions;
use super::first_pass;

/// The second pass through the events is responsible for three tasks:
///
/// 1. Applying syntax highlighting.
/// 2. Properly emitting footnotes.
/// 3. Performing any template-language-type rewriting of text nodes.
struct State<'e, 's> {
   footnote_definitions: FootnoteDefinitions<'e>,
   highlighter: Option<&'s mut Highlighter>,
   code_block: Option<CodeBlock<'e>>,
   image: Option<Image<'e>>,
   figure_image: bool,
   events: Vec<pulldown_cmark::Event<'e>>,
   /// Definitions for which a corresponding reference has been found in the document.
   emitted_definitions: Vec<EmittedDefinition<'e>>,
}

struct EmittedDefinition<'e> {
   /// The name of the reference, like `foo` in `[^foo]`.
   ///
   /// Currently only used to keep track of whether I have seen the definition before, but
   /// it may also be useful for disambiguating references across documents if I find I
   /// need to do that at some point.
   ref_name: CowStr<'e>,

   events: Vec<pulldown_cmark::Event<'e>>,
   /// Can be combined with a backref index to produce a [`Backref`].
   ///
   /// This currently duplicates the item's position in the vector of `EmittedDefinition`s
   /// used to produce, but putting it here avoids relying implicitly on that
   /// implementation detail!
   footnote_index: usize,
   /// The number of back-references for a given footnote definition.
   backref_index_count: u8,
}

#[derive(Error, Debug)]
pub enum Error {
   #[error("cannot finish a code block we never started")]
   FinishedNonStartedCodeBlock,

   #[error(
      "all footnote references are handled in the first pass but {0} is provided to the second pass"
   )]
   UnhandledFootnoteReference(String),

   #[error("syntax highlighting failure")]
   SyntaxHighlighting {
      #[from]
      source: arborium::Error,
   },

   #[error("invalid value \"{value}\" in code block line selector: \"{selector}\"")]
   ParsingLineSelector {
      value: String,
      selector: String,
      source: ParseIntError,
   },

   #[error("Invalid range in selector \"{selector}\"")]
   InvalidRange { selector: String },

   #[error("bad LaTeX input")]
   BadLatex {
      #[from]
      source: latex2mathml::LatexError,
   },

   #[error("Could not postprocess text")]
   Postprocess {
      source: Box<dyn error::Error + Send + Sync>,
   },
}

impl Error {
   fn parsing_line_selector(
      value: impl Into<String>,
      selector: impl Into<String>,
      source: ParseIntError,
   ) -> Error {
      Error::ParsingLineSelector {
         value: value.into(),
         selector: selector.into(),
         source,
      }
   }
}

pub(super) fn second_pass<'e>(
   footnote_definitions: FootnoteDefinitions<'e>,
   highlighter: Option<&mut Highlighter>,
   events: Vec<first_pass::Event<'e>>,
   rewrite: impl Fn(&str) -> Result<String, Box<dyn error::Error + Send + Sync>>,
) -> Result<impl Iterator<Item = pulldown_cmark::Event<'e>>, Error> {
   let mut state = State {
      footnote_definitions,
      highlighter,
      code_block: None,
      image: None,
      figure_image: false,
      events: vec![],
      emitted_definitions: vec![],
   };

   let mut events = events.into_iter();
   while let Some(event) = events.next() {
      match event {
         event @ first_pass::Event::Basic(pulldown_cmark::Event::Start(
            pulldown_cmark::Tag::Paragraph,
         )) => {
            let mut paragraph = Vec::new();
            let mut end_paragraph = None;
            for inner in events.by_ref() {
               match inner {
                  end @ first_pass::Event::Basic(pulldown_cmark::Event::End(
                     pulldown_cmark::TagEnd::Paragraph,
                  )) => {
                     end_paragraph = Some(end);
                     break;
                  }
                  inner => paragraph.push(inner),
               }
            }

            if is_standalone_image(&paragraph) {
               state.figure_image = true;
               for inner in paragraph {
                  handle_event(&mut state, inner, &rewrite)?;
               }
               state.figure_image = false;
            } else {
               handle_event(&mut state, event, &rewrite)?;
               for inner in paragraph {
                  handle_event(&mut state, inner, &rewrite)?;
               }
               if let Some(end) = end_paragraph {
                  handle_event(&mut state, end, &rewrite)?;
               }
            }
         }
         other => handle_event(&mut state, other, &rewrite)?,
      }
   }

   Ok(state.into_iter())
}

fn handle_event<'e>(
   state: &mut State<'e, '_>,
   event: first_pass::Event<'e>,
   rewrite: &impl Fn(&str) -> Result<String, Box<dyn error::Error + Send + Sync>>,
) -> Result<(), Error> {
   // If I ever extract/generalize this, I will want to use some kind of log level
   // handling instead of just always emitting the error.
   if let HandledEvent::Weirdly(warning) = state.handle(event, rewrite)? {
      error!("{warning}");
   }
   Ok(())
}

fn emit_rewritten<'e>(state: &mut State<'e, '_>, rewritten: &str) {
   use pulldown_cmark::Event::{Html, Text};

   if rewritten.is_empty() {
      state.emit(Text(String::new().into()));
      return;
   }

   let mut rest = rewritten;
   while let Some((start, len)) = next_markup(rest) {
      if start > 0 {
         state.emit(Text(rest[..start].to_owned().into()));
      }
      state.emit(Html(rest[start..start + len].to_owned().into()));
      rest = &rest[start + len..];
   }

   if !rest.is_empty() {
      state.emit(Text(rest.to_owned().into()));
   }
}

fn next_markup(input: &str) -> Option<(usize, usize)> {
   let bytes = input.as_bytes();
   for (index, &byte) in bytes.iter().enumerate() {
      let len = match byte {
         b'&' => entity_reference_len(&input[index..]),
         b'<' => tag_len(&input[index..]),
         _ => None,
      };
      if let Some(len) = len {
         return Some((index, len));
      }
   }
   None
}

fn entity_reference_len(input: &str) -> Option<usize> {
   let semicolon = input.find(';')?;
   let body = &input[1..semicolon];
   if body.is_empty() {
      return None;
   }

   let valid =
      if let Some(hex) = body.strip_prefix("#x").or_else(|| body.strip_prefix("#X")) {
         !hex.is_empty() && hex.len() <= 6 && hex.bytes().all(|b| b.is_ascii_hexdigit())
      } else if let Some(decimal) = body.strip_prefix('#') {
         !decimal.is_empty()
            && decimal.len() <= 7
            && decimal.bytes().all(|b| b.is_ascii_digit())
      } else {
         body.len() <= 32
            && body.as_bytes()[0].is_ascii_alphabetic()
            && body.bytes().all(|b| b.is_ascii_alphanumeric())
      };

   valid.then_some(semicolon + 1)
}

fn tag_len(input: &str) -> Option<usize> {
   let bytes = input.as_bytes();
   let mut index = 1;
   if bytes.get(index) == Some(&b'/') {
      index += 1;
   }
   if !bytes.get(index).is_some_and(|b| b.is_ascii_alphabetic()) {
      return None;
   }
   index += 1;
   while bytes
      .get(index)
      .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'-')
   {
      index += 1;
   }
   if !bytes
      .get(index)
      .is_some_and(|b| matches!(b, b'>' | b' ' | b'/' | b'\t'))
   {
      return None;
   }
   let end = input[index..].find('>')?;
   let body = &input[index..index + end];
   if body.contains('<') || body.contains('\n') {
      return None;
   }
   Some(index + end + 1)
}

fn is_standalone_image(events: &[first_pass::Event<'_>]) -> bool {
   let Some(first_pass::Event::Basic(pulldown_cmark::Event::Start(
      pulldown_cmark::Tag::Image { .. },
   ))) = events.first()
   else {
      return false;
   };

   let mut depth = 0;
   for (index, event) in events.iter().enumerate() {
      match event {
         first_pass::Event::Basic(pulldown_cmark::Event::Start(
            pulldown_cmark::Tag::Image { .. },
         )) => depth += 1,
         first_pass::Event::Basic(pulldown_cmark::Event::End(
            pulldown_cmark::TagEnd::Image,
         )) => {
            depth -= 1;
            if depth == 0 {
               return index + 1 == events.len();
            }
         }
         _ => {}
      }
   }
   false
}

enum HandledEvent {
   Normally,
   Weirdly(String),
}

impl<'e> State<'e, '_> {
   fn emit(&mut self, event: pulldown_cmark::Event<'e>) {
      match self.image.as_mut() {
         Some(image) => image.alt.push(event),
         None => self.events.push(event),
      }
   }

   fn handle(
      &mut self,
      event: first_pass::Event<'e>,
      rewrite: &impl Fn(&str) -> Result<String, Box<dyn error::Error + Send + Sync>>,
   ) -> Result<HandledEvent, Error> {
      use pulldown_cmark::Event::*;

      match event {
         first_pass::Event::Basic(basic) => match basic {
            Text(text) => {
               // We do *not* want to rewrite text in code blocks!
               match self.code_block.as_mut() {
                  Some(code_block) => {
                     code_block.source.push_str(&text);
                  }
                  None => {
                     let rewritten = rewrite(text.as_ref())
                        .map_err(|source| Error::Postprocess { source })?;
                     emit_rewritten(self, &rewritten);
                  }
               };
               Ok(HandledEvent::Normally)
            }

            Start(Tag::CodeBlock(kind)) => {
               self.code_block = CodeBlock::start(kind)?;
               Ok(HandledEvent::Normally)
            }

            End(TagEnd::CodeBlock) => match self.code_block.take() {
               Some(code_block) => {
                  self
                     .events
                     .append(&mut code_block.end(self.highlighter.as_deref_mut())?);
                  Ok(HandledEvent::Normally)
               }
               None => Err(Error::FinishedNonStartedCodeBlock),
            },

            Start(Tag::Image {
               link_type,
               dest_url,
               title,
               id,
            }) => {
               if self.figure_image {
                  self.image = Some(Image::start(dest_url, title));
               } else {
                  self.emit(Start(Tag::Image {
                     link_type,
                     dest_url,
                     title,
                     id,
                  }));
               }
               Ok(HandledEvent::Normally)
            }

            End(TagEnd::Image) => match self.image.take() {
               Some(image) => {
                  self.events.extend(image.end());
                  Ok(HandledEvent::Normally)
               }
               None => {
                  self.emit(End(TagEnd::Image));
                  Ok(HandledEvent::Normally)
               }
            },

            DisplayMath(content) => {
               let math = latex2mathml::latex_to_mathml(
                  content.as_ref(),
                  latex2mathml::DisplayStyle::Block,
               )?;
               self.emit(Html(math.into()));
               Ok(HandledEvent::Normally)
            }

            InlineMath(content) => {
               let math = latex2mathml::latex_to_mathml(
                  content.as_ref(),
                  latex2mathml::DisplayStyle::Inline,
               )?;
               self.emit(Html(math.into()));
               Ok(HandledEvent::Normally)
            }

            // If we find a footnote reference here, something has gone wrong: we should
            // have handled them all during `first_pass`.
            FootnoteReference(name) => {
               Err(Error::UnhandledFootnoteReference(name.to_string()))
            }

            // Everything else can just be emitted exactly as is.
            other => {
               self.emit(other.clone());
               Ok(HandledEvent::Normally)
            }
         },

         // When I find footnote *references*, push the corresponding *definitions* into
         // the set of `emitted_definitions` so they will be rendered at the end of the
         // document. This approach guarantees two things:
         //
         // 1. I will always emit definitions in the order corresponding to the order the
         //    corresponding *reference* appears in the document.
         // 2. I will not emit definitions for which a reference never appears. (I do
         //    produce an error in that case, though, to be handled elsewhere!)
         first_pass::Event::FootnoteReference(name) => {
            match self.footnote_definitions.get(&name) {
               Some(definition) => {
                  // Only emit footnote definitions once. This means I need to track both
                  // whether I have emitted a given definition *and* how many times I have
                  // done so, so that I can target the correct footnote when generating a
                  // link and generate the correct `id` for the backref.
                  //
                  // Check whether I have previously emitted a definition, by finding it
                  // in the set of emitted definitions. A simple linear search *should* be
                  // fine here, as the number of emitted definitions should be pretty low
                  // in a large document.
                  //
                  // If I have previously emitted it, I will update its internal state;
                  // otherwise, I will emit it!

                  let previously_emitted = self
                     .emitted_definitions
                     .iter_mut() // so I can mutate `emitted_def` directly!
                     .find(|emitted| emitted.ref_name == name);

                  let (footnote_index, backref_index) = match previously_emitted {
                     Some(emitted_def) => {
                        emitted_def.backref_index_count += 1;
                        (emitted_def.footnote_index, emitted_def.backref_index_count)
                     }
                     None => {
                        let footnote_index = self.emitted_definitions.len() + 1;
                        let backref_index_count = 1;
                        self.emitted_definitions.push(EmittedDefinition {
                           ref_name: name.clone(),
                           events: definition.clone(),
                           footnote_index,
                           backref_index_count,
                        });
                        (footnote_index, backref_index_count)
                     }
                  };

                  let link = format!(
                     r##"<sup><a href="#{name}" id="{backref}">{footnote_index}</a></sup>"##,
                     name = footnote_ref_name(footnote_index),
                     backref = footnote_backref_name(Backref {
                        index: backref_index,
                        for_footnote_index: footnote_index,
                     }),
                  );

                  self.emit(Html(link.into()));
                  Ok(HandledEvent::Normally)
               }
               None => {
                  let event = Text(format!("[^{name}]").into());
                  self.emit(event);
                  Ok(HandledEvent::Weirdly(format!(
                     "Missing definition for footnote labeled '{name}'"
                  )))
               }
            }
         }
      }
   }
}

#[inline]
fn footnote_ref_name(index: usize) -> String {
   format!("fn{index}")
}

#[inline]
fn footnote_backref_name(backref: Backref) -> String {
   let mut name = format!("fnref{}", backref.for_footnote_index);

   if backref.index != 0 {
      // I cannot see a way this would fail: the minimum length of a normal `String`
      // allocation should *always* be sufficient for this. Allocation failure would be
      // the only potential issue, and if *that* happens, it should happen when allocating
      // the string in the first place. There should never be reallocation at this site,
      // because the normal minimum string allocation should be plenty long.
      write!(name, "{}", backref.index)
         .expect("Writing to a `String` (for a footnote name) should always succeed");
   }

   name
}

/// A simple bit of structure for backrefs to use with [`footnote_backref_name`].
struct Backref {
   index: u8,
   for_footnote_index: usize,
}

impl<'e> IntoIterator for State<'e, '_> {
   type Item = pulldown_cmark::Event<'e>;
   type IntoIter = std::vec::IntoIter<pulldown_cmark::Event<'e>>;

   fn into_iter(self) -> Self::IntoIter {
      use pulldown_cmark::Event::*;

      let mut events = self.events;

      if !self.emitted_definitions.is_empty() {
         events.push(Html(r#"<hr class="major"/>"#.into()));
         events.push(Html(
            unindent(
               r#"
               <section class="footnotes">
                  <h2><a name="notes"></a>Notes</h2>
                  <ol class="footnotes-list">
            "#,
            )
            .into(),
         ));

         for (index, mut emitted) in self.emitted_definitions.into_iter().enumerate() {
            // Offset by 1 because I make sure the reference numbers and link numbers
            // match for the sake of URLs matching footnotes!
            events.push(Html(format!(r#"<li id="fn{}">"#, index + 1).into()));

            let backrefs = Html(
               // Back-refs start at 1, and I want to emit a backref for the total count.
               (1..=emitted.backref_index_count)
                  .map(|backref_index| {
                     format!(
                        r##"<a href="#{target}" class="fn-backref">↩{suffix}</a>"##,
                        target = footnote_backref_name(Backref {
                           index: backref_index,
                           for_footnote_index: emitted.footnote_index,
                        }),
                        suffix = if backref_index == 1 {
                           String::new()
                        } else {
                           format!("<sup>({})</sup>", backref_index)
                        }
                     )
                  })
                  .collect::<Vec<_>>()
                  .join(" ")
                  .into(),
            );

            // Handle the case where a footnote backref would end up rendered wiredly by
            // not being included in a paragraph.
            match emitted.events.pop() {
               // If the last event is `</p>`, push the backrefs *before* it.
               Some(end @ End(TagEnd::Paragraph)) => {
                  events.append(&mut emitted.events);
                  events.push(backrefs);
                  events.push(end);
               }

               // Otherwise, push them *after* the last item.
               Some(other) => {
                  events.append(&mut emitted.events);
                  events.push(other);
                  events.push(backrefs);
               }

               // If there was no last event emitted, there were also no earlier events
               // emitted, so just push in the backrefs. (Seems weird.)
               None => {
                  events.push(backrefs);
               }
            }

            events.push(End(TagEnd::Item));
         }

         events.push(Html("</ol></section>".into()));
      }

      events.into_iter()
   }
}

struct Image<'e> {
   dest_url: CowStr<'e>,
   /// E.g. `![](http://example.com "this is the title")`
   title: CowStr<'e>,
   /// Events that make up the alt tag content, `![alt tag content]()`.
   alt: Vec<pulldown_cmark::Event<'e>>,
}

impl<'e> Image<'e> {
   fn start(dest_url: CowStr<'e>, title: CowStr<'e>) -> Self {
      Image {
         dest_url,
         title,
         alt: Vec::new(),
      }
   }

   fn end(self) -> Vec<pulldown_cmark::Event<'e>> {
      use pulldown_cmark::Event::*;

      let mut events = Vec::new();

      let mut open = String::from("<figure>\n  <img src=\"");
      pulldown_cmark_escape::escape_href(&mut open, &self.dest_url)
         .expect("writing to a string should succeed");
      open.push('"');

      if !self.title.is_empty() {
         open.push_str(" title=\"");
         pulldown_cmark_escape::escape_html(&mut open, &self.title)
            .expect("writing to a string should succeed");
         open.push('"');
      }
      open.push_str(" />");
      events.push(Html(open.into()));

      if !self.alt.is_empty() {
         events.push(Html("\n  <figcaption>".into()));
         events.extend(self.alt);
         events.push(Html("</figcaption>".into()));
      }

      events.push(Html("\n</figure>".into()));
      events
   }
}

struct CodeBlock<'e> {
   info: FenceInfo<'e>,
   source: String,
   events: Vec<pulldown_cmark::Event<'e>>,
}

impl<'e> CodeBlock<'e> {
   /// Start highlighting a code block.
   fn start(kind: CodeBlockKind<'e>) -> Result<Option<Self>, Error> {
      match kind {
         CodeBlockKind::Fenced(src) => {
            let info = FenceInfo::try_from(src)?;
            let lang = match info.name.as_ref() {
               "sh" => "bash",
               _ => info.name.as_ref(),
            };
            let leading_html = pulldown_cmark::Event::Html(
               format!(r#"<pre lang="{lang}"><code class="{lang}">"#).into(),
            );
            Ok(Some(CodeBlock {
               info,
               source: String::new(),
               events: vec![leading_html],
            }))
         }
         // `arborium` does not support parsing from the text, and I always specify the
         // type on the “fence” anyway so in this case I *expect* no parsing to happen.
         CodeBlockKind::Indented => Ok(None),
      }
   }

   fn end(
      mut self,
      highlighter: Option<&mut Highlighter>,
   ) -> Result<Vec<pulldown_cmark::Event<'e>>, Error> {
      use pulldown_cmark::Event::*;

      enum Output {
         Highlighted(String),
         Plain(String),
      }

      // Extracted here rather than inline so I can move `self.source` in the next bits.
      let line_count = self.source.lines().count();

      let output = match highlighter {
         Some(highlighter) => {
            match highlighter.highlight(&self.info.name, &self.source) {
               Ok(html) => Output::Highlighted(html),
               Err(arborium::Error::UnsupportedLanguage { .. }) => {
                  debug!(
                     "could not highlight code block tagged as \"{}\"",
                     self.info.name
                  );
                  Output::Plain(self.source)
               }
               Err(highlight_err) => return Err(highlight_err.into()),
            }
         }

         None => Output::Plain(self.source),
      };

      match output {
         Output::Highlighted(html) => self.events.push(Html(
            mark_highlighted_lines(html, &self.info.marked, line_count).into(),
         )),
         Output::Plain(text) => self
            .events
            .extend(mark_plain_lines(text, &self.info.marked)),
      }
      self.events.push(Html("</code></pre>".into()));
      Ok(self.events)
   }
}

struct FenceInfo<'e> {
   name: CowStr<'e>,
   marked: Vec<Marked>,
}

impl<'e> FenceInfo<'e> {
   fn new(name: CowStr<'e>, marked: Vec<Marked>) -> FenceInfo<'e> {
      FenceInfo { name, marked }
   }
}

impl<'e> TryFrom<CowStr<'e>> for FenceInfo<'e> {
   type Error = Error;

   /// Split a marker like `rust:1-3,4,7-12` into `rust` and individual lines or ranges.
   fn try_from(src: CowStr<'e>) -> Result<Self, Error> {
      let parsed = src
         .as_ref()
         .split_once(':')
         .map(|(language, mark_source)| {
            Marked::parse(mark_source).map(|lines| (language.len(), lines))
         })
         .transpose()?;

      match (src, parsed) {
         (CowStr::Borrowed(info), Some((language_end, lines))) => Ok(FenceInfo::new(
            CowStr::Borrowed(&info[..language_end]),
            lines,
         )),
         (CowStr::Borrowed(info), None) => {
            Ok(FenceInfo::new(CowStr::Borrowed(info), Vec::new()))
         }
         (CowStr::Inlined(info), Some((language_end, lines))) => {
            let language = &info.as_ref()[..language_end];
            let language = CowStr::Inlined(language.try_into().unwrap());
            Ok(FenceInfo::new(language, lines))
         }
         (CowStr::Inlined(info), None) => {
            Ok(FenceInfo::new(CowStr::Inlined(info), Vec::new()))
         }
         (info, Some((language_end, lines))) => {
            let language = CowStr::from(info.as_ref()[..language_end].to_owned());
            Ok(FenceInfo::new(language, lines))
         }
         (info, None) => Ok(FenceInfo::new(info, Vec::new())),
      }
   }
}

enum Marked {
   Line(usize),
   Range(RangeInclusive<usize>),
}

impl Marked {
   fn contains(&self, line: usize) -> bool {
      match self {
         Marked::Line(l) => *l == line,
         Marked::Range(range) => range.contains(&line),
      }
   }

   fn parse(src: &str) -> Result<Vec<Marked>, Error> {
      src.split(',')
         .map(|part| match part.split_once('-') {
            Some((start, end)) => {
               let start = start
                  .parse::<NonZeroUsize>()
                  .map_err(|err| Error::parsing_line_selector(start, src, err))?
                  .get();
               let end = end
                  .parse::<NonZeroUsize>()
                  .map_err(|err| Error::parsing_line_selector(end, src, err))?
                  .get();

               if start > end {
                  return Err(Error::InvalidRange {
                     selector: src.to_owned(),
                  });
               }

               Ok(Marked::Range(start..=end))
            }
            None => {
               let line = part
                  .parse::<NonZeroUsize>()
                  .map_err(|err| Error::parsing_line_selector(part, src, err))?
                  .get();
               Ok(Marked::Line(line))
            }
         })
         .collect()
   }
}

fn is_selected(line: usize, selected: &[Marked]) -> bool {
   selected.iter().any(|s| s.contains(line))
}

fn mark_plain_lines<'e>(
   source: String,
   selected: &[Marked],
) -> Vec<pulldown_cmark::Event<'e>> {
   use pulldown_cmark::Event::*;

   if selected.is_empty() {
      return vec![Text(source.into())];
   }

   let mut events = Vec::new();
   for (index, line) in source.split_inclusive('\n').enumerate() {
      let selected = is_selected(index + 1, selected);
      let (content, newline) = match line.strip_suffix('\n') {
         Some(content) => (content, true),
         None => (line, false),
      };
      if selected {
         events.push(Html("<mark>".into()));
      }
      if !content.is_empty() {
         events.push(Text(content.to_owned().into()));
      }
      if selected {
         events.push(Html("</mark>".into()));
      }
      if newline {
         events.push(Text("\n".into()));
      }
   }
   events
}

fn mark_highlighted_lines(
   html: String,
   selected: &[Marked],
   line_count: usize,
) -> String {
   if selected.is_empty() {
      return html;
   }

   let mut output = String::new();
   let mut open_tags: Vec<&str> = Vec::new();
   let mut line = 1;
   let mut marked = line <= line_count && is_selected(line, selected);
   if marked {
      output.push_str("<mark>");
   }

   for chunk in html.split_inclusive('\n') {
      let (content, has_newline) = match chunk.strip_suffix('\n') {
         Some(content) => (content, true),
         None => (chunk, false),
      };
      append_highlighted_line(&mut output, content, &mut open_tags);

      if has_newline {
         advance_highlighted_line(
            &mut output,
            &open_tags,
            &mut line,
            &mut marked,
            selected,
            line_count,
         );
      }
   }

   let last_selected_line = selected
      .iter()
      .filter_map(|selector| match selector {
         Marked::Line(line) if *line <= line_count => Some(*line),
         Marked::Range(range) if *range.start() <= line_count => {
            Some((*range.end()).min(line_count))
         }
         _ => None,
      })
      .max();
   if let Some(last_selected_line) = last_selected_line {
      while line < last_selected_line {
         advance_highlighted_line(
            &mut output,
            &open_tags,
            &mut line,
            &mut marked,
            selected,
            line_count,
         );
      }
   }

   if marked {
      close_tags(&mut output, &open_tags);
      output.push_str("</mark>");
   }
   output
}

fn append_highlighted_line<'a>(
   output: &mut String,
   line: &'a str,
   open_tags: &mut Vec<&'a str>,
) {
   for chunk in line.split_inclusive('>') {
      let Some((text, tag)) = chunk.rsplit_once('<') else {
         output.push_str(chunk);
         continue;
      };

      if !tag.ends_with('>') {
         output.push_str(chunk);
         continue;
      }

      output.push_str(text);
      output.push('<');
      output.push_str(tag);
      track_tag(tag, open_tags);
   }
}

fn advance_highlighted_line(
   output: &mut String,
   open_tags: &[&str],
   line: &mut usize,
   marked: &mut bool,
   selected: &[Marked],
   line_count: usize,
) {
   close_tags(output, open_tags);
   if *marked {
      output.push_str("</mark>");
   }
   output.push('\n');
   *line += 1;
   *marked = *line <= line_count && is_selected(*line, selected);
   if *marked {
      output.push_str("<mark>");
   }
   for tag in open_tags {
      output.push('<');
      output.push_str(tag);
   }
}

fn close_tags(output: &mut String, open_tags: &[&str]) {
   for tag in open_tags.iter().rev() {
      if let Some(name) = tag_name(tag) {
         output.push_str("</");
         output.push_str(name);
         output.push('>');
      }
   }
}

fn tag_name(tag: &str) -> Option<&str> {
   let body = tag.strip_suffix('>')?;
   body
      .strip_prefix('/')
      .unwrap_or(body)
      .split_ascii_whitespace()
      .next()
}

fn track_tag<'a>(tag: &'a str, open_tags: &mut Vec<&'a str>) {
   let Some(body) = tag.strip_suffix('>') else {
      return;
   };
   if let Some(name) = body.strip_prefix('/') {
      if let Some(index) = open_tags
         .iter()
         .rposition(|open| tag_name(open) == Some(name))
      {
         open_tags.truncate(index);
      }
      return;
   }
   if body.starts_with('!') || body.starts_with('?') || body.ends_with('/') {
      return;
   }
   if body.split_ascii_whitespace().next().is_some() {
      open_tags.push(tag);
   }
}
