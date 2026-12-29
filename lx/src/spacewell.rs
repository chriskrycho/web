//! Add wrapping and spaces around various entities to get pleasant
//! typographical effects, including hanging punctuation, thin spaces after
//! initials, spans and thin spaces around en dashes joining numbers, and hair
//! spaces around em dashes.
//!
//! Uses Unicode entities like `\u{<entity number>}` rather than HTML entities
//! so that it works correctly in all Unicode-aware rendering contexts and is
//! not dependent on whether HTML5 entities are parsed correctly. (You would
//! think this wouldn’t matter in the Year of Our Lord 2026, but real-world
//! evidence indicates that alas, it does.)

use std::borrow::Cow;
use std::fmt::{self, Write};
use std::sync::LazyLock;

use regex::Regex;

mod quotes;
#[cfg(test)]
mod tests;

pub fn spacewell(content: &str) -> Result<Cow<'_, str>, fmt::Error> {
   let mut pipeline = Pipeline::new(content);
   pipeline.apply(em_dashes)?;
   pipeline.apply(en_dashes)?;
   pipeline.apply(initials)?;
   // Ordering between these two is important because the pipeline is just emitting
   // regular text. If we smarten quotes *after* wrapping parens and brackets, the output
   // from the latter, `<open type="lparen">(</open>`, would have quotes in it that would
   // be interpreted as in need of ‘smartening’. The alternatives that don’t require
   // thinking about ordering would be to do some kind of integrated streaming process
   // handling all of these at once, with a *lot* more bookkeeping, or to deal with the
   // emitted HTML *as HTML*, which would have a fair bit of overhead.
   pipeline.apply(quotes::smarten)?;
   pipeline.apply(parens_and_brackets)?;
   Ok(pipeline.into())
}

pub(super) struct Pipeline<'a> {
   current: Cow<'a, str>,
   destination: Option<String>,
   capacity: usize,
   written: bool,
}

impl<'a> Pipeline<'a> {
   /// The maximum additional length we require given how we replace the string
   /// bytes along the way. We will *slightly* overallocate in most cases, but
   /// never by all that much, and we will almost never (maybe *actually* never)
   /// have to reallocate dynamically because the buffer is guaranteed to be
   /// long enough in nearly every case (see [`ESTIMATED_QUOTE_RATIO`] for why).
   ///
   /// Using `31` bytes here accounts for:
   ///
   /// - Replacing a single-byte straight quote with a three-byte Unicode curly
   ///   quote.
   /// - Adding the wrapping tag for close tags (because “close” is longer than
   ///   “open”, and `rbracket` is longer than the quote types): `<close
   ///   type="rbracket">]</close>`.
   ///
   /// _N.b._: this is *extra* bytes; the total byte count for a wrapped close
   /// bracket is 32, but we have one byte already.
   ///
   /// (The other kinds of expansion we do here, e.g. for dashes, are always
   /// smaller, and there are fewer of them to boot.)
   ///
   /// Derived by looking at the actual ratios in the v5.chriskrycho.com corpus,
   /// using `scripts/smarten-expansion-ratio.rs`. The highest observed ratio
   /// there was 0.025, the mean was 0.006, and the median was 0.005, so it
   /// entirely is safe to assume that 0.03 is a very firm upper bound. Then:
   ///
   /// ```
   /// ESTIMATED_EXPANSION_RATIO = 0.03 * 31 = 0.93;
   /// ```
   ///
   /// This does mean that in the *very* unusual case where quotes etc. are just
   /// *everywhere*, the resulting string will be almost double the size of the
   /// original. This is surprising, but indicative of the weirdness of the
   /// string in question. The median case is `0.006` additional bytes over the
   /// baseline, which would have an expansion factor of just `0.186`. Given
   /// Since the goal here is to minimize overallocation, pick twice the median
   /// (assuming a roughly normal distribution, this should cover the *vast*
   /// majority of cases), so:
   ///
   /// - 0.005736823 × 2 = 0.011473646
   /// - round to `0.0115`
   /// - multiply by `31` bytes
   /// - → `0.3565`
   ///
   /// In the *extremely* rare cases where this ends up being wrong, this can do
   /// a single string reallocation.
   const ESTIMATED_EXPANSION_RATIO: f64 = 0.3565;

   fn new(content: &'a str) -> Self {
      let estimated_extra =
         (content.len() as f64 * Self::ESTIMATED_EXPANSION_RATIO).ceil() as usize;

      Pipeline {
         current: Cow::Borrowed(content),
         destination: None,
         capacity: content.len() + estimated_extra,
         written: false,
      }
   }

   fn apply(
      &mut self,
      transform: impl FnOnce(&str, &mut dyn Write) -> fmt::Result,
   ) -> fmt::Result {
      // This is slightly funky: it temporarily moves the `source` out of `self` so
      // `self` can be used mutably throughout. The `Cow::Borrowed("")` is just a cheap
      // placeholder (as cheap as it *can* be given the type) that gets dropped at the
      // point when the transform is done, one way or another (see below).
      let source = std::mem::replace(&mut self.current, Cow::Borrowed(""));

      // Clear the buffer at the start of each transformation, in case there was data
      // left from a previous `Pipeline::apply`.
      if let Some(destination) = &mut self.destination {
         destination.clear();
      }

      self.written = false;
      transform(source.as_ref(), self)?;

      // If the transform didn't do anything, great: we’re done here and can return
      // the original data, so move `source` back into `self.current` and return early.
      if !self.written {
         self.current = source;
         return Ok(());
      }

      // Otherwise, `transform` will have written to `destination` and we therefore need
      // a new `Cow::Owned` for future `Pipeline::apply` calls to use.
      self.current = Cow::Owned(
         self
            .destination
            .take()
            .expect("a write allocates the destination"),
      );

      // Then recycle the original `source` buffer: we produced a *new* `String` that is
      // now in `self.current` via `transform` and the assignment immediately above this
      // and so can use whatever buffer was in `source`.
      if let Cow::Owned(mut old) = source {
         old.clear();
         self.destination = Some(old);
      }
      Ok(())
   }

