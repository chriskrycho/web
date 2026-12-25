#[cfg(test)]
mod tests;

use std::fmt::{self, Write};

pub(super) fn smarten(content: &str, output: &mut dyn Write) -> fmt::Result {
   let mut output = QuoteOutput::new(content, output);
   let mut rest = content;
   let mut offset = 0;
   let mut prev: Option<char> = None;
   let mut last_non_apostrophe_single: Option<Option<usize>> = None;

   while !rest.is_empty() {
      let token = next_token_in(rest);
      let len = token.raw.len();
      let next = next_logical_char_in(&rest[len..]);
      let start = offset;
      let end = offset + len;
      rest = &rest[len..];
      offset = end;

      let Some(quote) = token.quote else {
         prev = Some(token.ch);
         continue;
      };

      let quote_char = match quote {
         Quote::StraightDouble => {
            if prev.is_some_and(|c| c.is_ascii_digit()) {
               output.replace(start..end, |output| output.write_char('″'))?;
               prev = Some('″');
               continue;
            }
            let tag = tag_for(prev, next);
            let quote_mark = match tag {
               Tag::Open => '“',
               Tag::Close => '”',
            };
            let mut buffer = [0; 4];
            output.replace(start..end, |output| {
               push(
                  output,
                  tag,
                  Type::Double,
                  quote_mark.encode_utf8(&mut buffer),
               )
            })?;
            quote_mark
         }

         Quote::StraightSingle => {
            if prev.is_some_and(|c| c.is_ascii_digit()) {
               output.replace(start..end, |output| output.write_char('′'))?;
               prev = Some('′');
               continue;
            }

            if is_inside_word(prev, next) {
               output.replace(start..end, |output| output.write_char('’'))?;
               prev = Some('’');
               continue;
            }

            let tag = tag_for(prev, next);
            let quote_mark = match tag {
               Tag::Open => {
                  if next.is_some_and(|c| c.is_ascii_digit()) {
                     '’'
                  } else {
                     let last = *last_non_apostrophe_single.get_or_insert_with(|| {
                        last_non_apostrophe_single_quote(content, end, token.ch)
                     });
                     if last.is_some_and(|last| last > start) {
                        '‘'
                     } else {
                        '’'
                     }
                  }
               }
               Tag::Close => '’',
            };
            let mut buffer = [0; 4];
            output.replace(start..end, |output| {
               push(
                  output,
                  tag,
                  Type::Single,
                  quote_mark.encode_utf8(&mut buffer),
               )
            })?;
            quote_mark
         }

         Quote::CurlyDouble => {
            let tag = tag_for(prev, next);
            output.replace(start..end, |output| {
               push(output, tag, Type::Double, token.raw)
            })?;
            token.ch
         }

         Quote::CurlySingle => {
            if is_inside_word(prev, next) {
               prev = Some(token.ch);
               continue;
            }
            let tag = tag_for(prev, next);
            output.replace(start..end, |output| {
               push(output, tag, Type::Single, token.raw)
            })?;
            token.ch
         }
      };
      prev = Some(quote_char);
   }

   output.finish()?;
   Ok(())
}

struct QuoteOutput<'a, 'b> {
   content: &'a str,
   output: &'b mut dyn Write,
   last_copied: Option<usize>,
}

impl<'a, 'b> QuoteOutput<'a, 'b> {
   fn new(content: &'a str, output: &'b mut dyn Write) -> Self {
      QuoteOutput {
         content,
         output,
         last_copied: None,
      }
   }

   fn replace(
      &mut self,
      quote_range: std::ops::Range<usize>,
      write_replacement: impl FnOnce(&mut dyn Write) -> fmt::Result,
   ) -> fmt::Result {
      let last_copied = self.last_copied.unwrap_or(0);
      if last_copied < quote_range.start {
         self
            .output
            .write_str(&self.content[last_copied..quote_range.start])?;
      }

      write_replacement(&mut *self.output)?;
      self.last_copied = Some(quote_range.end);
      Ok(())
   }

   fn finish(self) -> fmt::Result {
      if let Some(last_copied) = self.last_copied
         && last_copied < self.content.len()
      {
         self.output.write_str(&self.content[last_copied..])?;
      }
      Ok(())
   }
}

fn next_token_in(input: &str) -> Token<'_> {
   if input.starts_with('&')
      && let Some(token) = Token::parse_entity(input)
   {
      return token;
   }

   let ch = input.chars().next().expect("input is not empty");
   let quote = match ch {
      '"' => Some(Quote::StraightDouble),
      '\'' => Some(Quote::StraightSingle),
      '“' | '”' | '„' => Some(Quote::CurlyDouble),
      '‘' | '’' | '‚' => Some(Quote::CurlySingle),
      _ => None,
   };
   Token {
      raw: &input[..ch.len_utf8()],
      ch,
      quote,
   }
}

fn next_logical_char_in(input: &str) -> Option<char> {
   if input.is_empty() {
      return None;
   }

   if input.starts_with('&')
      && let Some(token) = Token::parse_entity(input)
   {
      return Some(token.ch);
   }

   input.chars().next()
}

struct Token<'a> {
   raw: &'a str,
   ch: char,
   quote: Option<Quote>,
}