   fn dest_mut(&mut self) -> &mut String {
      if !self.written {
         self.written = true;
      }

      self
         .destination
         .get_or_insert_with(|| String::with_capacity(self.capacity))
   }
}

impl<'a> From<Pipeline<'a>> for Cow<'a, str> {
   fn from(value: Pipeline<'a>) -> Self {
      value.current
   }
}

impl Write for Pipeline<'_> {
   fn write_str(&mut self, text: &str) -> fmt::Result {
      self.dest_mut().push_str(text);
      Ok(())
   }

   fn write_char(&mut self, ch: char) -> fmt::Result {
      self.dest_mut().push(ch);
      Ok(())
   }

   fn write_fmt(&mut self, args: fmt::Arguments<'_>) -> fmt::Result {
      self.dest_mut().write_fmt(args)
   }
}

// Top-level because used in both `em_dashes` and `initials`.
const HAIR_SP: &str = "\u{200A}";

fn em_dashes(content: &str, output: &mut dyn Write) -> fmt::Result {
   static EM_DASH_RE: LazyLock<Regex> = LazyLock::new(|| {
      Regex::new(r"(—|&mdash;|&#8212;|&#x2014;)").expect("valid em dash pattern")
   });

   const EM_DASH_REPLACEMENT: &str = "\u{200A}—\u{200A}";

   let mut matches = EM_DASH_RE.find_iter(content);
   let Some(first) = matches.next() else {
      return Ok(());
   };

   output.write_str(&content[..first.start()])?;

   output.write_str(EM_DASH_REPLACEMENT)?;
   let mut last = first.end();
   for m in matches {
      output.write_str(&content[last..m.start()])?;
      output.write_str(EM_DASH_REPLACEMENT)?;
      last = m.end();
   }
   output.write_str(&content[last..])?;
   Ok(())
}

fn en_dashes(content: &str, output: &mut dyn Write) -> fmt::Result {
   static EN_DASH_RE: LazyLock<Regex> = LazyLock::new(|| {
      Regex::new(r"([\w.:\p{No}]+) ?(–|&ndash;|&8211;|&#x2013;|&x2013;) ?([\w.:\p{No}]+)")
         .expect("valid en dash pattern")
   });

   let mut captures = EN_DASH_RE.captures_iter(content);
   let Some(first) = captures.next() else {
      return Ok(());
   };

   let first_match = first.get(0).expect("capture 0 always exists");
   output.write_str(&content[..first_match.start()])?;
   write_en_dash(output, &first)?;
   let mut last = first_match.end();
   for caps in captures {
      let m = caps.get(0).expect("capture 0 always exists");
      output.write_str(&content[last..m.start()])?;
      write_en_dash(output, &caps)?;
      last = m.end();
   }
   output.write_str(&content[last..])?;
   Ok(())
}

fn write_en_dash(output: &mut dyn Write, captures: &regex::Captures<'_>) -> fmt::Result {
   output.write_str("<dash-wrap>")?;
   output.write_str(&captures[1])?;
   output.write_str("\u{2009}–\u{2009}")?;
   output.write_str(&captures[3])?;
   output.write_str("</dash-wrap>")?;
   Ok(())
}

fn initials(content: &str, output: &mut dyn Write) -> fmt::Result {
   let bytes = content.as_bytes();
   if count_initials(bytes) == 0 {
      return Ok(());
   }

   let mut last = 0;
   let mut index = 0;
   while index < bytes.len() {
      if is_initials(bytes, index) {
         output.write_str(&content[last..index + 2])?;
         output.write_str(HAIR_SP)?;
         index += 2;
         last = index;
      } else {
         index += 1;
      }
   }
   output.write_str(&content[last..])?;
   Ok(())
}

fn count_initials(bytes: &[u8]) -> usize {
   let mut count = 0;
   let mut index = 0;
   while index < bytes.len() {
      if is_initials(bytes, index) {
         count += 1;
         index += 2;
      } else {
         index += 1;
      }
   }
   count
}

fn is_initials(bytes: &[u8], index: usize) -> bool {
   index + 3 < bytes.len()
      && bytes[index].is_ascii_uppercase()
      && bytes[index + 1] == b'.'
      && bytes[index + 2].is_ascii_uppercase()
      && bytes[index + 3] == b'.'
}

fn parens_and_brackets(content: &str, output: &mut dyn Write) -> fmt::Result {
   let mut last = 0;
   let mut found = false;
   for (index, ch) in content.char_indices() {
      let (open, close) = match ch {
         '(' => ("<open type=\"lparen\">", "</open>"),
         ')' => ("<close type=\"rparen\">", "</close>"),
         '[' => ("<open type=\"lbracket\">", "</open>"),
         ']' => ("<close type=\"rbracket\">", "</close>"),
         _ => continue,
      };
      found = true;
      output.write_str(&content[last..index])?;
      output.write_str(open)?;
      output.write_char(ch)?;
      output.write_str(close)?;
      last = index + ch.len_utf8();
   }
   if found {
      output.write_str(&content[last..])?;
   }
   Ok(())
}