impl Token<'_> {
   fn parse_entity(input: &str) -> Option<Token<'_>> {
      /// The size of the longest entity to scan for (`&ldquo;` etc.).
      const MAX_ENTITY_BYTES: usize = 8;

      let bytes = input.as_bytes();
      let search_end = bytes.len().min(MAX_ENTITY_BYTES);
      let semicolon = 1 + bytes[1..search_end].iter().position(|&b| b == b';')?;
      let body = &input[1..semicolon];
      if body.is_empty() {
         return None;
      }

      let (ch, quote) = if let Some(number) = body.strip_prefix('#') {
         let codepoint = if let Some(hex) = number
            .strip_prefix('x')
            .or_else(|| number.strip_prefix('X'))
         {
            u32::from_str_radix(hex, 16).ok()?
         } else {
            number.parse::<u32>().ok()?
         };
         let ch = char::from_u32(codepoint)?;
         let quote = match ch {
            '"' => Some(Quote::StraightDouble),
            '\'' => Some(Quote::StraightSingle),
            '“' | '”' | '„' => Some(Quote::CurlyDouble),
            '‘' | '’' | '‚' => Some(Quote::CurlySingle),
            _ => None,
         };
         (ch, quote)
      } else if !body.bytes().all(|b| b.is_ascii_alphanumeric()) {
         return None;
      } else {
         match body {
            "quot" => ('"', Some(Quote::StraightDouble)),
            "apos" => ('\'', Some(Quote::StraightSingle)),
            "ldquo" => ('“', Some(Quote::CurlyDouble)),
            "rdquo" => ('”', Some(Quote::CurlyDouble)),
            "bdquo" => ('„', Some(Quote::CurlyDouble)),
            "lsquo" => ('‘', Some(Quote::CurlySingle)),
            "rsquo" => ('’', Some(Quote::CurlySingle)),
            "sbquo" => ('‚', Some(Quote::CurlySingle)),
            "nbsp" | "thinsp" | "hairsp" => (' ', None),
            "mdash" => ('—', None),
            "ndash" => ('–', None),
            _ => ('&', None),
         }
      };

      Some(Token {
         raw: &input[..semicolon + 1],
         ch,
         quote,
      })
   }
}

#[derive(Clone, Copy)]
enum Quote {
   StraightDouble,
   StraightSingle,
   CurlyDouble,
   CurlySingle,
}

#[derive(PartialEq, Eq)]
enum Tag {
   Open,
   Close,
}

#[derive(Clone, Copy)]
enum Type {
   Single,
   Double,
}

fn push(
   output: &mut dyn Write,
   tag: Tag,
   quote_type: Type,
   quote_mark: &str,
) -> fmt::Result {
   let (open, close) = match (tag, quote_type) {
      (Tag::Open, Type::Single) => ("<open-quote type=\"single\">", "</open-quote>"),
      (Tag::Open, Type::Double) => ("<open-quote type=\"double\">", "</open-quote>"),
      (Tag::Close, Type::Single) => ("<close-quote type=\"single\">", "</close-quote>"),
      (Tag::Close, Type::Double) => ("<close-quote type=\"double\">", "</close-quote>"),
   };
   output.write_str(open)?;
   output.write_str(quote_mark)?;
   output.write_str(close)?;
   Ok(())
}

fn tag_for(prev: Option<char>, next: Option<char>) -> Tag {
   match prev {
      None => Tag::Open,
      Some(c) if c.is_whitespace() => Tag::Open,
      Some('′' | '″') => match next {
         Some(n) if !n.is_whitespace() && !is_closing_punctuation(n) => Tag::Open,
         Some(_) | None => Tag::Close,
      },
      Some(
         '(' | '[' | '{' | '<' | '—' | '–' | '-' | '/' | ':' | '«' | '‹' | '¿' | '¡',
      ) => Tag::Open,
      Some('“' | '‘' | '„' | '‚') => match next {
         Some(n) if !n.is_whitespace() && !is_closing_punctuation(n) => Tag::Open,
         Some(_) | None => Tag::Close,
      },
      Some(_) => Tag::Close,
   }
}

fn is_closing_punctuation(c: char) -> bool {
   matches!(
      c,
      '.' | ',' | ';' | ':' | '!' | '?' | ')' | ']' | '}' | '>' | '»' | '›'
   )
}

fn is_inside_word(prev: Option<char>, next: Option<char>) -> bool {
   prev.is_some_and(|c| c.is_alphanumeric()) && next.is_some_and(|c| c.is_alphanumeric())
}

fn last_non_apostrophe_single_quote(
   content: &str,
   start: usize,
   prev_char: char,
) -> Option<usize> {
   let mut rest = &content[start..];
   let mut offset = start;
   let mut prev = Some(prev_char);
   let mut last = None;

   while !rest.is_empty() {
      let token = next_token_in(rest);
      let len = token.raw.len();
      let next = next_logical_char_in(&rest[len..]);
      if matches!(
         token.quote,
         Some(Quote::StraightSingle | Quote::CurlySingle)
      ) && !is_inside_word(prev, next)
      {
         last = Some(offset);
      }
      prev = Some(token.ch);
      offset += len;
      rest = &rest[len..];
   }

   last
}
